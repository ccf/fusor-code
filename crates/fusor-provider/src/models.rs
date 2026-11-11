//! Model aliases: the short names Claude Code's `model` setting and `--model` accept,
//! resolved to the full model ids the API, the price table and the session log use.
//!
//! The table follows the Anthropic API column of Claude Code's model configuration docs,
//! <https://code.claude.com/docs/en/model-config#model-aliases>.

/// Each alias and the model id it stands for.
pub const ALIASES: &[(&str, &str)] = &[
    ("opus", "claude-opus-5-5"),
    ("best", "claude-opus-5-5"),
    ("sonnet", "claude-sonnet-5-5"),
    ("haiku", "claude-haiku-5-5"),
    ("fable", "claude-fable-5-2"),
];

/// The suffix that selects a model's 1M-token context window. Every model the aliases
/// resolve to runs with that window natively, so the suffix is dropped.
const ONE_M_SUFFIX: &str = "[1m]";

/// The full model id for `model`. An alias resolves to its model id; anything else,
/// a full id or an unknown name, is returned unchanged, and pricing then decides whether
/// it can run. A trailing `[1m]`, in any case, is removed first.
pub fn resolve_model(model: &str) -> String {
    let split = model.len().saturating_sub(ONE_M_SUFFIX.len());
    let model = match model.get(split..) {
        Some(tail) if split > 0 && tail.eq_ignore_ascii_case(ONE_M_SUFFIX) => &model[..split],
        _ => model,
    };
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == model)
        .map_or(model, |(_, id)| id)
        .to_owned()
}

/// The lead model a `--model` flag or `model` setting chooses, resolved. `default`
/// clears the choice, so the caller's own default applies.
pub fn chosen_model(model: Option<String>) -> Option<String> {
    model.filter(|m| m != "default").map(|m| resolve_model(&m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{BUILTIN_PRICES, load_price_table};

    #[test]
    fn aliases_resolve_to_full_ids() {
        assert_eq!(resolve_model("opus"), "claude-opus-5-5");
        assert_eq!(resolve_model("sonnet"), "claude-sonnet-5-5");
        assert_eq!(resolve_model("haiku"), "claude-haiku-5-5");
        assert_eq!(resolve_model("fable"), "claude-fable-5-2");
        assert_eq!(resolve_model("best"), "claude-opus-5-5");
    }

    #[test]
    fn the_1m_suffix_is_dropped_since_every_target_has_a_native_1m_window() {
        assert_eq!(resolve_model("opus[1m]"), "claude-opus-5-5");
        assert_eq!(resolve_model("sonnet[1M]"), "claude-sonnet-5-5");
        assert_eq!(resolve_model("claude-opus-5-5[1m]"), "claude-opus-5-5");
    }

    #[test]
    fn default_means_no_model_chosen() {
        assert_eq!(chosen_model(Some("default".into())), None);
        assert_eq!(
            chosen_model(Some("fable".into())),
            Some("claude-fable-5-2".into())
        );
        assert_eq!(chosen_model(None), None);
    }

    #[test]
    fn full_ids_are_unchanged() {
        for id in ["claude-opus-5-5", "claude-fable-5-1", "claude-haiku-5-5"] {
            assert_eq!(resolve_model(id), id);
        }
    }

    #[test]
    fn unknown_names_pass_through() {
        assert_eq!(resolve_model("claude-unpriced-9"), "claude-unpriced-9");
        assert_eq!(resolve_model("mystery"), "mystery");
        // Aliases are matched exactly, as written in the docs.
        assert_eq!(resolve_model("Opus"), "Opus");
    }

    #[test]
    fn every_alias_target_has_a_builtin_price() {
        let table = load_price_table(BUILTIN_PRICES, None).expect("the built-in table loads");
        for (alias, id) in ALIASES {
            assert!(
                table.lookup(id).is_some(),
                "`{alias}` -> `{id}` has no price"
            );
        }
    }
}
