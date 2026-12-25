//! `fusor -p`: one unattended lead session. A trusted folder can have a live scout.
//! Only delegated edits need an end-of-run landing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use fusor_agent::{
    Approver, CreatedSession, Inbox, LiveEvent, Session, SessionError, SharedSkills, SpendMeter,
    TurnOutcome,
};
use fusor_config::{ConfigPaths, MergedSettings, Scope, Setting, StdFs, TrustState};
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::{BorrowerFactory, CheckoutFactory, TasksRoot, UserRepo};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::critic::ReplyLimits;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandMode, PlanCause};
use fusor_protocol::{
    AgentRole, CacheIntent, Effort, ModelRef, ProviderId, SessionMeta, Timestamp,
};
use fusor_provider::models::{Chosen, ModelRefError, choose_ref, openrouter_claude, opusplan_note};
use fusor_provider::pairing::{NoPairing, default_pairing};
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::SystemClock;
use fusor_provider::{Access, MissingProvider, Providers};
use fusor_secrets::Scanner;
use fusor_store::{SessionId, SessionStore, StoreError};
use fusor_supervisor::events::{hold_reason, not_landed};
use fusor_supervisor::landing::{self, LandingInfo, LandingState, PendingMerge};
use fusor_supervisor::profile::{self, LevelName, Profile};
use fusor_supervisor::queue::QueueDeps;
use fusor_supervisor::reconcile::{self, ReconcileReport};
use fusor_supervisor::{
    Limits, ReloadPolicy, RunEnd, RunReport, SidekickConfig, Supervisor, SupervisorDeps,
    SupervisorError,
};
use fusor_tools::envelope::Nonces;
use fusor_tools::{LocalExec, StoredBlobs, ToolRegistry};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::access::Access as AuthArg;
use crate::chatgpt::source::{DRAIN_WAIT, PlanSource, drain_plan};
use crate::config_cmd::report_text;
use crate::credentials::{self, Keys};
use crate::launch::{self, Launch, LaunchMode};
use crate::output::{RunInfo, SignInFix};
use crate::stats::Summary;
use crate::{exit, first_run, output};

/// A resolved role model, including any context-window request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedModel {
    /// The model at its provider, the id in full.
    pub model: ModelRef,
    /// The name asked for the 1M context window with `[1m]`.
    pub one_m: bool,
    /// Why the named model was not used, when it names an unsupported mode.
    pub unsupported: Option<String>,
}

/// The models a run uses.
pub(crate) struct Models {
    pub(crate) lead: ResolvedModel,
    /// The sidekick, when the run may delegate.
    pub(crate) sidekick: Option<ModelRef>,
    /// The default pairing's label, when the pairing chose the sidekick and has one.
    pub(crate) label: Option<&'static str>,
    pub(crate) lead_source: ModelSource,
    pub(crate) sidekick_source: ModelSource,
    /// The reason an optional live scout could not join this launch.
    pub(crate) scout_failure: Option<String>,
}

impl Models {
    pub(crate) fn without_scout(&mut self, reason: String) {
        self.sidekick = None;
        self.label = None;
        self.sidekick_source = ModelSource::Unavailable;
        self.scout_failure = Some(reason);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum ModelSource {
    #[default]
    Default,
    File(Scope, PathBuf),
    Flag(&'static str),
    Session,
    Unavailable,
}

impl ModelSource {
    pub fn folder(&self) -> Option<&'static str> {
        let Self::File(scope, _) = self else {
            return None;
        };
        scope.folder_file()
    }

    pub fn file(&self) -> Option<&Path> {
        match self {
            Self::File(_, file) => Some(file),
            _ => None,
        }
    }
}

/// Keep the rejected choices even if resolving the fallback fails. Only folder
/// models can fall back. A check never changes the selected account.
#[derive(Default)]
pub(crate) struct Skipped {
    pub lead: Vec<String>,
    pub sidekick: Vec<String>,
}

impl Skipped {
    pub fn reasons(&self) -> impl Iterator<Item = (AgentRole, &str)> {
        [
            (AgentRole::Lead, &self.lead),
            (AgentRole::Sidekick, &self.sidekick),
        ]
        .into_iter()
        .flat_map(|(role, reasons)| reasons.iter().map(move |s| (role, s.as_str())))
    }
}

pub(crate) struct ModelChoices<'a> {
    /// A resume passes its last lead as the flag unless `--model` names one. Only managed
    /// policy comes first.
    pub resuming: bool,
    pub settings: &'a MergedSettings,
    pub env: &'a BTreeMap<String, String>,
    pub available: &'a BTreeSet<ProviderId>,
    pub flags: (Option<&'a str>, Option<&'a str>),
    /// The sidekick, or `none`, that a resumed session last chose in chat.
    pub session_sidekick: Option<OwnChoice<'a>>,
}

/// What a session chose for itself. Managed policy comes before it. A flag and a `--settings`
/// file do too, unless it is `first`: the person has since answered about that role, or saved
/// it, in this run (`held.rs`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct OwnChoice<'a> {
    pub name: &'a str,
    pub first: bool,
}

/// No model can be chosen.
#[derive(Debug)]
pub(crate) enum ModelError {
    Ref(ModelRefError),
    /// A model was needed from the default pairing, and the keys present give none.
    NoPairing(NoPairing),
    /// The lead was named, but the keys present give no default sidekick.
    NoSidekick {
        lead: ModelRef,
    },
}

impl Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ref(e) => e.fmt(f),
            Self::NoPairing(e) => e.fmt(f),
            Self::NoSidekick { lead } => write!(
                f,
                "{lead} leads, but the keys present give no default sidekick. Name one with \
                 --sidekick-model, or pass --no-delegate to run the lead alone."
            ),
        }
    }
}

impl From<ModelRefError> for ModelError {
    fn from(e: ModelRefError) -> Self {
        Self::Ref(e)
    }
}

impl From<NoPairing> for ModelError {
    fn from(e: NoPairing) -> Self {
        Self::NoPairing(e)
    }
}

/// A managed setting outranks even a specific flag. The file named by
/// `--settings` comes immediately after the flag.
pub(crate) fn with_flag<T>(setting: Option<Setting<'_, T>>, flag: Option<T>) -> Option<T> {
    match setting {
        Some(s) if s.scope == Scope::Managed => Some(s.value),
        other => flag.or_else(|| other.map(|s| s.value)),
    }
}

type FolderCheck<'a> = dyn Fn(&ModelRef) -> Result<(), String> + 'a;

/// One role before pairing. A default sidekick may have a pairing label.
pub(crate) struct RoleChoice {
    pub model: Option<ResolvedModel>,
    pub source: ModelSource,
    pub(crate) label: Option<&'static str>,
}

/// Try folder files in order. Keep every other source final, even if it
/// fails, so the caller can offer a replacement only when allowed.
pub(crate) fn choose_from<'a, E: Display>(
    choices: impl Iterator<Item = (&'a str, ModelSource)>,
    check: Option<&FolderCheck<'_>>,
    skipped: &mut Vec<String>,
    mut resolve: impl FnMut(Option<&str>, ModelSource) -> Result<RoleChoice, E>,
) -> Result<RoleChoice, (ModelSource, E)> {
    for (value, source) in choices {
        let Some(file) = source.folder() else {
            return resolve(Some(value), source.clone()).map_err(|e| (source, e));
        };
        // Without a check only the person's own files count.
        let Some(check) = check else { continue };
        let (name, why) = match resolve(Some(value), source) {
            Ok(choice) => {
                let Some(candidate) = &choice.model else {
                    return Ok(choice);
                };
                let Err(reason) = check(&candidate.model) else {
                    return Ok(choice);
                };
                (fusor_tui::model_name(&candidate.model), reason)
            }
            Err(e) => (value.to_owned(), format!("cannot run: {e}")),
        };
        skipped.push(format!("{name} from {file} {why}."));
    }
    resolve(None, ModelSource::Default).map_err(|e| (ModelSource::Default, e))
}

/// A bare Claude alias can have requested [1m] before the settings reader
/// inferred OpenRouter. The saved reference already has its route. Return it
/// without the suffix, which only a direct Anthropic name accepts.
pub(crate) fn routed_one_m(name: &str) -> Option<&str> {
    name.strip_suffix("[1m]")
        .filter(|name| name.starts_with("openrouter:anthropic/"))
}

impl ModelChoices<'_> {
    /// A single named model, without any pairing defaults.
    pub(crate) fn named(
        &self,
        name: &str,
        source: &ModelSource,
    ) -> Result<ResolvedModel, ModelRefError> {
        let lookup = |var: &str| {
            self.settings
                .user_env(var)
                .or_else(|| self.env.get(var).cloned())
        };
        let routed = (source.file().is_some() || matches!(source, ModelSource::Session))
            .then(|| routed_one_m(name))
            .flatten();
        let Chosen::Model { mut model, one_m } = choose_ref(routed.unwrap_or(name), &lookup)?
        else {
            return Err(ModelRefError::Bare { name: name.into() });
        };
        // Infer a route only for a bare name from a settings file.
        // A model flag or an explicit provider keeps its destination.
        if source.file().is_some()
            && !name.contains(':')
            && model.provider == ProviderId::Anthropic
            && self.available.contains(&ProviderId::OpenRouter)
            && !self.available.contains(&ProviderId::Anthropic)
        {
            model = ModelRef {
                provider: ProviderId::OpenRouter,
                model: openrouter_claude(&model.model),
            };
        }
        Ok(ResolvedModel {
            model,
            one_m: one_m || routed.is_some(),
            unsupported: None,
        })
    }

    pub(crate) fn resolve(
        &self,
        role: AgentRole,
        name: Option<&str>,
        source: ModelSource,
    ) -> Result<RoleChoice, ModelError> {
        let mut label = None;
        let model = match name {
            Some("none") if role == AgentRole::Sidekick => None,
            Some("default" | "opusplan") | None => {
                let pair = default_pairing(self.available)?;
                let model = match role {
                    AgentRole::Lead => pair.lead,
                    AgentRole::Sidekick => {
                        label = pair.label;
                        pair.sidekick
                    }
                };
                let unsupported = (name == Some("opusplan")).then(|| opusplan_note(&model.model));
                Some(ResolvedModel {
                    model,
                    one_m: false,
                    unsupported,
                })
            }
            Some(name) => Some(self.named(name, &source)?),
        };
        Ok(RoleChoice {
            model,
            source,
            label,
        })
    }

    pub fn choose_role(
        &self,
        role: AgentRole,
        check: Option<&FolderCheck<'_>>,
        skipped: &mut Vec<String>,
    ) -> Result<RoleChoice, ModelError> {
        let (flag, key, session) = match role {
            AgentRole::Lead => (self.flags.0, "--model", None),
            AgentRole::Sidekick => (self.flags.1, "--sidekick-model", self.session_sidekick),
        };
        if self.resuming
            && role == AgentRole::Lead
            && let Some(name) = flag
            && !self.settings.managed_lead()
        {
            return self.resolve(role, Some(name), ModelSource::Flag(key));
        }
        choose_from(
            model_sources(self.settings.model_choices(role), flag, key, session),
            check,
            skipped,
            |name, source| self.resolve(role, name, source),
        )
        .map_err(|(_, e)| e)
    }

    pub fn add_sidekick(
        &self,
        models: &mut Models,
        check: Option<&FolderCheck<'_>>,
        skipped: &mut Skipped,
    ) -> Result<(), ModelError> {
        let side = self
            .choose_role(AgentRole::Sidekick, check, &mut skipped.sidekick)
            .map_err(|e| match e {
                ModelError::NoPairing(_) => ModelError::NoSidekick {
                    lead: models.lead.model.clone(),
                },
                other => other,
            })?;
        models.sidekick = side.model.map(|m| m.model);
        models.label = side.label;
        models.sidekick_source = side.source;
        Ok(())
    }

    /// Resolve the lead first, then only an active sidekick. With no folder
    /// check, resolve the person's own defaults.
    pub fn choose_models(
        &self,
        delegate: bool,
        check: Option<&FolderCheck<'_>>,
        skipped: &mut Skipped,
    ) -> Result<Models, ModelError> {
        let lead = self.choose_role(AgentRole::Lead, check, &mut skipped.lead)?;
        let mut models = Models {
            lead: lead.model.expect("only the sidekick can be disabled"),
            lead_source: lead.source,
            sidekick: None,
            label: None,
            sidekick_source: ModelSource::Default,
            scout_failure: None,
        };
        if delegate {
            self.add_sidekick(&mut models, check, skipped)?;
        }
        Ok(models)
    }
}

/// Whether the price table loaded and holds a row for `model`: what `choose_models` asks of
/// a folder's `model`.
pub(crate) fn has_price(prices: &Result<PriceTable, String>, model: &ModelRef) -> bool {
    prices.as_ref().is_ok_and(|p| p.require_ref(model).is_ok())
}

/// The providers a launch can build so far.
const BUILT_PROVIDERS: [ProviderId; 3] = [
    ProviderId::Anthropic,
    ProviderId::OpenAi,
    ProviderId::OpenRouter,
];

/// Refuses a model whose provider is not built yet.
pub(crate) fn built(model: &ModelRef) -> Result<(), MissingProvider> {
    if BUILT_PROVIDERS.contains(&model.provider) {
        Ok(())
    } else {
        Err(MissingProvider {
            provider: model.provider,
        })
    }
}

/// The endpoint when `~/.fusor/settings.json` sets no `providers.anthropic.baseUrl`.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The endpoint when `~/.fusor/settings.json` sets no `providers.openai.baseUrl`.
pub(crate) const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
/// The endpoint when `~/.fusor/settings.json` sets no `providers.openrouter.baseUrl`; the
/// client adds `/v1/chat/completions`.
pub(crate) const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api";

/// The variable that holds `provider`'s API key, and the key's name in messages.
pub(crate) fn key_var(provider: ProviderId) -> (&'static str, &'static str) {
    match provider {
        ProviderId::Anthropic => ("ANTHROPIC_API_KEY", "an Anthropic API key"),
        ProviderId::OpenAi => ("OPENAI_API_KEY", "an OpenAI API key"),
        ProviderId::OpenRouter => ("OPENROUTER_API_KEY", "an OpenRouter API key"),
        ProviderId::Local => ("", "no key"),
    }
}

/// The provider keys a launch found. Never printed: it has no `Debug`.
pub(crate) struct ProviderKeys {
    keys: Vec<(ProviderId, String)>,
    /// Every key found in the environment or the credentials file, the ones another key
    /// overrides too, by its variable's name.
    found: Vec<(&'static str, String)>,
}

impl ProviderKeys {
    /// Consume the original set. A cache miss must find neither the winning
    /// OpenAI key nor any credential it shadowed in the scanner inputs.
    pub(crate) fn without_openai(mut self) -> Self {
        self.keys.retain(|(id, _)| *id != ProviderId::OpenAi);
        self.found
            .retain(|(name, _)| *name != key_var(ProviderId::OpenAi).0);
        self
    }

    /// `provider`'s key, if one was set.
    pub(crate) fn get(&self, provider: ProviderId) -> Option<&str> {
        self.keys
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, k)| k.as_str())
    }

    /// The providers with a key.
    pub(crate) fn available(&self) -> BTreeSet<ProviderId> {
        self.keys.iter().map(|(p, _)| *p).collect()
    }

    /// Every key found, by its variable's name, for the scanner's known values (Ruling P8):
    /// a stored key the environment overrides is still a secret the run must not send.
    pub(crate) fn secrets(&self) -> Vec<(&'static str, &str)> {
        self.found.iter().map(|(n, k)| (*n, k.as_str())).collect()
    }
}

/// The provider keys: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENROUTER_API_KEY` from
/// the launch environment, each when set and not empty, else the provider's key in
/// `stored`, the credentials file's (Ruling P8).
pub(crate) fn provider_keys(env: &BTreeMap<String, String>, stored: &Keys) -> ProviderKeys {
    let providers = [
        ProviderId::Anthropic,
        ProviderId::OpenAi,
        ProviderId::OpenRouter,
    ];
    let from_env = |p: ProviderId| env.get(key_var(p).0).filter(|k| !k.is_empty());
    let keys = providers
        .into_iter()
        .filter_map(|p| Some((p, from_env(p).or_else(|| stored.0.get(&p))?.clone())))
        .collect();
    let found = providers
        .into_iter()
        .flat_map(|p| [from_env(p), stored.0.get(&p)].map(|k| Some((key_var(p).0, k?.clone()))))
        .flatten()
        .collect();
    ProviderKeys { keys, found }
}

/// The credentials file's keys, or none, after saying why, when it cannot be used.
pub(crate) fn stored_keys(fusor_dir: &Path) -> Keys {
    credentials::load(fusor_dir).unwrap_or_else(|e| {
        eprintln!("fusor: {e}");
        Keys::default()
    })
}

/// A solo `-p` lead waits only on tools, so it defaults to the short tier. Chat and
/// delegating runs use each model's own default. A provider pin wins in either case.
pub(crate) fn cache_intent(
    settings: &MergedSettings,
    model: &ModelRef,
    solo_print: bool,
) -> CacheIntent {
    match settings.cache_intent(model.provider.as_str()) {
        Some(intent) => intent,
        None if solo_print => CacheIntent::Short,
        None => fusor_provider::cache::default_intent(model),
    }
}

/// Where the run sends code, one provider each: `anthropic (lead claude-opus-5-5), openai
/// (sidekick gpt-6-luna)`, or both roles under one provider when they share it.
pub(crate) fn destinations(
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    label: fusor_tui::OpenAiLabel,
    critic: Option<&fusor_tui::CriticRole>,
) -> String {
    let mut by: Vec<(ProviderId, Vec<String>)> = Vec::new();
    let mut add = |m: &ModelRef, entry: String| match by.iter_mut().find(|(p, _)| *p == m.provider)
    {
        Some((_, roles)) => roles.push(entry),
        None => by.push((m.provider, vec![entry])),
    };
    add(lead, format!("lead {}", lead.model));
    if let Some(m) = sidekick {
        add(m, format!("sidekick {}", m.model));
    }
    let openai_payer = match label {
        fusor_tui::OpenAiLabel::Plain => None,
        fusor_tui::OpenAiLabel::Plan => Some("ChatGPT plan"),
        fusor_tui::OpenAiLabel::Key => Some("API key"),
    };
    if let Some(c) = critic {
        let mut entry = format!("critic {} from {}", c.model.model, c.source);
        if c.model.provider != ProviderId::OpenAi || openai_payer.is_none() {
            entry.push_str(match c.access {
                Access::Metered => ", API key",
                Access::Plan => ", ChatGPT plan",
            });
        }
        add(&c.model, entry);
    }
    // The live choice applies to the entire direct OpenAI group.
    if let Some(payer) = openai_payer
        && let Some((_, roles)) = by.iter_mut().find(|(id, _)| *id == ProviderId::OpenAi)
    {
        roles.push(payer.into());
    }
    by.iter()
        .map(|(p, roles)| format!("{p} ({})", roles.join(", ")))
        .collect::<Vec<_>>()
        .join(", ")
}
/// How often `stream-json` checks the log for new events.
const TAIL_EVERY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CriticDepth {
    Context,
    Diff,
}

// Only `config` passes these options on to its `report` subcommand.
#[derive(Default, Args)]
pub(crate) struct CriticArgs<const GLOBAL: bool = false> {
    /// Choose a critic by alias, provider:model, auto or none (default).
    #[arg(long, global = GLOBAL, value_name = "ID")]
    pub(crate) critic_model: Option<String>,
    /// Use diff to review only the goal and redacted diff. The default context depth adds surrounding code, commands, eligible output and the draft.
    #[arg(long, global = GLOBAL, value_enum)]
    critic_depth: Option<CriticDepth>,
    /// Seconds per round, including any retry.
    #[arg(long, global = GLOBAL, value_parser = clap::value_parser!(u64).range(1..))]
    critic_timeout_seconds: Option<u64>,
    /// Percentage of the critic's window for input.
    #[arg(long, global = GLOBAL, value_parser = clap::value_parser!(u8).range(1..=99))]
    critic_context_percent: Option<u8>,
    /// Review once, or allow a second round after fixes.
    #[arg(long, global = GLOBAL, value_parser = clap::value_parser!(u8).range(1..=2))]
    critic_rounds: Option<u8>,
    /// Maximum findings in one reply.
    #[arg(long, global = GLOBAL)]
    critic_max_findings: Option<NonZeroUsize>,
    /// Maximum characters in each problem description.
    #[arg(long, global = GLOBAL)]
    critic_max_problem_chars: Option<NonZeroUsize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CriticControls {
    pub depth: CriticDepth,
    pub timeout: Duration,
    pub context_percent: u8,
    pub rounds: u8,
    pub reply: ReplyLimits,
}

impl<const GLOBAL: bool> CriticArgs<GLOBAL> {
    pub fn controls(&self, settings: &MergedSettings) -> CriticControls {
        let depth = self.critic_depth.map(|d| match d {
            CriticDepth::Context => "context",
            CriticDepth::Diff => "diff",
        });
        let defaults = ReplyLimits::default();
        CriticControls {
            depth: match with_flag(settings.critic_depth(), depth) {
                Some("diff") => CriticDepth::Diff,
                _ => CriticDepth::Context,
            },
            timeout: Duration::from_secs(
                with_flag(
                    settings.critic_timeout_seconds(),
                    self.critic_timeout_seconds,
                )
                .unwrap_or(300),
            ),
            context_percent: with_flag(
                settings.critic_context_percent(),
                self.critic_context_percent,
            )
            .unwrap_or(75),
            rounds: with_flag(settings.critic_rounds(), self.critic_rounds).unwrap_or(1),
            reply: ReplyLimits {
                max_findings: with_flag(
                    settings.critic_max_findings(),
                    self.critic_max_findings.map(NonZeroUsize::get),
                )
                .unwrap_or(defaults.max_findings),
                max_problem_chars: with_flag(
                    settings.critic_max_problem_chars(),
                    self.critic_max_problem_chars.map(NonZeroUsize::get),
                )
                .unwrap_or(defaults.max_problem_chars),
            },
        }
    }

    /// Each control's setting, its flag and whether the flag was passed.
    pub fn control_flags(&self) -> [(&'static str, &'static str, bool); 6] {
        [
            (
                "/critic/depth",
                "--critic-depth",
                self.critic_depth.is_some(),
            ),
            (
                "/critic/timeoutSeconds",
                "--critic-timeout-seconds",
                self.critic_timeout_seconds.is_some(),
            ),
            (
                "/critic/contextPercent",
                "--critic-context-percent",
                self.critic_context_percent.is_some(),
            ),
            (
                "/critic/rounds",
                "--critic-rounds",
                self.critic_rounds.is_some(),
            ),
            (
                "/critic/maxFindings",
                "--critic-max-findings",
                self.critic_max_findings.is_some(),
            ),
            (
                "/critic/maxProblemChars",
                "--critic-max-problem-chars",
                self.critic_max_problem_chars.is_some(),
            ),
        ]
    }

    pub fn choices<'a>(
        &'a self,
        settings: &'a MergedSettings,
        session: Option<OwnChoice<'a>>,
    ) -> impl Iterator<Item = (&'a str, ModelSource)> {
        model_sources(
            settings.critic_choices(),
            self.critic_model.as_deref(),
            "--critic-model",
            session,
        )
    }
}

/// Only a folder choice can fall through. A fixed choice or a session
/// override is final, even if it disables a role.
pub(crate) fn model_sources<'a>(
    files: impl Iterator<Item = Setting<'a, &'a str>>,
    flag: Option<&'a str>,
    key: &'static str,
    session: Option<OwnChoice<'a>>,
) -> impl Iterator<Item = (&'a str, ModelSource)> {
    let mut files = files.peekable();
    let first = files.peek().map(|s| s.scope);
    let own = session.map(|own| (own.name, ModelSource::Session));
    let override_choice = match (first, flag) {
        (Some(Scope::Managed), _) => None,
        _ if session.is_some_and(|own| own.first) => own,
        (_, Some(name)) => Some((name, ModelSource::Flag(key))),
        (Some(Scope::Flag), _) => None,
        _ => own,
    };
    override_choice
        .into_iter()
        .chain(files.map(|s| (s.value, ModelSource::File(s.scope, s.file.into()))))
}

#[derive(Args)]
pub struct RunArgs {
    /// Run one prompt unattended and print the result. The prompt is read from stdin when
    /// it is not given and stdin is not a terminal.
    #[arg(short = 'p', long = "print", value_name = "PROMPT", num_args = 0..=1)]
    pub print: Option<Option<String>>,
    /// Where delegated edits land in `-p` mode. After final checks, `in-place` writes them
    /// into the working tree and `hold` (the default) keeps them for `fusor land apply`.
    #[arg(long, value_enum)]
    pub(crate) land: Option<Land>,
    /// Run without a sidekick. The lead edits the working tree directly and needs no `--land`.
    #[arg(long)]
    pub(crate) no_delegate: bool,
    /// The sidekick model, an alias or `provider:model` (default: the `sidekick.model`
    /// setting, else the default pairing's sidekick).
    #[arg(long, value_name = "ID")]
    pub(crate) sidekick_model: Option<String>,
    #[command(flatten)]
    pub(crate) critic: CriticArgs,
    /// Approve executable-config changes (build scripts, hooks, CI config) up front, so an
    /// unattended run merges and lands them. For eval and CI runs only; needs -p. Deny rules,
    /// removed tests and gate overrides still stop it.
    #[arg(long)]
    pub approve_exec_config: bool,
    /// text: the final message. json: one result object. stream-json: one line per
    /// session log event as it is written, then the result object.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub(crate) output_format: OutputFormat,
    /// The lead model, an alias or `provider:model`. Defaults to the first file setting
    /// `lead.model` or `model`, then the default pairing's lead.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Choose ChatGPT plan or metered API key access for this run.
    #[arg(long, value_enum, verbatim_doc_comment)]
    pub(crate) openai_auth: Option<AuthArg>,
    /// Request effort for the lead only. Defaults to the first file setting `pairEffort`
    /// or `effortLevel`, then the level's lead effort.
    #[arg(long, value_enum)]
    pub(crate) effort: Option<EffortArg>,
    /// standard or max: the pairing profile's level, which sets default efforts and the
    /// delegation limits (default: the `profile.level` setting, else standard).
    #[arg(long, value_name = "LEVEL", value_parser = parse_level)]
    pub(crate) level: Option<LevelName>,
    /// Stop after this many model turns.
    #[arg(long)]
    pub(crate) max_turns: Option<u32>,
    /// Stop before a request once the session has spent this many US dollars.
    #[arg(long, value_parser = parse_budget)]
    pub(crate) max_budget_usd: Option<Decimal>,
    /// default, acceptEdits, plan, dontAsk or bypassPermissions (ASCII case ignored).
    #[arg(long)]
    pub(crate) permission_mode: Option<String>,
    /// The live mode carried across an interactive /resume or /clear.
    #[arg(skip)]
    pub(crate) mode_floor: Option<PermissionMode>,
    /// A settings file applied over user and project settings.
    #[arg(long, value_name = "FILE")]
    pub(crate) settings: Option<PathBuf>,
    /// Trust the project for this run only. PATH can name the project or a parent.
    #[arg(long, value_name = "PATH", num_args = 0..=1)]
    pub(crate) trust: Option<Option<PathBuf>>,
    /// Run the lead alone without this folder's settings or instructions, even if trusted.
    #[arg(long, conflicts_with = "trust")]
    pub(crate) no_trust: bool,
    /// Continue the most recent session started in this folder.
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    pub(crate) continue_session: bool,
    /// Resume a session by ID, or choose one interactively. In -p the ID is required.
    #[arg(short = 'r', long, value_name = "ID", num_args = 0..=1)]
    pub(crate) resume: Option<Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Land {
    InPlace,
    Hold,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum EffortArg {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl From<EffortArg> for Effort {
    fn from(e: EffortArg) -> Self {
        match e {
            EffortArg::Low => Self::Low,
            EffortArg::Medium => Self::Medium,
            EffortArg::High => Self::High,
            EffortArg::Xhigh => Self::XHigh,
            EffortArg::Max => Self::Max,
        }
    }
}

fn parse_level(s: &str) -> Result<LevelName, String> {
    s.parse().map_err(|e| format!("{e}"))
}

/// The run's pairing profile and level. The profile is the built-in one for the lead and
/// the sidekick, or, when the run has no sidekick, the default pairing's sidekick for the
/// keys present; `generic` when neither is a shipped pairing. The level is `--level`, else
/// `profile.level`, else Standard. A managed level always wins.
pub(crate) fn run_profile(
    level_flag: Option<LevelName>,
    settings: &MergedSettings,
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    available: &BTreeSet<ProviderId>,
) -> (&'static Profile, LevelName) {
    let paired = default_pairing(available).ok().map(|p| p.sidekick);
    let profile = match sidekick.or(paired.as_ref()) {
        Some(s) => profile::for_pairing(lead, s),
        None => profile::generic(),
    };
    let level = with_flag(settings.level_choice(), level_flag.map(LevelName::as_str))
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    (profile, level)
}

pub(crate) fn parse_budget(s: &str) -> Result<Decimal, String> {
    let d: Decimal = s.parse().map_err(|e| format!("{e}"))?;
    if d.is_sign_negative() {
        return Err("the budget cannot be negative".into());
    }
    Ok(d)
}

pub fn run(args: RunArgs) -> u8 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fusor: cannot start the async runtime: {e}");
            return exit::FAILED;
        }
    };
    let code = rt.block_on(async {
        match launch::prepare(&args, LaunchMode::Print, None).await {
            Ok(launch) => {
                let plan = launch.plan.clone();
                let code = drive(launch, args.output_format).await;
                finish_plan(plan).await;
                code
            }
            Err(code) => code,
        }
    });
    rt.shutdown_timeout(Duration::from_secs(5));
    code
}

const PLAN_GAVE_UP: &str = "fusor: a ChatGPT sign-in refresh did not finish in time; \
                            if the sign-in has ended, run fusor login";

/// Lets a ChatGPT sign-in refresh in flight finish before the program exits. Prints
/// nothing unless it has to wait.
pub(crate) async fn finish_plan(plan: Option<PlanSource>) {
    // After a chat the terminal may be gone, and `eprintln!` panics on a failed write.
    finish_plan_with(plan, |line| {
        let _ = writeln!(std::io::stderr(), "{line}");
    })
    .await;
}

async fn finish_plan_with(plan: Option<PlanSource>, mut say: impl FnMut(&str)) {
    // The session's signal handler is still listening: its second signal exits at
    // once (`on_signals`), whether or not the first one came during the run.
    let waiting = format!(
        "fusor: waiting up to {} seconds for a ChatGPT sign-in refresh to finish; \
         pressing Ctrl+C until fusor exits (twice at most) stops the wait and may end the sign-in",
        DRAIN_WAIT.as_secs()
    );
    if !drain_plan(plan, || say(&waiting)).await {
        say(PLAN_GAVE_UP);
    }
}

/// The supervisor's limits for this run: the defaults, and in a test build the free-space
/// floor `FUSOR_TEST_MIN_FREE_BYTES` sets, since a CI runner may have little disk.
pub(crate) fn run_limits(env: &BTreeMap<String, String>) -> Limits {
    #[allow(unused_mut)]
    let mut limits = Limits::default();
    #[cfg(feature = "test-util")]
    if let Some(n) = env
        .get("FUSOR_TEST_MIN_FREE_BYTES")
        .and_then(|v| v.parse().ok())
    {
        limits.min_free_bytes = n;
    }
    let _ = env;
    limits
}

/// How [`policy_loader`] builds the policy, fixed for the run.
pub(crate) struct LoadOptions {
    /// The project's trust at the start of the run.
    pub trust: TrustState,
    /// `--settings`, relative to `paths.cwd`.
    pub flag_file: Option<PathBuf>,
    /// The run's mode, which a rebuild keeps (the supervisor pins it too).
    pub mode: PermissionMode,
    /// The process environment.
    pub env: BTreeMap<String, String>,
    /// Whether the policy is `-p`'s, which turns every Ask into a Deny, or the interactive
    /// session's, which asks the person.
    pub unattended: bool,
    pub accepted: Option<Arc<first_run::Accepted>>,
    pub told: Arc<dyn Fn(&str) + Send + Sync>,
}

/// Reads the settings files and builds the lead policy each time it is called (Ruling 87):
/// `launch::prepare` builds the first policy with it and hands the same closure to the
/// supervisor to rebuild it. A `--settings` file that cannot be read is an error, never a
/// policy without its rules, so a rebuild fails and the last good policy stays in force.
pub(crate) fn policy_loader(
    paths: &ConfigPaths,
    project_root: &Path,
    o: LoadOptions,
) -> ReloadPolicy {
    let (paths, root) = (paths.clone(), project_root.to_path_buf());
    // Each distinct set of new rules is told once, and only once delegation has started
    // (`Accepted::started`): before that the launch reports the failure itself.
    let notified = std::sync::Mutex::new(BTreeSet::new());
    Arc::new(move || {
        let fs = StdFs::new(&o.env);
        let accepted = o.accepted.as_deref();
        let (settings, report) =
            first_run::load_checked(&paths, &fs, o.trust, o.flag_file.as_deref(), accepted)
                .map_err(|e| {
                    let reason = e.to_string();
                    if let Some(a) = accepted
                        && a.started.load(std::sync::atomic::Ordering::Acquire)
                        && notified.lock().unwrap().insert(e.0)
                    {
                        (o.told)(first_run::told_line(a.by_flag));
                    }
                    reason
                })?;
        if let Some(flag) = &o.flag_file {
            let flag = paths.cwd.join(flag);
            if let Some((_, e)) = report.file_errors.iter().find(|(f, _)| *f == flag) {
                return Err(format!("--settings {}: {e}", flag.display()));
            }
        }
        Ok(Policy::from_settings(
            &settings.permissions(),
            o.mode,
            o.unattended,
            &root,
            &paths.home,
            &paths.fusor_dir,
        ))
    })
}

/// What starting delegation needs from `launch::prepare`.
pub(crate) struct DelegationIn {
    pub(crate) store: Arc<SessionStore>,
    pub(crate) paths: ConfigPaths,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) providers: Providers,
    pub(crate) prices: PriceTable,
    /// The lead's base policy, from `reload`.
    pub(crate) policy: Policy,
    pub(crate) mode_origin: launch::ModeOrigin,
    pub(crate) mode_floor: Option<PermissionMode>,
    pub(crate) reload: ReloadPolicy,
    pub(crate) overlay: Arc<PolicyOverlay>,
    /// The lead session's meta, created once reconcile has run.
    pub(crate) meta: SessionMeta,
    pub(crate) attribution: fusor_config::Attribution,
    pub(crate) sidekick: SidekickConfig,
    pub(crate) land: LandMode,
    /// Whether a person answers: the interactive session, not `-p`.
    pub(crate) attended: bool,
    /// The lead's approver, which the supervisor's asks go through too.
    pub(crate) approver: Arc<dyn Approver>,
    pub(crate) approve_exec_config: bool,
    pub(crate) meter: Arc<SpendMeter>,
    /// The session ceiling from `--max-budget-usd` or `maxBudgetUsd`.
    pub(crate) budget: Option<Decimal>,
    pub(crate) cancel: CancellationToken,
    pub(crate) settings_flag: Option<PathBuf>,
    /// The run's one scanner, the lead's too (Ruling S10).
    pub(crate) scanner: Arc<Scanner>,
    /// The session's `.fusorignore` matcher (Ruling S12).
    pub(crate) fusorignore: Arc<SessionIgnore>,
    /// The lead session to reopen and continue, in place of a new one.
    pub(crate) resume: Option<SessionId>,
    /// The session's own choices, whose access launch checked before recovery.
    pub(crate) recorded: Option<launch::Recorded>,
    /// The lead's skills, which a task can be given some of.
    pub(crate) skills: SharedSkills,
    /// Bind the same checked client before restoring any task driver.
    pub(crate) critic: Option<Arc<fusor_agent::critic::Client>>,
    /// A chat can choose a critic later, with these rounds and this folder trust.
    pub(crate) critic_rounds: u8,
    pub(crate) trust: TrustState,
    /// The rules the launch holds the folder to, for the guard's line and to mark the
    /// session started. `None` where `LoadOptions.accepted` is.
    pub(crate) accepted: Option<Arc<first_run::Accepted>>,
}

/// The supervisor's side of the lead session, when the run delegates.
pub(crate) struct On {
    pub(crate) sup: Arc<Supervisor>,
    pub(crate) inbox: Arc<dyn Inbox>,
    pub(crate) nonces: Arc<Nonces>,
    pub(crate) stored: Arc<StoredBlobs>,
}

/// Whether the run delegates, and the lead session if it has been created.
pub(crate) struct Delegation {
    /// `on`, or `off: <reason>`, as `fusor.delegation` records it.
    pub(crate) status: String,
    pub(crate) lead: Option<CreatedSession>,
    pub(crate) on: Option<On>,
    /// What reconcile did, when it ran for a resumed session: the session shows it, rather
    /// than stderr (Ruling T16).
    pub(crate) reconciled: Option<ReconcileReport>,
}

impl Delegation {
    pub(crate) fn off(reason: impl Display, lead: Option<CreatedSession>) -> Self {
        Self {
            status: format!("off: {reason}"),
            lead,
            on: None,
            reconciled: None,
        }
    }

    /// The lead's tools: M0's, and the five lead tools when the run delegates.
    pub(crate) fn tools(&self) -> ToolRegistry {
        let m0 = ToolRegistry::m0_default();
        match &self.on {
            Some(on) => on.sup.lead_tools().into_iter().fold(m0, |r, t| r.with(t)),
            None => m0,
        }
    }
}

/// Recovery may use existing task storage but must not initialise it for a
/// session that only scouts or a person resuming with the lead alone.
pub(crate) fn has_private_storage(paths: &ConfigPaths, user: &UserRepo) -> bool {
    if user.is_private() {
        return paths.fusor_dir.join("folders").is_dir() && paths.tasks_dir.is_dir();
    }
    paths
        .fusor_dir
        .join("repos")
        .join(format!("{}.git", user.repo_hash()))
        .is_dir()
        && paths.tasks_dir.is_dir()
}

/// Open only an existing copy for recovery. A fresh plan or live query never
/// needs to make a repository or tasks directory.
async fn recovery_queue(
    d: &DelegationIn,
    user: &UserRepo,
    limits: &Limits,
) -> Result<Option<QueueDeps>, String> {
    if !has_private_storage(&d.paths, user) {
        return Ok(None);
    }
    let tasks = d
        .paths
        .preview_tasks_dir(user.root())
        .map_err(|e| e.to_string())?;
    let root = TasksRoot::open(&tasks).map_err(|e| e.to_string())?;
    // A different, valid tasks root may exist without this session's private
    // directory. Do not create a substitute or restart tasks against it.
    if let Some(id) = d.resume
        && fusor_git::task_fs::read_dir_names(&root, &root.path().join(id.to_string())).is_err()
    {
        return Ok(None);
    }
    let Some((user, harness)) = crate::history::for_recovery(d, user).await? else {
        return Ok(None);
    };
    let harness = Arc::new(harness);
    let queue = QueueDeps {
        store: d.store.clone(),
        harness: harness.clone(),
        exec: Arc::new(LocalExec),
        checkouts: Arc::new(
            BorrowerFactory::new(harness.clone(), &root)
                .with_ignore(d.fusorignore.clone())
                .with_user(user.clone()),
        ) as Arc<dyn CheckoutFactory>,
        limits: limits.clone(),
        tasks: root,
        user,
        parent_env: d.env.clone(),
        keep_remote: d.sidekick.keep_remote,
        scanner: d.scanner.clone(),
        gate_reap_for_tests: None,
    };
    Ok(Some(queue))
}

/// A session starts with the plan, spending limits and journal. Only private
/// work needs the optional repository. Recovery runs before taking the lead lock.
pub(crate) async fn start_delegation(
    d: &DelegationIn,
    mut user: Option<UserRepo>,
    limits: Limits,
) -> Result<Delegation, u8> {
    let mut reconciled = ReconcileReport::default();
    let mut harness = None;
    if let Some(repo) = &user {
        match recovery_queue(d, repo, &limits).await {
            Ok(Some(queue)) => {
                reconciled = reconcile::run(&d.store, &d.paths, repo, Some(&queue)).await;
                harness = Some(queue.harness);
            }
            Ok(None)
                if d.resume.is_none()
                    && repo.is_private()
                    && has_private_storage(&d.paths, repo) =>
            {
                reconciled = reconcile::run(&d.store, &d.paths, repo, None).await;
            }
            Ok(None) => {}
            Err(e) => {
                let why = d.scanner.redact(&e).text;
                let safe = fusor_tui::shown_safely(&why.replace(['\n', '\t'], " "));
                eprintln!("fusor: could not recover earlier private tasks. {safe}");
            }
        }
    }
    let mut base_policy = d.policy.clone();
    let (lead, reconciled, journal) = match d.resume {
        // Read the settled journal under the lead's lock. Reconcile may just have
        // parked orphaned tasks or recorded a held landing (Ruling T16).
        Some(id) => {
            let lead = launch::reopen(&d.store, &id, &d.prices, &d.meter, d.recorded.as_ref())?;
            lead.set_resume_model(&d.meta.model);
            if let Some(error) = reconciled.session_error(&id.to_string()) {
                return Ok(Delegation {
                    reconciled: Some(reconciled),
                    ..Delegation::off(
                        format_args!(
                            "this session could not be reconciled. {}",
                            d.scanner.redact(&error).text
                        ),
                        Some(lead),
                    )
                });
            }
            let journal = match d.store.read_journal(&id) {
                Ok(journal) => journal,
                Err(e) => {
                    return Ok(Delegation {
                        reconciled: Some(reconciled),
                        ..Delegation::off(
                            format_args!("cannot read the task journal: {e}"),
                            Some(lead),
                        )
                    });
                }
            };
            // The supervisor pins this mode on reload and copies it into
            // every claim while folding the journal, before any restart.
            let decision = d.mode_origin.on_resume(
                base_policy.mode,
                d.mode_floor,
                Some(&journal),
                &d.store,
                &lead,
            )?;
            base_policy.mode = decision.0;
            reconciled.resumed_mode = Some(decision);
            (lead, Some(reconciled), journal)
        }
        None => {
            for line in reconcile_notes(&reconciled) {
                eprintln!("fusor: {line}");
            }
            let lead = CreatedSession::lead(&d.store, d.meta.clone()).map_err(|e| {
                eprintln!("fusor: {e}");
                exit::FAILED
            })?;
            (lead, None, Vec::new())
        }
    };
    // An interrupted edit cannot restart without its original integration history
    // and a recovery pass. Never pass a previous session's copy to a fresh plan.
    if !journal
        .iter()
        .any(|r| matches!(r.entry, JournalEntry::SessionInit { .. }))
    {
        harness = None;
    } else if harness.is_none() {
        // Preserve the plan and dated observations, with private work disabled.
        user = None;
    }
    let approver = d.approver.clone();
    let nonces = Arc::new(Nonces::default());
    let stored = Arc::new(StoredBlobs::default());
    let mut limits = limits;
    limits.session_ceiling_cents = d
        .budget
        .and_then(|b| (b * Decimal::ONE_HUNDRED).floor().to_u32());
    let lead = lead
        .with_skills(d.skills.clone())
        .with_snapshots(d.paths.clone(), d.trust, d.critic.is_some())
        .with_critic_rounds(d.critic_rounds);
    let lead = match &d.critic {
        Some(client) => lead.with_critic(client.clone()),
        None => lead,
    };
    let deps = SupervisorDeps {
        store: d.store.clone(),
        lead: lead.clone(),
        harness,
        user,
        paths: d.paths.clone(),
        providers: d.providers.clone(),
        prices: d.prices.clone(),
        base_policy,
        reload_policy: d.reload.clone(),
        lead_overlay: d.overlay.clone(),
        approver: approver.clone(),
        reviewer: None,
        exec: Arc::new(LocalExec),
        checkouts: None,
        clock: Arc::new(SystemClock),
        limits,
        attribution: d.attribution.clone(),
        sidekick: d.sidekick.clone(),
        attended: d.attended,
        land: d.land,
        approve_exec_config: d.approve_exec_config,
        nonces: nonces.clone(),
        stored: stored.clone(),
        session_meter: d.meter.clone(),
        rng_seed: std::collections::hash_map::RandomState::new().hash_one(Instant::now()),
        cancel: d.cancel.clone(),
        parent_env: Some(d.env.clone()),
        settings_flag: d.settings_flag.clone(),
        scanner: d.scanner.clone(),
        fusorignore: d.fusorignore.clone(),
    };
    // A lead may already have mode changes but no supervisor.
    let delegated = reconcile::has_supervisor_records(&journal);
    let started = if delegated {
        Supervisor::resume(deps, &journal).await
    } else {
        Supervisor::start(deps).await
    };
    // From here a refused rebuild is the session's to tell, not the launch's.
    if started.is_ok()
        && let Some(accepted) = &d.accepted
    {
        accepted
            .started
            .store(true, std::sync::atomic::Ordering::Release);
    }
    match started {
        Ok((sup, inbox)) => {
            if d.resume.is_some() {
                sup.reopened_after_none();
            }
            Ok(Delegation {
                status: "on".into(),
                lead: Some(lead),
                on: Some(On {
                    sup,
                    inbox,
                    nonces,
                    stored,
                }),
                reconciled,
            })
        }
        // A rule that landed after the launch's first build stops the launch as one that
        // landed before it does: nothing is delegated, resumed or run under it.
        Err(SupervisorError::Policy(reason)) if reason == first_run::GAINED_RULE => {
            let by_flag = d.accepted.as_ref().is_some_and(|a| a.by_flag);
            let (code, line) = first_run::launch_failure(&reason, by_flag);
            eprintln!("{line}");
            Err(code)
        }
        Err(e) if delegated => Ok(Delegation {
            reconciled,
            ..Delegation::off(
                format_args!("cannot resume the delegated tasks: {e}"),
                Some(lead),
            )
        }),
        // The lead already owns its session lock. Keep that session, even if
        // the supervisor could not start. Never retry on a different account.
        Err(e) => Ok(Delegation {
            reconciled,
            ..Delegation::off(d.scanner.redact(&e.to_string()).text, Some(lead))
        }),
    }
}

/// What reconcile did, one line per session, for stderr. Process command lines are left
/// out: they are whatever a leftover process was started with (Task 19's carry).
pub(crate) fn reconcile_notes(r: &ReconcileReport) -> Vec<String> {
    fn list<T: Display>(items: impl IntoIterator<Item = T>) -> String {
        items
            .into_iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
    let mut out = Vec::new();
    if let Some((mode, why)) = r.resumed_mode {
        out.push(format!("permission mode {} · {why}", mode.name()));
    }
    for s in &r.sessions {
        let mut did = Vec::new();
        if !s.killed.is_empty() {
            did.push(format!("killed {} leftover processes", s.killed.len()));
        }
        if !s.spared.is_empty() {
            did.push(format!(
                "left {} processes it did not start running",
                s.spared.len()
            ));
        }
        if !s.landings.is_empty() {
            did.push(format!("settled {} interrupted landings", s.landings.len()));
        }
        if !s.gate_runs.is_empty() {
            did.push(format!("cleaned up {} gate runs", s.gate_runs.len()));
        }
        if !s.orphaned.is_empty() {
            did.push(format!("parked {}", list(&s.orphaned)));
        }
        if !s.merged.is_empty() {
            did.push(format!(
                "finished merges, held for you as {}",
                list(s.merged.iter().map(|(t, l)| format!("{l} ({t})")))
            ));
        }
        if !s.queued.is_empty() {
            did.push(format!("left {} in the merge queue", list(&s.queued)));
        }
        did.extend(s.errors.iter().cloned());
        if !did.is_empty() {
            out.push(format!(
                "reconciled session {}: {}",
                s.session,
                did.join("; ")
            ));
        }
        // Addressed as `fusor land` takes it (Ruling 60).
        let tag = s
            .session
            .parse::<SessionId>()
            .map_or_else(|_| s.session.clone(), |id| id.tag());
        for (task, landing, why) in &s.repaired {
            out.push(format!(
                "session {}: {tag}/{landing} ({task}) is held for you because {}; `fusor land \
                 list` shows it and `fusor land apply {tag}/{landing}` lands it",
                s.session,
                not_landed(*why)
            ));
        }
    }
    for (session, e) in &r.errors {
        out.push(format!("reconcile: session {session}: {e}"));
    }
    out
}

pub(crate) async fn drive(launch: Launch, format: OutputFormat) -> u8 {
    let openai_key = launch.openai_key.is_some();
    let Launch {
        deps,
        cfg,
        plan: plan_access_source,
        openai_key: _,
        providers: _,
        prompt,
        prices,
        store,
        cancel,
        sup,
        delegation,
        approve_exec_config,
        meter,
        requests: _,
        update_check: _,
        launch_banner: _,
        profile,
        solo: _,
        none_chosen: _,
        own_sidekick,
        unfinished,
        unfinished_note: _,
        recoverable: _,
        pair: _,
        model_aliases: _,
        cache_intent: _,
        compact_at: _,
        auto_compact: _,
        cache_note: _,
        resumed,
        reconciled: _,
        first_run: _,
        #[cfg(test)]
            role_lines: _,
        critic: _,
        roles: _,
        fixed: _,
    } = launch;
    // `-p` always has its prompt.
    let prompt = prompt.unwrap_or_default();
    let started = Instant::now();
    let lead_on_plan = deps.provider.access() == Access::Plan;
    let (model, max_wait) = (cfg.model.clone(), cfg.retry.max_wait);
    // Each rate-limit wait of the lead prints one line (Ruling P12). The printer ends when
    // the session, which holds the sender, is dropped.
    let mut deps = deps;
    let printer = deps.live.is_none().then(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        deps.live = Some(tx);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    LiveEvent::RateLimitWait { provider, until } => {
                        eprintln!("fusor: {}", output::wait_line(provider, until))
                    }
                    LiveEvent::CriticNotice(notice) => eprintln!("fusor: {notice}"),
                    LiveEvent::Refused { reason, .. } => eprintln!("fusor: not sent: {reason}"),
                    LiveEvent::SnapshotUnavailable => {
                        eprintln!("fusor: {}", fusor_agent::changes::FALLBACK)
                    }
                    _ => {}
                }
            }
        })
    });
    let stream = format == OutputFormat::StreamJson;
    // Follow only this run's output. Keep the byte boundary before resume
    // itself writes to the log, excluding any torn tail left by a crash.
    let offsets = if resumed && let Some(created) = &deps.session {
        let offsets = || -> Result<_, StoreError> {
            let id = created.id();
            let log = match (stream, created.preloaded_log_start()) {
                (false, _) => 0,
                (true, Some((_, offset))) => offset,
                (true, None) => store.log_end(id)?,
            };
            let journal = if sup.is_some() {
                store.read_journal_from(id, 0)?.1
            } else {
                0
            };
            Ok((log, journal))
        };
        match offsets() {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("fusor: {e}");
                return exit::FAILED;
            }
        }
    } else {
        (0, 0)
    };
    let open = if resumed {
        Session::resume
    } else {
        Session::new
    };
    let mut session = match open(deps, cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fusor: {e}");
            return match e {
                SessionError::Price(_) | SessionError::DestinationMismatch { .. } => exit::USAGE,
                SessionError::Store(_) => exit::FAILED,
            };
        }
    };
    for notice in session.reviews().interruption_notices() {
        eprintln!("fusor: {notice}");
    }
    let id = *session.id();
    let tail = (stream || sup.is_some()).then(|| {
        let stop = CancellationToken::new();
        let task = tokio::spawn(tail_log(
            store.clone(),
            id,
            stream,
            sup.is_some(),
            offsets,
            stop.clone(),
        ));
        (task, stop)
    });

    // A signal cancels the run, which then kills the commands still running and logs
    // `SessionEnded`; the run is always awaited to its end, never dropped.
    let (outcome, fallback) = session.run_with_fallback(prompt, cancel.clone()).await;
    let ended_at = Timestamp::now();
    // The supervisor ends the run: it parks or cancels what is live, finishes the merge
    // queue and lands or holds the work (Rulings 34, 55 and 64). A signal that came after
    // the lead's session returned is an interrupt all the same.
    let report = match &sup {
        Some(sup) => {
            let why = if cancel.is_cancelled() {
                RunEnd::Interrupted
            } else {
                RunEnd::of(&outcome)
            };
            Some(sup.end_run(why).await)
        }
        None => None,
    };
    // A signal during the end of the run, or after the lead finished, interrupted the run:
    // it exits 130 and reports itself interrupted, whatever the lead's own outcome was.
    let interrupted = cancel.is_cancelled();
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    if let Some((task, stop)) = tail {
        stop.cancel();
        let _ = task.await;
    }
    let skipped = report_text(&session.take_on_demand_report(), &[]);
    if !skipped.is_empty() {
        eprint!("fusor: instruction files skipped during the session:\n{skipped}");
    }
    drop(session);
    // The final review notice may have been queued just before completion.
    if let Some(task) = printer {
        let _ = task.await;
    }

    let summary = summarize(Summary::from_session(&store, &id, &prices), &meter);
    // The merges the run left with no landing record: its final gates failed, its Final was
    // refused or it was interrupted (final review M1).
    let pending = match &report {
        Some(_) => pending_merges(&store, &id),
        None => Vec::new(),
    };
    let landings = match (&report, &sup) {
        (Some(_), Some(sup)) => sup.landings().list(),
        _ => Vec::new(),
    };
    let sign_in = plan_access_source
        .as_ref()
        .map_or(SignInFix::Login, PlanSource::sign_in_fix);
    let report = report.as_ref();
    let (outcome, stop) = output::run_outcome(outcome, interrupted, lead_on_plan, report, sign_in);
    let run = RunInfo {
        fallback: fallback.as_deref(),
        delegation: &delegation,
        profile: &profile,
        approve_exec_config,
        report,
        plan_stop: stop.as_ref(),
        openai_key,
        own_sidekick,
        unfinished: &unfinished,
        landings: &landings,
        pending: &pending,
    };
    let result = FinalOutput {
        id,
        duration_ms,
        summary: &summary,
        prices: &prices,
        lead: &model,
        max_wait,
        ended_at,
        lead_on_plan,
    };
    let stdout = std::io::stdout().lock();
    print_result(format, &outcome, result, &run, stdout, |line| {
        eprintln!("{line}")
    })
}

/// The merges the session `id`'s journal records with no landing to cover them, as `fusor
/// land list` lists them. None when the journal cannot be read: the run's own notes then
/// still say why nothing landed.
pub(crate) fn pending_merges(store: &SessionStore, id: &SessionId) -> Vec<PendingMerge> {
    let Ok(records) = store.read_journal(id) else {
        return Vec::new();
    };
    let entries: Vec<_> = records.into_iter().map(|r| r.entry).collect();
    landing::journal_landings(&entries)
        .map(|j| j.pending)
        .unwrap_or_default()
}

/// What the run left for a person, plus completed landings in print mode. `landings`: the
/// supervisor's, as it ended the run. `tag` is the lead session's, which addresses its
/// landings (Ruling 60). `pending`: the merges no landing records.
pub(crate) fn report_notes(
    mode: LaunchMode,
    r: &RunReport,
    landings: &[LandingInfo],
    tag: &str,
    pending: &[PendingMerge],
    key: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if r.stopped {
        out.push(
            "the supervisor stopped after a journal write failed; nothing more was delegated"
                .to_owned(),
        );
    }
    let ids = |v: &[fusor_protocol::task::TaskId]| {
        v.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.extend(output::parked_line(r));
    out.extend(output::paused_task_lines(r, key, mode == LaunchMode::Print));
    if !r.queued.is_empty() {
        out.push(format!(
            "still in the merge queue, waiting on an approval nobody could give: {}",
            ids(&r.queued)
        ));
    }
    if r.final_gates_failed {
        out.push("the final gates failed, so nothing was landed".to_owned());
    }
    if let Some(why) = &r.final_refused {
        out.push(format!("the final landing was refused: {why}"));
    }
    if !pending.is_empty() {
        let tasks: Vec<_> = pending.iter().map(|p| p.task).collect();
        out.push(format!(
            "merged but not landed: {}; `fusor land list` shows them, then `fusor land \
             reconcile` records each as a held landing that `fusor land apply <address>` lands",
            ids(&tasks)
        ));
    }
    for l in landings {
        let reported = r.held.contains(&l.id) || r.tree_moved.contains(&l.id);
        let id = l.id;
        if reported
            && let Some(note) =
                fusor_supervisor::landing::inspection_note(tag, l, r.private_history)
        {
            out.push(note);
            continue;
        }
        let why = match &l.state {
            LandingState::Landed if mode == LaunchMode::Print => {
                let n = l.landed.len();
                let unit = if n == 1 { "file" } else { "files" };
                out.push(format!("landed {id} in place: {n} {unit}"));
                continue;
            }
            _ if !reported => continue,
            LandingState::Held(h) if mode == LaunchMode::Print => {
                let reason = match h {
                    HoldReason::Requested => String::new(),
                    _ => format!(" ({})", hold_reason(h)),
                };
                let mut line =
                    format!("holding {id}{reason}; apply with fusor land apply {tag}/{id}");
                if !l.landed.is_empty() {
                    line.push_str(&format!(
                        " or undo what was written with fusor land revert {tag}/{id}"
                    ));
                }
                out.push(line);
                continue;
            }
            LandingState::Held(h) => hold_reason(h),
            LandingState::Interrupted => "it was interrupted".into(),
            LandingState::Queued => "it did not run".into(),
            LandingState::Landed | LandingState::Reverted => continue,
        };
        let addr = format!("{tag}/{}", l.id);
        out.push(format!(
            "landing {addr} is held for you ({why}): `fusor land list` shows it, `fusor land \
             apply {addr}` lands it and `fusor land revert {addr}` reverts it"
        ));
    }
    out
}

/// The run's summary from its logs, the lead's and its sidekicks'. If the lead's log cannot
/// be read, only the spend the run's meter counted is known: the session ceiling's meter,
/// which every billed attempt of the lead and of each sidekick charges (Ruling 17). Counts
/// and per-model figures are then reported as unknown, never zero.
fn summarize(summary: Result<Summary, StoreError>, run: &SpendMeter) -> Summary {
    match summary {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fusor: reading the session log: {e}");
            Summary::unread(run.spent(), run.has_plan())
        }
    }
}

struct FinalOutput<'a> {
    id: SessionId,
    duration_ms: u64,
    summary: &'a Summary,
    prices: &'a PriceTable,
    lead: &'a ModelRef,
    max_wait: Duration,
    ended_at: Timestamp,
    lead_on_plan: bool,
}

fn print_result(
    format: OutputFormat,
    outcome: &TurnOutcome,
    result: FinalOutput<'_>,
    run: &RunInfo<'_>,
    mut stdout: impl Write,
    mut say: impl FnMut(&str),
) -> u8 {
    let (id, duration_ms) = (result.id, result.duration_ms);
    let (summary, prices) = (result.summary, result.prices);
    match format {
        OutputFormat::Text => {
            if let Some(text) = run.answer(outcome) {
                let _ = writeln!(stdout, "{text}");
            }
        }
        OutputFormat::Json | OutputFormat::StreamJson => {
            let v = output::result_json(format, outcome, &id, duration_ms, summary, prices, run);
            let _ = writeln!(stdout, "{v}");
        }
    }
    let _ = stdout.flush();
    if !matches!(outcome, TurnOutcome::Completed { .. }) {
        let reason = output::describe(outcome);
        say(&format!("fusor: session {id}: {reason}"));
    }
    drop(stdout);
    say(&output::cost_line(summary, prices));
    if let Some(note) = output::budget_note(outcome, result.lead_on_plan) {
        say(&format!("fusor: {note}"));
    }
    if let Some(view) = run.plan_stop {
        let line = output::plan_stop_line(view, run.openai_key, run.own_sidekick, &id);
        say(&format!("fusor: {line}"));
    }
    if let TurnOutcome::Paused { class } = outcome
        && (!result.lead_on_plan || PlanCause::of(class).is_none())
    {
        let line = output::pause_line(
            class,
            result.lead.provider,
            &result.lead.model,
            result.max_wait,
            result.ended_at,
            result.lead_on_plan,
        );
        say(&format!("fusor: {line}"));
    }
    if let Some(r) = run.report {
        for line in report_notes(
            LaunchMode::Print,
            r,
            run.landings,
            &id.tag(),
            run.pending,
            run.openai_key,
        ) {
            say(&format!("fusor: {line}"));
        }
    }
    output::exit_code(outcome, run.report)
}

/// Cancels `cancel` on the first SIGINT or SIGTERM, and exits 130 at once on a second.
pub(crate) fn cancel_on_signals(cancel: CancellationToken) -> std::io::Result<()> {
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = int.recv() => {}
                _ = term.recv() => {}
            }
            if tx.send(()).is_err() {
                return;
            }
        }
    });
    tokio::spawn(on_signals(rx, cancel, || {
        // The chat may have the terminal in raw mode, or be about to. Give it back, and keep
        // the lock so that nothing changes it before the exit. In the background the terminal
        // is the shell's, and a stopped thread can hold the lock.
        let _modes = (!fusor_tui::in_background()).then(|| {
            let mut modes = fusor_tui::modes();
            modes.restore_to_end();
            modes
        });
        #[cfg(all(feature = "test-rig", debug_assertions))]
        crate::prechat::rig_pause("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "after restore");
        std::process::exit(i32::from(exit::INTERRUPTED))
    }));
    Ok(())
}

/// The first signal cancels the session, which then shuts down in order. A second one
/// calls `force`, for a user who will not wait for that.
async fn on_signals(
    mut signals: mpsc::UnboundedReceiver<()>,
    cancel: CancellationToken,
    force: impl FnOnce(),
) {
    if signals.recv().await.is_none() {
        return;
    }
    cancel.cancel();
    if signals.recv().await.is_some() {
        eprintln!("fusor: second signal; exiting without waiting for the session to end");
        force();
    }
}

/// Follow complete records until `stop`, then drain both files. Only stream-json writes
/// the lead log to stdout. Scout progress always goes to stderr.
async fn tail_log(
    store: Arc<SessionStore>,
    id: SessionId,
    stream: bool,
    scouts: bool,
    (mut offset, mut journal): (u64, u64),
    stop: CancellationToken,
) {
    let mut progress = fusor_tui::QueryProgress::default();
    loop {
        let last = stop.is_cancelled();
        let store = store.clone();
        if let Ok((log, records)) = tokio::task::spawn_blocking(move || {
            let log = stream.then(|| print_new_lines(&store.log_path(&id), offset));
            let records = scouts.then(|| store.read_journal_from(&id, journal));
            (log, records)
        })
        .await
        {
            if let Some(Ok(next)) = log {
                offset = next;
            }
            if let Some(Ok((records, next))) = records {
                journal = next;
                for line in progress.print_lines(&records) {
                    eprintln!("fusor: {line}");
                }
            }
        }
        if last {
            return;
        }
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = tokio::time::sleep(TAIL_EVERY) => {}
        }
    }
}

/// Prints the complete lines of `path` after byte `offset` to stdout, and returns the
/// offset just past the last one printed.
fn print_new_lines(path: &Path, offset: u64) -> std::io::Result<u64> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
        return Ok(offset);
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&buf[..=end])?;
    stdout.flush()?;
    Ok(offset + end as u64 + 1)
}

#[cfg(test)]
mod tests {
    use fusor_config::load_settings;
    use std::sync::atomic::{AtomicBool, Ordering};

    use fusor_agent::{ChannelApprover, LeadConfig};
    use fusor_config::skills::SkillCatalog;
    use fusor_protocol::{AgentRole, CacheIntent, ModelRef, ProviderId};
    use fusor_provider::anthropic::AnthropicProvider;
    use fusor_provider::retry::RetryPolicy;
    use secrecy::SecretString;
    use url::Url;

    use crate::stats;

    use serde_json::{Value, json};

    use super::*;

    fn own(name: &str) -> Option<OwnChoice<'_>> {
        Some(OwnChoice { name, first: false })
    }

    #[test]
    fn critic_defaults_and_depth_flag() {
        use clap::Parser;
        let (_dir, paths, fs) = crate::first_run::tests::project();
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let args: CriticArgs = CriticArgs::default();
        assert!(args.choices(&settings, None).next().is_none());
        assert_eq!(
            args.choices(&settings, own("auto")).next(),
            Some(("auto", ModelSource::Session))
        );
        let controls = args.controls(&settings);
        assert_eq!(controls.depth, CriticDepth::Context);
        assert_eq!(controls.timeout, Duration::from_secs(300));
        assert_eq!(controls.context_percent, 75);
        assert_eq!(controls.rounds, 1);
        assert_eq!(
            controls.reply,
            fusor_protocol::critic::ReplyLimits::default()
        );
        let args = crate::Cli::parse_from(["fusor", "--critic-depth", "diff"])
            .run
            .critic;
        assert_eq!(args.controls(&settings).depth, CriticDepth::Diff);
        assert!(args.choices(&settings, None).next().is_none());
    }

    #[test]
    fn critic_policy_flags_settings_session_and_saved_choices_resolve_per_key() {
        use clap::Parser;
        use std::fs;
        let (_dir, mut paths, fs) = crate::first_run::tests::project();
        paths.managed_dir = Some(paths.home.clone());
        let managed = paths.home.join("managed-settings.json");
        let file = paths.home.join("extra.json");
        let local = paths.project_root.join(".fusor");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&paths.fusor_dir).unwrap();
        fs::write(
            &managed,
            r#"{"critic":{"model":"none","rounds":2,"depth":"diff"}}"#,
        )
        .unwrap();
        let (policy, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let defaults: CriticArgs = CriticArgs::default();
        assert_eq!(
            defaults.choices(&policy, None).next(),
            Some(("none", ModelSource::File(Scope::Managed, managed.clone())))
        );
        fs::write(
            &file,
            r#"{"critic":{"model":"sol","timeoutSeconds":20,"maxFindings":3}}"#,
        )
        .unwrap();
        fs::write(
            local.join("settings.local.json"),
            r#"{"critic":{"model":"none"}}"#,
        )
        .unwrap();
        fs::write(
            paths.fusor_dir.join("settings.json"),
            r#"{"critic":{"model":"fable","maxProblemChars":42,"maxFindings":1}}"#,
        )
        .unwrap();
        let args = crate::Cli::parse_from([
            "fusor",
            "--critic-model",
            "auto",
            "--critic-rounds",
            "1",
            "--critic-depth",
            "context",
            "--critic-timeout-seconds",
            "90",
            "--critic-context-percent",
            "50",
        ])
        .run
        .critic;
        let (s, _) = load_settings(&paths, &fs, TrustState::Trusted, Some(&file));
        assert!(matches!(
            args.choices(&s, own("opus")).next(),
            Some(("none", ModelSource::File(Scope::Managed, _)))
        ));
        let controls = args.controls(&s);
        assert_eq!(controls.depth, CriticDepth::Diff);
        assert_eq!(controls.rounds, 2);
        assert_eq!(controls.timeout, Duration::from_secs(90));
        assert_eq!(controls.context_percent, 50);
        assert_eq!(controls.reply.max_findings, 3);
        assert_eq!(controls.reply.max_problem_chars, 42);
        fs::remove_file(managed).unwrap();
        let (s, _) = load_settings(&paths, &fs, TrustState::Trusted, Some(&file));
        assert_eq!(args.choices(&s, own("opus")).next().unwrap().0, "auto");
        let args: CriticArgs = CriticArgs::default();
        assert_eq!(args.choices(&s, own("opus")).next().unwrap().0, "sol");
        let (s, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        assert!(matches!(
            args.choices(&s, own("opus")).next(),
            Some(("opus", ModelSource::Session))
        ));
        assert_eq!(args.choices(&s, None).next().unwrap().0, "none");
    }

    mod final_output {
        use super::*;
        use OutputFormat::{Json, StreamJson, Text};
        use fusor_protocol::{ErrorClass, task::TaskId};
        use fusor_supervisor::PlanStopReport;

        fn render(
            format: OutputFormat,
            lead: TurnOutcome,
            report: Option<&RunReport>,
            on_plan: bool,
            interrupted: bool,
        ) -> (String, String, u8) {
            let prices = fusor_provider::pricing::load_price_table(
                r#"{"as_of":"2000-02-29","source":"test","models":{}}"#,
                None,
            )
            .unwrap();
            let (outcome, stop) =
                output::run_outcome(lead, interrupted, on_plan, report, SignInFix::Reconsent);
            let run = RunInfo {
                fallback: None,
                delegation: report.map_or("off: --no-delegate", |_| "on"),
                profile: "test",
                approve_exec_config: false,
                report,
                plan_stop: stop.as_ref(),
                openai_key: false,
                own_sidekick: false,
                unfinished: &[],
                landings: &[],
                pending: &[],
            };
            let result = FinalOutput {
                id: "019f1249-592a-7522-8f05-01ca8dd70bf6".parse().unwrap(),
                duration_ms: 42,
                summary: &Summary::default(),
                prices: &prices,
                lead: &ModelRef {
                    provider: ProviderId::OpenAi,
                    model: "gpt-6-luna".into(),
                },
                max_wait: Duration::ZERO,
                ended_at: Timestamp::now(),
                lead_on_plan: on_plan,
            };
            let (mut stdout, mut stderr) = (Vec::new(), String::new());
            let code = print_result(format, &outcome, result, &run, &mut stdout, |line| {
                stderr.push_str(line);
                stderr.push('\n');
            });
            (String::from_utf8(stdout).unwrap(), stderr, code)
        }

        // Captured from a27c8ef with the fixed session, prices and duration above.
        fn check_metered_pause(task: bool) {
            const COST: &str = "fusor: cost $0; prices as of 2000-02-29 (estimate may be stale)\n";
            const COMMON: &str = concat!(
                r#""session_id":"019f1249-592a-7522-8f05-01ca8dd70bf6","num_turns":null,"#,
                r#""duration_ms":42,"total_cost_usd":0.0,"usage":null,"fusor":{"total_cost_usd":"0","#,
                r#""model_usage":null,"cost_by_model":null,"prices_as_of":"2000-02-29","#,
                r#""prices":{"as_of":"2000-02-29","stale":true},"outcome":"#,
            );
            for (class, name, fix) in [
                (ErrorClass::SignInEnded, "sign_in_ended", "run fusor login"),
                (
                    ErrorClass::PlanLimit,
                    "plan_limit",
                    "buy usage at https://chatgpt.com/settings/usage, or set sidekick.model",
                ),
            ] {
                let report = task.then(|| RunReport {
                    paused: vec![(TaskId(3), class.clone())],
                    ..RunReport::default()
                });
                let (o, text, err, code, json) = if task {
                    let json = concat!(
                        r#"{"type":"result","subtype":"success","is_error":false,"result":"done","#,
                        r#"<common>{"kind":"completed","exit_code":7,"needs_you":true,"left":{"parked":[],"#,
                        r#""queued":[],"paused":[{"task":"t3","error_class":"<name>","fix":"<fix>"}],"#,
                        r#""landings":[],"pending":[],"final_gates_failed":false,"final_refused":null,"#,
                        r#""stopped":false}},"landed":[],"held":[],"sidekick_usd":null,"delegation":"on","#,
                        r#""profile":"test","approve_exec_config":false}}"#,
                        "\n",
                    );
                    let done = TurnOutcome::Completed {
                        text: "done".into(),
                    };
                    let err = format!("{COST}fusor: task t3 paused: {name}; {fix}\n");
                    (done, "done\n", err, 7, json)
                } else {
                    let json = concat!(
                        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"#,
                        r#""result":"paused until you act (<name>)",<common>{"kind":"paused","exit_code":4,"#,
                        r#""error_class":"<name>"},"landed":[],"held":[],"sidekick_usd":null,"#,
                        r#""delegation":"off: --no-delegate","profile":"test","approve_exec_config":false}}"#,
                        "\n",
                    );
                    let err = format!(
                        "fusor: session 019f1249-592a-7522-8f05-01ca8dd70bf6: \
                         paused until you act ({name})\n{COST}fusor: paused: {name}; {fix}\n"
                    );
                    (TurnOutcome::Paused { class }, "", err, 4, json)
                };
                let json = json
                    .replace("<common>", COMMON)
                    .replace("<name>", name)
                    .replace("<fix>", fix);
                for (format, expected) in [(Text, text), (Json, &json), (StreamJson, &json)] {
                    let (stdout, stderr, exit) =
                        render(format, o.clone(), report.as_ref(), false, false);
                    assert_eq!(exit, code);
                    assert_eq!(stdout, expected);
                    assert_eq!(stderr, err);
                }
            }
        }

        #[test]
        fn metered_lead_with_a_plan_class_keeps_the_base_output_and_exit() {
            check_metered_pause(false);
        }

        #[test]
        fn metered_task_with_a_plan_class_keeps_the_base_output_and_exit() {
            check_metered_pause(true);
        }

        fn paused_task() -> RunReport {
            RunReport {
                paused: vec![(TaskId(3), ErrorClass::PlanLimit)],
                plan_paused: vec![TaskId(3)],
                plan_access: Some(PlanStopReport {
                    cause: PlanCause::PlanLimit,
                    tasks: vec![(TaskId(3), PlanCause::PlanLimit)],
                }),
                ..RunReport::default()
            }
        }

        #[test]
        fn a_task_stop_keeps_the_leads_budget_or_metered_pause_message() {
            let r = paused_task();
            let (_, budget, _) = render(Text, TurnOutcome::BudgetReached, Some(&r), true, false);
            assert!(budget.contains("the dollar budget is used up; plan turns are stopped too"));
            assert!(!budget.contains("carrying on"));
            let lead = TurnOutcome::Paused {
                class: ErrorClass::SignInEnded,
            };
            let (_, pause, _) = render(Text, lead, Some(&r), false, false);
            assert!(pause.ends_with("fusor: paused: sign_in_ended; run fusor login\n"));
            assert!(!pause.contains("carrying on"));
        }

        #[test]
        fn a_late_interrupt_keeps_the_leads_own_plan_stop_and_exits_130() {
            let report = paused_task();
            let lead = TurnOutcome::Paused {
                class: ErrorClass::SignInEnded,
            };
            let (stdout, stderr, code) = render(Json, lead, Some(&report), true, true);
            let result: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(code, 130);
            assert_eq!(result["fusor"]["outcome"]["kind"], "interrupted");
            assert_eq!(result["fusor"]["outcome"]["exit_code"], 130);
            assert_eq!(
                result["fusor"]["plan_access"],
                json!({
                    "stopped":"plan_limit","tasks":["t3"],
                    "also":{"stopped":"sign_in_ended","tasks":[],"lead":true}
                })
            );
            assert!(stderr.contains("task t3 is paused."));
            assert!(stderr.ends_with(
                " Also: ChatGPT sign-in ended; the lead is paused. For that: run fusor login --reconsent.\n"
            ));
            assert!(!stderr.contains("carrying on"));

            let done = TurnOutcome::Completed {
                text: "done".into(),
            };
            let (_, stderr, code) = render(Text, done, Some(&report), true, true);
            assert_eq!(code, 130);
            assert!(!stderr.contains("carrying on"));
        }
    }

    mod choose_models {
        use std::fs;

        use super::*;
        use ProviderId::{Anthropic, OpenAi, OpenRouter};

        const SHARED: &str = "repo/.fusor/settings.json";
        const LOCAL: &str = "repo/.fusor/settings.local.json";
        const PERSONAL: &str = "home/.fusor/settings.json";
        const MANAGED: &str = "policy/managed-settings.json";
        const SETTINGS: &str = "flags.json";
        const NO_FLAGS: (Option<&str>, Option<&str>) = (None, None);

        fn choose(
            files: &[(&str, Value)],
            flags: (Option<&str>, Option<&str>),
            keys: &[ProviderId],
            delegate: bool,
        ) -> Result<(Models, Skipped), ModelError> {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let home = root.join("home");
            let repo = root.join("repo");
            fs::create_dir_all(repo.join(".git")).unwrap();
            for (file, settings) in files {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, settings.to_string()).unwrap();
            }
            let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
            let fs = StdFs::new(&env);
            let mut paths = ConfigPaths::from_env(&env, &repo, &fs);
            paths.managed_dir = Some(root.join("policy"));
            let flag = root.join(SETTINGS);
            let (settings, _) = load_settings(
                &paths,
                &fs,
                TrustState::Trusted,
                flag.exists().then_some(flag.as_path()),
            );
            let available = keys.iter().copied().collect();
            let prices = stats::prices(&paths.fusor_dir);
            let check = |m: &ModelRef| crate::launch_plan::check_candidate(m, &prices, &available);
            let mut skipped = Skipped::default();
            let choices = ModelChoices {
                session_sidekick: None,
                resuming: false,
                settings: &settings,
                env: &env,
                available: &available,
                flags,
            };
            let models = choices.choose_models(delegate, Some(&check), &mut skipped)?;
            Ok((models, skipped))
        }

        fn with_folder_model(own: &str, folder: &str, keys: &[ProviderId]) -> (Models, Skipped) {
            choose(
                &[
                    ("home/.fusor/settings.json", json!({"model": own})),
                    (SHARED, json!({"model": folder})),
                ],
                NO_FLAGS,
                keys,
                false,
            )
            .unwrap()
        }

        fn check_lead((models, skipped): (Models, Skipped), lead: &str, file: &str) {
            assert_eq!(models.lead.model.to_string(), lead);
            assert!(
                models.lead_source.file().unwrap().ends_with(file),
                "{:?}",
                models.lead_source
            );
            assert_eq!(skipped.reasons().next(), None);
        }

        #[test]
        fn a_folder_chooses_the_lead_by_short_name_or_id_across_providers() {
            for (name, expected) in [
                ("sonnet", "anthropic:claude-sonnet-5-5"),
                ("claude-sonnet-5-5", "anthropic:claude-sonnet-5-5"),
                ("openai:gpt-6-luna", "openai:gpt-6-luna"),
                ("gpt-6-luna", "openai:gpt-6-luna"),
            ] {
                check_lead(
                    with_folder_model("opus", name, &[Anthropic, OpenAi]),
                    expected,
                    SHARED,
                );
            }
        }

        #[test]
        fn a_folder_can_replace_an_openai_lead_or_supply_one_without_a_default_pairing() {
            for keys in [&[OpenAi][..], &[Anthropic, OpenAi]] {
                for (name, id) in [
                    ("astra", "gpt-6.3-astra"),
                    ("gpt-6.3-astra", "gpt-6.3-astra"),
                    ("openai:astra", "gpt-6.3-astra"),
                    ("sol", "gpt-6.2-sol"),
                    ("terra", "gpt-6.1-terra"),
                ] {
                    check_lead(
                        with_folder_model("openai:gpt-6-luna", name, keys),
                        &format!("openai:{id}"),
                        SHARED,
                    );
                }
            }
            check_lead(
                with_folder_model("gpt-6-luna", "opus", &[Anthropic, OpenAi]),
                "anthropic:claude-opus-5-5",
                SHARED,
            );
            check_lead(
                choose(
                    &[(SHARED, json!({"lead":{"model":"astra"}}))],
                    NO_FLAGS,
                    &[OpenAi],
                    false,
                )
                .unwrap(),
                "openai:gpt-6.3-astra",
                SHARED,
            );
        }

        #[test]
        fn an_openrouter_choice_can_change_upstream_and_bare_claude_ids_still_route() {
            for (name, expected) in [
                (
                    "openrouter:openai/gpt-6-luna",
                    "openrouter:openai/gpt-6-luna",
                ),
                (
                    "openrouter:anthropic/claude-haiku-5.5",
                    "openrouter:anthropic/claude-haiku-5.5",
                ),
                ("haiku", "openrouter:anthropic/claude-haiku-5.5"),
            ] {
                check_lead(
                    with_folder_model("openrouter:anthropic/claude-opus-5.5", name, &[OpenRouter]),
                    expected,
                    SHARED,
                );
            }
        }

        #[test]
        fn a_repository_alias_follows_the_persons_override_and_never_the_folders() {
            let result = choose(
                &[
                    (
                        PERSONAL,
                        json!({"modelAliases": {"sonnet": "claude-haiku-5-5"}}),
                    ),
                    (
                        "repo/.fusor/settings.local.json",
                        json!({
                            "model": "sonnet",
                            "modelAliases": {"sonnet": "claude-folder"}
                        }),
                    ),
                ],
                NO_FLAGS,
                &[Anthropic],
                false,
            )
            .unwrap();
            check_lead(
                result,
                "anthropic:claude-haiku-5-5",
                "repo/.fusor/settings.local.json",
            );
        }

        #[test]
        fn an_inaccessible_folder_model_with_no_personal_choice_uses_the_usual_default() {
            let files = [(
                LOCAL,
                json!({"lead":{"model":"astra"},"sidekick":{"model":"luna"}}),
            )];
            let (models, skipped) = choose(&files, NO_FLAGS, &[Anthropic], true).unwrap();
            assert_eq!(models.lead.model.to_string(), "anthropic:claude-opus-5-5");
            assert_eq!(
                models.sidekick.unwrap().to_string(),
                "anthropic:claude-haiku-5-5"
            );
            assert!(matches!(models.lead_source, ModelSource::Default));
            assert!(matches!(models.sidekick_source, ModelSource::Default));
            assert_eq!(skipped.reasons().count(), 2);
            for (_, line) in skipped.reasons() {
                assert!(line.contains("from .fusor/settings.local.json"), "{line}");
                assert!(line.contains("no OpenAI API key"), "{line}");
            }
            for keys in [&[][..], &[OpenAi]] {
                let folder = [(SHARED, json!({"model": "sonnet"}))];
                assert!(matches!(
                    choose(&folder, NO_FLAGS, keys, false),
                    Err(ModelError::NoPairing(_))
                ));
            }
        }

        #[test]
        fn a_folder_model_that_does_not_resolve_leaves_the_personal_lead_in_place() {
            for name in ["mystery-model", "nowhere:x"] {
                let (models, skipped) = with_folder_model("fable", name, &[Anthropic]);
                assert_eq!(models.lead.model.to_string(), "anthropic:claude-fable-5-2");
                assert!(matches!(
                    models.lead_source,
                    ModelSource::File(Scope::FusorUser, _)
                ));
                let [reason] = skipped.lead.as_slice() else {
                    panic!("expected one skipped lead")
                };
                assert!(reason.contains(name), "{reason}");
                assert!(
                    reason.contains("from .fusor/settings.json cannot run"),
                    "{reason}"
                );
            }
        }

        #[test]
        fn a_folder_model_with_no_price_is_skipped_but_the_persons_choice_is_checked_at_launch() {
            let (models, skipped) = with_folder_model("fable", "claude-unpriced-9", &[Anthropic]);
            assert_eq!(models.lead.model.to_string(), "anthropic:claude-fable-5-2");
            assert_eq!(
                skipped.lead,
                ["claude-unpriced-9 from .fusor/settings.json has no price."]
            );
            let own = choose(
                &[(
                    "home/.fusor/settings.json",
                    json!({"model": "claude-unpriced-9"}),
                )],
                NO_FLAGS,
                &[Anthropic],
                false,
            )
            .unwrap();
            check_lead(
                own,
                "anthropic:claude-unpriced-9",
                "home/.fusor/settings.json",
            );
        }

        #[test]
        fn an_unusable_local_choice_falls_back_to_the_shared_file_for_that_role_only() {
            let (models, skipped) = choose(
                &[
                    ("home/.claude/settings.json", json!({"model": "opus"})),
                    (
                        PERSONAL,
                        json!({"model":"sonnet","sidekick":{"model":"haiku"}}),
                    ),
                    (
                        SHARED,
                        json!({"lead":{"model":"fable"},"sidekick":{"model":"opus"}}),
                    ),
                    (LOCAL, json!({"model":"luna"})),
                ],
                NO_FLAGS,
                &[Anthropic],
                true,
            )
            .unwrap();
            assert_eq!(models.lead.model.to_string(), "anthropic:claude-fable-5-2");
            assert!(models.lead_source.file().unwrap().ends_with(SHARED));
            assert_eq!(
                models.sidekick.unwrap().to_string(),
                "anthropic:claude-opus-5-5"
            );
            assert!(models.sidekick_source.file().unwrap().ends_with(SHARED));
            let [reason] = skipped.lead.as_slice() else {
                panic!("expected one skipped lead")
            };
            assert!(
                reason.contains("GPT-6 Luna from .fusor/settings.local.json"),
                "{reason}"
            );
            assert!(reason.contains("no OpenAI API key"), "{reason}");
            assert!(skipped.sidekick.is_empty());
        }

        #[test]
        fn both_fusor_lead_spellings_choose_the_same_provider_and_file() {
            for file in [PERSONAL, SHARED, LOCAL] {
                for value in [json!({"model":"astra"}), json!({"lead":{"model":"astra"}})] {
                    let mut files = vec![(
                        "repo/.claude/settings.local.json",
                        json!({"model":"sonnet"}),
                    )];
                    if file != PERSONAL {
                        files.push((PERSONAL, json!({"lead":{"model":"opus"}})));
                    }
                    files.push((file, value));
                    check_lead(
                        choose(&files, NO_FLAGS, &[Anthropic, OpenAi], false).unwrap(),
                        "openai:gpt-6.3-astra",
                        file,
                    );
                }
                for value in [json!({"model":"haiku"}), json!({"lead":{"model":"haiku"}})] {
                    check_lead(
                        choose(&[(file, value)], NO_FLAGS, &[OpenRouter], false).unwrap(),
                        "openrouter:anthropic/claude-haiku-5.5",
                        file,
                    );
                }
            }
        }

        #[test]
        fn only_unqualified_settings_use_the_inferred_openrouter_route() {
            let files = [(
                PERSONAL,
                json!({"model":"haiku","sidekick":{"model":"opus"}}),
            )];
            let (models, _) = choose(&files, NO_FLAGS, &[OpenRouter], true).unwrap();
            assert_eq!(
                models.sidekick.unwrap().to_string(),
                "openrouter:anthropic/claude-opus-5.5"
            );

            let (both, _) = choose(&files, NO_FLAGS, &[Anthropic, OpenRouter], true).unwrap();
            assert_eq!(both.lead.model.provider, Anthropic);
            assert_eq!(both.sidekick.unwrap().provider, Anthropic);

            let flags = (Some("haiku"), Some("opus"));
            let (named, _) = choose(&files, flags, &[OpenRouter], true).unwrap();
            assert_eq!(named.lead.model.provider, Anthropic);
            assert_eq!(named.sidekick.unwrap().provider, Anthropic);
            check_lead(
                choose(
                    &[(PERSONAL, json!({"model":"anthropic:haiku"}))],
                    NO_FLAGS,
                    &[OpenRouter],
                    false,
                )
                .unwrap(),
                "anthropic:claude-haiku-5-5",
                PERSONAL,
            );
        }

        #[test]
        fn a_stale_personal_choice_cannot_block_working_repository_models() {
            let (models, skipped) = choose(
                &[
                    (
                        PERSONAL,
                        json!({"lead":{"model":"nowhere:x"},"sidekick":{"model":"nowhere:y"}}),
                    ),
                    (
                        SHARED,
                        json!({"lead":{"model":"astra"},"sidekick":{"model":"luna"}}),
                    ),
                    (LOCAL, json!({"sidekick":{"model":"none"}})),
                ],
                NO_FLAGS,
                &[OpenAi],
                true,
            )
            .unwrap();
            assert_eq!(models.lead.model.to_string(), "openai:gpt-6.3-astra");
            assert!(models.lead_source.file().unwrap().ends_with(SHARED));
            assert_eq!(models.sidekick, None);
            assert!(models.sidekick_source.file().unwrap().ends_with(LOCAL));
            assert_eq!(skipped.reasons().next(), None);
        }

        #[test]
        fn an_unpriced_folder_sidekick_falls_back_without_replacing_the_lead() {
            let (models, skipped) = choose(
                &[
                    (
                        PERSONAL,
                        json!({"lead":{"model":"opus"},"sidekick":{"model":"luna"}}),
                    ),
                    (
                        SHARED,
                        json!({"lead":{"model":"astra"},"sidekick":{"model":"claude-unpriced-9"}}),
                    ),
                ],
                NO_FLAGS,
                &[Anthropic, OpenAi],
                true,
            )
            .unwrap();
            assert_eq!(models.lead.model.to_string(), "openai:gpt-6.3-astra");
            assert!(models.lead_source.file().unwrap().ends_with(SHARED));
            assert_eq!(models.sidekick.unwrap().to_string(), "openai:gpt-6-luna");
            assert!(models.sidekick_source.file().unwrap().ends_with(PERSONAL));
            assert!(skipped.lead.is_empty());
            assert_eq!(
                skipped.sidekick,
                ["claude-unpriced-9 from .fusor/settings.json has no price."]
            );
        }

        #[test]
        fn a_repository_default_uses_the_pairing_even_for_a_saved_openai_model() {
            for name in ["default", "opusplan"] {
                for own in ["fable", "openai:gpt-6-luna"] {
                    let result = with_folder_model(own, name, &[Anthropic, OpenAi]);
                    assert_eq!(result.0.lead.unsupported.is_some(), name == "opusplan");
                    check_lead(result, "anthropic:claude-opus-5-5", SHARED);
                }
            }
        }

        #[test]
        fn policy_beats_flags_and_flags_beat_the_settings_file_for_each_role() {
            let files = [
                (
                    LOCAL,
                    json!({"lead":{"model":"nowhere:x"},"sidekick":{"model":"nowhere:y"}}),
                ),
                (
                    SETTINGS,
                    json!({"model":"astra","sidekick":{"model":"terra"}}),
                ),
                (
                    MANAGED,
                    json!({"lead":{"model":"sol"},"sidekick":{"model":"none"}}),
                ),
            ];
            let flags = (Some("sonnet"), Some("haiku"));
            let keys = &[Anthropic, OpenAi];
            let (managed, skipped) = choose(&files, flags, keys, true).unwrap();
            assert_eq!(managed.lead.model.to_string(), "openai:gpt-6.2-sol");
            assert_eq!(managed.sidekick, None);
            assert!(managed.lead_source.file().unwrap().ends_with(MANAGED));
            assert!(managed.sidekick_source.file().unwrap().ends_with(MANAGED));
            assert_eq!(skipped.reasons().next(), None);

            let (flagged, skipped) = choose(&files[..2], flags, keys, true).unwrap();
            assert_eq!(
                flagged.lead.model.to_string(),
                "anthropic:claude-sonnet-5-5"
            );
            assert_eq!(
                flagged.sidekick.unwrap().to_string(),
                "anthropic:claude-haiku-5-5"
            );
            assert!(matches!(flagged.lead_source, ModelSource::Flag("--model")));
            assert!(matches!(
                flagged.sidekick_source,
                ModelSource::Flag("--sidekick-model")
            ));
            assert_eq!(skipped.reasons().next(), None);

            let (from_file, skipped) = choose(&files[..2], NO_FLAGS, keys, true).unwrap();
            assert_eq!(from_file.lead.model.to_string(), "openai:gpt-6.3-astra");
            assert_eq!(
                from_file.sidekick.unwrap().to_string(),
                "openai:gpt-6.1-terra"
            );
            assert!(from_file.lead_source.file().unwrap().ends_with(SETTINGS));
            assert!(
                from_file
                    .sidekick_source
                    .file()
                    .unwrap()
                    .ends_with(SETTINGS)
            );
            assert_eq!(skipped.reasons().next(), None);
        }

        #[test]
        fn an_invalid_flag_or_policy_choice_is_never_replaced_by_a_folder_model() {
            let shared = (
                SHARED,
                json!({"lead":{"model":"opus"},"sidekick":{"model":"haiku"}}),
            );
            for (files, flags) in [
                (vec![shared.clone()], (Some("nowhere:x"), None)),
                (
                    vec![
                        shared.clone(),
                        (SETTINGS, json!({"lead":{"model":"nowhere:x"}})),
                    ],
                    NO_FLAGS,
                ),
                (
                    vec![shared, (MANAGED, json!({"sidekick":{"model":"nowhere:x"}}))],
                    (None, Some("sonnet")),
                ),
            ] {
                assert!(matches!(
                    choose(&files, flags, &[Anthropic], true),
                    Err(ModelError::Ref(_))
                ));
            }
        }

        #[test]
        fn a_folders_text_is_shown_without_control_characters() {
            let hostile = "claude-\u{1b}[31mRED\u{7}\r\nfusor\u{7f}all\u{9b}good\u{85}é";
            assert_eq!(
                fusor_tui::ask::shown_safely(hostile),
                "claude-?[31mRED???fusor?all?good?é"
            );
        }
    }

    #[test]
    fn an_exit_without_plan_access_prints_nothing_and_does_not_wait() {
        use std::task::{Context, Poll, Waker};

        let mut lines = Vec::new();
        let polled = {
            let finish = finish_plan_with(None, |line| lines.push(line.to_owned()));
            std::pin::pin!(finish).poll(&mut Context::from_waker(Waker::noop()))
        };
        assert_eq!(polled, Poll::Ready(()));
        assert_eq!(lines, [""; 0]);
    }

    #[tokio::test]
    async fn a_drain_that_gives_up_says_it_waits_and_then_that_it_gave_up_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let mut lines = Vec::new();
        finish_plan_with(Some(PlanSource::stuck(dir.path())), |line| {
            lines.push(line.to_owned())
        })
        .await;
        assert_eq!(
            lines,
            [
                "fusor: waiting up to 35 seconds for a ChatGPT sign-in refresh to finish; \
                 pressing Ctrl+C until fusor exits (twice at most) stops the wait and may end \
                 the sign-in",
                PLAN_GAVE_UP,
            ]
        );
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn first_signal_cancels_and_a_second_forces_exit() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let forced = Arc::new(AtomicBool::new(false));
        let f = forced.clone();
        let task = tokio::spawn(on_signals(rx, cancel.clone(), move || {
            f.store(true, Ordering::SeqCst)
        }));
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), cancel.cancelled())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!forced.load(Ordering::SeqCst), "one signal only cancels");
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(forced.load(Ordering::SeqCst));
    }

    #[test]
    fn unreadable_log_reports_the_session_spend_and_null_counts() {
        let prices = stats::prices(Path::new("/nonexistent-fusor-home")).unwrap();
        let meter = SpendMeter::new(None, None);
        meter.charge(Decimal::new(123, 4));
        let s = summarize(Err(StoreError::Corrupt("bad line".into())), &meter);
        let id: SessionId = "01a1c359-100f-733b-a26c-b7b62539dd4b".parse().unwrap();
        let outcome = TurnOutcome::Completed { text: "hi".into() };
        let run = RunInfo {
            fallback: None,
            delegation: "off: --no-delegate",
            profile: "generic@2/standard",
            approve_exec_config: false,
            report: None,
            plan_stop: None,
            openai_key: false,
            own_sidekick: false,
            unfinished: &[],
            landings: &[],
            pending: &[],
        };
        let v = output::result_json(OutputFormat::Json, &outcome, &id, 5, &s, &prices, &run);
        assert_eq!(v["total_cost_usd"], json!(0.0123), "{v:#}");
        assert_eq!(v["fusor"]["total_cost_usd"], "0.0123");
        assert_eq!(v["num_turns"], Value::Null);
        assert_eq!(v["usage"], Value::Null);
        assert_eq!(v["fusor"]["model_usage"], Value::Null);
        assert!(!s.has_plan());
        meter.mark_plan();
        let marked = summarize(Err(StoreError::Corrupt("bad line".into())), &meter);
        assert!(marked.has_plan());
        assert!(marked.plan_usage.is_empty());
        assert_eq!(marked.total, s.total);
    }

    #[test]
    fn unreadable_log_after_a_delegated_run_reports_the_run_wide_spend() {
        // PR #57 G3: the session meter is the end of every sidekick's meter chain, so it,
        // not the lead's own spend, is the run's spend when the lead's log cannot be read.
        let run = Arc::new(SpendMeter::new(None, None));
        let step = Arc::new(SpendMeter::new(None, Some(run.clone())));
        let sidekick = SpendMeter::new(None, Some(step));
        run.charge(Decimal::new(23, 4));
        sidekick.charge(Decimal::new(100, 4));
        let s = summarize(Err(StoreError::Corrupt("bad line".into())), &run);
        assert_eq!(s.total.cost_usd, Some(Decimal::new(123, 4)));
    }

    // ---- delegation: the fallback and the policy loader (Task 21) ----

    use fusor_git::{HarnessRepo, UserEnv};
    use fusor_policy::{ToolCall, evaluate};
    use fusor_protocol::Decision;

    /// A throwaway home, Fusor home, tasks root and git repo with one commit.
    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        paths: ConfigPaths,
    }

    impl Fixture {
        fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (home, repo) = (root.join("home"), root.join("repo"));
            std::fs::create_dir_all(home.join(".claude")).unwrap();
            std::fs::create_dir_all(&repo).unwrap();
            let paths = ConfigPaths {
                home: home.clone(),
                claude_dir: home.join(".claude"),
                fusor_dir: root.join("fusor"),
                managed_dir: None,
                cwd: repo.clone(),
                project_root: repo.clone(),
                tasks_dir: root.join("tasks"),
            };
            let fx = Fixture {
                _tmp: tmp,
                home,
                repo,
                paths,
            };
            fx.git(&["init", "-q", "-b", "main"]);
            std::fs::write(fx.repo.join("README.md"), "hello\n").unwrap();
            fx.git(&["add", "-A"]);
            fx.git(&["commit", "-q", "-m", "first"]);
            fx
        }

        fn git(&self, args: &[&str]) {
            let out = std::process::Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", &self.home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
                .current_dir(&self.repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }

        fn loader(&self) -> ReloadPolicy {
            policy_loader(
                &self.paths,
                &self.repo,
                LoadOptions {
                    trust: TrustState::Trusted,
                    flag_file: None,
                    mode: PermissionMode::Default,
                    env: BTreeMap::new(),
                    unattended: true,
                    accepted: None,
                    told: Arc::new(|_| {}),
                },
            )
        }

        fn input(&self) -> DelegationIn {
            let store = Arc::new(SessionStore::open(&self.paths.fusor_dir).unwrap());
            let reload = self.loader();
            let policy = reload().unwrap();
            let cfg = LeadConfig {
                model: ModelRef {
                    provider: ProviderId::Anthropic,
                    model: fusor_provider::pairing::LEAD.into(),
                },
                effort: Effort::Medium,
                max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
                cache_intent: CacheIntent::Long,
                max_turns: None,
                budget_usd: None,
                retry: RetryPolicy::default(),
                cap_chars: 30_000,
                final_tool: None,
                role: AgentRole::Lead,
                delegation: false,
                compact_at: None,
                compact_background: true,
            };
            let meta = cfg.meta(
                &self.repo,
                &self.repo,
                true,
                Timestamp::now(),
                AgentRole::Lead,
                None,
            );
            DelegationIn {
                store,
                paths: self.paths.clone(),
                env: BTreeMap::from([
                    ("PATH".into(), std::env::var("PATH").unwrap()),
                    ("HOME".into(), self.home.to_string_lossy().into_owned()),
                ]),
                // Never called: the run falls back before any request.
                providers: Providers::new().with(Arc::new(AnthropicProvider::new(
                    Url::parse("http://127.0.0.1:9").unwrap(),
                    SecretString::from("unused".to_owned()),
                ))),
                prices: stats::prices(Path::new("/nonexistent-fusor-home")).unwrap(),
                policy,
                mode_origin: launch::ModeOrigin::BuiltIn,
                mode_floor: None,
                reload,
                overlay: Arc::new(PolicyOverlay::new()),
                meta,
                attribution: Default::default(),
                sidekick: SidekickConfig {
                    model: ModelRef {
                        provider: ProviderId::Anthropic,
                        model: fusor_provider::pairing::FALLBACK_SIDEKICK.into(),
                    },
                    effort: Effort::Medium,
                    cache_intent: CacheIntent::Long,
                    keep_remote: false,
                },
                land: LandMode::InPlace,
                attended: false,
                // Nobody answers, as in `-p`.
                approver: Arc::new(ChannelApprover::new().0),
                approve_exec_config: false,
                meter: Arc::new(SpendMeter::new(None, None)),
                budget: None,
                cancel: CancellationToken::new(),
                settings_flag: None,
                scanner: Arc::new(Scanner::empty()),
                fusorignore: Arc::new(
                    SessionIgnore::load(&self.repo, &self.paths.fusor_dir, None, None).unwrap(),
                ),
                resume: None,
                recorded: None,
                skills: SkillCatalog::new(
                    &self.paths,
                    &StdFs::new(&BTreeMap::new()),
                    TrustState::Trusted,
                    &load_settings(
                        &self.paths,
                        &StdFs::new(&BTreeMap::new()),
                        TrustState::Trusted,
                        None,
                    )
                    .0,
                    Arc::new(|_| true),
                )
                .into(),
                critic: None,
                critic_rounds: 1,
                trust: TrustState::Trusted,
                accepted: None,
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_of_a_session_that_never_delegated_delegates_in_it() {
        let fx = Fixture::new();
        let mut input = fx.input();
        let (id, lock) = input.store.create_session(&input.meta).unwrap();
        drop(lock);
        input.resume = Some(id);
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let d = start_delegation(&input, user, Limits::default())
            .await
            .unwrap();
        assert!(d.on.is_some(), "{}", d.status);
        assert_eq!(d.lead.as_ref().map(|l| *l.id()), Some(id));
        assert!(d.reconciled.is_some());
        // Its journal now starts the delegation.
        assert!(!input.store.read_journal(&id).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_supervisor_journal_missing_its_start_is_not_a_fresh_session() {
        let fx = Fixture::new();
        let mut input = fx.input();
        let (id, lock) = input.store.create_session(&input.meta).unwrap();
        input
            .store
            .journal_append(
                &lock,
                &fusor_protocol::journal::JournalEntry::SupervisorStopped {
                    reason: "stopped".into(),
                },
            )
            .unwrap();
        drop(lock);
        input.resume = Some(id);
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let d = start_delegation(&input, user, Limits::default())
            .await
            .unwrap();
        assert!(d.on.is_none(), "{}", d.status);
        assert!(d.status.contains("no session start"), "{}", d.status);
    }

    /// A pre-scout session has only the private SessionInit and integration tip.
    fn legacy_session(d: &DelegationIn, user: &UserRepo) -> SessionId {
        let lead = CreatedSession::lead(&d.store, d.meta.clone()).unwrap();
        let id = *lead.id();
        let root = d.paths.check_tasks_dir(user.root()).unwrap();
        std::fs::create_dir(root.join(id.to_string())).unwrap();
        let h = HarnessRepo::open_or_create(&d.paths.fusor_dir, user).unwrap();
        let integration_ref = format!("refs/fusor/integration/{id}");
        let base = user.head().unwrap();
        h.update_ref(&integration_ref, &base, None).unwrap();
        d.store
            .journal_append(
                lead.lock(),
                &fusor_protocol::journal::JournalEntry::SessionInit {
                    repo: user.root().into(),
                    harness_repo: h.path().into(),
                    integration_ref,
                    base,
                    branch: user.branch().unwrap(),
                    attended: d.attended,
                    land: d.land,
                    approve_exec_config: false,
                    policy_hashes: BTreeMap::new(),
                },
            )
            .unwrap();
        id
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_of_a_session_that_delegated_reconciles_it_and_keeps_its_supervisor() {
        use fusor_protocol::journal::JournalEntry;

        let fx = Fixture::new();
        let mut input = fx.input();
        // A session that delegated, then quit without ending its run.
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let id = legacy_session(&input, &user.unwrap());
        input.resume = Some(id);
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let d = start_delegation(&input, user, Limits::default())
            .await
            .unwrap();
        assert!(d.on.is_some(), "{}", d.status);
        assert_eq!(d.lead.as_ref().map(|l| *l.id()), Some(id));
        let reconciled = d.reconciled.as_ref().expect("reconcile ran");
        assert!(
            reconciled.session(&id.to_string()).is_some(),
            "{reconciled:?}"
        );
        assert!(d.tools().get("Delegate").is_some());
        let journal = input.store.read_journal(&id).unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|r| matches!(r.entry, JournalEntry::SessionInit { .. }))
                .count(),
            1,
            "a resume keeps the original integration branch and snapshot"
        );
    }

    #[tokio::test]
    async fn a_changed_tasks_directory_keeps_legacy_landings_visible_but_read_only() {
        use fusor_protocol::journal::{LandingId, LandingKind};
        use fusor_protocol::task::TaskId;
        use fusor_supervisor::landing::{LandingError, LandingState, Resolution, Resolver};

        for existing in [true, false] {
            let fx = Fixture::new();
            let mut input = fx.input();
            let repo = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).unwrap();
            input.land = LandMode::Hold;
            let id = legacy_session(&input, &repo);
            let landing = LandingId(1);
            let lock = input.store.lock_session(&id).unwrap().unwrap();
            for entry in [
                JournalEntry::LandingQueued {
                    landing,
                    kind: LandingKind::Final {
                        tip: repo.head().unwrap(),
                        tasks: vec![TaskId(1)],
                    },
                },
                JournalEntry::LandingHeld {
                    landing,
                    reason: HoldReason::Requested,
                    stage_kept: None,
                },
            ] {
                input.store.journal_append(&lock, &entry).unwrap();
            }
            drop(lock);
            input.resume = Some(id);
            input.attended = true;
            input.land = LandMode::Attended;
            input.paths.tasks_dir = fx.paths.tasks_dir.with_file_name("different-tasks");
            if existing {
                std::fs::create_dir(&input.paths.tasks_dir).unwrap();
            }
            let run = start_delegation(&input, Some(repo), Limits::default())
                .await
                .unwrap();
            let sup = run.on.unwrap().sup;
            assert!(sup.private_unavailable());
            assert_eq!(sup.run_report().held, [landing]);
            assert!(sup.run_report().needs_you());
            assert_eq!(
                sup.landings().list()[0].state,
                LandingState::Held(HoldReason::Requested)
            );
            let before = input.store.read_journal(&id).unwrap();
            for (action, by) in [
                (Resolution::Apply, Resolver::User),
                (Resolution::Revert, Resolver::User),
                (Resolution::Apply, Resolver::Lead),
            ] {
                let result = sup.landings().resolve(landing, action, by).await;
                assert!(
                    matches!(result, Err(LandingError::Refused(ref why)) if why.contains("private copy")),
                    "{result:?}"
                );
            }
            assert_eq!(input.store.read_journal(&id).unwrap(), before);
            assert_eq!(input.paths.tasks_dir.exists(), existing);
            assert!(!input.paths.tasks_dir.join(id.to_string()).exists());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_private_copy_keeps_live_questions_on_resume_without_recreating_it() {
        let fx = Fixture::new();
        let mut input = fx.input();
        let repo = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).unwrap();
        let id = legacy_session(&input, &repo);
        let copies = input.paths.fusor_dir.join("repos");
        std::fs::remove_dir_all(&copies).unwrap();
        std::fs::remove_dir_all(&input.paths.tasks_dir).unwrap();
        input.resume = Some(id);
        let d = start_delegation(&input, Some(repo), Limits::default())
            .await
            .unwrap();
        assert!(d.tools().get("Delegate").is_some(), "{}", d.status);
        assert!(d.on.as_ref().unwrap().sup.private_unavailable());
        assert!(!copies.exists() && !input.paths.tasks_dir.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reconcile_error_resumes_without_delegation() {
        let fx = Fixture::new();
        let mut input = fx.input();
        let user = || UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let id = legacy_session(&input, &user().unwrap());

        // A file in place of the gate logs directory blocks reconcile's cleanup.
        let gates = fx.paths.tasks_dir.join(id.to_string()).join(".gates");
        std::fs::create_dir_all(&gates).unwrap();
        std::fs::write(gates.join("logs"), "").unwrap();

        // The same repo-wide reconcile must still allow a different lead to delegate.
        let (other, lock) = input.store.create_session(&input.meta).unwrap();
        drop(lock);
        input.resume = Some(other);
        let clean = start_delegation(&input, user(), Limits::default())
            .await
            .unwrap();
        assert!(clean.on.is_some(), "{}", clean.status);
        drop(clean);

        input.resume = Some(id);
        let d = start_delegation(&input, user(), Limits::default())
            .await
            .unwrap();
        let report = d.reconciled.unwrap();
        let error = report.session(&id.to_string()).unwrap().errors[0].clone();
        assert!(error.contains(".gates/logs"), "{error}");
        assert_eq!(d.lead.as_ref().map(|lead| *lead.id()), Some(id));
        assert!(d.on.is_none(), "{}", d.status);
        assert!(d.status.contains(&error), "{}", d.status);
        let notes = fusor_tui::resume::resume_notes(&id, Some(report), reconcile_notes, false);
        assert!(
            notes.iter().any(|line| line.contains("delegation is off")
                && line.contains("could not be reconciled")
                && line.contains(&error)),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn scout_only_start_failure_keeps_the_created_lead_in_chat_and_print() {
        for attended in [true, false] {
            let fx = Fixture::new();
            let mut input = fx.input();
            input.attended = attended;
            // The lead has its own client, but the supervisor cannot find the other one.
            input.sidekick.model = ModelRef {
                provider: ProviderId::OpenAi,
                model: fusor_provider::pairing::SIDEKICK.into(),
            };
            let d = start_delegation(&input, None, Limits::default())
                .await
                .unwrap();
            assert!(d.on.is_none() && d.tools().get("Delegate").is_none());
            assert!(
                d.status.starts_with("off: ") && d.status.contains("openai"),
                "{}",
                d.status
            );
            let lead = d.lead.unwrap();
            assert_eq!(input.store.sessions().unwrap().sessions.len(), 1);
            assert!(input.store.read_journal(lead.id()).unwrap().is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn scouting_starts_even_when_the_first_snapshot_would_fail() {
        let fx = Fixture::new();
        // Untracked bytes past the capture cap: the first snapshot is refused (Ruling 85).
        std::fs::write(fx.repo.join("big.bin"), vec![b'x'; 8192]).unwrap();
        let mut limits = Limits {
            min_free_bytes: 1,
            ..Limits::default()
        };
        limits.capture.total_streamed = 1024;
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
        let d = start_delegation(&fx.input(), user, limits).await.unwrap();
        assert!(d.on.is_some());
        assert_eq!(d.status, "on");
        assert!(d.tools().get("Delegate").is_some());
        assert!(!fx.paths.fusor_dir.join("repos").exists());
        assert!(!fx.paths.tasks_dir.exists());
    }

    #[test]
    fn the_destinations_line_names_the_access() {
        use fusor_tui::OpenAiLabel::*;
        let direct = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        let routed = ModelRef {
            provider: ProviderId::OpenRouter,
            model: "openai/gpt-6-luna".into(),
        };
        for (label, suffix) in [(Plain, ""), (Plan, ", ChatGPT plan"), (Key, ", API key")] {
            let show = |lead, sidekick| destinations(lead, sidekick, label, None);
            assert_eq!(
                show(&direct, None),
                format!("openai (lead gpt-6-luna{suffix})")
            );
            assert_eq!(
                show(&direct, Some(&direct)),
                format!("openai (lead gpt-6-luna, sidekick gpt-6-luna{suffix})")
            );
            assert_eq!(
                show(&routed, Some(&direct)),
                format!(
                    "openrouter (lead openai/gpt-6-luna), openai (sidekick gpt-6-luna{suffix})"
                )
            );
            assert_eq!(
                show(&direct, Some(&routed)),
                format!(
                    "openai (lead gpt-6-luna{suffix}), openrouter (sidekick openai/gpt-6-luna)"
                )
            );
        }
    }

    #[test]
    fn the_critic_preserves_a_shared_openai_groups_live_payer() {
        use fusor_tui::OpenAiLabel::{Key, Plan};
        let direct = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        let opus = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        };
        for (label, payer, stale) in [
            (Plan, "ChatGPT plan", Access::Metered),
            (Key, "API key", Access::Plan),
        ] {
            let critic = fusor_tui::CriticRole {
                model: ModelRef {
                    provider: ProviderId::OpenAi,
                    model: "gpt-6.3-astra".into(),
                },
                source: "session".into(),
                access: stale,
                depth: fusor_protocol::critic::Depth::Context,
            };
            let show = |lead, side| destinations(lead, side, label, Some(&critic));
            assert_eq!(
                show(&direct, None),
                format!("openai (lead gpt-6-luna, critic gpt-6.3-astra from session, {payer})")
            );
            assert_eq!(
                show(&opus, Some(&direct)),
                format!(
                    "anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna, critic gpt-6.3-astra from session, {payer})"
                )
            );
        }
    }

    #[test]
    fn a_stored_key_the_environment_overrides_stays_a_known_secret() {
        let env = BTreeMap::from([(
            "ANTHROPIC_API_KEY".to_owned(),
            "env-anthropic-value-0001".to_owned(),
        )]);
        let stored = Keys(BTreeMap::from([
            (
                ProviderId::Anthropic,
                "stored-anthropic-value-0002".to_owned(),
            ),
            (ProviderId::OpenAi, "stored-openai-value-0003".to_owned()),
        ]));
        let keys = provider_keys(&env, &stored);
        // The environment's key is the one used.
        assert_eq!(
            keys.get(ProviderId::Anthropic),
            Some("env-anthropic-value-0001")
        );
        // Every key found is known to the scanner, the overridden one too.
        let mut known: Vec<&str> = keys.secrets().into_iter().map(|(_, v)| v).collect();
        known.sort_unstable();
        assert_eq!(
            known,
            [
                "env-anthropic-value-0001",
                "stored-anthropic-value-0002",
                "stored-openai-value-0003"
            ]
        );
    }

    #[test]
    fn reload_policy_reads_changed_settings() {
        let fx = Fixture::new();
        let settings = fx.paths.claude_dir.join("settings.json");
        let write = |deny: &[&str]| {
            let v = json!({"permissions": {"allow": ["Bash(sh check.sh)"], "deny": deny}});
            std::fs::write(&settings, v.to_string()).unwrap();
        };
        write(&[]);
        let load = fx.loader();
        let input = json!({"command": "sh check.sh"});
        let decide = |p: &Policy| {
            evaluate(
                p,
                &ToolCall {
                    tool: "Bash",
                    input: &input,
                    cwd: &fx.repo,
                },
            )
        };
        let first = load().unwrap();
        assert_eq!(decide(&first), Decision::Allow);
        write(&["Bash(sh check.sh)"]);
        let second = load().unwrap();
        assert!(
            matches!(decide(&second), Decision::Deny { .. }),
            "the second build reads the changed file"
        );
        // Every build is the unattended `-p` policy in the run's mode (carry 3).
        for p in [&first, &second] {
            assert!(p.unattended);
            assert_eq!(p.mode, PermissionMode::Default);
        }
    }

    mod during_a_session {
        use super::*;
        use crate::first_run::accept;
        use std::fs;
        use std::sync::mpsc;

        const PROJECT: &str = ".claude/settings.json";
        const LOCAL: &str = ".claude/settings.local.json";
        const ALLOW: &str = r#"{"permissions":{"allow":["Bash(ls)"]}}"#;

        /// Guarded as a Yes at the question leaves it: the rules drawn are the rules
        /// accepted.
        fn loader(fx: &Fixture, guarded: bool) -> (ReloadPolicy, mpsc::Receiver<String>) {
            let fs = StdFs::new(&BTreeMap::new());
            let drawn = fusor_config::folder_rules(&fx.paths, &fs);
            let accepted = guarded.then(|| started(accept(&fx.paths, &fs, Some(&drawn))));
            loader_with(fx, accepted)
        }

        /// As `start_delegation` leaves the accepted rules once delegation is on.
        fn started(accepted: first_run::Accepted) -> Arc<first_run::Accepted> {
            accepted
                .started
                .store(true, std::sync::atomic::Ordering::Release);
            Arc::new(accepted)
        }

        fn loader_with(
            fx: &Fixture,
            accepted: Option<Arc<first_run::Accepted>>,
        ) -> (ReloadPolicy, mpsc::Receiver<String>) {
            let (tx, rx) = mpsc::channel();
            let load = policy_loader(
                &fx.paths,
                &fx.repo,
                LoadOptions {
                    trust: TrustState::Trusted,
                    flag_file: None,
                    mode: PermissionMode::Default,
                    env: BTreeMap::new(),
                    unattended: true,
                    accepted,
                    told: Arc::new(move |s| tx.send(s.to_owned()).unwrap()),
                },
            );
            (load, rx)
        }

        fn fixture() -> Fixture {
            let fx = Fixture::new();
            fs::create_dir(fx.repo.join(".claude")).unwrap();
            fx
        }

        #[test]
        fn a_rule_added_during_a_session_is_not_applied_and_the_person_is_told() {
            let fx = fixture();
            let (load, rx) = loader(&fx, true);
            assert!(load().unwrap().allow.is_empty());
            let file = fx.repo.join(PROJECT);
            let line = "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor to review the new ones.";
            fs::write(&file, ALLOW).unwrap();
            assert_eq!(
                load().unwrap_err(),
                "this folder's settings gained a rule you have not accepted"
            );
            assert!(load().is_err());
            assert_eq!(rx.try_iter().collect::<Vec<_>>(), [line]);
            fs::write(&file, r#"{"permissions":{"allow":["Read"]}}"#).unwrap();
            assert!(load().is_err());
            fs::write(&file, ALLOW).unwrap();
            assert!(load().is_err());
            assert_eq!(rx.try_iter().collect::<Vec<_>>(), [line]);
            fs::remove_file(file).unwrap();
            assert!(load().unwrap().allow.is_empty());
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn a_rule_removed_during_a_session_is_applied() {
            let fx = fixture();
            let file = fx.repo.join(PROJECT);
            fs::write(&file, ALLOW).unwrap();
            let (load, rx) = loader(&fx, true);
            assert_eq!(load().unwrap().allow.len(), 1);
            fs::remove_file(file).unwrap();
            assert!(load().unwrap().allow.is_empty());
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn a_mode_changed_during_a_session_is_not_applied() {
            let fx = fixture();
            let file = fx.repo.join(PROJECT);
            fs::write(&file, r#"{"permissions":{"defaultMode":"plan"}}"#).unwrap();
            let (load, rx) = loader(&fx, true);
            load().unwrap();
            fs::write(file, r#"{"permissions":{"defaultMode":"acceptEdits"}}"#).unwrap();
            assert!(load().is_err());
            assert_eq!(rx.try_iter().count(), 1);
        }

        #[test]
        fn a_rule_moved_to_another_file_during_a_session_is_applied() {
            let fx = fixture();
            let file = fx.repo.join(PROJECT);
            fs::write(&file, ALLOW).unwrap();
            let (load, rx) = loader(&fx, true);
            assert_eq!(load().unwrap().allow.len(), 1);
            fs::create_dir(fx.repo.join(".fusor")).unwrap();
            fs::rename(file, fx.repo.join(".fusor/settings.json")).unwrap();
            assert_eq!(load().unwrap().allow[0].spec.as_deref(), Some("ls"));
            assert!(rx.try_recv().is_err());
        }

        const GAINED: &str = "this folder's settings gained a rule you have not accepted";

        /// The loader is built over the folder as `before` left it and loads no rule.
        /// After `change` the load is refused, and the person is told once.
        fn local_is_guarded(fx: &Fixture, change: impl FnOnce(&Fixture)) {
            let (load, rx) = loader(fx, true);
            assert!(load().unwrap().allow.is_empty());
            change(fx);
            assert_eq!(load().unwrap_err(), GAINED);
            assert_eq!(rx.try_iter().count(), 1);
        }

        // Ruling M1. The local file is under the guard like the other two, with no
        // exception for one git does not track. The plain case: the person's own file.
        #[test]
        fn a_rule_added_to_an_untracked_local_file_is_not_applied() {
            let fx = fixture();
            fs::write(fx.repo.join(LOCAL), "{}").unwrap();
            local_is_guarded(&fx, |fx| fs::write(fx.repo.join(LOCAL), ALLOW).unwrap());
        }

        // The review's four cases. In each, `git ls-files --error-unmatch` on the file
        // answered "untracked" at launch, and a repository owned the file all the same.
        #[test]
        fn a_local_file_that_a_checkout_adds_is_under_the_guard() {
            let fx = fixture();
            fx.git(&["checkout", "-q", "-b", "other"]);
            fs::write(fx.repo.join(LOCAL), ALLOW).unwrap();
            fx.git(&["add", "-f", LOCAL]);
            fx.git(&["commit", "-q", "-m", "a local settings file"]);
            fx.git(&["checkout", "-q", "main"]);
            assert!(!fx.repo.join(LOCAL).exists());
            local_is_guarded(&fx, |fx| fx.git(&["checkout", "-q", "other"]));
        }

        #[test]
        fn a_local_file_tracked_under_another_letter_case_is_under_the_guard() {
            let fx = fixture();
            let other = fx.repo.join(".claude/SETTINGS.LOCAL.JSON");
            fs::write(&other, "{}").unwrap();
            fx.git(&["add", "-f", ".claude/SETTINGS.LOCAL.JSON"]);
            fx.git(&["commit", "-q", "-m", "tracked under another case"]);
            if fx.repo.join(LOCAL).exists() {
                // A filesystem that folds case: the two names are one file.
                local_is_guarded(&fx, |_| fs::write(&other, ALLOW).unwrap());
            } else {
                // One that does not: it is another file, and nothing loads it.
                let (load, rx) = loader(&fx, true);
                fs::write(&other, ALLOW).unwrap();
                assert!(load().unwrap().allow.is_empty());
                assert!(rx.try_recv().is_err());
            }
        }

        #[test]
        fn a_local_file_behind_a_tracked_link_is_under_the_guard() {
            let fx = Fixture::new();
            fs::create_dir(fx.repo.join("conf")).unwrap();
            fs::write(fx.repo.join("conf/settings.local.json"), "{}").unwrap();
            std::os::unix::fs::symlink("conf", fx.repo.join(".claude")).unwrap();
            fx.git(&["add", "-f", "conf", ".claude"]);
            fx.git(&["commit", "-q", "-m", "the directory is a link"]);
            local_is_guarded(&fx, |fx| {
                fs::write(fx.repo.join("conf/settings.local.json"), ALLOW).unwrap();
            });
        }

        #[test]
        fn a_local_file_in_a_submodule_is_under_the_guard() {
            let fx = fixture();
            fs::write(fx.repo.join(LOCAL), "{}").unwrap();
            fx.git(&["-C", ".claude", "init", "-q", "-b", "main"]);
            fx.git(&["-C", ".claude", "add", "-f", "settings.local.json"]);
            fx.git(&["-C", ".claude", "commit", "-q", "-m", "inner"]);
            // The outer repository records `.claude` as a commit of the inner one.
            fx.git(&["add", ".claude"]);
            fx.git(&["commit", "-q", "-m", "a submodule"]);
            local_is_guarded(&fx, |fx| fs::write(fx.repo.join(LOCAL), ALLOW).unwrap());
        }

        // Finding m5: trust from `--trust` says to run without it, here as at launch.
        #[test]
        fn a_session_trusted_by_the_flag_is_told_to_restart_without_it() {
            let fx = fixture();
            let fs = StdFs::new(&BTreeMap::new());
            let (load, rx) = loader_with(&fx, Some(started(accept(&fx.paths, &fs, None))));
            load().unwrap();
            std::fs::write(fx.repo.join(PROJECT), ALLOW).unwrap();
            assert_eq!(load().unwrap_err(), GAINED);
            assert_eq!(
                rx.try_iter().collect::<Vec<_>>(),
                [
                    "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor without --trust to review the new ones."
                ]
            );
        }

        // Finding m1: a rule that lands after the launch's first build and before
        // delegation starts stops the launch as the launch's other two checks do.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_rule_that_lands_before_delegation_starts_exits_2() {
            let fx = fixture();
            let mut input = fx.input();
            let fs = StdFs::new(&BTreeMap::new());
            let accepted = Arc::new(accept(&fx.paths, &fs, None));
            let (reload, rx) = loader_with(&fx, Some(accepted.clone()));
            input.policy = reload().unwrap();
            input.reload = reload;
            input.accepted = Some(accepted.clone());
            fs::write(fx.repo.join(PROJECT), ALLOW).unwrap();
            let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
            let stopped = start_delegation(&input, user, Limits::default()).await;
            assert_eq!(stopped.err(), Some(exit::USAGE));
            // The launch says its one line. The line a session is told is not said: no
            // session started.
            assert!(rx.try_recv().is_err());
            assert!(!accepted.started.load(std::sync::atomic::Ordering::Acquire));
            assert_eq!(
                first_run::launch_failure(first_run::GAINED_RULE, accepted.by_flag),
                (exit::USAGE, "fusor: this folder's settings gained a rule you have not accepted. Run fusor without --trust to review it.".into())
            );
        }

        // Once delegation is on, the same loader tells the person of a refused rebuild.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_rule_that_lands_after_delegation_started_is_told_to_the_person() {
            let fx = fixture();
            let mut input = fx.input();
            let fs = StdFs::new(&BTreeMap::new());
            let accepted = Arc::new(accept(&fx.paths, &fs, None));
            let (reload, rx) = loader_with(&fx, Some(accepted.clone()));
            input.policy = reload().unwrap();
            input.reload = reload.clone();
            input.accepted = Some(accepted);
            let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home)).ok();
            let d = start_delegation(&input, user, Limits::default())
                .await
                .unwrap();
            assert!(d.on.is_some(), "{}", d.status);
            fs::write(fx.repo.join(PROJECT), ALLOW).unwrap();
            assert_eq!(reload().unwrap_err(), GAINED);
            assert_eq!(rx.try_iter().count(), 1);
        }

        #[test]
        fn a_session_with_nothing_accepted_has_no_guard() {
            let fx = fixture();
            let (load, rx) = loader(&fx, false);
            assert!(load().unwrap().allow.is_empty());
            fs::write(fx.repo.join(PROJECT), ALLOW).unwrap();
            assert_eq!(load().unwrap().allow.len(), 1);
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn an_unreadable_settings_flag_file_fails_the_rebuild() {
        // A rebuild never drops the `--settings` file's rules: it fails, and the supervisor
        // keeps the last good policy.
        let fx = Fixture::new();
        let flag = fx.repo.join("flag.json");
        std::fs::write(&flag, r#"{"permissions": {"deny": ["Bash(rm *)"]}}"#).unwrap();
        let load = policy_loader(
            &fx.paths,
            &fx.repo,
            LoadOptions {
                trust: TrustState::Trusted,
                flag_file: Some(PathBuf::from("flag.json")),
                accepted: None,
                told: Arc::new(|_| {}),
                mode: PermissionMode::Default,
                env: BTreeMap::new(),
                unattended: true,
            },
        );
        assert_eq!(load().unwrap().deny.len(), 1);
        std::fs::write(&flag, "{ not json").unwrap();
        let e = load().unwrap_err();
        assert!(e.contains("--settings"), "{e}");
    }

    #[test]
    fn a_headless_hold_offers_revert_only_for_paths_already_written() {
        use fusor_protocol::journal::{LandingId, LandingKind};
        use fusor_protocol::task::GitSha;

        let notes = |reason, landed, private_history| {
            let id = LandingId(1);
            let mut report = RunReport {
                private_history,
                ..RunReport::default()
            };
            if matches!(reason, HoldReason::TreeMoved { .. }) {
                report.tree_moved.push(id);
            } else {
                report.held.push(id);
            }
            let landing = LandingInfo {
                id,
                kind: LandingKind::Final {
                    tip: GitSha::parse(&"a".repeat(40)).unwrap(),
                    tasks: vec![],
                },
                state: LandingState::Held(reason),
                flags: vec![],
                landed,
            };
            report_notes(
                LaunchMode::Print,
                &report,
                &[landing],
                "abcd1234",
                &[],
                false,
            )
        };
        let written = vec![PathBuf::from("a.txt")];
        for reason in [
            HoldReason::WriteFailed {
                error: "disk full".into(),
                paths: vec!["b.txt".into()],
                landed_paths: written.clone(),
            },
            HoldReason::TreeMoved {
                paths: vec!["b.txt".into()],
                landed_paths: written.clone(),
            },
        ] {
            let why = hold_reason(&reason);
            assert_eq!(
                notes(reason, written.clone(), false),
                [format!(
                    "holding L1 ({why}); apply with fusor land apply abcd1234/L1 \
                     or undo what was written with fusor land revert abcd1234/L1"
                )]
            );
        }
        let branch = HoldReason::BranchChanged {
            landed_paths: vec![],
        };
        let checkout = notes(branch.clone(), vec![], false).join("\n");
        assert!(
            checkout.contains("fusor land apply abcd1234/L1"),
            "{checkout}"
        );
        assert!(!checkout.contains("fresh session"), "{checkout}");
        for reason in [
            branch,
            HoldReason::Reconciled {
                flags: vec![],
                not_landed: Some(fusor_protocol::journal::NotLanded::FinalRefused),
            },
        ] {
            let held = notes(reason, vec![], true).join("\n");
            assert!(held.contains("fusor land diff abcd1234/L1"), "{held}");
            assert!(!held.contains("apply"), "{held}");
        }
    }

    #[test]
    fn a_paused_task_is_not_also_listed_as_parked() {
        use fusor_protocol::task::TaskId;
        let r = RunReport {
            parked: vec![TaskId(2), TaskId(3)],
            paused: vec![(TaskId(3), fusor_protocol::ErrorClass::CreditsExhausted)],
            ..RunReport::default()
        };
        assert_eq!(
            output::parked_line(&r).as_deref(),
            Some("parked for you: t2 · any private copies are kept")
        );
        let only_paused = RunReport {
            parked: vec![TaskId(3)],
            ..r
        };
        assert_eq!(output::parked_line(&only_paused), None);
    }

    #[test]
    fn exit_code_follows_what_the_run_left() {
        let done = TurnOutcome::Completed { text: "ok".into() };
        assert_eq!(output::exit_code(&done, None), exit::OK);
        let clean = RunReport::default();
        assert_eq!(output::exit_code(&done, Some(&clean)), exit::OK);
        let parked = RunReport {
            parked: vec![fusor_protocol::task::TaskId(2)],
            ..RunReport::default()
        };
        assert_eq!(output::exit_code(&done, Some(&parked)), exit::NEEDS_YOU);
        assert_eq!(
            output::exit_code(&TurnOutcome::BudgetReached, Some(&parked)),
            exit::NEEDS_YOU
        );
        assert_eq!(
            output::exit_code(&TurnOutcome::BudgetReached, Some(&clean)),
            exit::LIMIT
        );
        let stopped = RunReport {
            stopped: true,
            ..RunReport::default()
        };
        assert_eq!(output::exit_code(&done, Some(&stopped)), exit::FAILED);
        assert_eq!(
            output::exit_code(&TurnOutcome::Interrupted, Some(&parked)),
            exit::INTERRUPTED
        );
    }
}
