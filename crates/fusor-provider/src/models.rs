//! Model aliases: the short names Claude Code's `model` setting and `--model` accept,
//! resolved to the full model ids the API, the price table and the session log use; and
//! model references, `provider:model` (Ruling P1).
//!
//! The Claude aliases follow the Anthropic API column of Claude Code's model configuration docs,
//! <https://code.claude.com/docs/en/model-config#model-aliases>.

use std::fmt;

use fusor_protocol::{ModelRef, ProviderId};

use crate::catalogue::{Model, by_alias};

/// The suffix that selects a model's 1M-token context window, matched in any case.
const ONE_M_SUFFIX: &str = "[1m]";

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

/// A Claude override names a literal ID at Anthropic. Only Claude's own
/// aliases and special choices are reserved in these variables.
fn resolve_alias(
    alias: &Model,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(String, bool), OverrideError> {
    if let Some(var) = alias.override_var
        && let Some(value) = env(var).filter(|v| !v.is_empty())
    {
        let (id, suffix) = strip_one_m(&value);
        if matches!(id, "default" | "opusplan")
            || by_alias(id).is_some_and(|row| row.override_var.is_some())
        {
            return Err(OverrideError {
                var,
                alias: id.to_owned(),
            });
        }
        return Ok((id.to_owned(), suffix));
    }
    Ok((alias.direct.1.to_owned(), false))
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

/// What a `--model`, `--sidekick-model` or settings value chooses, with its provider named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// A model at its provider. `one_m`: the name, or the override variable an alias
    /// resolved through, asked for the 1M context window with `[1m]`.
    Model { model: ModelRef, one_m: bool },
    /// `default`: no override, so the caller's default model applies.
    Default,
    /// `opusplan`: plan-mode model switching, not supported yet.
    OpusPlan,
}

/// Resolve a flag or setting. An explicit provider takes precedence over aliases
/// and ID prefixes. Only direct Anthropic models can carry the `[1m]` suffix.
pub fn choose_ref(s: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Chosen, ModelRefError> {
    match s {
        "default" => return Ok(Chosen::Default),
        "opusplan" => return Ok(Chosen::OpusPlan),
        _ => {}
    }
    let (prefix, raw) = match s.split_once(':') {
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
            if provider == ProviderId::Anthropic && matches!(rest, "default" | "opusplan") {
                return Err(ModelRefError::Bare {
                    name: rest.to_owned(),
                });
            }
            (Some(provider), rest)
        }
        None => (None, s),
    };
    let (name, suffix) = strip_one_m(raw);
    // Resolve only aliases belonging to the named provider. An override can
    // change the ID, but the alias still belongs to its original provider.
    let alias = by_alias(name).filter(|m| prefix.is_none_or(|p| p == m.direct.0));
    let provider = match prefix.or_else(|| alias.map(|m| m.direct.0)) {
        Some(p) => p,
        None if name.starts_with("claude-") => ProviderId::Anthropic,
        None if name.starts_with("gpt-") => ProviderId::OpenAi,
        None => return Err(ModelRefError::Bare { name: s.to_owned() }),
    };
    let (model, override_suffix) = match alias {
        Some(row) => resolve_alias(row, env)?,
        None => (name.to_owned(), false),
    };
    let one_m = suffix || override_suffix;
    if provider != ProviderId::Anthropic && one_m {
        return Err(ModelRefError::OneMNotAnthropic { name: s.to_owned() });
    }
    Ok(Chosen::Model {
        model: ModelRef { provider, model },
        one_m,
    })
}

/// [`choose_ref`] for a value that must name a model: `default` and `opusplan` are errors
/// naming the form, and the `[1m]` flag is dropped.
pub fn parse_model_ref(
    s: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ModelRef, ModelRefError> {
    match choose_ref(s, env)? {
        Chosen::Model { model, .. } => Ok(model),
        Chosen::Default | Chosen::OpusPlan => Err(ModelRefError::Bare { name: s.to_owned() }),
    }
}

/// The OpenRouter slug of an Anthropic model id, as OpenRouter's model list and the price
/// table write it: `claude-opus-5-5` is `anthropic/claude-opus-5.5`. An id that does not end
/// in a two-part version keeps its form.
pub fn openrouter_claude(id: &str) -> String {
    let dotted = id
        .rsplit_once('-')
        .filter(|(head, minor)| {
            let major = head.rsplit_once('-').map_or("", |(_, m)| m);
            [major, *minor]
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|(head, minor)| format!("{head}.{minor}"));
    format!("anthropic/{}", dotted.as_deref().unwrap_or(id))
}

fn upstream_parts(model: &ModelRef) -> (&str, &str) {
    if model.provider != ProviderId::OpenRouter {
        return (model.provider.as_str(), &model.model);
    }
    let slug = model.model.strip_prefix('~').unwrap_or(&model.model);
    if let Some(row) = crate::catalogue::find(ProviderId::OpenRouter, slug) {
        return (row.direct.0.as_str(), row.direct.1);
    }
    // Personal price rows can name routes outside the catalogue.
    slug.split_once('/')
        .filter(|(vendor, _)| !vendor.is_empty())
        .unwrap_or(("", slug))
}

/// The direct provider or the vendor named by an OpenRouter slug.
pub fn upstream(model: &ModelRef) -> &str {
    upstream_parts(model).0
}

/// Compare resolved model identities without changing the route used for
/// pricing or access. Alias and window resolution precede this comparison.
pub fn same_model(a: &ModelRef, b: &ModelRef) -> bool {
    let (vendor, left) = upstream_parts(a);
    let (other, right) = upstream_parts(b);
    vendor == other
        && (left == right
            || (vendor == ProviderId::Anthropic.as_str()
                && openrouter_claude(left) == openrouter_claude(right)))
}

/// Retired model ids and the model to try instead. The ids are those Anthropic's model
/// deprecations page lists as retired (checked 2026-12-14). The replacement is the current
/// model of the same tier, which can be newer than the one that page names. The table is
/// read only after a provider has refused a model or does not offer it, so `-p` and
/// `fusor setup` can name the replacement.
pub const RETIRED: &[(&str, &str)] = &[
    ("claude-1.0", "claude-sonnet-5-5"),
    ("claude-1.1", "claude-sonnet-5-5"),
    ("claude-1.2", "claude-sonnet-5-5"),
    ("claude-1.3", "claude-sonnet-5-5"),
    ("claude-instant-1.0", "claude-haiku-5-5"),
    ("claude-instant-1.1", "claude-haiku-5-5"),
    ("claude-instant-1.2", "claude-haiku-5-5"),
    ("claude-2.0", "claude-sonnet-5-5"),
    ("claude-2.1", "claude-sonnet-5-5"),
    ("claude-3-haiku-20240307", "claude-haiku-5-5"),
    ("claude-3-sonnet-20240229", "claude-sonnet-5-5"),
    ("claude-3-opus-20240229", "claude-opus-5-5"),
    ("claude-3-5-haiku-20241022", "claude-haiku-5-5"),
    ("claude-3-5-sonnet-20240620", "claude-sonnet-5-5"),
    ("claude-3-5-sonnet-20241022", "claude-sonnet-5-5"),
    ("claude-3-7-sonnet-20250219", "claude-sonnet-5-5"),
    ("claude-sonnet-4-20250514", "claude-sonnet-5-5"),
    ("claude-sonnet-4-5-20250929", "claude-sonnet-5-5"),
    ("claude-opus-4-20250514", "claude-opus-5-5"),
    ("claude-opus-4-1-20250805", "claude-opus-5-5"),
];

/// The model to try in place of `model`, which a provider refused as retired or does not
/// offer: its [`RETIRED`] replacement, else the newest model of the same family (the same
/// name with its version numbers left out) in `offered`, a provider's model list.
pub fn retired_replacement(model: &str, offered: &[String]) -> Option<String> {
    let bare = model.rsplit_once(':').map_or(model, |(_, m)| m);
    if let Some((_, new)) = RETIRED.iter().find(|(old, _)| *old == bare) {
        return Some((*new).to_owned());
    }
    let family = |id: &str| -> Vec<String> {
        id.split(['-', '/'])
            .filter(|p| !p.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .map(str::to_owned)
            .collect()
    };
    // The version numbers in order, compared as numbers: `6-10` is newer than `6-9`.
    let version = |id: &str| -> Vec<u64> {
        id.split(['-', '/', '.'])
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .map(|p| p.parse().unwrap_or(u64::MAX))
            .collect()
    };
    let want = family(bare);
    offered
        .iter()
        .filter(|id| id.as_str() != bare && family(id) == want)
        .max_by_key(|id| (version(id), id.as_str()))
        .cloned()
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

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn model_identity_follows_the_upstream_across_routes() {
        for (direct, route, vendor) in [
            ("best[1M]", "anthropic/claude-opus-5.5", "anthropic"),
            ("luna", "openai/gpt-6-luna", "openai"),
            ("openai:custom", "~openai/custom", "openai"),
            (
                "anthropic:claude-other-1-2",
                "anthropic/claude-other-1.2",
                "anthropic",
            ),
        ] {
            let direct = parse_model_ref(direct, &none).unwrap();
            let routed = parse_model_ref(&format!("openrouter:{route}"), &none).unwrap();
            assert_eq!(upstream(&direct), vendor);
            assert_eq!(upstream(&routed), vendor);
            assert!(same_model(&direct, &routed));
            assert!(same_model(&routed, &direct));
        }
    }

    #[test]
    fn model_identity_is_transitive_across_anthropic_spellings() {
        for (id, slug) in [
            ("claude-opus-5-5", "anthropic/claude-opus-5.5"),
            ("claude-other-1-2", "~anthropic/claude-other-1.2"),
        ] {
            let direct = parse_model_ref(id, &none).unwrap();
            let dashed = parse_model_ref(&format!("openrouter:anthropic/{id}"), &none).unwrap();
            let dotted = parse_model_ref(&format!("openrouter:{slug}"), &none).unwrap();
            assert!(same_model(&direct, &dashed));
            assert!(same_model(&direct, &dotted));
            assert!(same_model(&dashed, &dotted));
            assert!(same_model(&dotted, &dashed));
        }
    }

    #[test]
    fn model_identity_keeps_versions_and_vendors_distinct() {
        let model = |s| parse_model_ref(s, &none).unwrap();
        let opus = model("opus");
        assert!(same_model(&opus, &model("anthropic:best[1m]")));
        assert!(!same_model(
            &opus,
            &model("openrouter:anthropic/claude-opus-5.4")
        ));
        assert!(!same_model(
            &model("openai:custom"),
            &model("anthropic:custom")
        ));
        let other = model("openrouter:vendor/custom");
        assert_eq!(upstream(&other), "vendor");
        assert!(!same_model(&other, &model("openrouter:openai/custom")));
        assert!(same_model(&other, &model("openrouter:~vendor/custom")));
    }

    fn anthropic(id: &str, one_m: bool) -> Chosen {
        Chosen::Model {
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: id.to_owned(),
            },
            one_m,
        }
    }

    #[test]
    fn aliases_resolve_to_full_ids() {
        for (alias, id) in [
            ("opus", "claude-opus-5-5"),
            ("sonnet", "claude-sonnet-5-5"),
            ("haiku", "claude-haiku-5-5"),
            ("fable", "claude-fable-5-2"),
            ("best", "claude-opus-5-5"),
        ] {
            assert_eq!(choose_ref(alias, &none).unwrap(), anthropic(id, false));
        }
    }

    #[test]
    fn the_1m_suffix_is_stripped_and_recorded() {
        for (model, want) in [
            ("opus[1m]", "claude-opus-5-5"),
            ("sonnet[1M]", "claude-sonnet-5-5"),
            ("claude-opus-5-5[1m]", "claude-opus-5-5"),
        ] {
            assert_eq!(
                choose_ref(model, &none).unwrap(),
                anthropic(want, true),
                "{model}"
            );
        }
    }

    #[test]
    fn default_and_opusplan_are_not_models() {
        assert_eq!(choose_ref("default", &none).unwrap(), Chosen::Default);
        assert_eq!(choose_ref("opusplan", &none).unwrap(), Chosen::OpusPlan);
    }

    #[test]
    fn override_variables_redirect_their_alias() {
        let env = |var: &str| match var {
            "ANTHROPIC_DEFAULT_FABLE_MODEL" => Some("claude-fable-5-1".to_owned()),
            "ANTHROPIC_DEFAULT_OPUS_MODEL" => Some("my-opus[1m]".to_owned()),
            "ANTHROPIC_DEFAULT_HAIKU_MODEL" => Some(String::new()),
            _ => None,
        };
        let pick = |m: &str| choose_ref(m, &env).unwrap();
        assert_eq!(pick("fable"), anthropic("claude-fable-5-1", false));
        // `best` follows the Opus variable, and an override may carry `[1m]` too.
        for m in ["opus", "best"] {
            assert_eq!(pick(m), anthropic("my-opus", true), "{m}");
        }
        // An empty variable counts as unset, and an unset one keeps the built-in target.
        assert_eq!(pick("haiku"), anthropic("claude-haiku-5-5", false));
        assert_eq!(pick("sonnet"), anthropic("claude-sonnet-5-5", false));
        // A full id is never redirected.
        assert_eq!(
            pick("claude-fable-5-2"),
            anthropic("claude-fable-5-2", false)
        );
    }

    #[test]
    fn openai_short_names_are_literal_ids_in_claude_overrides() {
        for alias in ["fable", "opus", "best", "sonnet", "haiku"] {
            for id in ["luna", "sol", "terra", "astra"] {
                let env = |_: &str| Some(id.to_owned());
                assert_eq!(
                    choose_ref(alias, &env).unwrap(),
                    anthropic(id, false),
                    "{alias} -> {id}"
                );
            }
        }
    }

    #[test]
    fn an_override_naming_an_alias_is_an_error() {
        for value in ["opus", "fable[1m]", "best", "default", "opusplan"] {
            let env =
                |var: &str| (var == "ANTHROPIC_DEFAULT_FABLE_MODEL").then(|| value.to_owned());
            let err = choose_ref("fable", &env).unwrap_err();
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
        assert!(choose_ref("claude-opus-5-5", &env).is_ok());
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
            assert_eq!(choose_ref(m, &none).unwrap(), anthropic(m, false));
        }
    }

    #[test]
    fn an_unknown_name_needs_a_provider() {
        for id in ["claude-unpriced-9", "mystery", "Opus"] {
            let name = format!("anthropic:{id}");
            assert_eq!(choose_ref(&name, &none).unwrap(), anthropic(id, false));
        }
        // Aliases are matched exactly, as written in the docs.
        assert!(matches!(
            choose_ref("Opus", &none),
            Err(ModelRefError::Bare { .. })
        ));
    }
}
