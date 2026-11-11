//! Model aliases: the short names Claude Code's `model` setting and `--model` accept,
//! resolved to the full model ids the API, the price table and the session log use.
//!
//! The table follows the Anthropic API column of Claude Code's model configuration docs,
//! <https://code.claude.com/docs/en/model-config#model-aliases>.

/// Each alias, the model id it stands for, and the variable that redirects it.
pub const ALIASES: &[(&str, &str, &str)] = &[
    ("opus", "claude-opus-5-5", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("best", "claude-opus-5-5", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    (
        "sonnet",
        "claude-sonnet-5-5",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
    ),
    ("haiku", "claude-haiku-5-5", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("fable", "claude-fable-5-2", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
];

/// The variables that redirect an alias.
pub const OVERRIDE_VARS: &[&str] = &[
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
];

/// The suffix that selects a model's 1M-token context window, matched in any case.
const ONE_M_SUFFIX: &str = "[1m]";

/// A resolved model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The full model id, without `[1m]`: what the API and the price table see.
    pub id: String,
    /// The name carried a `[1m]` suffix. It does not change the price.
    pub one_m: bool,
}

/// What a `model` setting or `--model` value chooses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Model(Resolved),
    /// `default`: no override, so the caller's default model applies.
    Default,
    /// `opusplan`: plan-mode model switching, not supported yet. The caller's default
    /// model applies.
    OpusPlan,
}

/// Resolves `model`. An alias resolves to its model id, or to the value of its override
/// variable when `env` returns a non-empty one. Anything else, a full id or an unknown
/// name, is kept, and pricing then decides whether it can run. A trailing `[1m]` is
/// stripped and recorded.
pub fn choose(model: &str, env: &dyn Fn(&str) -> Option<String>) -> Choice {
    match model {
        "default" => return Choice::Default,
        "opusplan" => return Choice::OpusPlan,
        _ => {}
    }
    let (name, mut one_m) = strip_one_m(model);
    let id = match ALIASES.iter().find(|(alias, _, _)| *alias == name) {
        Some((_, target, var)) => match env(var).filter(|v| !v.is_empty()) {
            Some(over) => {
                let (over, over_one_m) = strip_one_m(&over);
                one_m |= over_one_m;
                over.to_owned()
            }
            None => (*target).to_owned(),
        },
        None => name.to_owned(),
    };
    Choice::Model(Resolved { id, one_m })
}

fn strip_one_m(model: &str) -> (&str, bool) {
    let split = model.len().saturating_sub(ONE_M_SUFFIX.len());
    match model.get(split..) {
        Some(tail) if split > 0 && tail.eq_ignore_ascii_case(ONE_M_SUFFIX) => {
            (&model[..split], true)
        }
        _ => (model, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{BUILTIN_PRICES, load_price_table};

    fn none(_: &str) -> Option<String> {
        None
    }

    fn id(model: &str) -> String {
        match choose(model, &none) {
            Choice::Model(r) => r.id,
            other => panic!("{model}: {other:?}"),
        }
    }

    #[test]
    fn aliases_resolve_to_full_ids() {
        assert_eq!(id("opus"), "claude-opus-5-5");
        assert_eq!(id("sonnet"), "claude-sonnet-5-5");
        assert_eq!(id("haiku"), "claude-haiku-5-5");
        assert_eq!(id("fable"), "claude-fable-5-2");
        assert_eq!(id("best"), "claude-opus-5-5");
    }

    #[test]
    fn the_1m_suffix_is_stripped_and_recorded() {
        for (model, want) in [
            ("opus[1m]", "claude-opus-5-5"),
            ("sonnet[1M]", "claude-sonnet-5-5"),
            ("claude-opus-5-5[1m]", "claude-opus-5-5"),
        ] {
            assert_eq!(
                choose(model, &none),
                Choice::Model(Resolved {
                    id: want.into(),
                    one_m: true
                }),
                "{model}"
            );
        }
        assert_eq!(
            choose("opus", &none),
            Choice::Model(Resolved {
                id: "claude-opus-5-5".into(),
                one_m: false
            })
        );
    }

    #[test]
    fn default_and_opusplan_are_not_models() {
        assert_eq!(choose("default", &none), Choice::Default);
        assert_eq!(choose("opusplan", &none), Choice::OpusPlan);
    }

    #[test]
    fn override_variables_redirect_their_alias() {
        let env = |var: &str| match var {
            "ANTHROPIC_DEFAULT_FABLE_MODEL" => Some("claude-fable-5-1".to_owned()),
            "ANTHROPIC_DEFAULT_OPUS_MODEL" => Some("my-opus[1m]".to_owned()),
            "ANTHROPIC_DEFAULT_HAIKU_MODEL" => Some(String::new()),
            _ => None,
        };
        let pick = |m: &str| choose(m, &env);
        assert_eq!(
            pick("fable"),
            Choice::Model(Resolved {
                id: "claude-fable-5-1".into(),
                one_m: false
            })
        );
        // `best` follows the Opus variable, and an override may carry `[1m]` too.
        for m in ["opus", "best"] {
            assert_eq!(
                pick(m),
                Choice::Model(Resolved {
                    id: "my-opus".into(),
                    one_m: true
                }),
                "{m}"
            );
        }
        // An empty variable counts as unset; an unset one keeps the built-in target.
        assert_eq!(id_with(&env, "haiku"), "claude-haiku-5-5");
        assert_eq!(id_with(&env, "sonnet"), "claude-sonnet-5-5");
        // A full id is never redirected.
        assert_eq!(id_with(&env, "claude-fable-5-2"), "claude-fable-5-2");
    }

    fn id_with(env: &dyn Fn(&str) -> Option<String>, model: &str) -> String {
        match choose(model, env) {
            Choice::Model(r) => r.id,
            other => panic!("{model}: {other:?}"),
        }
    }

    #[test]
    fn full_ids_are_unchanged() {
        for m in ["claude-opus-5-5", "claude-fable-5-1", "claude-haiku-5-5"] {
            assert_eq!(id(m), m);
        }
    }

    #[test]
    fn unknown_names_pass_through() {
        assert_eq!(id("claude-unpriced-9"), "claude-unpriced-9");
        assert_eq!(id("mystery"), "mystery");
        // Aliases are matched exactly, as written in the docs.
        assert_eq!(id("Opus"), "Opus");
    }

    #[test]
    fn every_alias_target_has_a_builtin_price() {
        let table = load_price_table(BUILTIN_PRICES, None).expect("the built-in table loads");
        for (alias, id, _) in ALIASES {
            assert!(
                table.lookup(id).is_some(),
                "`{alias}` -> `{id}` has no price"
            );
        }
    }
}
