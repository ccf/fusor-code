//! Resolve a new session without prompting, importing settings or contacting providers.
use std::collections::BTreeSet;
use std::path::PathBuf;

use fusor_config::{MergedSettings, ReadFs, TrustState, folder_settings_not_plain};
use fusor_policy::PermissionMode;
use fusor_protocol::{AgentRole, ProviderId};
use fusor_secrets::Scanner;
use fusor_supervisor::profile::LevelName;
use rust_decimal::Decimal;

use crate::headless::{self, EffortArg, ModelChoices, ModelSource, ResolvedModel, Skipped};
use crate::{Launch, access, carry, launch_plan, stats};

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
    #[command(flatten)]
    pub critic: headless::CriticArgs<true>,
    /// Resolve a solo launch.
    #[arg(long, global = true)]
    pub no_delegate: bool,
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
    // The launch argument with the same spelling stores a String in clap.
    #[arg(long, id = "config_permission_mode", value_name = "MODE", global = true, value_parser = parse_mode)]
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
    pub unavailable: Option<&'static str>,
}

impl Role {
    pub fn full(&self) -> String {
        self.model.as_ref().map_or_else(
            || "none".into(),
            |m| format!("{}{}", m.model, if m.one_m { "[1m]" } else { "" }),
        )
    }
}

pub(crate) enum Purpose {
    /// Init proposes the configured pair even before the first commit.
    Init,
    Report(TrustState),
}

/// Preserve a valid lead even if the sidekick fails, and keep rejected choices
/// even if a fallback cannot be resolved.
pub(crate) struct Resolution {
    pub settings: MergedSettings,
    pub pending: carry::ImportSources,
    pub import_error: Option<String>,
    pub import_diagnostics: carry::ImportDiagnostics,
    pub lead: Result<Role, String>,
    pub sidekick: Result<Role, String>,
    pub skipped: Skipped,
    pub available: BTreeSet<ProviderId>,
    pub auth: Result<Option<access::Access>, String>,
}

impl Resolution {
    /// A blocked alias error can include its own warning. Keep both fields in
    /// JSON, but only print the explanation once in a terminal.
    pub fn import_lines(&self) -> impl Iterator<Item = &String> {
        self.import_diagnostics.lines().filter(|line| {
            !self
                .import_error
                .as_ref()
                .is_some_and(|e| e.contains(line.as_str()))
        })
    }

    pub fn new(
        launch: &Launch,
        fs: &dyn ReadFs,
        settings: MergedSettings,
        flags: &Options,
        keys: &headless::ProviderKeys,
        scanner: &Scanner,
        purpose: Purpose,
    ) -> Self {
        // Scouting needs a trusted folder and readable policy files. Git can
        // affect private work, but never determines which model we resolve.
        let (trust, unavailable) = match purpose {
            Purpose::Init => (TrustState::Trusted, None),
            Purpose::Report(trust) if flags.no_delegate => (trust, None),
            Purpose::Report(TrustState::Untrusted) => {
                (TrustState::Untrusted, Some("folder not trusted"))
            }
            Purpose::Report(TrustState::Trusted) => (
                TrustState::Trusted,
                folder_settings_not_plain(&launch.paths, fs)
                    .map(|_| "a folder settings file is not a regular file of at most 1 MiB"),
            ),
        };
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
        let check = |model: &fusor_protocol::ModelRef| {
            launch_plan::check_candidate(model, &prices, &available)?;
            selection
                .as_ref()
                .map_err(Clone::clone)?
                .check_role_offline(model, scanner)
        };
        // Use the non-interactive launch proposal. The settings and import
        // record are the exact bytes captured before the folder trust check.
        let import = carry::Import {
            launch,
            fs,
            scanner,
            trust,
            args: Some(carry::ImportFlags {
                settings: flags.settings.as_deref(),
                model: flags.model.is_some(),
                effort: flags.effort.is_some(),
                budget: flags.max_budget_usd.is_some(),
                preview_only: true,
            }),
            resuming: false,
        };
        let model_flags = (flags.model.as_deref(), flags.sidekick_model.as_deref());
        let mut sidekick_alias_error = None;
        let proposal = import
            .propose_with_diagnostics(&settings, &available, false, check)
            .and_then(|proposal| {
                if let Err(error) = proposal.check_role_aliases(
                    launch,
                    model_flags,
                    false,
                    !flags.no_delegate && unavailable.is_none(),
                    &available,
                    check,
                ) {
                    if error.role == AgentRole::Lead || matches!(purpose, Purpose::Init) {
                        return Err((error.message, proposal.diagnostics));
                    }
                    // Only the sidekick depends on the refused override. Keep the
                    // trial settings for the lead and the full warning in diagnostics.
                    sidekick_alias_error = Some(format!("cannot use alias {}", error.alias));
                }
                Ok(proposal.into_preview())
            });
        let (settings, pending, import_diagnostics, import_error) = match proposal {
            Ok((trial, pending, diagnostics)) => (trial, pending, diagnostics, None),
            Err((e, diagnostics)) => {
                // Without a completed trial merge, we cannot tell which
                // Claude keys are still waiting to be imported.
                let mut settings = settings;
                settings.unused_claude_keys.clear();
                (settings, Default::default(), diagnostics, Some(e))
            }
        };
        let choices = ModelChoices {
            resuming: false,
            flags: model_flags,
            settings: &settings,
            env: &launch.env,
            available: &available,
        };
        let resolve = |role, skipped: &mut Vec<String>| {
            let selection = selection.as_ref().map_err(Clone::clone)?;
            if import_error.is_some() {
                return Err("the pending settings import could not be previewed".into());
            }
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
                unavailable: None,
            })
        };
        let mut skipped = Skipped::default();
        let lead = resolve(AgentRole::Lead, &mut skipped.lead);
        let sidekick = if flags.no_delegate || unavailable.is_some() {
            Ok(Role {
                model: None,
                source: if flags.no_delegate {
                    ModelSource::Flag("--no-delegate")
                } else {
                    ModelSource::Unavailable
                },
                check: None,
                error: None,
                unavailable,
            })
        } else if let Some(reason) = sidekick_alias_error {
            Err(reason)
        } else {
            resolve(AgentRole::Sidekick, &mut skipped.sidekick)
        };
        Self {
            settings,
            pending,
            import_error,
            import_diagnostics,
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
    fn both_config_forms_read_the_critic_flags_without_a_launch() {
        use clap::Parser;
        let (_dir, paths, fs) = project();
        let (settings, _) = load_settings(&paths, &fs, TrustState::Untrusted, None);
        for command in [&["fusor", "config"][..], &["fusor", "config", "report"]] {
            let cli = crate::Cli::try_parse_from(command.iter().copied().chain([
                "--critic-model",
                "auto",
                "--critic-depth",
                "diff",
                "--critic-timeout-seconds",
                "10",
                "--critic-context-percent",
                "80",
                "--critic-rounds",
                "2",
                "--critic-max-findings",
                "9",
                "--critic-max-problem-chars",
                "80",
            ]))
            .unwrap();
            let Some(crate::Command::Config { options, .. }) = cli.command else {
                unreachable!()
            };
            let args = options.critic;
            assert_eq!(args.choices(&settings, None).next().unwrap().0, "auto");
            let controls = args.controls(&settings);
            assert_eq!(controls.depth, headless::CriticDepth::Diff);
            assert_eq!(controls.timeout.as_secs(), 10);
            assert_eq!(controls.context_percent, 80);
            assert_eq!(controls.rounds, 2);
            assert_eq!(controls.reply.max_findings, 9);
            assert_eq!(controls.reply.max_problem_chars, 80);
        }
    }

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
        let roles = Resolution::new(
            &launch,
            &launch.fs,
            settings,
            &flags,
            &keys,
            &scanner,
            Purpose::Init,
        );
        let report =
            super::super::effective::settings(&launch, &roles.settings, &flags, &roles, &[]);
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
