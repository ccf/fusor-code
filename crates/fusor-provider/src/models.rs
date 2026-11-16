//! Model aliases: the short names Claude Code's `model` setting and `--model` accept,
//! resolved to the full model ids the API, the price table and the session log use; and
//! model references, `provider:model` (Ruling P1).
//!
//! The table follows the Anthropic API column of Claude Code's model configuration docs,
//! <https://code.claude.com/docs/en/model-config#model-aliases>.

use std::fmt;

use fusor_protocol::{ModelRef, ProviderId};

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

/// An override variable names something other than a model id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideError {
    pub var: &'static str,
    pub alias: String,
}

impl fmt::Display for OverrideError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is set to the alias `{}`; set a full model id",
            self.var, self.alias
        )
    }
}

impl std::error::Error for OverrideError {}

/// What a caller says when `opusplan` falls back to `default_model`.
pub fn opusplan_note(default_model: &str) -> String {
    format!("opusplan (plan-mode model switching) is not supported yet; using {default_model}")
}

/// Resolves `model`. An alias resolves to its model id, or to the value of its override
/// variable when `env` returns a non-empty one; a value that is itself an alias,
/// `default` or `opusplan` is an error. Anything else, a full id or an unknown name, is
/// kept, and pricing then decides whether it can run. A trailing `[1m]` is stripped and
/// recorded.
pub fn choose(model: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Choice, OverrideError> {
    match model {
        "default" => return Ok(Choice::Default),
        "opusplan" => return Ok(Choice::OpusPlan),
        _ => {}
    }
    let (name, mut one_m) = strip_one_m(model);
    let id = match ALIASES.iter().find(|(alias, _, _)| *alias == name) {
        Some((_, target, var)) => match env(var).filter(|v| !v.is_empty()) {
            Some(over) => {
                let (over, over_one_m) = strip_one_m(&over);
                if is_name(over) {
                    return Err(OverrideError {
                        var,
                        alias: over.to_owned(),
                    });
                }
                one_m |= over_one_m;
                over.to_owned()
            }
            None => (*target).to_owned(),
        },
        None => name.to_owned(),
    };
    Ok(Choice::Model(Resolved { id, one_m }))
}

/// A model name that does not say which provider runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRefError {
    /// An alias's override variable names an alias.
    Override(OverrideError),
    /// `provider:` names no provider Fusor knows.
    UnknownProvider { provider: String },
    /// `provider:` with nothing after it.
    NoModel { provider: ProviderId },
    /// A bare name that is neither an alias, `claude-*` nor `gpt-*`; or `default` or
    /// `opusplan`, which callers handle before parsing.
    Bare { name: String },
    /// A trailing `[1m]` on a model another provider runs.
    OneMNotAnthropic { name: String },
}

impl fmt::Display for ModelRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const FORM: &str = "write it as provider:model, such as openai:gpt-6-luna or \
                            openrouter:openai/gpt-6-luna";
        match self {
            Self::Override(e) => e.fmt(f),
            Self::UnknownProvider { provider } => {
                let known: Vec<&str> = ProviderId::ALL.iter().map(|p| p.as_str()).collect();
                write!(
                    f,
                    "unknown provider `{provider}`: use one of {}",
                    known.join(", ")
                )
            }
            Self::NoModel { provider } => write!(f, "`{provider}:` names no model; {FORM}"),
            Self::Bare { name } => write!(f, "model `{name}` names no provider; {FORM}"),
            Self::OneMNotAnthropic { name } => write!(
                f,
                "model `{name}`: the 1M-context suffix [1m] applies to Anthropic models only"
            ),
        }
    }
}

impl std::error::Error for ModelRefError {}

impl From<OverrideError> for ModelRefError {
    fn from(e: OverrideError) -> Self {
        Self::Override(e)
    }
}

/// Parses a `--model`, `--sidekick-model` or settings value into a model at a provider
/// (Ruling P1). Aliases resolve first, as [`choose`] resolves them, to Anthropic models; a
/// trailing `[1m]` is dropped, and is an error on any other provider's model. Then
/// `provider:model` names its provider, a bare `claude-*` name or alias means Anthropic and a
/// bare `gpt-*` name means OpenAI. Any other bare name is an error naming the form. An
/// Anthropic model given as `anthropic:<alias>` resolves too.
pub fn parse_model_ref(
    s: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ModelRef, ModelRefError> {
    let anthropic = |name: &str| -> Result<String, ModelRefError> {
        match choose(name, env)? {
            Choice::Model(r) => Ok(r.id),
            Choice::Default | Choice::OpusPlan => Err(ModelRefError::Bare {
                name: name.to_owned(),
            }),
        }
    };
    let (provider, model) = match s.split_once(':') {
        Some((p, rest)) => {
            let provider = ProviderId::ALL
                .into_iter()
                .find(|id| id.as_str() == p)
                .ok_or_else(|| ModelRefError::UnknownProvider {
                    provider: p.to_owned(),
                })?;
            if rest.is_empty() {
                return Err(ModelRefError::NoModel { provider });
            }
            let model = match provider {
                ProviderId::Anthropic => anthropic(rest)?,
                _ => rest.to_owned(),
            };
            (provider, model)
        }
        None => {
            let id = anthropic(s)?;
            // An alias is Anthropic's, whatever its override variable names.
            let alias = ALIASES.iter().any(|(a, _, _)| *a == strip_one_m(s).0);
            let provider = if alias || id.starts_with("claude-") {
                ProviderId::Anthropic
            } else if id.starts_with("gpt-") {
                ProviderId::OpenAi
            } else {
                return Err(ModelRefError::Bare { name: s.to_owned() });
            };
            (provider, id)
        }
    };
    if provider != ProviderId::Anthropic && strip_one_m(s).1 {
        return Err(ModelRefError::OneMNotAnthropic { name: s.to_owned() });
    }
    Ok(ModelRef { provider, model })
}

/// An alias, `default` or `opusplan`: a name, not a model id.
fn is_name(value: &str) -> bool {
    matches!(value, "default" | "opusplan") || ALIASES.iter().any(|(a, _, _)| *a == value)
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
        match choose(model, &none).unwrap() {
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
                choose(model, &none).unwrap(),
                Choice::Model(Resolved {
                    id: want.into(),
                    one_m: true
                }),
                "{model}"
            );
        }
        assert_eq!(
            choose("opus", &none).unwrap(),
            Choice::Model(Resolved {
                id: "claude-opus-5-5".into(),
                one_m: false
            })
        );
    }

    #[test]
    fn default_and_opusplan_are_not_models() {
        assert_eq!(choose("default", &none).unwrap(), Choice::Default);
        assert_eq!(choose("opusplan", &none).unwrap(), Choice::OpusPlan);
    }

    #[test]
    fn override_variables_redirect_their_alias() {
        let env = |var: &str| match var {
            "ANTHROPIC_DEFAULT_FABLE_MODEL" => Some("claude-fable-5-1".to_owned()),
            "ANTHROPIC_DEFAULT_OPUS_MODEL" => Some("my-opus[1m]".to_owned()),
            "ANTHROPIC_DEFAULT_HAIKU_MODEL" => Some(String::new()),
            _ => None,
        };
        let pick = |m: &str| choose(m, &env).unwrap();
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
        match choose(model, env).unwrap() {
            Choice::Model(r) => r.id,
            other => panic!("{model}: {other:?}"),
        }
    }

    #[test]
    fn an_override_naming_an_alias_is_an_error() {
        for value in ["opus", "fable[1m]", "default", "opusplan"] {
            let env =
                |var: &str| (var == "ANTHROPIC_DEFAULT_FABLE_MODEL").then(|| value.to_owned());
            let err = choose("fable", &env).unwrap_err();
            let alias = value.trim_end_matches("[1m]");
            assert_eq!(
                err.to_string(),
                format!(
                    "ANTHROPIC_DEFAULT_FABLE_MODEL is set to the alias `{alias}`; \
                     set a full model id"
                ),
                "{value}"
            );
        }
        // The variable is only read for its own alias.
        let env = |_: &str| Some("opus".to_owned());
        assert!(choose("claude-opus-5-5", &env).is_ok());
    }

    #[test]
    fn opusplan_note_names_the_fallback() {
        assert_eq!(
            opusplan_note("claude-opus-5-5"),
            "opusplan (plan-mode model switching) is not supported yet; using claude-opus-5-5"
        );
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
