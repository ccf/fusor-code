//! What the keys and the selected models allow at launch. Planning makes no requests.

use std::collections::BTreeSet;
use std::path::PathBuf;

use fusor_config::MergedSettings;
use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::pricing::PriceTable;

use crate::headless::{ModelError, Models, built, choose_models};

pub(crate) enum Plan {
    Run(Models),
    NoKey,
    /// The lead can run but the keys give no default sidekick.
    LeadAlone(Models),
    Cannot(Cannot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Lead,
    Sidekick,
    NoFusion,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Why {
    NoKey(ProviderId),
    NoPrice,
    NotBuilt,
}

#[allow(dead_code)] // Part 2a-2 uses the details to ask the launch question.
pub(crate) struct Cannot {
    pub which: Which,
    pub model: Option<ModelRef>,
    pub why: Why,
    /// The file that supplied the name, unless it was the user's Fusor settings.
    pub source: Option<PathBuf>,
    /// The existing diagnostic for unattended runs.
    pub today: String,
}

pub(crate) fn plan(
    (lead, sidekick): (Option<&str>, Option<&str>),
    settings: &MergedSettings,
    launch: &crate::Launch,
    available: &BTreeSet<ProviderId>,
    prices: &PriceTable,
    may_delegate: bool,
    check_key: impl Fn(ProviderId) -> Result<(), String>,
) -> Result<Plan, ModelError> {
    if available.is_empty() {
        return Ok(Plan::NoKey);
    }

    let priced = |m: &ModelRef| prices.require_ref(m).is_ok();
    let choose = |delegate| {
        choose_models(
            lead,
            sidekick,
            delegate,
            settings,
            &launch.env,
            available,
            &priced,
        )
    };
    // Resolve the lead on its own first. Even a malformed sidekick must not mask
    // the reason a named lead cannot run.
    let mut models = match choose(false) {
        Ok(models) => models,
        Err(ModelError::NoPairing(e)) => {
            // The only remaining case without a default pair is an OpenAI key alone.
            return Ok(Plan::Cannot(Cannot {
                which: Which::NoFusion,
                model: None,
                why: Why::NoKey(ProviderId::Anthropic),
                source: None,
                today: e.to_string(),
            }));
        }
        Err(e) => return Err(e),
    };

    let check = |which, model: &ModelRef| {
        let (why, today) = if let Err(e) = built(model) {
            (Why::NotBuilt, e.to_string())
        } else if let Err(e) = prices.require_ref(model) {
            let text = if which == Which::Sidekick {
                format!("the sidekick model: {e}")
            } else {
                e.to_string()
            };
            (Why::NoPrice, text)
        } else if let Err(e) = check_key(model.provider) {
            (Why::NoKey(model.provider), e)
        } else {
            return None;
        };
        let file = |key: &str| settings.sources.get(key).map(|(_, path)| path.as_path());
        let source = match which {
            Which::Lead if lead.is_some() => None,
            Which::Lead if settings.lead_model().is_some() => file("/lead/model"),
            Which::Lead if models.refused_model.is_some() => settings.own_model_source(),
            Which::Lead => settings.model_source(),
            Which::Sidekick if sidekick.is_none() => file("/sidekick/model"),
            _ => None,
        };
        Some(Plan::Cannot(Cannot {
            which,
            model: Some(model.clone()),
            why,
            source: source
                .filter(|p| *p != launch.paths.fusor_dir.join("settings.json"))
                .map(PathBuf::from),
            today,
        }))
    };
    if let Some(stop) = check(Which::Lead, &models.lead.model) {
        return Ok(stop);
    }
    if may_delegate {
        // Use the same settings and keys, keeping the lead we just checked.
        let pair = match choose(true) {
            Ok(pair) => pair,
            Err(ModelError::NoSidekick { .. }) => return Ok(Plan::LeadAlone(models)),
            Err(e) => return Err(e),
        };
        if let Some(m) = &pair.sidekick
            && let Some(stop) = check(Which::Sidekick, m)
        {
            return Ok(stop);
        }
        models.sidekick = pair.sidekick;
        models.label = pair.label;
    }
    Ok(Plan::Run(models))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};
    use fusor_protocol::ProviderId::{Anthropic, OpenAi};
    use serde_json::{Value, json};

    use super::*;

    fn with_keys(keys: &[ProviderId], file: &str, value: Value, delegate: bool) -> Plan {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let file = home.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, value.to_string()).unwrap();
        let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, &home.join("repo"), &fs);
        paths.managed_dir = None;
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let prices = crate::stats::prices(&paths.fusor_dir).unwrap();
        plan(
            (None, None),
            &settings,
            &crate::Launch { env, paths, fs },
            &keys.iter().copied().collect(),
            &prices,
            delegate,
            |p| {
                keys.contains(&p)
                    .then_some(())
                    .ok_or_else(|| format!("missing {p}"))
            },
        )
        .unwrap()
    }

    const SAVED: &str = ".fusor/settings.json";

    #[test]
    fn no_key_comes_before_every_model_check() {
        for model in ["unknown:x", "local:llama-3", "claude-unpriced-9", "fable"] {
            let saved = json!({"lead": {"model": model}, "sidekick": {"model": "unknown:x"}});
            assert!(matches!(with_keys(&[], SAVED, saved, true), Plan::NoKey));
        }
    }

    #[test]
    fn a_lead_that_can_run_with_no_sidekick_is_lead_alone() {
        let saved = json!({"lead": {"model": "openai:gpt-6-luna"}});
        let Plan::LeadAlone(models) = with_keys(&[OpenAi], SAVED, saved, true) else {
            panic!("the named lead can run");
        };
        assert_eq!(models.lead.model.to_string(), "openai:gpt-6-luna");
        assert!(models.sidekick.is_none());
    }

    #[test]
    fn a_saved_lead_without_its_key_cannot_run() {
        let saved = json!({"lead": {"model": "openai:gpt-6-luna"}});
        let Plan::Cannot(c) = with_keys(&[Anthropic], SAVED, saved, true) else {
            panic!("missing OpenAI key");
        };
        assert_eq!(c.which, Which::Lead);
        assert_eq!(c.why, Why::NoKey(OpenAi));
        assert_eq!(c.model.unwrap().to_string(), "openai:gpt-6-luna");
        assert_eq!(c.source, None);
        assert_eq!(c.today, "missing openai");

        // A missing lead key also takes precedence over the lack of a default sidekick.
        let claude = ".claude/settings.json";
        let Plan::Cannot(c) = with_keys(&[OpenAi], claude, json!({"model":"fable"}), true) else {
            panic!("missing Anthropic key");
        };
        assert_eq!(c.which, Which::Lead);
        assert_eq!(c.why, Why::NoKey(Anthropic));
        assert!(c.source.unwrap().ends_with(claude));
    }

    #[test]
    fn a_saved_sidekick_without_its_key_cannot_run() {
        let saved = json!({"sidekick": {"model": "openai:gpt-6-luna"}});
        let Plan::Cannot(c) = with_keys(&[Anthropic], SAVED, saved, true) else {
            panic!("missing sidekick key");
        };
        assert_eq!(c.which, Which::Sidekick);
        assert_eq!(c.why, Why::NoKey(OpenAi));
        assert_eq!(c.model.unwrap().to_string(), "openai:gpt-6-luna");
        assert_eq!(c.source, None);
    }

    #[test]
    fn an_openai_key_alone_with_nothing_named_gives_no_fusion() {
        let Plan::Cannot(c) = with_keys(&[OpenAi], SAVED, json!({}), true) else {
            panic!("no pairing");
        };
        assert_eq!(c.which, Which::NoFusion);
        assert_eq!(c.why, Why::NoKey(Anthropic));
        assert!(c.model.is_none() && c.source.is_none());
        assert!(c.today.starts_with("an OpenAI key alone"));
    }

    #[test]
    fn a_session_that_cannot_delegate_checks_no_sidekick() {
        for model in [
            "unknown:x",
            "local:llama-3",
            "claude-unpriced-9",
            "openai:gpt-6-luna",
        ] {
            let saved = json!({"sidekick": {"model": model}});
            let Plan::Run(models) = with_keys(&[Anthropic], SAVED, saved, false) else {
                panic!("unused sidekick {model} stopped the run");
            };
            assert_eq!(models.lead.model.provider, Anthropic);
            assert!(models.sidekick.is_none());
        }
    }
}
