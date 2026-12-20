//! Resolve a new session without prompting, importing settings or contacting providers.
use std::collections::BTreeSet;
use std::path::PathBuf;

use fusor_config::MergedSettings;
use fusor_policy::PermissionMode;
use fusor_protocol::{AgentRole, ProviderId};
use fusor_secrets::Scanner;
use fusor_supervisor::profile::LevelName;
use rust_decimal::Decimal;

use crate::headless::{self, EffortArg, ModelChoices, ModelSource, ResolvedModel, Skipped};
use crate::{Launch, access, launch_plan, stats};

pub(super) const PLAN_UNCHECKED: &str = "not checked: depends on your plan's model list";

/// Only launch options that change a reported setting. Global within `config` so
/// both `config --json` and the original `config report --json` work.
#[derive(Default, clap::Args)]
pub(crate) struct Options {
    /// Print the report as JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Include an additional settings file.
    #[arg(long, global = true, value_name = "FILE")]
    pub settings: Option<PathBuf>,
    /// Preview a lead model.
    #[arg(long, global = true)]
    model: Option<String>,
    /// Preview a sidekick model or `none`.
    #[arg(long, global = true)]
    sidekick_model: Option<String>,
    /// Resolve a solo launch.
    #[arg(long, global = true)]
    no_delegate: bool,
    /// Override the lead effort request.
    #[arg(long, global = true, value_enum)]
    pub effort: Option<EffortArg>,
    /// Preview the standard or max level.
    #[arg(long, global = true)]
    pub level: Option<LevelName>,
    /// Preview a session budget in US dollars.
    #[arg(long, global = true, value_parser = headless::parse_budget)]
    pub max_budget_usd: Option<Decimal>,
    /// Preview a starting permission mode.
    #[arg(long, global = true, value_parser = parse_mode)]
    pub permission_mode: Option<PermissionMode>,
    /// Select local OpenAI access for this report.
    #[arg(long, global = true, value_enum)]
    pub openai_auth: Option<access::Access>,
}

fn parse_mode(s: &str) -> Result<PermissionMode, String> {
    PermissionMode::parse(s).ok_or_else(|| "unknown permission mode".into())
}

pub(crate) struct Role {
    pub model: Option<ResolvedModel>,
    pub source: ModelSource,
    pub check: Option<&'static str>,
    pub error: Option<String>,
}

impl Role {
    pub fn full(&self) -> String {
        self.model.as_ref().map_or_else(
            || "none".into(),
            |m| format!("{}{}", m.model, if m.one_m { "[1m]" } else { "" }),
        )
    }
}

/// Preserve a valid lead even if the sidekick fails, and keep rejected choices
/// even if a fallback cannot be resolved.
pub(crate) struct Resolution {
    pub lead: Result<Role, String>,
    pub sidekick: Result<Role, String>,
    pub skipped: Skipped,
    pub available: BTreeSet<ProviderId>,
    pub auth: Result<Option<access::Access>, String>,
}

impl Resolution {
    pub fn new(
        launch: &Launch,
        settings: &MergedSettings,
        flags: &Options,
        keys: &headless::ProviderKeys,
        scanner: &Scanner,
    ) -> Self {
        let selection = access::with_backend(
            &launch.paths,
            keys,
            scanner,
            flags.openai_auth,
            settings.openai_settings(),
            access::installed().as_deref(),
        );
        let available = selection
            .as_ref()
            .map(|s| s.available(keys))
            .unwrap_or_default();
        let prices = stats::prices(&launch.paths.fusor_dir);
        let choices = ModelChoices {
            resuming: false,
            flags: (flags.model.as_deref(), flags.sidekick_model.as_deref()),
            settings,
            env: &launch.env,
            available: &available,
        };
        let resolve = |role, skipped: &mut Vec<String>| {
            let selection = selection.as_ref().map_err(Clone::clone)?;
            let check = |model: &fusor_protocol::ModelRef| {
                launch_plan::check_candidate(model, &prices, &available)?;
                selection.check_role_offline(model, scanner)
            };
            let choice = choices
                .choose_role(role, Some(&check), skipped)
                .map_err(|e| e.to_string())?;
            let mut note = None;
            let mut error = None;
            if let Some(model) = &choice.model {
                let on_plan = selection.uses_plan(model.model.provider);
                // Repository candidates were already checked by choose_role. Keep
                // the legacy report's named model for a missing key or price, but
                // distinguish that choice from a fallback that can actually run.
                if choice.source.folder().is_none()
                    && let Err(reason) = check(&model.model)
                {
                    if on_plan {
                        return Err(reason);
                    }
                    error = Some(reason);
                }
                note = on_plan.then_some(PLAN_UNCHECKED);
            }
            Ok(Role {
                model: choice.model,
                source: choice.source,
                check: note,
                error,
            })
        };
        let mut skipped = Skipped::default();
        let lead = resolve(AgentRole::Lead, &mut skipped.lead);
        let sidekick = if flags.no_delegate {
            Ok(Role {
                model: None,
                source: ModelSource::Flag("--no-delegate"),
                check: None,
                error: None,
            })
        } else {
            resolve(AgentRole::Sidekick, &mut skipped.sidekick)
        };
        Self {
            lead,
            sidekick,
            skipped,
            available,
            auth: selection.map(|s| s.access),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_run::tests::project;
    use fusor_config::{TrustState, load_settings};
    use serde_json::json;
    use std::fs;

    #[test]
    fn managed_leaves_and_rules_name_the_policy_file_even_with_flags() {
        let (_dir, mut paths, fs) = project();
        let dir = paths.home.join("policy");
        let drop_ins = dir.join("managed-settings.d");
        fs::create_dir_all(&drop_ins).unwrap();
        let base = dir.join("managed-settings.json");
        let extra = drop_ins.join("20-more.json");
        fs::write(&base, r#"{"lead":{"model":"sonnet"},"pairEffort":"high","maxBudgetUsd":5,"permissions":{"deny":["Write"]}}"#).unwrap();
        fs::write(
            &extra,
            r#"{"profile":{"level":"max"},"permissions":{"deny":["Edit"]}}"#,
        )
        .unwrap();
        paths.managed_dir = Some(dir);
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let flags = Options {
            model: Some("haiku".into()),
            effort: Some(EffortArg::Low),
            level: Some(LevelName::Standard),
            max_budget_usd: Some(Decimal::TEN),
            ..Default::default()
        };
        let launch = Launch {
            paths,
            fs,
            env: [("ANTHROPIC_API_KEY".into(), "sk-ant-test-key".into())].into(),
        };
        let (keys, scanner) = crate::launch::keys_and_scanner(&launch);
        let roles = Resolution::new(&launch, &settings, &flags, &keys, &scanner);
        let report = super::super::effective::settings(&launch, &settings, &flags, &roles, &[]);
        for (key, expected, file) in [
            ("lead.model", json!("anthropic:claude-sonnet-5-5"), &base),
            ("lead.effort", json!("high"), &base),
            ("profile.level", json!("max"), &extra),
            ("maxBudgetUsd", json!(5), &base),
        ] {
            assert_eq!(
                report[key],
                json!({"source":"managed policy","value":expected,"file":file})
            );
        }
        assert_eq!(report["permissions.deny"][0]["file"], json!(extra));
        assert_eq!(report["permissions.deny"][1]["file"], json!(base));
    }
}
