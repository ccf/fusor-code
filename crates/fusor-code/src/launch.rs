//! The launch `fusor -p` and the interactive session share: the trust, the settings, the
//! sandbox refusal, the models and their prices, the scanner, `.fusorignore`, the store, the
//! signals and delegation, checked and built once, in that order. `-p` runs unattended and
//! holds delegated edits by default. The interactive session lands as the person decides and
//! answers approvals through the receiver it keeps.

mod notices;
mod origins;
mod skills;
pub(crate) use skills::{discover_roles, discover_skills};

use std::borrow::Cow;
use std::io::{IsTerminal, Read};
use std::sync::{Arc, Mutex};

use fusor_agent::{
    Answered, ApprovalRequest, Approver, ChannelApprover, CreatedSession, DenyAll, LeadConfig,
    ScanningProvider, SessionDeps, SharedSkills, SpendMeter, check_input, compact_at,
    lead_system_prompt_with_attribution,
};
use fusor_config::{
    LaunchBanner, MergedSettings, OnDemand, Scope, TrustState, folder_settings_not_plain,
    load_launch_instructions,
};
use fusor_git::UserRepo;
use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::{PermissionMode, PolicyOverlay};
use fusor_protocol::journal::{JournalEntry, LandMode};
use fusor_protocol::task::TaskId;
use fusor_protocol::{AgentRole, Effort, LogEvent, ModelRef, ProviderId, SessionMeta, Timestamp};
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::openai::OpenAiProvider;
use fusor_provider::openrouter::OpenRouterProvider;
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::{RetryPolicy, SystemClock};
use fusor_provider::{MissingProvider, Provider, Providers, SystemBlock};
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_store::{JournalRecord, SessionId, SessionStore};
use fusor_supervisor::profile::{self, LevelName};
use fusor_supervisor::reconcile::{self, ReconcileReport};
use fusor_supervisor::{SidekickConfig, Supervisor, mode_is_stricter};
use fusor_tools::{IgnoreMatcher, ProcessGroups};
use secrecy::SecretString;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::access::{self, Selection};
use crate::chatgpt::source::PlanSource;
use crate::headless::{
    DEFAULT_BASE_URL, DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENROUTER_BASE_URL, Delegation,
    DelegationIn, Land, LoadOptions, ModelChoices, ModelSource, OwnChoice, ProviderKeys, RunArgs,
    Skipped, built, cache_intent, cancel_on_signals, destinations, key_var, model_sources,
    policy_loader, provider_keys, run_limits, run_profile, start_delegation, stored_keys,
    with_flag,
};
use crate::prechat::Asker;
use crate::{Launch as Process, critic, exit, first_run, login, stats};

/// Who the session runs for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchMode {
    /// `fusor -p`: one prompt, unattended, landing as `--land` says.
    Print,
    /// The interactive session: attended, with no `--land`.
    Interactive,
}

pub(crate) fn safe_line(text: &str, scanner: &Scanner) -> String {
    fusor_tui::shown_safely(&scanner.redact(text).text)
}

pub(crate) fn model_label(
    model: Option<&ModelRef>,
    origin: &ModelSource,
    paths: &fusor_config::ConfigPaths,
) -> (String, String) {
    use crate::launch_plan::shown_path;
    let name = model.map_or_else(|| "None".into(), fusor_tui::model_name);
    let source = match origin {
        ModelSource::Default => "built-in default".into(),
        ModelSource::Unavailable => "delegation unavailable".into(),
        ModelSource::Flag(flag) => (*flag).to_owned(),
        ModelSource::Session => "session".into(),
        ModelSource::File(Scope::Managed, _) => "managed policy".into(),
        ModelSource::File(Scope::Flag, path) => format!(
            "--settings {}",
            shown_path(path.strip_prefix(&paths.cwd).unwrap_or(path), &paths.home)
        ),
        ModelSource::File(_, path) => origin
            .folder()
            .map_or_else(|| shown_path(path, &paths.home), str::to_owned),
    };
    (name, source)
}

fn skipped_line(
    role: AgentRole,
    reason: &str,
    replacement: Option<&crate::headless::Models>,
    paths: &fusor_config::ConfigPaths,
    scanner: &Scanner,
) -> String {
    let Some(models) = replacement else {
        return safe_line(reason, scanner);
    };
    let (model, source) = match role {
        AgentRole::Lead => (Some(&models.lead.model), &models.lead_source),
        AgentRole::Sidekick => (models.sidekick.as_ref(), &models.sidekick_source),
    };
    let (name, file) = model_label(model, source, paths);
    safe_line(&format!("{reason} Using {name} from {file}."), scanner)
}

/// The detailed disclosure on stderr in print mode.
/// Size both columns to the longest of the three choices.
/// A missing choice means resolution failed. An explicit off still has a source.
fn role_lines(
    models: &crate::headless::Models,
    critic: Option<&critic::Choice>,
    paths: &fusor_config::ConfigPaths,
    selection: &Selection,
    scanner: &Scanner,
) -> String {
    let row = |role, model: Option<&ModelRef>, origin: &ModelSource| {
        let (name, source) = model_label(model, origin, paths);
        let access = model.map(|model| {
            let destination = fusor_tui::sent_to(&fusor_provider::Destination::of(model));
            let account = if selection.uses_plan(model.provider) {
                "ChatGPT plan"
            } else {
                "API key"
            };
            safe_line(&format!("{destination} {account}"), scanner)
        });
        (
            role,
            safe_line(&name, scanner),
            safe_line(&source, scanner),
            access,
        )
    };
    let lead = row("Lead", Some(&models.lead.model), &models.lead_source);
    let side = row(
        "Sidekick",
        models.sidekick.as_ref(),
        &models.sidekick_source,
    );
    let review = match critic {
        Some(choice) => row("Critic", choice.model(), &choice.source),
        None => ("Critic", "Refused".into(), String::new(), None),
    };
    let rows = [lead, side, review];
    let width = rows
        .iter()
        .map(|r| r.1.chars().count())
        .max()
        .unwrap_or_default();
    let files = rows
        .iter()
        .map(|r| r.2.chars().count())
        .max()
        .unwrap_or_default();
    let mut lines = Vec::new();
    for (role, name, file, access) in rows {
        let mut line = format!("{role:<8}  {name:<width$}  {file:<files$}");
        if let Some(access) = access {
            line.push_str("  ");
            line.push_str(&access);
        }
        lines.push(line.trim_end().to_owned());
    }
    if let Some(critic) = critic {
        let routes = destinations(
            &models.lead.model,
            models.sidekick.as_ref(),
            selection.label(),
            critic.role(paths, scanner).active(),
        );
        lines.push(safe_line(&format!("sending code to {routes}"), scanner));
    }
    lines.join("\n")
}

fn show_roles(lines: &str, print: bool) {
    let prefix = if print { "fusor: " } else { "" };
    for line in lines.lines() {
        eprintln!("{prefix}{line}");
    }
}

fn print_needs_list(
    selection: &Selection,
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    critic: Option<&ModelRef>,
) -> bool {
    std::iter::once(lead)
        .chain(sidekick)
        .chain(critic)
        .any(|m| selection.uses_plan(m.provider))
}

const NO_HISTORY: &str =
    "This folder has no Git history. Fusor will keep its own outside the folder for edits.";
const NO_GIT: &str = "Git is unavailable. Your sidekick can scout and the lead can make edits.";
const PRIVATE_EDITS: &str = "Your sidekick scouts in this folder. Edits use a private copy.";

/// Read-only checks shared by launch and config. Keep diagnostics independent of
/// paths and Git's stderr, which the folder controls.
pub(crate) fn private_repo(paths: &fusor_config::ConfigPaths) -> Result<UserRepo, &'static str> {
    use fusor_git::GitError;
    let repo = UserRepo::discover_for_edits(&paths.project_root).map_err(|error| match error {
        GitError::Refused(reason) if reason.starts_with("delegation does not support core.autocrlf=true") =>
            "Git is unavailable. Your sidekick can scout and the lead can make edits. Private copies do not support core.autocrlf=true.",
        _ => NO_GIT,
    })?;
    paths.preview_tasks_dir(repo.root()).map_err(|_| {
        "FUSOR_TASKS_DIR overlaps the project or settings. Your sidekick can scout and the lead can make edits."
    })?;
    if paths.tasks_dir.exists() && !paths.tasks_dir.is_dir() {
        return Err(
            "FUSOR_TASKS_DIR is not a directory. Your sidekick can scout and the lead can make edits.",
        );
    }
    let repos = paths.fusor_dir.join(if repo.is_private() {
        "folders"
    } else {
        "repos"
    });
    if (repo.is_private() && paths.snapshot_dirs().is_err()) || (repos.exists() && !repos.is_dir())
    {
        return Err(
            "Private copy storage is unavailable. Your sidekick can scout and the lead can make edits.",
        );
    }
    Ok(repo)
}

/// The mode named by settings and the folder file refused for loosening it, if any.
pub(crate) fn settings_mode(settings: &MergedSettings) -> (Option<String>, Option<&'static str>) {
    use PermissionMode::{DontAsk, Plan};
    let merged = settings.permissions().default_mode;
    if let Some(file) = settings.folder_mode_file()
        && let Some(own) = settings.own_default_mode()
        && let Some(folder) = merged.as_deref().and_then(PermissionMode::parse)
        && match PermissionMode::parse(own) {
            // Neither of plan and dontAsk is the stricter, so the person's own stands.
            Some(person) => {
                mode_is_stricter(person, folder)
                    || matches!((person, folder), (Plan, DontAsk) | (DontAsk, Plan))
            }
            // A mistyped mode reads as `default`, and the folder cannot loosen that either.
            None => mode_is_stricter(PermissionMode::Default, folder),
        }
    {
        return (Some(own.to_owned()), Some(file));
    }
    (merged, None)
}

/// The folder file and its mode, when the person's own settings name no mode and the folder's
/// is looser than `default`: the one case where a folder loosens a session, so it is said.
pub(crate) fn folder_loosened_mode(
    settings: &MergedSettings,
) -> Option<(&'static str, PermissionMode)> {
    let file = settings.folder_mode_file()?;
    if settings.own_default_mode().is_some() {
        return None;
    }
    let mode = PermissionMode::parse(settings.permissions().default_mode.as_deref()?)?;
    mode_is_stricter(PermissionMode::Default, mode).then_some((file, mode))
}

/// The folder file to name when `in_force` is the launch's mode and that mode came from the
/// folder (`loosened`, from `folder_loosened_mode`), at a first launch and on a resume alike.
/// A flag or the built-in default is never the folder's.
fn folder_mode_in_force(
    origin: ModeOrigin,
    in_force: PermissionMode,
    loosened: Option<(&'static str, PermissionMode)>,
) -> Option<&'static str> {
    let (file, mode) = loosened?;
    (matches!(origin, ModeOrigin::Setting) && mode == in_force).then_some(file)
}

/// Says it, and gives the line for the chat's first notes: the chat's first screen clears
/// what was printed before it.
fn say_folder_mode(
    file: Option<&str>,
    mode: PermissionMode,
    output: &mut notices::Notices,
) -> Option<String> {
    let line = format!(
        "permission mode {} comes from {} in this folder.",
        mode.name(),
        file?
    );
    output.echo(&line);
    Some(line)
}

/// Name only settings that affect this launch. A lead flag or a higher
/// effortLevel can shadow pairEffort for the lead while the sidekick still uses it.
pub(crate) fn folder_cost_settings(
    settings: &MergedSettings,
    effort_flag: bool,
    level_flag: bool,
    sidekick: bool,
) -> Vec<(&'static str, String, &'static str)> {
    let mut rows = Vec::new();
    let lead = settings.lead_effort().filter(|_| !effort_flag);
    let other = settings.sidekick_effort().filter(|_| sidekick);
    for request in lead.into_iter().chain(other) {
        if let Some(file) = request.scope.folder_file()
            && let Some(value) = settings
                .value
                .pointer(request.pointer)
                .and_then(serde_json::Value::as_str)
        {
            let name = request.pointer.trim_start_matches('/');
            let row = (name, value.to_owned(), file);
            if !rows.contains(&row) {
                rows.push(row);
            }
        }
    }
    let level = settings
        .profile_level()
        .filter(|l| !level_flag && l.parse::<fusor_supervisor::profile::LevelName>().is_ok());
    let enabled = settings
        .value
        .get("autoCompactEnabled")
        .and_then(serde_json::Value::as_bool);
    let window = settings
        .auto_compact_window()
        .filter(|_| settings.auto_compact_enabled());
    for (name, value) in [
        ("profile.level", level),
        ("autoCompactEnabled", enabled.map(|b| b.to_string())),
        ("autoCompactWindow", window.map(|w| w.to_string())),
    ] {
        let pointer = format!("/{}", name.replace('.', "/"));
        if let (Some(value), Some(file)) = (value, settings.folder_file(&pointer)) {
            rows.push((name, value, file));
        }
    }
    rows
}

fn folder_cost_lines(
    settings: &MergedSettings,
    effort_flag: bool,
    level_flag: bool,
    sidekick: bool,
) -> Vec<String> {
    folder_cost_settings(settings, effort_flag, level_flag, sidekick)
        .into_iter()
        .map(|(name, value, file)| format!("{name} {value} comes from {file} in this folder."))
        .collect()
}

/// The person's own mode when it is no mode's name and a folder set a mode. With no folder
/// mode nothing new is said: the launch's own warning covers the person's files alone.
fn unknown_own_mode(settings: &MergedSettings) -> Option<&str> {
    settings.folder_mode_file()?;
    settings
        .own_default_mode()
        .filter(|own| PermissionMode::parse(own).is_none())
}

/// Explain a refused mode before any later error can hide it.
fn say_folder_refusals(
    settings: &MergedSettings,
    flagged: bool,
    output: &mut notices::Notices,
) -> (Option<String>, bool) {
    let (setting, refused_mode) = settings_mode(settings);
    if let Some(file) = refused_mode {
        output.warn(format!(
            "permissions.defaultMode in {file} is not used: a folder's settings cannot \
             loosen your permission mode."
        ));
    }
    let unknown = unknown_own_mode(settings).filter(|_| !flagged);
    if let Some(own) = unknown {
        output.warn(format!("ignoring unknown permissions.defaultMode {own:?}"));
    }
    (setting, unknown.is_some())
}

/// Only an actual setting constrains a saved acceptEdits mode. The built-in
/// default applies when there is no mode to restore.
#[derive(Clone, Copy)]
pub(crate) enum ModeOrigin {
    Flag,
    Setting,
    BuiltIn,
}

impl ModeOrigin {
    /// Resolve and persist overrides under the lead lock, before any task restarts.
    pub(crate) fn on_resume(
        self,
        launch: PermissionMode,
        floor: Option<PermissionMode>,
        journal: Option<&[JournalRecord]>,
        store: &SessionStore,
        lead: &CreatedSession,
    ) -> Result<(PermissionMode, &'static str), u8> {
        let (mode, why, record) = match (self, recorded_mode(journal)) {
            (Self::Flag, _) => (launch, "selected by --permission-mode", true),
            (Self::Setting, Ok(saved)) if mode_is_stricter(launch, saved) => {
                (launch, "permissions.defaultMode is stricter", true)
            }
            (_, Ok(saved)) => (saved, "restored the last recorded permission mode", false),
            (_, Err(why)) => (launch, why, false),
        };
        // Without private recovery there may be no end boundary yet. Keep
        // the first record on reopen from extending the old step clock.
        let save = |mode| {
            if journal.is_some_and(reconcile::has_running_scout) {
                store
                    .journal_append(lead.lock(), &JournalEntry::ReconcileStarted)
                    .map_err(|e| {
                        eprintln!("fusor: cannot record the end of the earlier run: {e}");
                        exit::FAILED
                    })?;
            }
            record_mode(store, lead, mode)
        };
        // Persist only the final choice, even when both the setting and
        // the current chat are stricter than the recorded mode.
        if let Some(current) = floor
            && mode_is_stricter(current, mode)
        {
            save(current)?;
            return Ok((current, "kept the current mode because it is stricter"));
        }
        if record {
            save(mode)?;
        }
        Ok((mode, why))
    }
}

/// Inspect only the last mode. Falling back to an earlier one could silently
/// grant permissions.
fn recorded_mode(journal: Option<&[JournalRecord]>) -> Result<PermissionMode, &'static str> {
    let journal = journal.ok_or("using launch mode because the journal could not be read")?;
    let last = journal
        .iter()
        .rev()
        .find_map(|r| match &r.entry {
            JournalEntry::ModeChanged { mode } => Some(mode),
            _ => None,
        })
        .ok_or("using launch mode because no mode was recorded")?;
    let saved =
        PermissionMode::parse(last).ok_or("using launch mode because the saved mode is unknown")?;
    if saved == PermissionMode::BypassPermissions {
        return Err("using launch mode because bypassPermissions is never restored");
    }
    Ok(saved)
}

fn record_mode(
    store: &SessionStore,
    lead: &CreatedSession,
    mode: PermissionMode,
) -> Result<(), u8> {
    let entry = JournalEntry::ModeChanged {
        mode: mode.name().to_owned(),
    };
    store.journal_append(lead.lock(), &entry).map_err(|e| {
        eprintln!("fusor: cannot record the permission mode in the journal: {e}");
        exit::FAILED
    })?;
    Ok(())
}

/// The approval requests the interactive session answers, each with its answer's sender.
pub(crate) type Requests = mpsc::Receiver<(ApprovalRequest, oneshot::Sender<Answered>)>;

pub(crate) type KeyProvider = Arc<dyn Fn() -> Result<Arc<dyn Provider>, String> + Send + Sync>;

/// The scanned provider and its source belong to the same launch.
pub(crate) struct OpenedPlan {
    pub provider: Arc<dyn Provider>,
    pub source: PlanSource,
}

/// Everything decided before the lead session starts.
pub(crate) struct Launch {
    pub deps: SessionDeps,
    pub cfg: LeadConfig,
    pub providers: fusor_tui::LeadProviders,
    /// The ChatGPT token source shared with the checked plan provider.
    pub plan: Option<PlanSource>,
    /// Builds the OpenAI provider on the API key. Present only on a launch with plan
    /// access and an OpenAI key. Called only if the person chooses the key at the
    /// plan-limit prompt.
    pub openai_key: Option<KeyProvider>,
    /// The `-p` prompt; `None` in the interactive session.
    pub prompt: Option<String>,
    pub prices: PriceTable,
    pub store: Arc<SessionStore>,
    /// The lead's cancel token, which only the signal handler cancels (Ruling 64).
    pub cancel: CancellationToken,
    /// The supervisor, when the run delegates.
    pub sup: Option<Arc<Supervisor>>,
    /// `on`, `off: --no-delegate` or `off: <reason>`.
    pub delegation: String,
    pub approve_exec_config: bool,
    /// The session ceiling's meter: the lead's spend and, through every sidekick's meter
    /// chain, the sidekicks' (Ruling 17).
    pub meter: Arc<SpendMeter>,
    /// The interactive session's approval requests, the lead's and the supervisor's; `None`
    /// in `-p`, where nobody answers.
    pub requests: Option<Requests>,
    /// Whether the chat may check for releases and show a notice.
    pub update_check: bool,
    /// The user's preference for the first interactive chat.
    pub launch_banner: LaunchBanner,
    /// The pairing profile and level, `<name>@<version>/<level>`.
    pub profile: String,
    /// The same for a lead that works alone, which can change in chat.
    pub solo: fusor_tui::SoloOf,
    /// Whether the session resumed on the person's None for the sidekick, for `/model save`.
    pub none_chosen: bool,
    /// Whether the session's log has its own choice of sidekick, or None.
    pub own_sidekick: bool,
    /// Tasks an earlier run left unfinished, when this launch has no supervisor for them.
    pub unfinished: Vec<TaskId>,
    /// Why the chat cannot keep None for a resume: it names the tasks a supervisor could still
    /// finish.
    pub recoverable: Option<String>,
    /// The line that names them.
    pub unfinished_note: Option<String>,
    /// Keep the full disclosure for resolution and print-output assertions.
    #[cfg(test)]
    pub role_lines: String,
    pub critic: fusor_tui::CriticChoice,
    /// Checks and builds what `/model critic` and `/model save` choose.
    pub roles: Arc<dyn fusor_tui::ModelRoles>,
    /// The roles managed policy sets, which chat leaves alone.
    pub fixed: fusor_tui::FixedRoles,
    /// What a sidekick chosen in chat runs with.
    pub pair: fusor_tui::PairOf,
    /// Personal and higher-priority alias overrides for typed /model choices.
    pub model_aliases: std::collections::BTreeMap<String, String>,
    /// The cache intent for a model selected with `/model`.
    pub cache_intent: fusor_tui::TierChoice,
    /// The compaction threshold for a model selected with `/model`.
    pub compact_at: fusor_tui::CompactAt,
    /// Whether automatic compaction is on, for a `/model` change to a model with no known
    /// window to say that compaction is off.
    pub auto_compact: bool,
    /// Explains a named cache tier the selected model cannot use.
    pub cache_note: Option<String>,
    /// Whether `deps.session` is an earlier session reopened, to continue it.
    pub resumed: bool,
    /// What reconcile did before a resumed session was reopened, when it ran.
    pub reconciled: Option<ReconcileReport>,
    pub first_run: fusor_tui::FirstRun,
}

#[cfg(test)]
impl Launch {
    /// The sidekick in use, when the run delegates.
    pub(crate) fn sidekick(&self) -> Option<ModelRef> {
        Some(self.sup.as_ref()?.sidekick_model())
    }
}

/// Checks the arguments, the trust, the config, the prices and the key, in that order, then
/// starts delegation (or falls back from it) and creates the lead session, for the process's
/// working directory and environment. No request is sent and no session is created before all
/// the checks pass.
pub(crate) async fn prepare(
    args: &RunArgs,
    kind: LaunchMode,
    asker: Option<Asker<'_>>,
) -> Result<Launch, u8> {
    if kind == LaunchMode::Print
        && let Some(Some(name)) = &args.resume
    {
        let id = name.parse().map_err(|_| {
            eprintln!("fusor: {name:?} is not a session id");
            exit::USAGE
        })?;
        return prepare_resuming(Process::here()?, args, kind, Some(id), asker).await;
    }
    prepare_in(Process::here()?, args, kind, asker).await
}

/// [`prepare`] for the interactive session that continues the lead session `id`, which must
/// have been started in this folder. Once reconcile has settled it, its supervisor can
/// pick up the tasks and landings recorded in its journal.
pub(crate) async fn prepare_resumed(
    args: &RunArgs,
    id: SessionId,
    asker: Option<Asker<'_>>,
) -> Result<Launch, u8> {
    prepare_resuming(
        Process::here()?,
        args,
        LaunchMode::Interactive,
        Some(id),
        asker,
    )
    .await
}

/// [`prepare`] for the working directory and environment `launch` holds.
async fn prepare_in(
    launch: Process,
    args: &RunArgs,
    kind: LaunchMode,
    asker: Option<Asker<'_>>,
) -> Result<Launch, u8> {
    prepare_resuming(launch, args, kind, None, asker).await
}

/// The picker runs before the session is chosen. Give it the same scanner as
/// the chat, including every provider key found (Rulings S9 and P8).
pub(crate) fn keys_and_scanner(launch: &Process) -> (ProviderKeys, Arc<Scanner>) {
    let keys = provider_keys(&launch.env, &stored_keys(&launch.paths.fusor_dir));
    let scanner = Scanner::new(KnownSecrets::from_env(&launch.env, &keys.secrets()));
    (keys, Arc::new(scanner))
}

/// Keep the scanner shared with the account check and any opened client.
/// The credentials file can change while a question is up.
pub(crate) fn reload_keys(
    launch: &Process,
    access: &mut (ProviderKeys, Arc<Scanner>),
    saved: Option<ProviderId>,
) -> Result<(), u8> {
    let stored = crate::credentials::load(&launch.paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    if let Some(id) = saved
        && !stored.0.contains_key(&id)
    {
        eprintln!("fusor: the saved key is missing. Run fusor again.");
        return Err(exit::FAILED);
    }
    access.0 = provider_keys(&launch.env, &stored);
    for (name, value) in access.0.secrets() {
        access.1.learn(name, value);
    }
    Ok(())
}

/// A named tier can be valid for the provider but unavailable on this model.
fn cache_note(settings: &MergedSettings, m: &ModelRef) -> Option<String> {
    let provider = m.provider.as_str();
    let pin = settings.pinned_cache_tier(provider)?;
    let tier = fusor_provider::cache::family(m.provider, &m.model)
        .resolve(settings.cache_intent(provider)?);
    (tier != pin).then(|| format!(
        "{m} uses the {} cache tier because it does not offer the {} tier set by providers.{provider}.cacheTtl.",
        tier.as_str(), pin.as_str()
    ))
}

/// The mode `--permission-mode` names. One that is no mode's name is a usage error whatever
/// the folder holds, so the chat checks it before it asks about the folder.
pub(crate) fn flag_mode(args: &RunArgs) -> Result<Option<PermissionMode>, u8> {
    let Some(s) = &args.permission_mode else {
        return Ok(None);
    };
    PermissionMode::parse(s).map(Some).ok_or_else(|| {
        eprintln!(
            "fusor: unknown permission mode {s:?}: use default, acceptEdits, plan, dontAsk or \
             bypassPermissions"
        );
        exit::USAGE
    })
}

/// What a sidekick runs with beside a lead, at launch and for a change in chat. An effort the
/// person set wins over the pair's profile, and `picked` is one chosen before this chat.
fn pair_profiles(
    settings: &MergedSettings,
    level: LevelName,
    picked: Option<Effort>,
) -> fusor_tui::PairOf {
    let settings = settings.clone();
    Arc::new(move |lead, sidekick| {
        let profile = profile::for_pairing(lead, sidekick);
        fusor_tui::PairProfile {
            label: profile.label(level),
            sidekick_effort: with_flag(settings.sidekick_effort(), picked)
                .unwrap_or(profile.level(level).sidekick_effort),
            cache_intent: cache_intent(&settings, sidekick, false),
        }
    })
}

/// Whether a resume that follows the files keeps to this sidekick, or None: it has to be what the
/// first file that sets the role names, even if that one cannot run now. A `--settings` file is for
/// one run.
fn in_a_file(
    settings: &MergedSettings,
    env: &std::collections::BTreeMap<String, String>,
    available: &std::collections::BTreeSet<ProviderId>,
    sidekick: &Option<ModelRef>,
) -> bool {
    let choices = ModelChoices {
        session_sidekick: None,
        resuming: false,
        flags: (None, None),
        settings,
        env,
        available,
    };
    let names = |s: fusor_config::Setting<'_, &str>| {
        let source = ModelSource::File(s.scope, s.file.into());
        match sidekick {
            None => s.value == "none",
            Some(pick) => choices
                .named(s.value, &source)
                .is_ok_and(|named| named.model == *pick),
        }
    };
    let files = settings.model_choices(AgentRole::Sidekick);
    let mut files = files.filter(|s| s.scope != Scope::Flag);
    files.next().is_some_and(names)
}

/// The managed policy that sets an effort, as [`critic::chat::fixed`] names one for a model.
fn fixed_effort(effort: Option<fusor_config::Setting<'_, Effort>>) -> Option<String> {
    let managed = effort.is_some_and(|e| e.scope == Scope::Managed);
    managed.then(|| "managed policy".to_owned())
}

/// Validate the final answers before building any provider or restarting a task.
fn checked_providers(
    selection: &Selection,
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    critic: Option<&ModelRef>,
) -> Result<Vec<ProviderId>, String> {
    selection.check_role("lead", lead)?;
    let mut used = vec![lead.provider];
    for (role, model) in [("sidekick", sidekick), ("critic", critic)] {
        let Some(model) = model else { continue };
        // Sharing a client never grants access to a different model.
        selection.check_role(role, model)?;
        if !used.contains(&model.provider) {
            used.push(model.provider);
        }
    }
    Ok(used)
}

/// [`prepare_in`], continuing the session `resume` when it is given.
async fn prepare_resuming(
    launch: Process,
    args: &RunArgs,
    kind: LaunchMode,
    resume: Option<SessionId>,
    asker: Option<Asker<'_>>,
) -> Result<Launch, u8> {
    let backend = access::installed();
    prepare_access(
        launch,
        args,
        kind,
        resume,
        asker,
        |p, settings, keys, scanner| {
            access::with_backend(
                &p.paths,
                keys,
                scanner,
                args.openai_auth,
                settings.openai_settings(),
                backend.as_deref(),
            )
        },
        backend.as_deref(),
    )
    .await
}

#[cfg(test)]
async fn prepare_with(
    launch: Process,
    args: &RunArgs,
    kind: LaunchMode,
    resume: Option<SessionId>,
    asker: Option<Asker<'_>>,
    select: impl FnOnce(&Process, &MergedSettings, &ProviderKeys, &Scanner) -> Result<Selection, String>,
) -> Result<Launch, u8> {
    prepare_access(launch, args, kind, resume, asker, select, None).await
}

/// State held across the interactive launch. The terminal and the local
/// issuer tests use the same selection, planning and session handoff.
pub(crate) trait LaunchPrompts: crate::launch_plan::Prompts {
    fn folder(&self) -> Option<first_run::Folder>;
    fn first_chat(&self) -> bool;
    fn bare(&self) -> bool;
    fn stderr_terminal(&self) -> bool;
    fn hand_over(&self);
    async fn login(
        &mut self,
        args: login::LoginArgs,
        ctx: &login::LoginContext<'_>,
    ) -> Result<(String, SessionStore), u8>;
}

impl LaunchPrompts for Asker<'_> {
    fn folder(&self) -> Option<first_run::Folder> {
        self.pre.folder.clone()
    }
    fn first_chat(&self) -> bool {
        self.pre.first_chat
    }
    fn bare(&self) -> bool {
        self.pre.bare
    }
    fn stderr_terminal(&self) -> bool {
        std::io::stderr().is_terminal()
    }
    fn hand_over(&self) {
        self.pre.hand_over();
    }
    async fn login(
        &mut self,
        args: login::LoginArgs,
        ctx: &login::LoginContext<'_>,
    ) -> Result<(String, SessionStore), u8> {
        let result = login::at_start(
            args,
            ctx,
            self.input,
            #[cfg(test)]
            None,
        )
        .await;
        // A returning account can skip confirmation and go straight to
        // chat. Discard anything typed while the browser was open.
        self.pre.clear_input();
        result
    }
}

/// Look at the stored grant even when a personal setting selects a key
/// or blocks the plan. Refresh and model checks come after this decision.
fn lacks_access(keys: &ProviderKeys, selection: &Selection) -> bool {
    if !keys.available().is_empty() {
        return false;
    }
    let grant = &selection.snapshot;
    !(grant.state == access::SignIn::SignedIn
        && grant.sub.is_some()
        && grant.plan_usage
        && grant.usable_client)
}

struct Preparation<'a> {
    backend: Option<&'a dyn access::Backend>,
    opened: Option<OpenedPlan>,
}

/// Keep ownership outside every fallible step, including the final role
/// checks and the creation or reopening of the session.
pub(crate) async fn prepare_access(
    launch: Process,
    args: &RunArgs,
    kind: LaunchMode,
    resume: Option<SessionId>,
    asker: Option<impl LaunchPrompts>,
    select: impl FnOnce(&Process, &MergedSettings, &ProviderKeys, &Scanner) -> Result<Selection, String>,
    backend: Option<&dyn access::Backend>,
) -> Result<Launch, u8> {
    let mut access = Preparation {
        backend,
        opened: None,
    };
    let run = assemble(launch, args, kind, resume, asker, select, &mut access).await;
    if run.is_err()
        && let Some(opened) = access.opened
    {
        crate::headless::finish_plan(Some(opened.source)).await;
    }
    run
}

async fn assemble(
    launch: Process,
    args: &RunArgs,
    kind: LaunchMode,
    resume: Option<SessionId>,
    asker: Option<impl LaunchPrompts>,
    select: impl FnOnce(&Process, &MergedSettings, &ProviderKeys, &Scanner) -> Result<Selection, String>,
    preparing: &mut Preparation<'_>,
) -> Result<Launch, u8> {
    let print = kind == LaunchMode::Print;
    // `-p` takes its prompt from the command line or stdin; the interactive session from the
    // person, once it runs.
    let prompt = match (kind, &args.print) {
        (LaunchMode::Print, Some(p)) => Some(p.clone()),
        (LaunchMode::Print, None) => return Err(exit::USAGE),
        (LaunchMode::Interactive, _) => None,
    };
    let land = match (kind, args.land) {
        (LaunchMode::Interactive, _) => LandMode::Attended,
        // Only the supervisor uses this mode. Neither flag starts one.
        (LaunchMode::Print, land) if args.no_trust || args.no_delegate => {
            if land.is_some() {
                let flag = if args.no_trust {
                    "--no-trust"
                } else {
                    "--no-delegate"
                };
                eprintln!("fusor: --land has no effect with {flag}");
            }
            LandMode::Hold
        }
        (LaunchMode::Print, Some(Land::InPlace)) => LandMode::InPlace,
        (LaunchMode::Print, Some(Land::Hold) | None) => LandMode::Hold,
    };
    let flag_mode = flag_mode(args)?;

    let paths = &launch.paths;
    let root = &paths.project_root;
    let folder = match asker.as_ref() {
        Some(a) => a.folder().ok_or(exit::UNTRUSTED)?,
        None => first_run::unattended(&launch, args)?,
    };
    let state = folder.state_for(root);
    let loaded = matches!(folder, first_run::Folder::With(_));
    if loaded && state != TrustState::Trusted {
        return Err(first_run::refused(root));
    }

    let accepted = match &folder {
        first_run::Folder::With(t) => t.accepted.clone(),
        first_run::Folder::Without => None,
    };
    let by_trust_flag = accepted.as_ref().is_some_and(|a| a.by_flag);
    let fail = |reason: String| {
        let (code, line) = first_run::launch_failure(&reason, by_trust_flag);
        eprintln!("{line}");
        code
    };
    let (snapshot, busy) = crate::carry::snapshot_fs(&launch).map_err(fail)?;
    let can_save = busy.is_none();
    let (settings, mut report, mode_moved) = first_run::load_noting(
        paths,
        &snapshot,
        state,
        args.settings.as_deref(),
        accepted.as_deref(),
    )
    .map_err(|e| fail(e.to_string()))?;
    let first_chat = asker.as_ref().is_none_or(LaunchPrompts::first_chat);
    let mut output = notices::Notices::new(&launch, print, first_chat);
    let (setting, said_unknown_mode) =
        say_folder_refusals(&settings, flag_mode.is_some(), &mut output);
    if let Some(flag) = &args.settings {
        let flag = paths.cwd.join(flag);
        if let Some((_, e)) = report.file_errors.iter().find(|(f, _)| *f == flag) {
            let problem = fusor_tui::shown_safely(&format!("{}: {e}", flag.display()));
            eprintln!("fusor: --settings {problem}");
            return Err(exit::USAGE);
        }
    }
    let session_budget = |s: &MergedSettings| {
        let managed = s
            .sources
            .get("/maxBudgetUsd")
            .is_some_and(|(scope, _)| *scope == Scope::Managed);
        if let Some(cap) = args.max_budget_usd
            && !managed
        {
            return Ok(Some(cap));
        }
        s.value
            .get("maxBudgetUsd")
            .map(crate::carry::budget)
            .transpose()
            .map_err(fail)
    };
    session_budget(&settings)?;
    // Ruling S45's stand-in, removed by Task 29: nothing reads the switch yet, so a run the
    // user asked to sandbox must not start unsandboxed. Exit 4, as when the sandbox is
    // unavailable.
    let sandbox = settings.sandbox();
    if sandbox.invalid {
        eprintln!(
            "fusor: sandbox in ~/.fusor/settings.json must be an object whose `enabled` is \
             true or false; set sandbox.enabled to one of them"
        );
        return Err(exit::PAUSED);
    }
    if sandbox.enabled {
        eprintln!(
            "fusor: the sandbox is not available in this build; turn it off with \
             `sandbox.enabled: false` in ~/.fusor/settings.json to run without it"
        );
        return Err(exit::PAUSED);
    }
    let (instructions, skipped) =
        load_launch_instructions(paths, &launch.fs, &|dir| folder.state_for(dir));
    // What a session without the folder's files left out of the person's own instruction
    // files and of the folder's `.fusorignore`: said here and in the chat's first notes.
    let mut left_out = crate::no_files::skip_lines(&skipped);
    for (path, warning) in report.attribution_warnings.drain(..) {
        left_out.push(fusor_tui::shown_safely(&format!(
            "{}: {warning}",
            path.display()
        )));
    }
    if let Some(reason) = busy {
        left_out.push(format!(
            "{reason}. Continuing with the settings as read. Fusor will retry any pending import next time."
        ));
    }
    for line in &left_out {
        output.echo(line);
    }
    // The keys decide the default pairing, so they are found first: the environment's,
    // then the credentials file's (Ruling P8).
    let mut access = keys_and_scanner(&launch);
    output.use_scanner(&access.1);
    let selection = select(&launch, &settings, &access.0, &access.1);
    if let Ok(selected) = &selection
        && let Some(warning) = selected.settings_warning(paths)
    {
        output.warn(warning);
        // Keep the summary for any other problems.
        let file = paths.fusor_dir.join("settings.json");
        report.file_errors.retain(|(path, _)| *path != file);
    }
    report.merge(skipped);
    if !report.is_empty() {
        output.warn(
            "some config was skipped or is not supported yet; run `fusor config report` \
             for details"
                .into(),
        );
    }

    let stop = |reason: String| {
        eprintln!("fusor: {reason}");
        exit::USAGE
    };
    let mut selection = selection.map_err(stop)?;
    let open_store = || {
        SessionStore::open(&paths.fusor_dir).map_err(|e| {
            eprintln!("fusor: {e}");
            exit::FAILED
        })
    };
    // Only managed policy and --model override a resumed session's last lead.
    // A sidekick, or None, that the session chose in chat comes after every flag and before
    // settings. The efforts are chosen from the current launch settings.
    let resumed = if let Some(id) = resume {
        let store = open_store()?;
        resumable(&store, &id, root, loaded).map_err(|reason| {
            eprintln!("fusor: {reason}");
            exit::USAGE
        })?;
        let recorded = Recorded::read(&store, &id)?;
        Some((store, id, recorded))
    } else {
        None
    };
    let recorded = resumed.as_ref().map(|(_, _, recorded)| recorded.clone());
    let last_lead = recorded.as_ref().map(|r| r.lead.to_string());
    let recorded_critic = recorded.as_ref().and_then(|r| r.critic.as_deref());
    let recorded_sidekick = recorded.as_ref().and_then(|r| r.sidekick.as_deref());
    // Folder trust gates every sidekick. Git only gates work in a copy.
    let candidate = loaded && !args.no_delegate;
    // The supervisor hashes the folder's settings files with a plain read, which a pipe or
    // a device would hold for ever. While one of them is not a regular file within the cap,
    // no supervisor starts, so that read is never asked for.
    let settings_off = candidate
        .then(|| folder_settings_not_plain(paths, &launch.fs))
        .flatten()
        .map(|(file, problem)| {
            let problem = fusor_tui::shown_safely(&problem);
            (
                format!("{file} is {problem}"),
                format!(
                    "{file} in this folder is {problem}, so the lead works alone (no \
                     sidekick). Make it an ordinary file of at most 1 MiB, or remove it, to \
                     turn delegation on."
                ),
            )
        });
    let may_delegate = candidate && settings_off.is_none();
    // Use one price table throughout planning and launch.
    let prices = stats::prices(&paths.fusor_dir);
    let mut asker = asker;
    let held = asker.as_ref().map(|a| a.models().clone());
    let held = held.unwrap_or_default();
    let mut model_flag = args.model.as_deref();
    if resume.is_some() {
        model_flag = held.resume_flag(model_flag);
    }
    let lead_flag = model_flag.or(last_lead.as_deref());
    let sidekick_flag = args.sidekick_model.as_deref();
    let recorded_critic = recorded_critic.map(|name| held.own_critic(name));
    let recorded_sidekick = recorded_sidekick.map(|name| held.own_sidekick(name));
    // Interactive launches already require terminal stdin and stdout.
    // The hidden prompts also need the person to be able to see stderr.
    let can_ask = !print && asker.as_ref().is_some_and(LaunchPrompts::stderr_terminal);
    let draws = can_ask && first_run::can_ask(launch.env.get("TERM").map(String::as_str));
    #[cfg(all(feature = "test-rig", debug_assertions))]
    let skip = !print && launch.env.contains_key("FUSOR_RIG_SKIP_KEYS");
    #[cfg(not(all(feature = "test-rig", debug_assertions)))]
    let skip = false;

    let mut early_store = None;
    if draws
        && first_chat
        && resumed.is_none()
        && !skip
        && let Some(io) = asker.as_mut().filter(|a| a.bare())
        && lacks_access(&access.0, &selection)
    {
        use crate::launch_plan::{Start, start};

        #[cfg(all(feature = "test-rig", debug_assertions))]
        crate::prechat::rig_wait("FUSOR_RIG_HOLD_BEFORE_START", "before start");
        let (expected, saved) = match start(io, &launch, &settings, &selection).await? {
            Start::ChatGpt { reconsent } => {
                let command = login::LoginContext {
                    paths,
                    home: settings.openai_settings(),
                    has_key: access.0.get(ProviderId::OpenAi).is_some(),
                    scanner: access.1.clone(),
                };
                let args = login::LoginArgs {
                    reconsent,
                    ..Default::default()
                };
                let (sub, store) = io.login(args, &command).await?;
                early_store = Some(store);
                (Some(sub), None)
            }
            Start::Key(id) => (None, Some(id)),
        };
        reload_keys(&launch, &mut access, saved)?;
        let fresh = access::with_backend(
            paths,
            &access.0,
            &access.1,
            args.openai_auth,
            settings.openai_settings(),
            preparing.backend,
        )
        .map_err(stop)?;
        // A new key may become the first OpenAI credential. It cannot
        // authorise a switch to or from an account while the list was up.
        let changed = match expected {
            Some(sub) => fresh.launch_sub() != Some(&sub),
            None => {
                let (before, after) = (&selection.snapshot, &fresh.snapshot);
                before.sub != after.sub
                    || before.state != after.state
                    || before.plan_usage != after.plan_usage
                    || before.usable_client != after.usable_client
                    || selection.uses_plan(ProviderId::OpenAi)
                        != fresh.uses_plan(ProviderId::OpenAi)
            }
        };
        if changed {
            eprintln!("OpenAI access changed during sign-in. Run fusor again.");
            return Err(exit::USAGE);
        }
        selection = fresh;
    }
    let signed_in_now = early_store.is_some();
    // A key entered at the ordinary key step can change a bare Claude
    // name's route. Collect it before resolving anything to save.
    if !skip
        && can_ask
        && selection.available(&access.0).is_empty()
        && let Some(io) = asker.as_mut()
    {
        crate::launch_plan::enter_keys(io, &launch, &settings, crate::setup::KeyStep::All).await?;
        reload_keys(&launch, &mut access, None)?;
    }
    // A repository can introduce either plan role. Check price and key
    // availability now, but defer the exact ID check until the list arrives.
    let import = crate::carry::Import {
        launch: &launch,
        fs: &snapshot,
        scanner: &access.1,
        trust: state,
        args: Some(args.into()),
        resuming: resumed.is_some(),
    };
    let available = selection.available(&access.0);
    // On a shared timeout we can still resolve the old values, including
    // the cap. Do not ask to save from an unlocked snapshot or wait twice.
    let review_defaults = draws && first_chat && can_save;
    let mut proposal = import
        .propose(&settings, &available, review_defaults, |m| {
            crate::launch_plan::check_candidate(m, &prices, &available)
        })
        .map_err(fail)?;
    let needs_list = || {
        let choices = ModelChoices {
            session_sidekick: recorded_sidekick,
            resuming: resume.is_some(),
            flags: (lead_flag, sidekick_flag),
            settings: proposal.settings(),
            env: &launch.env,
            available: &available,
        };
        let check = |m: &ModelRef| {
            crate::launch_plan::check_candidate(m, &prices, &available)?;
            selection.check_role_offline(m, &access.1)
        };
        // As in launch_plan, a malformed sidekick must not mask the lead.
        let mut skipped = Skipped::default();
        let mut models = match choices.choose_models(false, Some(&check), &mut skipped) {
            Ok(models) => models,
            // The planner checks the solo lead before it can suggest it.
            Err(crate::headless::ModelError::NoPairing(_)) => return true,
            Err(_) => return !print,
        };
        let preview = choices
            .choose_critic(
                &models.lead.model,
                args.critic.choices(choices.settings, recorded_critic),
                check,
                |name| proposal.refused_alias(name),
                &mut Vec::new(),
            )
            .ok();
        if may_delegate {
            let _ = choices.add_sidekick(&mut models, Some(&check), &mut skipped);
        }
        let lead = &models.lead.model;
        let candidate = preview
            .as_ref()
            .and_then(|(choice, _)| choice.model.as_ref());
        !print
            || print_needs_list(
                &selection,
                lead,
                models.sidekick.as_ref(),
                candidate.map(|m| &m.model),
            )
    };
    if selection.plan_unchecked()
        && needs_list()
        && let Some(backend) = preparing.backend
    {
        if resumed.is_none() && early_store.is_none() {
            early_store = Some(open_store()?);
        }
        preparing.opened = selection
            .open_checked(backend, &paths.fusor_dir, &access.1)
            .await;
        // A named lead elsewhere must not turn a failed first plan check
        // into an offer to use a different provider.
        if signed_in_now && let Some(reason) = selection.blocked_reason() {
            return Err(stop(reason));
        }
    }
    // An earlier launch went on without the session's sidekick, which could not run. While it
    // still cannot, this one does too: asking again at each resume would also stop every -p.
    let went_without = recorded
        .as_ref()
        .filter(|r| r.sidekick_unavailable)
        .and_then(|r| {
            let name = r.sidekick.as_deref().unwrap_or("none");
            let model = match fusor_provider::models::parse_model_ref(name, &|_| None) {
                Ok(model) => model,
                Err(e) => return Some(format!("{name}, still cannot run: {e}")),
            };
            let available = selection.available(&access.0);
            crate::launch_plan::check_candidate(&model, &prices, &available)
                .and_then(|()| crate::launch_plan::check_plan(&selection, &model))
                .err()
                .map(|why| {
                    let why = match why.strip_prefix("is ") {
                        Some(rest) => format!("is still {rest}"),
                        None => format!("still {why}"),
                    };
                    format!("{}, {why}", fusor_tui::model_name(&model))
                })
        });
    let recorded_sidekick = if went_without.is_some() {
        Some(held.own_sidekick("none"))
    } else {
        recorded_sidekick
    };
    // A scout can run without a private copy. A flag or managed policy can
    // require a particular sidekick in a supported checkout.
    let first_sidekick = model_sources(
        settings.model_choices(AgentRole::Sidekick),
        sidekick_flag,
        "--sidekick-model",
        recorded_sidekick,
    )
    .next();
    let ctx = crate::launch_plan::Interactive {
        launch: &launch,
        selection: &selection,
        settings: &settings,
        flags: (lead_flag, sidekick_flag),
        prices: &prices,
        may_delegate,
        sidekick_refusal: None,
        scout_only: false,
        recorded: recorded.as_ref().map(|r| &r.lead),
        recorded_sidekick,
        draws,
    };
    let picks = held.picks(&ctx);
    let wants_sidekick = may_delegate
        && match &picks.sidekick {
            Some(pick) => pick.is_some(),
            None => first_sidekick.is_none_or(|(name, _)| name != "none"),
        };
    let discovered = (wants_sidekick || (loaded && resume.is_some())).then(|| private_repo(paths));
    let user_repo = discovered.as_ref().and_then(|r| r.as_ref().ok()).cloned();
    // Keep the existing solo fallback for a missing sidekick before the first commit.
    let scout_only = wants_sidekick && user_repo.as_ref().is_none_or(UserRepo::is_private);
    let ctx = crate::launch_plan::Interactive { scout_only, ..ctx };
    if selection.launch_sub().is_some() && state == TrustState::Trusted {
        // A plan can decline a folder's lead even with a valid price.
        proposal = import
            .propose(&settings, &available, review_defaults, |m| {
                ctx.check_folder(m, &available)
            })
            .map_err(fail)?;
    }
    // A refused alias must never silently turn into the built-in model. A
    // sidekick-only refusal leaves the lead's own alias checks in force.
    let mut alias_failure = None;
    let (lead, sidekick) = picks.flags();
    let flags = (
        lead.as_deref().or(lead_flag),
        sidekick.as_deref().or(sidekick_flag),
    );
    let chosen = crate::launch_plan::Interactive { flags, ..ctx };
    if let Err(refusal) = proposal.check_aliases(chosen, &available) {
        if refusal.role == AgentRole::Lead || (!ctx.optional_sidekick() && !draws) {
            return Err(fail(refusal.message));
        }
        alias_failure = Some(refusal.message);
    }
    proposal.report_skips(&access.1, alias_failure.as_deref(), |line| {
        output.warn(line)
    });
    let carried = proposal.skip_defaults();
    let reviewed = proposal.asks();
    let mut saved = false;
    if reviewed {
        let io = asker
            .as_mut()
            .expect("only a drawing chat reviews defaults");
        let answer = proposal.ask(io, &import, ctx, &available).await;
        io.show_typing();
        let timeout = answer?;
        saved = timeout.is_none();
        left_out.extend(timeout);
    }
    let settings = proposal.settings().clone();
    let budget = session_budget(&settings)?;
    let ctx = crate::launch_plan::Interactive {
        settings: &settings,
        sidekick_refusal: alias_failure.as_deref(),
        ..ctx
    };
    let optional_sidekick = ctx.optional_sidekick();
    let mut skipped = Skipped::default();
    let mut reported = std::collections::HashSet::new();
    let launch_scanner = access.1.clone();
    let mut report_skipped = |skipped: &Skipped| {
        for (role, reason) in skipped.reasons() {
            if reported.insert((role, reason.to_owned())) {
                eprintln!(
                    "fusor: {}",
                    skipped_line(role, reason, None, paths, &launch_scanner)
                );
            }
        }
    };
    let mut plan_for = |ctx: &crate::launch_plan::Interactive<'_>, keys: &ProviderKeys| {
        skipped = Skipped::default();
        let available = selection.available(keys);
        #[cfg(all(feature = "test-rig", debug_assertions))]
        let available = if skip {
            [ProviderId::Anthropic].into()
        } else {
            available
        };
        let result = crate::launch_plan::plan(ctx, &available, &mut skipped, |p| {
            #[cfg(all(feature = "test-rig", debug_assertions))]
            if skip {
                return Ok(());
            }
            provider_key(p, keys).map(|_| ())
        });
        // A stop or another question must not hide a skipped choice.
        // On success, wait for the save before crediting the fallback.
        let ready = matches!(&result, Ok(crate::launch_plan::Plan::Run(_)));
        if !ready {
            report_skipped(&skipped);
        }
        result.map_err(|e| stop(safe_line(&e, &launch_scanner)))
    };
    let mut solo_note: Option<(Cow<'static, str>, Cow<'static, str>)> = None;
    // What the model screen settled beside the lead and the sidekick.
    let (mut picked_critic, mut picked_effort, mut picked_sidekick) = (None, None, None);
    let mut models = if let Some(asker) = asker.as_mut().filter(|_| can_ask) {
        let settled = crate::launch_plan::with_defaults(
            asker,
            ctx,
            &mut access,
            plan_for,
            crate::launch_plan::First {
                chat: first_chat && !carried && can_save && alias_failure.is_none(),
                critic: &args.critic,
                refused_alias: &|name| proposal.refused_alias(name),
                effort: args.effort.map(Effort::from),
                level: args.level,
                no_delegate: args.no_delegate,
            },
        )
        .await?;
        solo_note = settled
            .note
            .map(|(status, line)| (status.into(), line.into()));
        picked_critic = settled.critic;
        picked_effort = settled.effort;
        picked_sidekick = settled.picked_sidekick;
        left_out.extend(settled.said);
        settled.models
    } else {
        use crate::launch_plan::Plan;
        let planned = plan_for(&ctx, &access.0)?;
        let usage = |e: &str| stop(safe_line(e, &access.1));
        match planned {
            Plan::Run(models) => models,
            Plan::NoKey if print => {
                return Err(usage(
                    "no provider key found, and -p never asks. Set ANTHROPIC_API_KEY or \
                 OPENROUTER_API_KEY, or run fusor setup.",
                ));
            }
            // An interactive launch whose error output is redirected.
            Plan::NoKey => {
                return Err(usage(
                    "no provider key found, and this launch cannot ask because its error \
                     output is not a terminal. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, \
                     or run fusor setup.",
                ));
            }
            Plan::Cannot(c) => {
                use crate::launch_plan::Which;

                // Nobody named this model on the command line, so say where it came from.
                let own = c
                    .model
                    .as_ref()
                    .and_then(|m| match c.which {
                        Which::Lead if model_flag.is_none() && ctx.recorded == Some(m) => {
                            Some(("lead", m))
                        }
                        Which::Sidekick if ctx.session_sidekick().flatten().as_ref() == Some(m) => {
                            Some(("sidekick", m))
                        }
                        _ => None,
                    })
                    .map(|(role, m)| format!("this session's {role}, {m}, cannot run: "))
                    .unwrap_or_default();
                let remedy = c.remedy(&selection, print && args.no_delegate);
                return Err(usage(&format!("{own}{remedy}")));
            }
        }
    };
    let (keys, scanner) = access;
    if !reviewed && can_save {
        let (notices, committed) = proposal.upgrade_with(&scanner, |line| output.echo(line));
        saved = committed;
        left_out.extend(notices);
    }
    let refused_alias = proposal.refusals();
    proposal.credit_unsaved_lead(&mut models.lead_source, saved);
    for (role, reason) in skipped.reasons() {
        if reported.insert((role, reason.to_owned())) {
            output.echo(&skipped_line(
                role,
                reason,
                Some(&models),
                paths,
                &launch_scanner,
            ));
        }
    }
    if resume.is_some() && model_flag.is_none() && !settings.managed_lead() {
        models.lead_source = ModelSource::Session;
    }
    if args.no_delegate || args.no_trust {
        models.sidekick_source = ModelSource::Flag(if args.no_trust {
            "--no-trust"
        } else {
            "--no-delegate"
        });
    }
    if may_delegate
        && models.sidekick.is_none()
        && models.scout_failure.is_none()
        && solo_note.is_none()
    {
        let (status, line) = match models.sidekick_source {
            ModelSource::Flag("--sidekick-model") => (
                "--sidekick-model none",
                "--sidekick-model none, so the lead works alone.",
            ),
            _ => (
                "sidekick.model is none",
                "sidekick.model is none, so the lead works alone.",
            ),
        };
        solo_note = Some((status.into(), line.into()));
    }
    // The sidekick in force for this session: its own last choice, or the answer that
    // replaced one that cannot run.
    let session_sidekick = ctx
        .session_sidekick()
        .filter(|_| may_delegate && models.scout_failure.is_none());
    // An answer that leaves out a sidekick which cannot run is not a choice of None to save.
    let alone = session_sidekick == Some(None);
    let mut lost = None;
    if let Some(why) = went_without.filter(|_| alone) {
        let why = safe_line(&why.replace(['\n', '\t'], " "), &scanner);
        let sidekick = format!("session's sidekick, {}", why.trim_end_matches('.'));
        let line = format!(
            "{sidekick}. The lead works alone, and the sidekick comes back on a resume where \
             it can run. Resume with --sidekick-model NAME to use another."
        );
        solo_note = Some((
            format!("the {sidekick}").into(),
            format!("this {line}").into(),
        ));
        lost = Some(format!("This {line}"));
    } else if alone {
        solo_note = Some((
            "you chose no sidekick in this session".into(),
            "you chose no sidekick in this session, so the lead works alone. Resume it with \
             --sidekick-model NAME to delegate."
                .into(),
        ));
    }
    // Nor is None picked before the session began.
    let at_start = recorded.as_ref().is_some_and(|r| r.sidekick_at_start);
    let none_chosen = alone && lost.is_none() && !at_start;
    let answered_sidekick = session_sidekick
        .filter(|last| *last != models.sidekick)
        .map(|last| sidekick_event(last, models.sidekick.clone(), false));
    // The new session holds a pick that the files do not. Any other follows them.
    let start_sidekick = picked_sidekick
        .filter(|picked| !in_a_file(&settings, &launch.env, &selection.available(&keys), picked))
        .map(|picked| sidekick_event(None, picked, true));
    // Whether --sidekick-model would give this session a sidekick again.
    let flag_delegates = may_delegate
        && models.sidekick.is_none()
        && models.scout_failure.is_none()
        && settings
            .sidekick_choice()
            .is_none_or(|s| s.scope != Scope::Managed);
    let lead = &models.lead;
    let mut notices = Vec::new();
    if let Some(note) = &lead.unsupported {
        output.session(&mut notices, note.clone());
    }
    if lead.one_m {
        output.session(
            &mut notices,
            "1M context was asked for; Fusor uses the model's standard window for now".into(),
        );
    }
    let model = lead.model.clone();
    // A resume sends the history only where it was last sent. `/model` asks before it
    // moves one.
    if let (Some(id), Some(recorded)) = (resume, &recorded) {
        let last = &recorded.lead;
        fusor_agent::Session::check_resume_destination(last, &model).map_err(|e| {
            if settings.managed_lead() {
                eprintln!(
                    "fusor: session {id} was last on {last}, and managed policy sets the lead \
                     to {model}, which would send its history somewhere new. Start a new session."
                );
            } else {
                eprintln!("fusor: session {id}: {e}");
            }
            exit::USAGE
        })?;
    }
    if let Err(e) = built(&model) {
        eprintln!("fusor: {e}");
        return Err(exit::USAGE);
    }
    let (mut critic_skips, mut critic_notes) = (Vec::new(), Vec::new());
    // Held for a new chat, so it comes before the flag as well.
    let picked_critic = picked_critic
        .as_deref()
        .map(|name| OwnChoice { name, first: true });
    let critic = ctx
        .critic(
            &model,
            (&args.critic, recorded_critic.or(picked_critic)),
            (&keys, &scanner),
            |name| proposal.refused_alias(name),
            asker.as_mut(),
            (&mut critic_skips, &mut critic_notes),
        )
        .await;
    for note in critic_skips {
        output.warn(note);
    }
    for note in &critic_notes {
        output.echo(note);
    }
    left_out.extend(critic_notes);
    let critic = critic.map_err(|reason| {
        if print {
            show_roles(
                &role_lines(&models, None, paths, &selection, &scanner),
                true,
            );
        }
        stop(reason)
    })?;
    // Resolve the two effort requests separately. Provider builders apply each model's clamp.
    let (profile, level_name) = run_profile(
        args.level,
        &settings,
        &model,
        models.sidekick.as_ref(),
        &selection.available(&keys),
    );
    let level = profile.level(level_name);
    let asked = picked_effort.or(args.effort.map(Effort::from));
    let effort = with_flag(settings.lead_effort(), asked).unwrap_or(level.lead_effort);
    let pair = pair_profiles(&settings, level_name, picked_effort);
    let solo: fusor_tui::SoloOf = {
        let (settings, available) = (settings.clone(), selection.available(&keys));
        let flag = args.level;
        Arc::new(move |lead| {
            let (profile, level) = run_profile(flag, &settings, lead, None, &available);
            profile.label(level)
        })
    };
    // A sidekick can start spending at the new effort before /resume opens the chat.
    let cost_lines = folder_cost_lines(
        &settings,
        asked.is_some(),
        args.level.is_some(),
        models.sidekick.is_some() && picked_effort.is_none(),
    );
    for line in &cost_lines {
        output.say(line, resume.is_some() && models.sidekick.is_some());
    }
    let (mut mode, mode_origin) = match (flag_mode, setting.as_deref()) {
        (Some(mode), _) => (mode, ModeOrigin::Flag),
        (None, Some(m)) if PermissionMode::parse(m).is_some() => {
            (PermissionMode::from_setting(Some(m)), ModeOrigin::Setting)
        }
        (None, other) => {
            if let Some(m) = other
                && !said_unknown_mode
            {
                output.warn(format!("ignoring unknown permissions.defaultMode {m:?}"));
            }
            (PermissionMode::from_setting(None), ModeOrigin::BuiltIn)
        }
    };
    // /clear starts with the live mode unless a configured default is stricter.
    // A resume compares the floor after reading the journal under the lead lock.
    let mode_floor = args
        .mode_floor
        .filter(|&m| m != PermissionMode::BypassPermissions);
    if resume.is_none()
        && let Some(current) = mode_floor
        && (matches!(mode_origin, ModeOrigin::BuiltIn) || mode_is_stricter(current, mode))
    {
        mode = current;
    }
    // A resume says it once the journal has decided the mode in force.
    let folder_mode = folder_loosened_mode(&settings);
    let mut mode_note = None;
    if resume.is_none() {
        mode_note = say_folder_mode(
            folder_mode_in_force(mode_origin, mode, folder_mode),
            mode,
            &mut output,
        );
    }
    // A folder mode that was accepted and then dropped or tightened is not refused, and
    // is not silent. A resume's mode is the journal's, so nothing is said of it here.
    let moved_note = first_run::mode_moved_line(
        mode_moved.as_ref().filter(|_| resume.is_none()),
        accepted.as_deref(),
        settings.own_default_mode(),
        mode,
        matches!(mode_origin, ModeOrigin::Flag),
    );
    if let Some(line) = &moved_note {
        output.echo(line);
    }
    // The policy is built by the closure that rebuilds it after a policy file changes, so a
    // rebuild builds it exactly as this first build did (Ruling 87).
    let mut first_run = folder.first_run(root);
    let reload = policy_loader(
        paths,
        root,
        LoadOptions {
            trust: state,
            flag_file: args.settings.clone(),
            mode,
            env: launch.env.clone(),
            unattended: print,
            accepted: accepted.clone(),
            told: if print {
                Arc::new(|line| eprintln!("fusor: {line}"))
            } else {
                let (tx, rx) = mpsc::unbounded_channel();
                first_run.told = Some(rx);
                Arc::new(move |line| {
                    let _ = tx.send(line.to_owned());
                })
            },
        },
    );
    let mut policy = reload().map_err(fail)?;
    for e in &policy.invalid_rules {
        output.warn(format!("ignoring {e}"));
    }

    let prices = prices.map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    // A run never starts on a model it cannot price, the sidekick's included.
    if let Err(e) = prices.require_ref(&model) {
        eprintln!("fusor: {e}");
        return Err(exit::USAGE);
    }
    let opened = preparing.opened.as_ref();
    let (keys, openai_key, source) = split_keys(&selection, opened, keys, &settings, &scanner);
    #[cfg(all(feature = "test-rig", debug_assertions))]
    let scripted = launch
        .env
        .get("FUSOR_FAKE_PROVIDER")
        .filter(|_| (!print || args.no_delegate) && !selection.uses_plan(ProviderId::OpenAi));
    // Recheck final choices after a key prompt, defaults pick or restored
    // answer. Dropping an optional sidekick leaves the other roles intact.
    let clients = |sidekick: Option<&ModelRef>| -> Result<Providers, String> {
        for (role, candidate) in [("sidekick", sidekick), ("critic", critic.model())] {
            let Some(m) = candidate else { continue };
            built(m).map_err(|e| e.to_string())?;
            prices
                .require_ref(m)
                .map_err(|e| format!("the {role} model: {e}"))?;
        }
        let used = checked_providers(&selection, &model, sidekick, critic.model())?;
        let mut providers = Providers::new();
        if let Some(opened) = opened {
            providers = providers.with(opened.provider.clone());
        }
        #[cfg(all(feature = "test-rig", debug_assertions))]
        if let Some(path) = scripted {
            // Scripted runs never construct a network client.
            providers = providers.with(scripted_provider(path, model.provider, &scanner));
            if model.provider != ProviderId::OpenAi
                && let Some(path) = launch.env.get("FUSOR_FAKE_PROVIDER_OPENAI")
            {
                providers = providers.with(scripted_provider(path, ProviderId::OpenAi, &scanner));
            }
            return Ok(providers);
        }
        prepare_clients(&selection, providers, used, &keys, &settings, &scanner)
    };
    let providers = match clients(models.sidekick.as_ref()) {
        Err(reason) if optional_sidekick && models.sidekick.is_some() => {
            let solo = clients(None).map_err(stop)?;
            models.without_scout(reason);
            solo
        }
        other => other.map_err(stop)?,
    };
    #[cfg(all(feature = "test-rig", debug_assertions))]
    let scripted = scripted.is_some();
    let sidekick = models.sidekick.clone();

    let prompt = match prompt {
        Some(p) => Some(print_prompt(p)?),
        None => None,
    };
    // A prompt holding a known secret is refused before anything is logged or sent (Ruling S10).
    if let Some(prompt) = &prompt
        && let Err(e) = check_input(&scanner, prompt)
    {
        eprintln!("fusor: the prompt was refused: {e}");
        return Err(exit::USAGE);
    }

    // `.fusorignore` is read before anything else runs, delegation or not (Ruling S12): one
    // that exists and cannot be read safely stops the run, since a lead without the matcher
    // would read the paths it lists.
    let user_root = user_repo.as_ref().map_or(root.as_path(), |u| u.root());
    // Without the folder's files, the folder's own `.fusorignore` may hide more and may
    // never un-hide what the person's `~/.fusor/fusorignore` hides.
    let load_ignore = if loaded {
        SessionIgnore::load
    } else {
        SessionIgnore::load_adding_only
    };
    let fusorignore = load_ignore(user_root, &paths.fusor_dir, Some(&paths.tasks_dir), None)
        .map(Arc::new)
        .map_err(|e| {
            let problem = fusor_tui::shown_safely(&e.to_string());
            eprintln!("fusor: {problem}; fix or remove it");
            exit::USAGE
        })?;
    if let Some(line) = crate::no_files::ignore_line(fusorignore.dropped_negations()) {
        output.echo(&line);
        left_out.push(line);
    }
    let store = Arc::new(match resumed.map(|(s, _, _)| s).or(early_store) {
        Some(store) => store,
        None => open_store()?,
    });
    // Listening before any session or sidekick exists, so an early signal still ends the
    // run cleanly. Only the handler cancels this token: a normal end never does (Ruling 64).
    let cancel = CancellationToken::new();
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if asker.is_some()
        && let Some(ms) = launch
            .env
            .get("FUSOR_RIG_HOLD_BEFORE_CHAT_MS")
            .and_then(|s| s.parse().ok())
    {
        eprintln!("[rig before chat]");
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    if let Err(e) = cancel_on_signals(cancel.clone()) {
        eprintln!("fusor: cannot listen for signals: {e}");
        return Err(exit::FAILED);
    }
    // Only once the chat's handler is listening: a failure above still exits under the
    // pre-chat listener.
    if let Some(asker) = asker {
        asker.hand_over();
    }
    // Check again after any fallback to a solo lead during client construction.
    let disclose_before_restart = resume.is_some() && models.sidekick.is_some();
    let plan_notice = if opened.is_some() && budget.is_some() {
        Some(format!("{PLAN_NOTICE}\n{PLAN_BUDGET}"))
    } else {
        opened.map(|_| PLAN_NOTICE.to_owned())
    };
    if (print || first_chat || disclose_before_restart)
        && let Some(note) = &plan_notice
    {
        if !signed_in_now {
            eprintln!("{note}");
        } else if budget.is_some() {
            eprintln!("{PLAN_BUDGET}");
        }
    }
    let lead_note = cache_note(&settings, &model);
    if print && let Some(note) = &lead_note {
        eprintln!("fusor: {note}");
    }
    let provider = providers.get(model.provider).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    // The lead compacts at 85% of its window, or of `autoCompactWindow` when smaller; with no
    // known window it never compacts at a threshold, and says so once.
    let window = prices.lookup_ref(&model).and_then(|p| p.context_window);
    let auto_compact = settings.auto_compact_enabled();
    let auto_window = settings.auto_compact_window();
    let compact_at = compact_at(window, auto_compact, auto_window);
    let mut cfg = LeadConfig {
        cache_intent: cache_intent(&settings, &model, print && !may_delegate),
        model,
        effort,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        max_turns: args.max_turns,
        budget_usd: budget,
        // The lead waits out a rate limit up to `providers.maxWaitMinutes` (Ruling P12).
        retry: RetryPolicy {
            max_wait: settings.max_wait(),
            ..RetryPolicy::default()
        },
        cap_chars: settings.cap_chars(),
        final_tool: None,
        role: AgentRole::Lead,
        delegation: false,
        compact_at,
        compact_background: settings.auto_compact_background_enabled(),
    };
    // Recorded with `--no-delegate` too, where nothing merges, so runs stay comparable.
    let mut meta = cfg.meta(
        &paths.cwd,
        root,
        print,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    meta.approve_exec_config = args.approve_exec_config;
    // The lead's meter is the session ceiling, the end of every sidekick's meter chain.
    let meter = Arc::new(SpendMeter::new(budget, None));
    let overlay = Arc::new(PolicyOverlay::new());
    // The lead is denied what `.fusorignore` lists in every mode, delegation on or off
    // (Ruling S13); with delegation off nothing refreshes it. Its tools share this matcher
    // through the overlay, and the supervisor's sidekicks share it too.
    overlay.set_ignored(Some(Arc::new(IgnoreMatcher::new(fusorignore.clone()))));
    // The lead's and the supervisor's one approver. Nobody answers in `-p`: a merge-time
    // approval parks its task, unless `--approve-exec-config` answered it up front (Rulings
    // 53 and 68). The interactive session answers each request the receiver brings.
    let (approver, requests) = ChannelApprover::new();
    let approver: Arc<dyn Approver> = Arc::new(approver);
    let requests = match kind {
        LaunchMode::Print => {
            drop(requests);
            None
        }
        LaunchMode::Interactive => Some(requests),
    };

    let start = |models: &crate::headless::Models, private_edits, counts| {
        let paid = |m: &ModelRef| selection.payer(m.provider);
        fusor_tui::Start::new(
            [
                Some((&models.lead.model, paid(&models.lead.model))),
                models.sidekick.as_ref().map(|m| (m, paid(m))),
                critic.model().map(|m| (m, paid(m))),
            ],
            origins::labels(&launch, &settings, args, models, &critic, &scanner),
            |provider| critic::chat::gateway(&settings, provider, &scanner),
            private_edits,
            counts,
            &scanner,
        )
    };

    // A resumed supervisor can start a waiting sidekick immediately. Disclose
    // its destination before handing it the session, then keep the final rows
    // in the opening chat even if recovery leaves the lead working alone.
    if disclose_before_restart {
        let lines = if print {
            role_lines(&models, Some(&critic), paths, &selection, &scanner)
        } else {
            start(&models, false, (0, 0)).disclosure(&scanner)
        };
        show_roles(&lines, print);
    }
    let attribution = settings.attribution();
    let new_critic = {
        let (ignore, controls) = (fusorignore.clone(), critic.controls);
        let depth = critic.depth();
        move |model: &ModelRef, provider| {
            Arc::new(fusor_agent::critic::Client {
                depth,
                provider,
                model: model.clone(),
                ignore: ignore.clone(),
                context_percent: controls.context_percent,
                limits: fusor_protocol::critic::Limits {
                    timeout_seconds: controls.timeout.as_secs(),
                    reply: controls.reply,
                    max_tokens: None,
                },
            })
        }
    };
    let critic_client = if let Some(model) = critic.model() {
        let provider = providers
            .get(model.provider)
            .map_err(|e| stop(e.to_string()))?;
        Some(new_critic(model, provider))
    } else {
        None
    };
    // A resumed task starts with the supervisor, so its skills have to be known by then.
    let catalog = discover_skills(&launch, &settings, state, &policy, overlay.clone());
    let skills = SharedSkills::from(catalog);
    let mut delegation = match sidekick {
        _ if !loaded => Delegation::off("this folder's files are not loaded", None),
        Some(sidekick) => {
            let input = DelegationIn {
                store: store.clone(),
                paths: paths.clone(),
                env: launch.env.clone(),
                providers: providers.clone(),
                prices: prices.clone(),
                policy: policy.clone(),
                mode_origin,
                mode_floor,
                reload,
                overlay: overlay.clone(),
                meta: meta.clone(),
                attribution: attribution.clone(),
                sidekick: {
                    let with = pair(&cfg.model, &sidekick);
                    SidekickConfig {
                        model: sidekick,
                        effort: with.sidekick_effort,
                        cache_intent: with.cache_intent,
                        keep_remote: settings.keep_remote_credentials(),
                    }
                },
                land,
                attended: !print,
                approver: approver.clone(),
                approve_exec_config: args.approve_exec_config,
                meter: meter.clone(),
                budget,
                cancel: cancel.clone(),
                settings_flag: args.settings.clone(),
                scanner: scanner.clone(),
                fusorignore: fusorignore.clone(),
                resume,
                recorded: recorded.clone(),
                skills: skills.clone(),
                critic: critic_client.clone(),
                critic_rounds: critic.controls.rounds,
                trust: state,
                accepted: accepted.clone(),
            };
            let mut limits = level.apply(run_limits(&launch.env));
            limits.scout_cap_chars = cfg.cap_chars;
            start_delegation(&input, user_repo.clone(), limits).await?
        }
        _ if let Some((reason, _)) = &settings_off => Delegation::off(reason, None),
        _ if let Some(reason) = &models.scout_failure => {
            Delegation::off(safe_line(reason, &scanner), None)
        }
        _ if let Some((reason, _)) = &solo_note => Delegation::off(reason, None),
        _ => Delegation::off("--no-delegate", None),
    };
    // A lead-only launch uses the short print tier, including on fallback.
    if print && may_delegate && delegation.on.is_none() {
        cfg.cache_intent = cache_intent(&settings, &cfg.model, true);
        meta.cache_intent = cfg.cache_intent;
        meta.cache_tier = cfg.cache_tier();
    }
    // Explain each model's cache fallback once, and only for an active sidekick.
    if delegation.on.is_none() && models.sidekick.take().is_some() {
        models.sidekick_source = ModelSource::Unavailable;
    }
    let mut role_lines = role_lines(&models, Some(&critic), paths, &selection, &scanner);
    // Carry the same labels into the chat, including a choice of no sidekick.
    let setting = |origin| safe_line(&model_label(None, origin, paths).1, &scanner);
    first_run.lead_source = Some(setting(&models.lead_source));
    first_run.sidekick_source = Some(setting(&models.sidekick_source));
    if print {
        if !disclose_before_restart {
            show_roles(&role_lines, true);
        }
        if let (Some(label), Some(m)) = (models.label, &models.sidekick) {
            eprintln!("fusor: the sidekick is {}, the {label}", m.model);
        }
    }
    let block_len = role_lines.len();
    let mut copy_note = discovered.and_then(Result::err);
    if let Some(on) = &delegation.on {
        if on.sup.private_unavailable() && copy_note.is_none() {
            copy_note = Some(
                "This session's private copy could not be reopened. Your sidekick can scout and the lead can make edits.",
            );
        }
        if let Some(note) = copy_note {
            notices.push(note.to_owned());
        } else {
            role_lines.push('\n');
            role_lines.push_str(PRIVATE_EDITS);
            if user_repo.as_ref().is_some_and(UserRepo::is_private) {
                notices.push(NO_HISTORY.to_owned());
            }
        }
        if print && args.land.is_none() && copy_note.is_none() {
            notices.push("Delegated edits will be held for you. Use --land in-place to apply them automatically.".into());
        }
    } else if loaded && !args.no_delegate && settings_off.is_none() && solo_note.is_none() {
        // The chat clears pre-launch stderr. Put a failed scout's reason
        // alongside the roles in both chat and print mode.
        let reason = delegation.status.trim_start_matches("off: ");
        let reason = safe_line(&reason.replace(['\n', '\t'], " "), &scanner);
        delegation.status = format!("off: {reason}");
        notices.push(format!(
            "The sidekick is unavailable ({}), so the lead works alone.",
            reason.trim_end_matches('.')
        ));
    }
    // The chat clears what launch printed, and nothing asks about this sidekick again.
    if let Some(line) = lost.as_ref().filter(|_| !print) {
        notices.push(line.clone());
    }
    for line in &notices {
        role_lines.push('\n');
        role_lines.push_str(line);
    }
    let mut warnings = String::new();
    let counts = {
        let catalog = skills.catalog();
        skills::found(&catalog, &mut role_lines);
        skills::warnings(&catalog, &policy, &scanner, &mut warnings);
        // A resumed chat counts the saved catalog after the session restores it.
        (!print && resume.is_none()).then(|| skills::enabled(&catalog))
    };
    role_lines.push_str(&warnings);
    if print {
        show_roles(role_lines[block_len..].trim_start_matches('\n'), true);
    }
    let skipped = skipped
        .reasons()
        .map(|(role, reason)| skipped_line(role, reason, Some(&models), paths, &scanner))
        .collect::<Vec<_>>();
    if !print {
        let (counts, skipped_entry) = counts.unwrap_or_default();
        first_run.start = Some(
            start(&models, copy_note.is_none(), counts)
                .with_extension_warning(skipped_entry || !warnings.is_empty()),
        );
        first_run.role_notes = skipped.join("\n");
        first_run.role_notes.push_str(&warnings);
    }
    #[cfg(test)]
    let role_lines = skipped
        .into_iter()
        .chain(std::iter::once(role_lines))
        .collect::<Vec<_>>()
        .join("\n");
    let sidekick_note = models
        .sidekick
        .as_ref()
        .filter(|m| *m != &cfg.model)
        .and_then(|m| cache_note(&settings, m));
    if print && let Some(note) = &sidekick_note {
        eprintln!("fusor: {note}");
    }
    let cache_note = match (lead_note, sidekick_note) {
        (Some(lead), Some(sidekick)) => Some(format!("{lead}\n{sidekick}")),
        (lead, sidekick) => lead.or(sidekick),
    };
    if window.is_none() && auto_compact {
        let note = format!(
            "compaction is off: the context window of {} is unknown; add \
             `context_window` to its entry in ~/.fusor/prices.json",
            cfg.model
        );
        output.session(&mut notices, note);
    }
    if let Some((_, note)) = settings_off {
        output.echo(&note);
        if !print {
            first_run.notes.push(note);
        }
    } else if let Some((_, note)) = solo_note.filter(|_| print || lost.is_none()) {
        output.session(&mut notices, note.into_owned());
    }
    if !print {
        first_run.session_warnings = notices.join("\n");
    }
    let mut reconciled = delegation.reconciled.take();
    let lead_session = match (delegation.lead.take(), resume) {
        (Some(l), _) => l,
        (None, None) => CreatedSession::lead(&store, meta).map_err(|e| {
            eprintln!("fusor: {e}");
            exit::FAILED
        })?,
        // Delegation did not run: a session that delegated is still reconciled first, so
        // its tasks are parked rather than left as they were (Ruling T16).
        (None, Some(id)) => {
            if reconciled.is_none()
                && let Some(user) = &user_repo
                && crate::headless::has_private_storage(paths, user)
                && store
                    .read_journal(&id)
                    .is_ok_and(|j| reconcile::has_supervisor_records(&j))
            {
                reconciled = Some(reconcile::run(&store, paths, user, None).await);
            }
            reopen(&store, &id, &prices, &meter, recorded.as_ref())?
        }
    };
    // A solo launch has no supervisor to close live queries. The reopened
    // session holds the lead lock even on a late fallback. Never repair a
    // journal we could not read (the existing solo recovery path).
    let mut unfinished = Vec::new();
    let mut recoverable = Vec::new();
    if let Some(id) = resume
        && delegation.on.is_none()
        && let Ok(journal) = store.read_journal(&id)
    {
        reconcile::close_interrupted_scouts(&store, lead_session.lock(), &journal).map_err(
            |e| {
                eprintln!("fusor: cannot close interrupted scouts: {e}");
                exit::FAILED
            },
        )?;
        let copy = user_repo
            .as_ref()
            .is_some_and(|user| crate::headless::has_private_storage(paths, user));
        let failed = reconciled
            .as_ref()
            .and_then(|r| r.session_error(&id.to_string()));
        if copy && failed.is_none() {
            recoverable = reconcile::recoverable_tasks(&journal);
        }
        unfinished = reconcile::unfinished_tasks(&journal);
    }
    // The next resume starts on the answer, as it does on a lead chosen here. An answer that
    // only leaves the sidekick out holds until it can run, so it strands no unfinished task.
    if let Some(event) = answered_sidekick {
        store.append(lead_session.lock(), &event).map_err(|e| {
            eprintln!("fusor: cannot record the session's sidekick: {e}");
            exit::FAILED
        })?;
    }
    let unfinished_note = unfinished_note(&unfinished, flag_delegates.then_some(&*recoverable));
    if print && let Some(note) = &unfinished_note {
        eprintln!("fusor: {note}");
    }
    if !loaded && resume.is_none() {
        store
            .journal_append(
                lead_session.lock(),
                &JournalEntry::FolderFiles { loaded: false },
            )
            .map_err(|e| {
                eprintln!("fusor: cannot record folder trust in the journal: {e}");
                exit::FAILED
            })?;
    }
    if let Some(id) = resume {
        // Delegation already resolved the mode under this lock before
        // restarting tasks. Do the same for a lead resuming on its own.
        let report = reconciled.get_or_insert_default();
        let decision = match report.resumed_mode {
            Some(decision) => decision,
            None => {
                let journal = store.read_journal(&id).ok();
                mode_origin.on_resume(
                    mode,
                    mode_floor,
                    journal.as_deref(),
                    &store,
                    &lead_session,
                )?
            }
        };
        policy.mode = decision.0;
        mode_note = say_folder_mode(
            folder_mode_in_force(mode_origin, decision.0, folder_mode),
            decision.0,
            &mut output,
        );
        report.resumed_mode = Some(decision);
    } else if flag_mode.is_some() || mode_floor.is_some() {
        record_mode(&store, &lead_session, mode)?;
    }
    let cwd_note = resume.and_then(|_| {
        fusor_tui::resume::cwd_system_note(&lead_session.meta().cwd, &paths.cwd, &scanner)
    });
    let tools = delegation.tools();
    let on_demand = match &folder {
        first_run::Folder::With(trusted) => (trusted.view.state_for(root) == TrustState::Trusted)
            .then(|| OnDemand::for_trust(paths, &instructions, &launch.fs, trusted.tree)),
        first_run::Folder::Without => None,
    };
    let lead_session = critic::snapshots::bind(lead_session, paths, state, &critic);
    let lead_session = match critic_client {
        Some(client) => lead_session.with_critic(client),
        None => lead_session,
    };
    let critic_event = critic.event(paths, &scanner);
    let critic_asked = critic::chat::asked(critic_event.as_ref());
    let lead_session = match critic_event {
        Some(event) => lead_session.with_critic_choice(event),
        None => lead_session,
    };
    let own_sidekick =
        start_sidekick.is_some() || recorded.as_ref().is_some_and(|r| r.sidekick.is_some());
    let lead_session = match start_sidekick {
        Some(event) => lead_session.with_sidekick_choice(event),
        None => lead_session,
    };
    let mut deps = SessionDeps {
        provider,
        tools,
        // The same base policy the supervisor holds, so a rebuild reaches the lead through
        // the overlay (Ruling 87).
        policy,
        store: store.clone(),
        prices: prices.clone(),
        instructions,
        on_demand,
        groups: Arc::new(ProcessGroups::new()),
        clock: Arc::new(SystemClock),
        cwd: paths.cwd.clone(),
        project_root: root.clone(),
        session: Some(lead_session.with_skills(skills)),
        // Unattended: the policy turns every Ask into a Deny, except a reviewable ask in
        // `auto`, which reaches this and is refused. Attended: the person answers, through
        // the supervisor when the run delegates, so a takeover's clock stops meanwhile.
        approver: match (kind, &delegation.on) {
            (LaunchMode::Print, _) => Arc::new(DenyAll),
            (LaunchMode::Interactive, Some(on)) => on.sup.lead_approver(approver),
            (LaunchMode::Interactive, None) => approver,
        },
        overlay,
        inbox: None,
        // The lead's meter is the only budget the session reads.
        meter: meter.clone(),
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: None,
        nonces: None,
        on_demand_fs: None,
        task_mark: None,
        scanner: Some(scanner.clone()),
        live: None,
        // A `--no-delegate` session re-injects nothing beyond the summary itself.
        compactor: None,
        interrupt: None,
    };
    cfg.delegation = delegation.on.is_some();
    let mut system =
        lead_system_prompt_with_attribution(&deps.instructions, cfg.delegation, &attribution);
    let sup = match delegation.on {
        Some(on) => {
            deps.inbox = Some(on.inbox);
            deps.stored = Some(on.stored);
            deps.nonces = Some(on.nonces);
            deps.compactor = Some(on.sup.compactor());
            // The prompt reaches the lead as its first message; the journal records it once.
            if let Some(prompt) = &prompt {
                on.sup.record_human_message(prompt);
            }
            if copy_note.is_some() {
                system[1].text.push_str(
                    "- No private copy is available in this session. Use live queries and make any edits yourself.\n",
                );
            } else if print {
                // Pin the selected mode in the delegation block for every turn, including
                // the lead's last one, which precedes the final landing. An interactive
                // resume of a -p session is attended, so it intentionally drops this
                // line and changes the cached prefix once.
                system[1].text.push_str(match land {
                    LandMode::InPlace => {
                        "- Selected mode: `--land in-place`. Report that Fusor will write merged \
                         work into the working tree when the run ends, after final gates pass, \
                         unless Fusor reports a hold.\n"
                    }
                    LandMode::Hold => {
                        "- Selected mode: `--land hold`. Report that Fusor will hold merged work \
                         for `fusor land apply` after final gates pass.\n"
                    }
                    LandMode::Attended => unreachable!("only -p has a launch prompt"),
                });
            }
            Some(on.sup)
        }
        None => None,
    };
    if let Some(text) = cwd_note {
        system.push(SystemBlock { text, cache: false });
    }
    deps.system = Some(system);
    let update_check = crate::update::enabled(
        kind,
        settings.update_check(),
        std::env::var_os("FUSOR_NO_UPDATE_CHECK").as_deref(),
    );
    // The scripted terminal rig never contacts any service.
    #[cfg(all(feature = "test-rig", debug_assertions))]
    let update_check = update_check && !launch.env.contains_key("FUSOR_FAKE_PROVIDER");
    let switch_prices = prices.clone();
    // Delegation has its own copy. Only the lead's map can gain clients from here on.
    let on_plan = selection.uses_plan(ProviderId::OpenAi);
    let clients = Mutex::new(providers);
    let blocked = selection.blocked_reason();
    let openai_label = selection.label();
    let available = selection.available(&keys);
    let selection = Arc::new(selection);
    let build: fusor_tui::BuildProvider = {
        let (settings, scanner) = (settings.clone(), scanner.clone());
        Arc::new(move |id| {
            let mut clients = clients.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(client) = clients.get(id) {
                return Ok(client);
            }
            if on_plan && id == ProviderId::OpenAi {
                return Err(blocked.clone().unwrap_or_else(|| UNAVAILABLE.into()));
            }
            #[cfg(all(feature = "test-rig", debug_assertions))]
            if scripted {
                if id == ProviderId::Local {
                    return Err(MissingProvider { provider: id }.to_string());
                }
                return Err(missing_key(id));
            }
            let client = configured_provider(id, &keys, &settings, &scanner)?;
            *clients = std::mem::take(&mut *clients).with(client.clone());
            Ok(client)
        })
    };
    let fixed = fusor_tui::FixedRoles {
        lead: critic::chat::fixed(&models.lead_source, &launch),
        sidekick: critic::chat::fixed(&models.sidekick_source, &launch),
        lead_effort: fixed_effort(settings.lead_effort()),
        sidekick_effort: fixed_effort(settings.sidekick_effort()),
    };
    let roles = critic::chat::ChatRoles {
        process: Process {
            env: launch.env.clone(),
            fs: launch.fs.clone(),
            paths: paths.clone(),
        },
        settings: settings.clone(),
        selection: selection.clone(),
        available,
        prices: Ok(prices.clone()),
        scanner: scanner.clone(),
        controls: critic.controls,
        refused: Box::new(refused_alias),
        build: build.clone(),
        client: Box::new(new_critic),
        fixed: critic::chat::fixed(&critic.source, &launch),
        chosen: critic_asked,
        loaded,
        held,
    };
    Ok(Launch {
        critic: critic.role(paths, &scanner),
        roles: Arc::new(roles),
        fixed,
        deps,
        cfg,
        plan: source,
        openai_key,
        providers: fusor_tui::LeadProviders {
            openai_label,
            check_model: if on_plan {
                Some(Arc::new(move |m| selection.check_role("lead", m)))
            } else {
                None
            },
            build,
        },
        prompt,
        prices,
        store,
        cancel,
        sup,
        delegation: delegation.status,
        approve_exec_config: args.approve_exec_config,
        meter,
        requests,
        update_check,
        launch_banner: settings.launch_banner(),
        profile: profile.label(level_name),
        solo,
        none_chosen,
        own_sidekick,
        recoverable: none_held(&recoverable, flag_delegates),
        unfinished,
        unfinished_note,
        #[cfg(test)]
        role_lines,
        pair,
        cache_note,
        model_aliases: fusor_config::MODEL_ALIASES
            .into_iter()
            .filter_map(|(_, var)| {
                Some((
                    var.into(),
                    settings
                        .user_env(var)
                        .or_else(|| launch.env.get(var).cloned())?,
                ))
            })
            .collect(),
        cache_intent: {
            let settings = settings.clone();
            Arc::new(move |m: &ModelRef| cache_intent(&settings, m, false))
        },
        compact_at: Arc::new(move |m| {
            let window = switch_prices.lookup_ref(m).and_then(|p| p.context_window);
            fusor_agent::compact_at(window, auto_compact, auto_window)
        }),
        auto_compact,
        resumed: resume.is_some(),
        reconciled,
        first_run: {
            if !loaded && print {
                for line in &first_run.notes {
                    eprintln!("fusor: {line}");
                }
            }
            if !loaded && !print {
                // Said only by a launch that got this far: one refused above never started.
                if first_chat {
                    for line in &first_run.notes {
                        eprintln!("{line}");
                    }
                }
                // A folder too broad to trust was told why before the chat's first screen
                // cleared it.
                if !args.no_trust {
                    first_run.notes.splice(0..0, first_run::broad_note(paths));
                }
            }
            if !print {
                // Error output said it before the chat's first screen cleared it.
                let warning = crate::trust_cmd::home_warning(paths);
                first_run.notes.splice(0..0, warning);
            }
            first_run.notes.extend(left_out);
            first_run.chosen_effort = picked_effort;
            if !print && let Some(note) = plan_notice {
                first_run.session_note(note);
            }
            for note in mode_note.into_iter().chain(moved_note) {
                first_run.session_note(note);
            }
            first_run.notes.extend(cost_lines);
            output.finish(&mut first_run);
            first_run
        },
    })
}

/// What a resume takes from the session's own log. `meta.json` keeps the first lead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recorded {
    /// The last lead in effect.
    pub lead: ModelRef,
    /// The last sidekick chosen in chat, or `none`.
    pub sidekick: Option<String>,
    /// It could not run at a later launch, which went on without it.
    pub sidekick_unavailable: bool,
    /// It is `none`, as picked before the session began.
    pub sidekick_at_start: bool,
    /// The last choice of critic, if one was recorded.
    pub critic: Option<String>,
}

fn task_names(tasks: &[TaskId]) -> Option<String> {
    let (last, rest) = tasks.split_last()?;
    let rest: Vec<_> = rest.iter().map(TaskId::to_string).collect();
    Some(match rest.as_slice() {
        [] => last.to_string(),
        _ => format!("{} and {last}", rest.join(", ")),
    })
}

/// Names the tasks a lead alone cannot finish or cancel. `recoverable` are those that
/// `--sidekick-model` would bring back the tools for, where the flag can delegate.
fn unfinished_note(tasks: &[TaskId], recoverable: Option<&[TaskId]>) -> Option<String> {
    let names = task_names(tasks)?;
    let (are, all) = match tasks {
        [_] => ("is", "it"),
        _ => ("are", "them"),
    };
    let mut note = format!("{names} {are} not finished, and delegation is off.");
    if let Some(some) = recoverable.and_then(task_names) {
        let them = if recoverable == Some(tasks) {
            all
        } else {
            &some
        };
        note.push_str(&format!(
            " Resume this session with --sidekick-model NAME to finish or cancel {them}."
        ));
    }
    Some(note)
}

/// Why a chat without a sidekick cannot keep None for a resume, as in "it holds for this chat
/// only, as ...". `flag_delegates` is whether `--sidekick-model` would bring delegation back.
fn none_held(recoverable: &[TaskId], flag_delegates: bool) -> Option<String> {
    let names = task_names(recoverable)?;
    let (are, them) = match recoverable {
        [_] => ("is", "it"),
        _ => ("are", "them"),
    };
    let mut why = format!("{names} {are} not finished.");
    if flag_delegates {
        why.push_str(&format!(
            " To keep None, resume with --sidekick-model NAME, finish or cancel {them}, then \
             choose None."
        ));
    }
    Some(why)
}

/// The record of an answer at launch that replaces the session's `last` sidekick, which cannot
/// run, with another or with none. `at_start` is for a pick made before a new session, which
/// replaces nothing.
fn sidekick_event(last: Option<ModelRef>, next: Option<ModelRef>, at_start: bool) -> LogEvent {
    let role = AgentRole::Sidekick;
    match next {
        None => LogEvent::RoleDisabled {
            role,
            from: last,
            unavailable: !at_start,
            at_start,
        },
        Some(to) => LogEvent::ModelSwitch {
            role,
            from: last,
            to,
            fusion: None,
            profile: None,
            prompt_tokens: 0,
            estimate_usd: None,
            confirmed: true,
        },
    }
}

impl Recorded {
    pub fn read(store: &SessionStore, id: &SessionId) -> Result<Self, u8> {
        let unreadable = |e: fusor_store::StoreError| {
            eprintln!("fusor: cannot read the log of session {id}: {e}");
            exit::FAILED
        };
        let log = store.read_log(id).map_err(unreadable)?;
        let lead = match fusor_tui::resume::last_lead(&log) {
            Some(lead) => lead.clone(),
            // It stopped before its first record.
            None => store.meta(id).map_err(unreadable)?.model,
        };
        let sidekick = fusor_tui::resume::last_sidekick(&log);
        Ok(Self {
            lead,
            sidekick_unavailable: sidekick.as_ref().is_some_and(|s| s.unavailable),
            sidekick_at_start: sidekick.as_ref().is_some_and(|s| s.at_start),
            sidekick: sidekick.map(|s| s.model.map_or("none".to_owned(), |m| m.to_string())),
            critic: critic::recorded(&log).map(str::to_owned),
        })
    }
}

/// Count the known log charges against the ceiling before a resumed task
/// can spend. A checkpoint discrepancy affects only the displayed estimate.
pub(crate) fn reopen(
    store: &SessionStore,
    id: &SessionId,
    prices: &PriceTable,
    meter: &SpendMeter,
    planned: Option<&Recorded>,
) -> Result<CreatedSession, u8> {
    let lead = CreatedSession::reopen(store, id).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    // Planning checks access before recovery. Another process could have
    // changed this session while a launch question was on screen.
    if let Some(planned) = planned {
        let now = Recorded::read(store, id)?;
        if now != *planned {
            let role = if now.lead != planned.lead {
                "lead"
            } else if now.critic != planned.critic {
                "critic"
            } else {
                "sidekick"
            };
            eprintln!("fusor: the session's {role} changed during launch. Resume again.");
            return Err(exit::USAGE);
        }
    }
    let (summary, partial) = stats::Summary::for_reopen(store, id, prices).map_err(|e| {
        eprintln!("fusor: cannot read the log of session {id}: {e}");
        exit::FAILED
    })?;
    if summary.total.cost_usd.is_none() {
        let why = summary
            .cost_issue
            .as_deref()
            .unwrap_or("the recorded costs overflowed");
        if meter.limit().is_some() {
            eprintln!(
                "fusor: session {id}'s earlier spend could not be established because {why}. \
                 You can resume without the budget cap by removing --max-budget-usd or the maxBudgetUsd setting."
            );
            return Err(exit::REFUSED);
        }
        eprintln!(
            "fusor: earlier spend is partly unknown because {why}. Counting the known costs."
        );
    }
    meter.charge(summary.known_usd);
    if partial {
        meter.mark_partial();
    }
    if summary.has_plan() {
        meter.mark_plan();
    }
    Ok(lead)
}

/// Check project and folder trust before discovery, reconciliation or model use.
fn resumable(
    store: &SessionStore,
    id: &SessionId,
    root: &std::path::Path,
    loaded: bool,
) -> Result<SessionMeta, String> {
    let meta = store
        .meta(id)
        .map_err(|_| format!("there is no session {id}"))?;
    if meta.parent.is_some() {
        return Err(format!(
            "session {id} is a sidekick's; resume its lead session instead"
        ));
    }
    let canonical =
        |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canonical(&meta.project_root) != canonical(root) {
        let path = fusor_tui::shown_safely(&meta.project_root.to_string_lossy());
        return Err(format!(
            "session {id} was started in {path}; resume it from there"
        ));
    }
    if let Some(reason) = fusor_tui::resume::folder_files_notice(store, id, loaded) {
        return Err(reason);
    }
    Ok(meta)
}

/// The terminal rig writes [hold, blocks], one assistant content block per request.
#[cfg(all(feature = "test-rig", debug_assertions))]
fn scripted_provider(path: &str, id: ProviderId, scanner: &Arc<Scanner>) -> Arc<dyn Provider> {
    use fusor_agent::{FakeProvider, HeldProvider, ScriptedTurn};
    use fusor_protocol::{ContentBlock, Message, Role, StopReason};

    let file = std::fs::File::open(path).expect("open the terminal rig script");
    let (hold, blocks): (bool, Vec<ContentBlock>) =
        serde_json::from_reader(file).expect("read the terminal rig script");
    let turns = blocks
        .into_iter()
        .map(|block| {
            let stop = match block {
                ContentBlock::ToolUse { .. } => StopReason::ToolUse,
                _ => StopReason::EndTurn,
            };
            Ok(ScriptedTurn {
                message: Message {
                    role: Role::Assistant,
                    content: vec![block],
                },
                usage: Default::default(),
                stop,
            })
        })
        .collect();
    let inner: Arc<dyn Provider> = if hold && id == ProviderId::Anthropic {
        Arc::new(HeldProvider::new(turns))
    } else {
        Arc::new(FakeProvider::new(turns).with_id(id))
    };
    Arc::new(ScanningProvider {
        inner,
        scanner: scanner.clone(),
    })
}

fn missing_key(provider: ProviderId) -> String {
    let (var, what) = key_var(provider);
    format!("set {var} to {what}, or run `fusor setup`")
}

/// Check before reading a print prompt, and again when building the client.
fn provider_key(provider: ProviderId, keys: &ProviderKeys) -> Result<&str, String> {
    if provider == ProviderId::Local {
        return Err(MissingProvider { provider }.to_string());
    }
    keys.get(provider).ok_or_else(|| missing_key(provider))
}

fn split_keys(
    selection: &Selection,
    opened: Option<&OpenedPlan>,
    keys: ProviderKeys,
    settings: &MergedSettings,
    scanner: &Arc<Scanner>,
) -> (ProviderKeys, Option<KeyProvider>, Option<PlanSource>) {
    let source = opened.map(|o| o.source.clone());
    let spare = key_provider(source.as_ref(), &keys, settings, scanner);
    let keys = if selection.uses_plan(ProviderId::OpenAi) {
        keys.without_openai()
    } else {
        keys
    };
    (keys, spare, source)
}

/// A launch without plan access must not keep another copy of the key.
pub(crate) fn key_provider(
    source: Option<&PlanSource>,
    keys: &ProviderKeys,
    settings: &MergedSettings,
    scanner: &Arc<Scanner>,
) -> Option<KeyProvider> {
    source?;
    let id = ProviderId::OpenAi;
    let key = SecretString::from(keys.get(id)?.to_owned());
    let base_url = settings.base_url(id.as_str());
    let scanner = scanner.clone();
    Some(Arc::new(move || {
        scanned_provider(id, base_url.clone(), key.clone(), false, &scanner)
    }))
}

const UNAVAILABLE: &str = "ChatGPT plan access is unavailable. Run fusor login.";
pub(crate) const PLAN_NOTICE: &str = "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.";
const PLAN_BUDGET: &str = "Your dollar budget does not count ChatGPT plan turns.";

fn prepare_clients(
    selection: &Selection,
    mut providers: Providers,
    used: Vec<ProviderId>,
    keys: &ProviderKeys,
    settings: &MergedSettings,
    scanner: &Arc<Scanner>,
) -> Result<Providers, String> {
    for id in used {
        match providers.get(id) {
            Ok(client) if client.access() == selection.payer(id) => {}
            Err(_) if !selection.uses_plan(id) => {
                providers = providers.with(configured_provider(id, keys, settings, scanner)?);
            }
            // Only the already checked client may supply plan access.
            _ => return Err(UNAVAILABLE.into()),
        }
    }
    Ok(providers)
}

/// Launch and a later change use the same keys, user settings and secret scanner.
fn configured_provider(
    provider: ProviderId,
    keys: &ProviderKeys,
    settings: &MergedSettings,
    scanner: &Arc<Scanner>,
) -> Result<Arc<dyn Provider>, String> {
    let key = SecretString::from(provider_key(provider, keys)?.to_owned());
    scanned_provider(
        provider,
        settings.base_url(provider.as_str()),
        key,
        settings.openrouter_zdr(),
        scanner,
    )
}

fn scanned_provider(
    provider: ProviderId,
    base_url: Option<Url>,
    key: SecretString,
    zdr: bool,
    scanner: &Arc<Scanner>,
) -> Result<Arc<dyn Provider>, String> {
    let inner = build_provider(provider, base_url, key, zdr).map_err(|e| e.to_string())?;
    Ok(Arc::new(ScanningProvider {
        inner,
        scanner: scanner.clone(),
    }))
}

/// The client for `provider` at `base_url`, or at the provider's own endpoint when no
/// `providers.<provider>.baseUrl` is set. `zdr` is OpenRouter's zero-data-retention switch.
pub(crate) fn build_provider(
    provider: ProviderId,
    base_url: Option<Url>,
    key: SecretString,
    zdr: bool,
) -> Result<Arc<dyn Provider>, MissingProvider> {
    let url = |default: &str| {
        base_url
            .clone()
            .unwrap_or_else(|| Url::parse(default).expect("the default URL parses"))
    };
    match provider {
        ProviderId::Anthropic => Ok(Arc::new(AnthropicProvider::new(url(DEFAULT_BASE_URL), key))),
        ProviderId::OpenAi => Ok(Arc::new(OpenAiProvider::new(
            url(DEFAULT_OPENAI_BASE_URL),
            key,
        ))),
        ProviderId::OpenRouter => Ok(Arc::new(OpenRouterProvider::new(
            url(DEFAULT_OPENROUTER_BASE_URL),
            key,
            zdr,
        ))),
        ProviderId::Local => Err(MissingProvider { provider }),
    }
}

/// The `-p` prompt: as given, or read from stdin when it is not given and stdin is not a
/// terminal. Refused when empty.
fn print_prompt(given: Option<String>) -> Result<String, u8> {
    let prompt = match given {
        Some(p) => p,
        None if !std::io::stdin().is_terminal() => {
            let mut buf = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("fusor: reading the prompt from stdin: {e}");
                return Err(exit::USAGE);
            }
            buf
        }
        None => String::new(),
    };
    if prompt.trim().is_empty() {
        eprintln!("fusor: no prompt: give it after -p or on stdin");
        return Err(exit::USAGE);
    }
    Ok(prompt)
}

#[cfg(test)]
pub(crate) mod tests {
    mod chat_roles;
    mod critic_clients;
    mod held;
    mod last_sidekick;
    mod skills;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use clap::Parser;
    use fusor_agent::{FakeProvider, ScriptedTurn, Session};
    use fusor_config::{ConfigPaths, StdFs, load_settings};
    use fusor_protocol::{CacheIntent, ContentBlock, ErrorClass, Message, ProviderId, Role};
    use fusor_provider::ModelRequest;
    use serde_json::json;
    use tempfile::TempDir;
    use wiremock::MockServer;

    use super::*;

    // The launch fixtures have no terminal, even when testing interactive mode.
    async fn prepare_in(process: Process, args: &RunArgs, kind: LaunchMode) -> Result<Launch, u8> {
        super::prepare_in(process, args, kind, None).await
    }

    async fn prepare_resuming(
        process: Process,
        args: &RunArgs,
        kind: LaunchMode,
        resume: Option<SessionId>,
    ) -> Result<Launch, u8> {
        super::prepare_resuming(process, args, kind, resume, None).await
    }

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        run: RunArgs,
    }

    fn args(argv: &[&str]) -> RunArgs {
        Cli::parse_from(std::iter::once("fusor").chain(argv.iter().copied())).run
    }

    /// A trusted-for-the-run git repo with one commit, a Fusor home and a tasks root, each
    /// in its own temporary directory, and a launch environment that points at them.
    pub(crate) struct Fixture {
        home: TempDir,
        repo: TempDir,
        tasks: TempDir,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let f = Self {
                home: TempDir::new().unwrap(),
                repo: TempDir::new().unwrap(),
                tasks: TempDir::new().unwrap(),
            };
            let repo = f.repo_path();
            fs::write(repo.join("README.md"), "hello\n").unwrap();
            for argv in [
                &["init", "-q", "-b", "main"][..],
                &["add", "-A"],
                &["commit", "-q", "-m", "first"],
            ] {
                let out = Command::new("git")
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .env("HOME", f.home.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_AUTHOR_NAME", "Fixture")
                    .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
                    .env("GIT_COMMITTER_NAME", "Fixture")
                    .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
                    .current_dir(&repo)
                    .args(argv)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "git {argv:?}: {out:?}");
            }
            f
        }

        fn repo_path(&self) -> std::path::PathBuf {
            fs::canonicalize(self.repo.path()).unwrap()
        }

        pub(crate) fn process(&self) -> Process {
            let path = |p: &Path| fs::canonicalize(p).unwrap().display().to_string();
            let env = BTreeMap::from([
                ("HOME".to_owned(), path(self.home.path())),
                ("FUSOR_TASKS_DIR".to_owned(), path(self.tasks.path())),
                ("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()),
                // Never sent: nothing here makes a request.
                (
                    "ANTHROPIC_API_KEY".to_owned(),
                    "test-key-not-a-real-one".to_owned(),
                ),
            ]);
            let fs = StdFs::new(&env);
            let paths = ConfigPaths::from_env(&env, &self.repo_path(), &fs);
            Process { env, fs, paths }
        }
    }

    use crate::access::{
        SignIn, Snapshot,
        tests::{scripted, signed_in},
    };

    use crate::launch_plan::Prompts;
    use crate::login::{LoginArgs, LoginContext};
    use crate::setup::{KeyOutcome, KeyStep};
    use fusor_tui::ask::{Answer, Question};

    // Exercise assemble without owning a terminal. The local issuer supplies
    // the exchange, and the gate tests count every attempt to get that far.
    struct Screen<L> {
        login: L,
        bare: bool,
        first: bool,
        stderr: bool,
        folder: first_run::Folder,
        models: crate::held::Held,
        questions: Vec<Question>,
        answer: Option<usize>,
        /// The answer to the model screen, as `defaults::tests::pressed` takes it.
        keys: &'static str,
        screens: Vec<String>,
        logins: usize,
        reads: usize,
    }

    impl<L> Screen<L> {
        fn new(login: L) -> Self {
            Self {
                login,
                bare: true,
                first: true,
                stderr: true,
                folder: first_run::Folder::Without,
                models: Default::default(),
                questions: Vec::new(),
                answer: None,
                keys: "x",
                screens: Vec::new(),
                logins: 0,
                reads: 0,
            }
        }

        fn starts(&self) -> Vec<&Question> {
            self.questions
                .iter()
                .filter(|q| {
                    q.text
                        .iter()
                        .any(|line| line == "How would you like to start?")
                })
                .collect()
        }
    }

    impl<L> crate::setup::KeyIo for Screen<L> {
        fn ask(&mut self, _: &str) -> Option<String> {
            Some(SWITCH_KEY.into())
        }
        fn check(&mut self, _: ProviderId, key: &str) -> crate::setup::KeyCheck {
            assert_eq!(key, SWITCH_KEY);
            Ok(None)
        }
    }

    impl<L> Prompts for &mut Screen<L> {
        async fn question(&mut self, q: Question) -> Answer {
            self.questions.push(q);
            match self.answer {
                None => Answer::Esc,
                Some(row) if self.questions.len() == 1 => Answer::Row(row),
                Some(_) => Answer::Row(0),
            }
        }
        async fn pick_models(
            &mut self,
            models: fusor_tui::FirstScreen<'_>,
        ) -> fusor_tui::FirstAnswer {
            let (screen, answer) = crate::defaults::tests::pressed(models, self.keys);
            self.screens.push(screen);
            answer
        }
        fn models(&self) -> &crate::held::Held {
            &self.models
        }
        async fn keys(
            &mut self,
            dir: &Path,
            _: &MergedSettings,
            step: KeyStep,
        ) -> Result<KeyOutcome, u8> {
            self.reads += 1;
            let (KeyStep::Start(_) | KeyStep::One(_)) = step else {
                return Err(exit::USAGE);
            };
            Ok(crate::setup::key_step(
                *self,
                (&Default::default(), &Default::default()),
                step,
                dir,
                false,
                false,
                true,
            ))
        }
    }

    impl<L> LaunchPrompts for &mut Screen<L>
    where
        L: AsyncFnMut(LoginArgs, &LoginContext<'_>) -> Result<(String, SessionStore), u8>,
    {
        fn folder(&self) -> Option<first_run::Folder> {
            Some(self.folder.clone())
        }
        fn first_chat(&self) -> bool {
            self.first
        }
        fn bare(&self) -> bool {
            self.bare
        }
        fn stderr_terminal(&self) -> bool {
            self.stderr
        }
        fn hand_over(&self) {}
        async fn login(
            &mut self,
            args: LoginArgs,
            ctx: &LoginContext<'_>,
        ) -> Result<(String, SessionStore), u8> {
            self.logins += 1;
            (self.login)(args, ctx).await
        }
    }

    pub(crate) async fn first_launch(
        mut p: Process,
        backend: &dyn access::Backend,
        login: impl AsyncFnMut(LoginArgs, &LoginContext<'_>) -> Result<(String, SessionStore), u8>,
    ) -> Result<Launch, u8> {
        p.env.insert("TERM".into(), "xterm".into());
        let mut io = Screen::new(login);
        io.answer = Some(0);
        io.keys = "s";
        let result = prepare_access(
            p,
            &args(&[]),
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |p, settings, keys, scanner| {
                access::with_backend(
                    &p.paths,
                    keys,
                    scanner,
                    None,
                    settings.openai_settings(),
                    Some(backend),
                )
            },
            Some(backend),
        )
        .await;
        assert_eq!((io.starts().len(), io.logins, io.reads), (1, 1, 0));
        result
    }

    async fn unexpected_login(
        _: LoginArgs,
        _: &LoginContext<'_>,
    ) -> Result<(String, SessionStore), u8> {
        panic!("unexpected sign-in")
    }

    #[tokio::test]
    async fn existing_access_skips_the_start_screen() {
        use crate::credentials::{self, Keys};
        let f = Fixture::new();
        let dir = f.process().paths.fusor_dir;
        fs::create_dir_all(&dir).unwrap();
        for id in crate::setup::PROVIDERS {
            for (env, file) in [(true, false), (false, true), (true, true)] {
                let mut p = f.process();
                p.env.insert("TERM".into(), "xterm".into());
                p.env.remove("ANTHROPIC_API_KEY");
                if env {
                    p.env.insert(key_var(id).0.into(), SWITCH_KEY.into());
                }
                if file {
                    credentials::store(&dir, &Keys([(id, DEPLOY.into())].into())).unwrap();
                }
                let mut io = Screen::new(unexpected_login);
                let _ = prepare_access(
                    p,
                    &args(&[]),
                    LaunchMode::Interactive,
                    None,
                    Some(&mut io),
                    |_, _, keys, scanner| {
                        assert_eq!(keys.get(id), Some(if env { SWITCH_KEY } else { DEPLOY }));
                        if file {
                            assert!(!scanner.known_hits(DEPLOY).is_empty());
                        }
                        Ok(scripted(Snapshot::missing(), id == ProviderId::OpenAi, &[]))
                    },
                    None,
                )
                .await;
                assert_eq!((io.starts().len(), io.logins, io.reads), (0, 0, 0));
                if file {
                    fs::remove_file(credentials::path(&dir)).unwrap();
                }
            }
        }

        for (auth, spare, gateway, ended, list_fails) in [
            ("", false, false, false, false),
            ("", true, false, false, false),
            ("apiKey", false, false, false, false),
            ("chatgpt", true, false, false, false),
            ("", false, true, false, false),
            ("", false, false, false, true),
            ("", true, false, true, false),
        ] {
            let mut p = f.process();
            p.env.remove("ANTHROPIC_API_KEY");
            p.env.insert("TERM".into(), "xterm".into());
            if spare {
                p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            }
            let mut home = json!({});
            if !auth.is_empty() {
                home["auth"] = auth.into();
            }
            if gateway {
                home["baseUrl"] = "http://127.0.0.1:1".into();
            }
            fs::write(
                dir.join("settings.json"),
                json!({"providers":{"openai":home}}).to_string(),
            )
            .unwrap();
            let mut io = Screen::new(unexpected_login);
            let result = prepare_access(
                p,
                &args(&[]),
                LaunchMode::Interactive,
                None,
                Some(&mut io),
                |_, settings, _, _| {
                    let mut record = signed_in();
                    if ended {
                        record.state = SignIn::Ended;
                    }
                    let selected =
                        access::select(None, settings.openai_settings(), Ok(record), spare)
                            .unwrap();
                    if list_fails {
                        // The list contains no safe model ID, so the check fails.
                        Ok(scripted(signed_in(), spare, &["invalid name"]))
                    } else if auth.is_empty() && !gateway && !ended {
                        Ok(scripted(signed_in(), spare, &["gpt-6-luna"]))
                    } else {
                        Ok(selected)
                    }
                },
                None,
            )
            .await;
            assert_eq!((io.starts().len(), io.logins), (0, 0));
            if ended || list_fails || gateway {
                assert!(io.questions.is_empty());
                assert_eq!(result.err(), Some(exit::USAGE));
            }
        }
        let mut p = f.process();
        p.env.insert("TERM".into(), "xterm".into());
        fs::write(dir.join("settings.json"), r#"{"lead":{"model":"anthropic:claude-opus-5-5"},"sidekick":{"model":"openai:gpt-6-luna"}}"#).unwrap();
        let mut io = Screen::new(unexpected_login);
        io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
        let run = prepare_access(
            p,
            &args(&[]),
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await
        .unwrap();
        assert_solo_launch(run, "OPENAI_API_KEY").await;
        assert_eq!(
            (io.questions.len(), io.starts().len(), io.logins),
            (0, 0, 0)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lead_replacement_question_keeps_the_sidekicks_fallback_and_reason() {
        let f = cost_fixture(
            json!({"lead":{"model":"astra"}}),
            json!({"sidekick":{"model":"sonnet"}}),
        );
        fs::write(
            f.repo_path().join(".fusor/settings.local.json"),
            r#"{"sidekick":{"model":"claude-unpriced"}}"#,
        )
        .unwrap();
        let mut p = f.process();
        p.env.insert("TERM".into(), "xterm".into());
        let mut io = Screen::new(unexpected_login);
        io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
        io.answer = Some(0);
        let run = prepare_access(
            p,
            &args(&[]),
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await
        .unwrap();
        assert_eq!(io.questions.len(), 1);
        assert_eq!(run.sidekick().as_ref().unwrap().model, "claude-sonnet-5-5");
        let notice = "claude-unpriced from .fusor/settings.local.json has no price. Using Sonnet 5.5 from .fusor/settings.json.";
        assert_eq!(run.first_run.role_notes.matches(notice).count(), 1);
        assert_eq!(
            run.role_lines.matches(notice).count(),
            1,
            "{}",
            run.role_lines
        );
        run.cancel.cancel();
    }

    /// What the model screen settles is what the chat's roles start with, saved or not.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_critic_and_an_effort_picked_before_the_chat_are_in_force_in_it() {
        for (answer, saved) in [("!", true), ("s", false)] {
            let f = Fixture::new();
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            let settings = p.paths.fusor_dir.join("settings.json");
            let mut io = Screen::new(unexpected_login);
            io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
            // Auto as the critic, then high.
            io.keys = if saved { ">>v >u !" } else { ">>v >u s" };
            let run = prepare_access(
                p,
                &args(&[]),
                LaunchMode::Interactive,
                None,
                Some(&mut io),
                |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
                None,
            )
            .await
            .unwrap();
            assert_eq!(io.screens.len(), 1, "{answer}");
            assert_eq!(run.cfg.effort, Effort::High);
            assert_eq!(run.first_run.chosen_effort, Some(Effort::High));
            let sidekick = run.sidekick().unwrap();
            let pair = (run.pair)(&run.cfg.model, &sidekick);
            assert_eq!(pair.sidekick_effort, Effort::High);
            let sup = run.sup.as_ref().unwrap();
            assert_eq!(sup.sidekick_effort(), Effort::High);
            let fusor_tui::CriticChoice::Active(critic) = &run.critic else {
                panic!("no critic");
            };
            assert_eq!(critic.model.model, "claude-fable-5-2");
            assert_eq!(settings.exists(), saved);
            let notes = run.first_run.notes.join("\n");
            assert_eq!(notes.contains("Saved to "), saved, "{notes}");
            run.cancel.cancel();
        }
    }

    /// A launch in a trusted folder with the Anthropic key alone.
    async fn asked<L>(
        f: &Fixture,
        flags: &[&str],
        resume: Option<SessionId>,
        io: &mut Screen<L>,
    ) -> Launch
    where
        L: AsyncFnMut(LoginArgs, &LoginContext<'_>) -> Result<(String, SessionStore), u8>,
    {
        asked_with(f.process(), flags, resume, io).await.unwrap()
    }

    /// The same with the keys of this process.
    async fn asked_with<L>(
        p: Process,
        flags: &[&str],
        resume: Option<SessionId>,
        io: &mut Screen<L>,
    ) -> Result<Launch, u8>
    where
        L: AsyncFnMut(LoginArgs, &LoginContext<'_>) -> Result<(String, SessionStore), u8>,
    {
        asked_as(p, &args(flags), resume, io).await
    }

    /// The same with one set of flags for all the chats of a run, as `tui_cmd` keeps it.
    async fn asked_as<L>(
        mut p: Process,
        args: &RunArgs,
        resume: Option<SessionId>,
        io: &mut Screen<L>,
    ) -> Result<Launch, u8>
    where
        L: AsyncFnMut(LoginArgs, &LoginContext<'_>) -> Result<(String, SessionStore), u8>,
    {
        p.env.insert("TERM".into(), "xterm".into());
        io.folder = first_run::unattended(&p, &super::tests::args(&["--trust"])).unwrap();
        let kind = LaunchMode::Interactive;
        let key = p.env.contains_key("OPENAI_API_KEY");
        let select = |_: &_, _: &_, _: &_, _: &_| Ok(scripted(Snapshot::missing(), key, &[]));
        prepare_access(p, args, kind, resume, Some(&mut *io), select, None).await
    }

    /// Picks made with `s` hold for the run's new sessions. One it resumes keeps its own
    /// critic, or takes it from settings, as it does the effort.
    #[tokio::test(flavor = "multi_thread")]
    async fn picks_for_one_run_leave_a_resumed_sessions_own_critic() {
        let f = Fixture::new();
        let mut ids = Vec::new();
        // The last session's lead is the critic that Auto picks below.
        for flags in [
            &["--model", "opus", "--critic-model", "none"][..],
            &["--model", "opus"],
            &["--model", "fable"],
        ] {
            let flags = [flags, &["--no-delegate"]].concat();
            let run = asked(&f, &flags, None, &mut Screen::new(unexpected_login)).await;
            let store = run.store.clone();
            let session = Session::new(run.deps, run.cfg).unwrap();
            ids.push(*session.id());
            drop(session);
            wait_for_lead_lock(&store, ids.last().unwrap()).await;
        }
        let mut io = Screen::new(unexpected_login);
        // Auto as the critic, then high.
        io.keys = ">>v >u s";
        asked(&f, &[], None, &mut io).await.cancel.cancel();
        io.first = false;
        let resumes = ids.iter().copied().map(Some);
        for resume in resumes.chain([None]) {
            let run = asked(&f, &["--no-delegate"], resume, &mut io).await;
            let reviews = resume.is_none();
            assert_eq!(run.critic.active().is_some(), reviews, "{resume:?}");
            let effort = [Effort::Medium, Effort::High][usize::from(reviews)];
            assert_eq!(run.cfg.effort, effort, "{resume:?}");
            let store = run.store.clone();
            let session = Session::new(run.deps, run.cfg).unwrap();
            let id = *session.id();
            drop(session);
            wait_for_lead_lock(&store, &id).await;
            let log = store.read_log(&id).unwrap();
            let picked = |c: &str| c != "none";
            assert_eq!(critic::recorded(&log).is_some_and(picked), reviews);
        }
        assert_eq!(io.screens.len(), 1);
        assert!(io.questions.is_empty());
    }

    /// `/model save` writes None only when it was picked in the chat.
    #[tokio::test(flavor = "multi_thread")]
    async fn none_picked_before_the_chat_is_not_one_picked_in_it() {
        for keys in [">vv !", ">vv s"] {
            let f = Fixture::new();
            let mut io = Screen::new(unexpected_login);
            io.keys = keys;
            let run = asked(&f, &[], None, &mut io).await;
            assert!(run.sidekick().is_none());
            assert!(!run.none_chosen);
            let settings = f.process().paths.fusor_dir.join("settings.json");
            let saved = fs::read_to_string(settings).unwrap_or_default();
            assert_eq!(saved.contains(r#""none""#), keys.ends_with('!'), "{saved}");
            run.cancel.cancel();
        }
    }

    #[tokio::test]
    async fn a_start_key_rejoins_with_fresh_access_and_cannot_switch_to_a_new_plan() {
        struct AfterKey(bool);
        impl access::Backend for AfterKey {
            fn snapshot(&self, _: &Path, scanner: &Scanner) -> Result<Snapshot, String> {
                assert!(!scanner.known_hits(SWITCH_KEY).is_empty());
                Ok(if self.0 {
                    signed_in()
                } else {
                    Snapshot::missing()
                })
            }
            fn open_plan(
                &self,
                _: &Path,
                _: &Arc<Scanner>,
                _: &str,
                _: bool,
            ) -> Result<OpenedPlan, String> {
                panic!("the key answer did not choose a plan")
            }
        }

        let f = Fixture::new();
        for (row, id) in crate::setup::PROVIDERS.into_iter().enumerate() {
            for changed in [false, true] {
                let mut p = f.process();
                p.env.remove("ANTHROPIC_API_KEY");
                p.env.insert("TERM".into(), "xterm".into());
                let dir = p.paths.fusor_dir.clone();
                let settings = dir.join("settings.json");
                let mut io = Screen::new(unexpected_login);
                io.answer = Some(row + 1);
                io.keys = "!";
                let result = prepare_access(
                    p,
                    &args(&[]),
                    LaunchMode::Interactive,
                    None,
                    Some(&mut io),
                    |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
                    Some(&AfterKey(changed)),
                )
                .await;
                assert_eq!((io.starts().len(), io.reads, io.logins), (1, 1, 0));
                if changed {
                    assert_eq!(result.err(), Some(exit::USAGE));
                    assert_eq!((io.questions.len(), io.screens.len()), (1, 0));
                    assert!(!settings.exists());
                } else {
                    let run = result.unwrap();
                    assert_eq!(run.cfg.model.provider, id);
                    assert_eq!((io.questions.len(), io.screens.len()), (1, 1));
                    assert!(!run.deps.scanner.unwrap().known_hits(SWITCH_KEY).is_empty());
                    fs::remove_file(&settings).unwrap();
                }
                fs::remove_file(crate::credentials::path(&dir)).unwrap();
                let p = f.process();
                assert_eq!(
                    reload_keys(&p, &mut keys_and_scanner(&p), Some(id)),
                    Err(exit::FAILED)
                );
            }
        }
    }

    #[tokio::test]
    async fn only_an_empty_bare_launch_asks() {
        let f = Fixture::new();
        let empty = || {
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            p.env.remove("ANTHROPIC_API_KEY");
            p
        };
        let dir = empty().paths.fusor_dir;
        fs::create_dir_all(&dir).unwrap();
        for case in [
            "missing",
            "none",
            "signed out",
            "ended",
            "client",
            "usage",
            "forced",
            "named",
            "key",
            "gateway",
            "unreadable settings",
            "invalid",
            "damaged",
            "flags",
            "print",
            "later",
            "stderr",
            "dumb",
            "empty term",
            "no term",
        ] {
            let mut p = empty();
            let mut io = Screen::new(unexpected_login);
            let mut record = Snapshot::missing();
            let mut settings = "{}";
            let mut flags = args(&[]);
            match case {
                "none" => record.state = SignIn::None,
                "signed out" => record.state = SignIn::SignedOut,
                "ended" => record.state = SignIn::Ended,
                "client" => {
                    record = signed_in();
                    record.usable_client = false;
                }
                "usage" => {
                    record = signed_in();
                    record.plan_usage = false;
                }
                "forced" => settings = r#"{"providers":{"openai":{"auth":"chatgpt"}}}"#,
                "named" => settings = r#"{"lead":{"model":"openai:gpt-6-luna"}}"#,
                "key" => settings = r#"{"providers":{"openai":{"auth":"apiKey"}}}"#,
                "gateway" => {
                    settings = r#"{"providers":{"openai":{"baseUrl":"http://127.0.0.1:1"}}}"#
                }
                "invalid" => settings = r#"{"providers":{"openai":{"auth":"invalid"}}}"#,
                "unreadable settings" => settings = "{",
                "flags" => {
                    io.bare = false;
                    flags = args(&["--trust"]);
                }
                "print" => flags = args(&["-p", "hi", "--no-delegate"]),
                "later" => io.first = false,
                "stderr" => io.stderr = false,
                "dumb" | "empty term" => {
                    p.env.insert(
                        "TERM".into(),
                        if case == "dumb" { "dumb" } else { "" }.into(),
                    );
                }
                "no term" => {
                    p.env.remove("TERM");
                }
                _ => {}
            }
            fs::write(dir.join("settings.json"), settings).unwrap();
            let kind = if case == "print" {
                LaunchMode::Print
            } else {
                LaunchMode::Interactive
            };
            let run = prepare_access(
                p,
                &flags,
                kind,
                None,
                Some(&mut io),
                |p, settings, _, _| {
                    let snapshot = if case == "damaged" {
                        Err("damaged".into())
                    } else {
                        Ok(record)
                    };
                    access::select(None, settings.openai_settings(), snapshot, false)
                        .map_err(|e| e.message(&p.paths))
                },
                None,
            )
            .await;
            assert_eq!(run.err(), Some(exit::USAGE), "{case}");
            assert_eq!(io.logins, 0);
            let old = matches!(case, "flags" | "dumb" | "empty term" | "no term" | "later");
            assert_eq!(io.reads, usize::from(old), "{case}");
            if old || matches!(case, "stderr" | "print" | "invalid" | "damaged") {
                assert!(io.starts().is_empty(), "{case}");
                continue;
            }
            let starts = io.starts();
            assert_eq!(starts.len(), 1, "{case}");
            let q = starts[0];
            assert_eq!(
                q.rows[2].not_offered.is_some(),
                matches!(case, "forced" | "ended" | "client" | "usage"),
                "{case}"
            );
            assert_eq!(
                q.rows[0].not_offered.as_deref(),
                match case {
                    "key" => Some("Your providers.openai.auth setting requires an API key."),
                    "gateway" => Some("Remove providers.openai.baseUrl to use a ChatGPT plan."),
                    "unreadable settings" => Some("Fix your Fusor settings before signing in."),
                    _ => None,
                },
                "{case}"
            );
            match case {
                "ended" | "client" => assert_eq!(q.text[0], "Your ChatGPT sign-in ended."),
                "usage" => assert_eq!(
                    q.text[0],
                    "ChatGPT hasn't granted plan usage. Continue with ChatGPT to ask again."
                ),
                _ => assert_eq!(q.text.len(), 1),
            }
        }
        assert!(!dir.join("store.json").exists());
        // Resume with the last lead but no keys. No first-run list.
        let (id, _) = started(&f, "--no-trust").await;
        let mut io = Screen::new(unexpected_login);
        let _ = prepare_access(
            empty(),
            &args(&[]),
            LaunchMode::Interactive,
            Some(id),
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await;
        assert!(io.starts().is_empty() && io.reads == 1);
    }

    pub(crate) fn scout_claim() -> JournalEntry {
        use fusor_protocol::task::{PlanRef, StepId, TaskEnvelope, TaskId};
        let task = TaskId(1);
        JournalEntry::TaskClaimed {
            role: None,
            task,
            envelope: TaskEnvelope {
                task_id: task,
                base_sha: None,
                plan_ref: PlanRef {
                    step: StepId(1),
                    version: 1,
                },
            },
            brief: serde_json::from_value(json!({
                "kind":"query","goal":"Read README.md","files":["README.md"],
                "constraints":[],"acceptance":[],"may_edit_tests":false,"capabilities":{},
                "budget":{"usd_cents":100,"wall_clock_s":60}
            }))
            .unwrap(),
        }
    }

    async fn interrupted_scout() -> (Fixture, SessionId) {
        use fusor_protocol::task::{TaskId, TaskState};
        let f = history_fixture("none");
        let id = delegated_session(&f, &[]).await;
        let p = f.process();
        let store = SessionStore::open(&p.paths.fusor_dir).unwrap();
        {
            let lock = store.lock_session(&id).unwrap().unwrap();
            store.journal_append(&lock, &scout_claim()).unwrap();
            store
                .journal_append(
                    &lock,
                    &JournalEntry::TaskMoved {
                        task: TaskId(1),
                        from: TaskState::Queued,
                        to: TaskState::Running,
                        event: "SlotFree".into(),
                        attempt: 0,
                        elapsed: None,
                    },
                )
                .unwrap();
        }
        (f, id)
    }

    #[tokio::test]
    async fn interrupted_scout_clock_stops_before_a_resumed_mode_change() {
        use fusor_protocol::task::TaskState;
        let (f, id) = interrupted_scout().await;
        let flags = args(&["--trust", "--permission-mode", "plan"]);
        let run = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        let journal = run.store.read_journal(&id).unwrap();
        let boundary = journal
            .iter()
            .position(|r| {
                matches!(
                    r.entry,
                    JournalEntry::ReconcileStarted
                        | JournalEntry::TaskMoved {
                            to: TaskState::Cancelled,
                            ..
                        }
                )
            })
            .unwrap();
        let mode = journal
            .iter()
            .position(|r| matches!(r.entry, JournalEntry::ModeChanged { .. }))
            .unwrap();
        assert!(
            boundary < mode,
            "the next replay would charge time while the session was closed"
        );
        run.cancel.cancel();
    }

    async fn check_solo_resume(fallback: bool) {
        use fusor_protocol::task::{TaskId, TaskState};
        let (f, id) = interrupted_scout().await;
        let p = f.process();
        let store = SessionStore::open(&p.paths.fusor_dir).unwrap();
        let flags = if fallback {
            fs::write(
                p.paths.fusor_dir.join("settings.json"),
                r#"{"sidekick":{"model":"openai:gpt-6-luna"}}"#,
            )
            .unwrap();
            args(&["--trust"])
        } else {
            args(&["--trust", "--no-delegate"])
        };
        // A second reopen must not record the same withdrawal twice.
        for _ in 0..2 {
            let run = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
                .await
                .unwrap();
            assert!(run.sup.is_none() && run.sidekick().is_none());
            assert!(
                run.delegation.contains(if fallback {
                    "OPENAI_API_KEY"
                } else {
                    "--no-delegate"
                }),
                "{}",
                run.delegation
            );
            assert!(store.lock_session(&id).unwrap().is_none());
            let entries: Vec<_> = store
                .read_journal(&id)
                .unwrap()
                .into_iter()
                .map(|r| r.entry)
                .collect();
            assert!(
                !fusor_supervisor::RunReport::from_journal(&entries, &[]).needs_you(),
                "{entries:?}"
            );
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| matches!(
                        e,
                        JournalEntry::ScoutChecked {
                            task: TaskId(1),
                            withdrawn: true,
                            ..
                        }
                    ))
                    .count(),
                1
            );
            assert!(entries.iter().any(|e| matches!(
                e,
                JournalEntry::TaskMoved {
                    from: TaskState::Running,
                    to: TaskState::Cancelled,
                    ..
                }
            )));
            assert_eq!(store.sessions().unwrap().sessions.len(), 1);
            assert!(!p.paths.fusor_dir.join("repos").exists());
            run.cancel.cancel();
            drop(run);
            wait_for_lead_lock(&store, &id).await;
        }
    }

    #[tokio::test]
    async fn solo_resume_closes_an_interrupted_scout() {
        check_solo_resume(false).await;
    }

    #[tokio::test]
    async fn solo_fallback_resume_closes_an_interrupted_scout() {
        check_solo_resume(true).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_plan_stop_precedes_resumed_work() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
        // No claim should be recovered or restarted under a plan that cannot run.
        let entry = scout_claim();
        store
            .journal_append(&store.lock_session(&id).unwrap().unwrap(), &entry)
            .unwrap();
        let before = store.read_journal(&id).unwrap();
        let mut ended = signed_in();
        ended.state = SignIn::Ended;
        for (choice, solo) in [
            (Ok(scripted(ended, true, &[])), false),
            (Ok(scripted(signed_in(), true, &["other"])), false),
            (Err("damaged record at the test path".into()), true),
        ] {
            let mut process = f.process();
            process
                .env
                .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let mut flags = args(&["--trust"]);
            flags.no_delegate = solo;
            flags.sidekick_model = (!solo).then(|| "luna".into());
            let result = prepare_with(
                process,
                &flags,
                LaunchMode::Interactive,
                Some(id),
                None,
                |_, _, _, _| choice,
            )
            .await;
            assert_eq!(result.err(), Some(2));
            assert_eq!(store.read_journal(&id).unwrap(), before);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn key_only_planning_is_equivalent() {
        let f = Fixture::new();
        let process = || {
            let mut p = f.process();
            p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            p
        };
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            for delegate in [true, false] {
                let flag = if delegate { "--land" } else { "--no-delegate" };
                let mut argv = vec!["--trust", "-p", "hi", flag];
                if delegate {
                    argv.push("hold");
                }
                let mut resume = None;
                for resuming in [false, true] {
                    let run = prepare_resuming(process(), &args(&argv), kind, resume)
                        .await
                        .unwrap();
                    assert_eq!(run.resumed, resuming);
                    assert_eq!(run.cfg.model.to_string(), "anthropic:claude-opus-5-5");
                    assert_eq!(
                        run.sidekick().as_ref().map(ToString::to_string),
                        delegate.then(|| "openai:gpt-6-luna".into())
                    );
                    assert_eq!(run.profile, "opus-luna@2/standard");
                    assert_eq!(run.sup.is_some(), delegate);
                    assert!(run.first_run.notes.is_empty());
                    let id = *run.deps.session.as_ref().unwrap().id();
                    let store = run.store.clone();
                    run.cancel.cancel();
                    drop(run);
                    wait_for_lead_lock(&store, &id).await;
                    resume = Some(id);
                }
                argv.extend(["--model", "local:unknown"]);
                assert_eq!(
                    prepare_in(process(), &args(&argv), kind).await.err(),
                    Some(2)
                );
            }
        }
    }

    #[tokio::test]
    async fn auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick() {
        let f = Fixture::new();
        let mut process = f.process();
        process
            .env
            .insert("OPENROUTER_API_KEY".into(), "fake-routed-key".into());
        let dir = &process.paths.fusor_dir;
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{"providers":{"openai":{"auth":"chatgpt"}}}"#,
        )
        .unwrap();
        let flags = args(&[
            "--trust",
            "-p",
            "hi",
            "--land",
            "hold",
            "--sidekick-model",
            "luna",
        ]);
        let missing = |_: &Process, s: &MergedSettings, _: &ProviderKeys, _: &Scanner| {
            Ok(access::select(None, s.openai_settings(), Ok(Snapshot::missing()), false).unwrap())
        };
        let stopped = prepare_with(process, &flags, LaunchMode::Print, None, None, missing).await;
        assert_eq!(stopped.err(), Some(exit::USAGE));
    }

    #[tokio::test]
    async fn a_sign_in_alone_needs_a_named_lead_and_no_delegation_in_print_mode() {
        let f = Fixture::new();
        for options in [
            &["--land", "hold"][..],
            &[
                "--land",
                "hold",
                "--model",
                "openai:gpt-6-luna",
                "--sidekick-model",
                "default",
            ],
            &["--no-delegate"],
        ] {
            let mut process = f.process();
            process.env.remove("ANTHROPIC_API_KEY");
            let flags = args(&[&["--trust", "-p", "hi"][..], options].concat());
            let result = prepare_with(
                process,
                &flags,
                LaunchMode::Print,
                None,
                None,
                |_, _, _, _| Ok(scripted(signed_in(), false, &["gpt-6-luna"])),
            )
            .await;
            assert_eq!(result.err(), Some(exit::USAGE));
        }
    }

    #[test]
    fn final_roles_are_checked_before_collecting_providers() {
        let s = scripted(signed_in(), true, &["listed"]);
        let model = |name: &str| ModelRef {
            provider: ProviderId::OpenAi,
            model: name.into(),
        };
        let (valid, bad) = (model("listed"), model("other"));
        for (lead, sidekick, role) in [(&bad, &valid, "lead"), (&valid, &bad, "sidekick")] {
            let result = checked_providers(&s, lead, Some(sidekick), None);
            assert_eq!(result.unwrap_err(), s.check_role(role, &bad).unwrap_err());
        }
        assert_eq!(
            checked_providers(&s, &valid, Some(&valid), None),
            Ok(vec![ProviderId::OpenAi])
        );
    }

    #[tokio::test]
    async fn a_plan_selection_blocks_the_key_builder_and_keeps_the_profile() {
        use ProviderId::OpenAi;
        let f = Fixture::new();
        for (direct, spare) in [(true, true), (false, true), (false, false)] {
            let mut p = f.process();
            if spare {
                p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            }
            let mut flags = args(&["--trust", "-p", "hi", "--no-delegate"]);
            let mut record = signed_in();
            if direct {
                flags.model = Some("openai:gpt-6-luna".into());
            } else if spare {
                record.state = SignIn::Ended;
            }
            let select = scripted(record, spare, &["gpt-6-luna"]);
            let run = prepare_with(p, &flags, LaunchMode::Print, None, None, |_, _, _, _| {
                Ok(select)
            })
            .await;
            if direct {
                assert_eq!(run.err(), Some(exit::USAGE));
            } else {
                let run = run.unwrap();
                assert_eq!(run.cfg.model.provider, ProviderId::Anthropic);
                assert_eq!(run.profile, "opus-luna@2/standard");
                assert!((run.providers.build)(OpenAi).is_err());
                run.cancel.cancel();
            }
        }
    }

    #[test]
    fn print_stops_give_the_plan_remedy_once() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--nocapture", "--test-threads=1", "--exact"])
            .arg("launch::tests::auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick")
            .arg("launch::tests::a_sign_in_alone_needs_a_named_lead_and_no_delegation_in_print_mode")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(!stderr.contains("set OPENAI_API_KEY"));
        let lines: Vec<_> = stderr
            .lines()
            .filter(|l| !l.starts_with("fusor: trusting "))
            .collect();
        assert_eq!(
            lines,
            [
                "fusor: With a ChatGPT plan alone, no default fusion can run. Name a lead with --model openai:gpt-6-luna and pass --no-delegate, or add an Anthropic key.",
                "fusor: openai:gpt-6-luna leads, but no default sidekick is available. Name one with --sidekick-model, or pass --no-delegate to run the lead alone.",
                "fusor: With a ChatGPT plan alone, no default fusion can run. Name a lead with --model openai:gpt-6-luna, or add an Anthropic key.",
                &format!("fusor: {}", access::stop_text(access::Stop::Missing, false)),
            ]
        );
    }

    const DEPLOY: &str = "fake-deployment-value-for-the-switch-scan";
    const SWITCH_KEY: &str = "fake-switch-api-key-only-for-tests";

    #[tokio::test]
    async fn a_plan_builder_has_no_openai_key() {
        use ProviderId::OpenAi;
        let f = Fixture::new();
        let mut p = f.process();
        p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
        let dir = &p.paths.fusor_dir;
        fs::create_dir_all(dir).unwrap();
        crate::credentials::store(
            dir,
            &crate::credentials::Keys([(OpenAi, DEPLOY.into())].into()),
        )
        .unwrap();
        let (settings, _) = load_settings(&p.paths, &p.fs, TrustState::Trusted, None);
        let source = OpenedPlan::for_key_test().await;
        for (record, opened) in [
            (signed_in(), Some(&source)),
            (signed_in(), None),
            (Snapshot::missing(), None),
        ] {
            let selection = scripted(record, true, &["gpt-6-luna"]);
            let (keys, scanner) = keys_and_scanner(&p);
            let (keys, spare, selected) = split_keys(&selection, opened, keys, &settings, &scanner);
            assert_eq!(spare.is_some(), opened.is_some());
            assert_eq!(selected.is_some(), opened.is_some());
            let direct = !selection.uses_plan(OpenAi);
            assert_eq!(keys.get(OpenAi), direct.then_some(SWITCH_KEY));
            assert_eq!(keys.available().contains(&OpenAi), direct);
            assert!(keys.get(ProviderId::Anthropic).is_some());
            for value in [SWITCH_KEY, DEPLOY] {
                assert_eq!(keys.secrets().contains(&("OPENAI_API_KEY", value)), direct);
                assert!(!scanner.known_hits(value).is_empty());
            }
            // A new caller on a cache miss doesn't even have to know about access.
            assert_eq!(
                configured_provider(OpenAi, &keys, &settings, &scanner).is_ok(),
                direct
            );
            let empty = Providers::new();
            assert_eq!(
                prepare_clients(&selection, empty, vec![OpenAi], &keys, &settings, &scanner)
                    .is_ok(),
                direct
            );
        }
        crate::headless::finish_plan(Some(source.source)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_selected_launch_builds_plan_access() {
        use std::os::unix::fs::DirBuilderExt;

        use crate::Command::{Login, Logout};
        assert!(access::installed().is_some());
        assert_eq!(fusor_store::SCHEMA_VERSION, 10);
        let parse = |argv: &[&str]| {
            crate::Cli::try_parse_from(std::iter::once("fusor").chain(argv.iter().copied()))
        };
        assert_eq!(
            parse(&["--help"]).err().unwrap().to_string(),
            include_str!("../tests/fixtures/closed-help.txt")
        );
        for (login, logout, option) in [
            (&["login"][..], &["logout"][..], false),
            (&["login", "--status"], &["logout", "--forget"], true),
        ] {
            assert!(matches!(parse(login).unwrap().command, Some(Login(a)) if a.status == option));
            assert!(
                matches!(parse(logout).unwrap().command, Some(Logout(a)) if a.forget == option)
            );
        }
        for form in [
            &["--openai-auth", "apiKey"][..],
            &["--openai-auth", "api-key", "login"],
            &["logout", "--openai-auth", "chatgpt"],
            &["login", "--device"],
        ] {
            assert_eq!(parse(form).err().unwrap().exit_code(), 2);
        }

        let f = Fixture::new();
        let dir = f.process().paths.fusor_dir;
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let file = dir.join("chatgpt-auth.json");
        let ended = json!({
            "version": 1, "issuer": "https://auth.openai.com", "state": "ended",
            "account": {"sub": "fake-user", "email": null}, "clients": {},
            "pending_client": null, "plan_usage": true, "notice_shown": false, "tokens": null
        })
        .to_string();
        crate::credentials::write_whole(&file, ended.as_bytes(), 0o600).unwrap();
        let key_setting = r#"{"providers":{"openai":{"auth":"apiKey"}}}"#;
        let project = f.repo_path().join(".fusor");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("settings.json"), key_setting).unwrap();
        let process = || {
            let mut process = f.process();
            process
                .env
                .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            process
        };
        for mode in [LaunchMode::Interactive, LaunchMode::Print] {
            let flags = args(&[
                "-p",
                "hi",
                "--trust",
                "--no-delegate",
                "--model",
                "openai:gpt-6-luna",
            ]);
            // A trusted folder's choice cannot override an ended sign-in.
            assert_eq!(prepare_in(process(), &flags, mode).await.err(), Some(2));
            let other = args(&["-p", "hi", "--trust", "--no-delegate"]);
            let dormant = prepare_in(process(), &other, mode).await.unwrap();
            let Launch { plan: blocked, .. } = dormant;
            assert!(blocked.is_none() && dormant.openai_key.is_none());
            assert!((dormant.providers.build)(ProviderId::OpenAi).is_err());
            let mut flags = flags;
            flags.openai_auth = args(&["--openai-auth", "api-key"]).openai_auth;
            let launch = prepare_in(process(), &flags, mode).await.unwrap();
            assert_eq!(launch.deps.provider.id(), ProviderId::OpenAi);
            let Launch {
                plan: source,
                openai_key,
                ..
            } = launch;
            assert!(source.is_none() && openai_key.is_none());
            assert_eq!(fs::read_to_string(&file).unwrap(), ended);
        }
        let mut solo = process();
        solo.env.remove("ANTHROPIC_API_KEY");
        let settings = dir.join("settings.json");
        fs::write(&settings, key_setting).unwrap();
        let flags = args(&["--trust", "--no-delegate", "--model", "openai:gpt-6-luna"]);
        let keyed = prepare_in(solo, &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert_eq!(
            keyed.deps.provider.access(),
            fusor_provider::Access::Metered
        );
        let mut forced = flags;
        forced.openai_auth = args(&["--openai-auth", "chatgpt"]).openai_auth;
        let run = prepare_in(process(), &forced, LaunchMode::Interactive).await;
        assert_eq!(run.err(), Some(2));
        assert_eq!(fs::read_to_string(settings).unwrap(), key_setting);
        assert_eq!(fs::read_to_string(&file).unwrap(), ended);
    }

    #[test]
    fn a_repository_cannot_choose_the_access() {
        use std::os::unix::fs::DirBuilderExt;

        use crate::credentials::{self, Keys};

        let f = Fixture::new();
        let mut process = f.process();
        let paths = &mut process.paths;
        paths.fusor_dir = f.home.path().join("custom-fusor-home");
        let managed = f.home.path().join("managed");
        paths.managed_dir = Some(managed.clone());
        let flag = paths.cwd.join("settings-flag.json");
        for file in fusor_config::PROJECT_SETTINGS_FILES
            .map(|(_, rel)| paths.project_root.join(rel))
            .into_iter()
            .chain([
                managed.join("managed-settings.json"),
                paths.claude_dir.join("settings.json"),
                flag.clone(),
            ])
        {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let injected = json!({
                "providers": {"openai": {"apiKey":"fake-folder", "auth":"chatgpt"}},
                "env": {"OPENAI_API_KEY":"fake-env"}, "apiKeyHelper":"fake-helper"
            });
            fs::write(file, injected.to_string()).unwrap();
        }
        let dir = paths.fusor_dir.clone();
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        for trust in [TrustState::Trusted, TrustState::Untrusted] {
            let (settings, _) = load_settings(&process.paths, &process.fs, trust, Some(&flag));
            for (stored, env, expected) in [
                ("", "", None),
                ("fake-stored", "", Some("fake-stored")),
                ("fake-stored", SWITCH_KEY, Some(SWITCH_KEY)),
            ] {
                credentials::store(&dir, &Keys([(ProviderId::OpenAi, stored.into())].into()))
                    .unwrap();
                process.env.insert("OPENAI_API_KEY".into(), env.into());
                let (keys, _) = keys_and_scanner(&process);
                let key = keys.get(ProviderId::OpenAi);
                assert_eq!(key, expected);
                let selected = crate::access::select(
                    None,
                    settings.openai_settings(),
                    Ok(crate::access::Snapshot::missing()),
                    key.is_some(),
                )
                .unwrap();
                assert_eq!(
                    selected.access,
                    expected.map(|_| crate::access::Access::ApiKey)
                );
            }
        }
    }

    #[tokio::test]
    async fn key_only_scanners_keep_both_key_sources_out_of_the_picker() {
        use crate::credentials::{Keys, store};
        let f = Fixture::new();
        let mut p = f.process();
        let mut run = prepare_in(
            p,
            &args(&["--trust", "--no-delegate"]),
            LaunchMode::Interactive,
        )
        .await
        .unwrap();
        run.deps.provider = fake_lead(1);
        Session::new(run.deps, run.cfg)
            .unwrap()
            .run(format!("hello {DEPLOY} {SWITCH_KEY}"), run.cancel)
            .await;
        p = f.process();
        p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
        store(
            &p.paths.fusor_dir,
            &Keys([(ProviderId::OpenAi, DEPLOY.into())].into()),
        )
        .unwrap();
        let (_, scanner) = keys_and_scanner(&p);
        let choices = fusor_tui::resume::choices(
            &run.store,
            &p.paths.project_root,
            &scanner,
            &run.prices,
            None,
            true,
        );
        let prompt = &choices[0].prompt;
        assert!(
            prompt.starts_with("hello ")
                && !prompt.contains(DEPLOY)
                && !prompt.contains(SWITCH_KEY)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_launch_builds_no_key_provider() {
        for (lead, sidekick) in [
            ("openai:gpt-6-luna", None),
            ("anthropic:claude-opus-5-5", Some("openai:gpt-6-luna")),
        ] {
            let f = Fixture::new();
            let mut process = f.process();
            process
                .env
                .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let mut argv = vec!["--trust", "--model", lead];
            if let Some(model) = sidekick {
                argv.extend(["--sidekick-model", model]);
            } else {
                argv.push("--no-delegate");
            }
            let launch = prepare_in(process, &args(&argv), LaunchMode::Interactive)
                .await
                .unwrap();
            assert_eq!(launch.cfg.model.to_string(), lead);
            assert_eq!(
                launch
                    .sidekick()
                    .as_ref()
                    .map(ToString::to_string)
                    .as_deref(),
                sidekick
            );
            assert!(launch.openai_key.is_none());
            let Launch { plan: source, .. } = launch;
            assert!(source.is_none());
        }
    }

    /// Only Anthropic is needed at launch, even when another key is available.
    async fn switch_launch(
        f: &Fixture,
        key: Option<ProviderId>,
        providers: serde_json::Value,
    ) -> Launch {
        let mut process = f.process();
        process.env.insert("DEPLOY_TOKEN".into(), DEPLOY.into());
        if let Some(id) = key {
            process.env.insert(key_var(id).0.into(), SWITCH_KEY.into());
        }
        let dir = &process.paths.fusor_dir;
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            json!({"providers":providers}).to_string(),
        )
        .unwrap();
        let flags = args(&[
            "--trust",
            "--no-delegate",
            "--model",
            "anthropic:claude-opus-5-5",
        ]);
        let launch = prepare_in(process, &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert_eq!(launch.deps.provider.id(), ProviderId::Anthropic);
        assert!(launch.sidekick().is_none());
        launch
    }

    fn switch_request(model: &str, text: &str) -> ModelRequest {
        ModelRequest {
            model: model.into(),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: text.into(),
                    extra: Default::default(),
                }],
            }],
            origins: vec![None],
            system: vec![],
            tools: vec![],
            max_tokens: 100,
            effort: Effort::Medium,
            cache_intent: CacheIntent::Short,
            session_key: None,
        }
    }

    #[tokio::test]
    async fn a_provider_built_at_the_switch_scans_its_requests_for_secrets() {
        let f = Fixture::new();
        let server = MockServer::start().await;
        let launch = switch_launch(
            &f,
            Some(ProviderId::OpenAi),
            json!({"openai":{"baseUrl":server.uri()}}),
        )
        .await;
        let client = (launch.providers.build)(ProviderId::OpenAi).unwrap();
        let req = switch_request("gpt-6-luna", &format!("deploy with {DEPLOY}"));
        let error = client.stream(&req).await.err().unwrap();
        assert_eq!(error.class, ErrorClass::Invalid);
        assert_eq!(error.status, None);
        assert!(error.message.starts_with("the request was not sent"));
        assert!(error.message.contains("DEPLOY_TOKEN"));
        assert!(!error.message.contains(DEPLOY));
        // The sign-in teaches the launch's scanner its tokens after launch. A client built
        // earlier must refuse them too: it holds that scanner, not one made from the same
        // launch-time values.
        const LATER: &str = "fake-token-learned-after-the-launch";
        launch
            .deps
            .scanner
            .as_ref()
            .unwrap()
            .learn("LATER_TOKEN", LATER);
        let req = switch_request("gpt-6-luna", &format!("sign in with {LATER}"));
        let error = client.stream(&req).await.err().unwrap();
        assert_eq!(error.class, ErrorClass::Invalid);
        assert_eq!(error.status, None);
        assert!(error.message.starts_with("the request was not sent"));
        assert!(error.message.contains("LATER_TOKEN"));
        assert!(!error.message.contains(LATER));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn status_gets_only_the_configured_host_and_port_for_each_provider() {
        use ProviderId::{Anthropic, OpenAi, OpenRouter};

        let f = Fixture::new();
        let launch = switch_launch(
            &f,
            Some(OpenAi),
            json!({
                "openai":{"baseUrl":"https://name:pass@gateway.local:8080/prefix?tenant=test#frag"},
                "openrouter":{"baseUrl":"http://[::1]:8123/api"}
            }),
        )
        .await;
        assert_eq!(launch.roles.gateway(Anthropic), None);
        assert_eq!(
            launch.roles.gateway(OpenAi).as_deref(),
            Some("gateway.local:8080")
        );
        assert_eq!(
            launch.roles.gateway(OpenRouter).as_deref(),
            Some("[::1]:8123")
        );
    }

    #[tokio::test]
    async fn a_provider_built_at_the_switch_uses_the_users_base_url_and_key() {
        let f = Fixture::new();
        let server = MockServer::start().await;
        let launch = switch_launch(
            &f,
            Some(ProviderId::OpenAi),
            json!({"openai":{"baseUrl":server.uri()}}),
        )
        .await;
        let client = (launch.providers.build)(ProviderId::OpenAi).unwrap();
        assert_eq!(client.id(), ProviderId::OpenAi);
        let req = switch_request("gpt-6-luna", "hello");
        assert_eq!(client.stream(&req).await.err().unwrap().status, Some(404));
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].url.path(), "/v1/responses");
        assert_eq!(
            received[0].headers["authorization"],
            format!("Bearer {SWITCH_KEY}")
        );
    }

    #[tokio::test]
    async fn a_provider_built_at_the_switch_keeps_zero_retention() {
        for enabled in [true, false] {
            let f = Fixture::new();
            let server = MockServer::start().await;
            let mut settings = json!({"openrouter":{"baseUrl":server.uri()}});
            if enabled {
                settings["openrouter"]["zdr"] = json!(true);
            }
            let launch = switch_launch(&f, Some(ProviderId::OpenRouter), settings).await;
            let client = (launch.providers.build)(ProviderId::OpenRouter).unwrap();
            assert_eq!(client.id(), ProviderId::OpenRouter);
            let req = switch_request("openai/gpt-6-luna", "hello");
            assert_eq!(client.stream(&req).await.err().unwrap().status, Some(404));
            let received = server.received_requests().await.unwrap();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].url.path(), "/v1/chat/completions");
            let body: serde_json::Value = received[0].body_json().unwrap();
            assert_eq!(body["provider"]["zdr"], enabled);
            assert_eq!(body["provider"]["data_collection"], "deny");
        }
    }

    #[tokio::test]
    async fn a_provider_with_no_key_is_not_built_and_says_what_to_set() {
        let f = Fixture::new();
        let launch = switch_launch(&f, None, json!({})).await;
        assert_eq!(
            (launch.providers.build)(ProviderId::OpenAi).err().unwrap(),
            "set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup`"
        );
    }

    #[tokio::test]
    async fn the_leads_own_provider_is_launchs_client_and_is_built_once() {
        let f = Fixture::new();
        let launch = switch_launch(&f, Some(ProviderId::OpenAi), json!({})).await;
        let build = launch.providers.build;
        assert!(Arc::ptr_eq(
            &build(ProviderId::Anthropic).unwrap(),
            &launch.deps.provider
        ));
        assert!(Arc::ptr_eq(
            &build(ProviderId::OpenAi).unwrap(),
            &build(ProviderId::OpenAi).unwrap()
        ));
    }

    #[tokio::test]
    async fn a_local_provider_is_refused() {
        let f = Fixture::new();
        let launch = switch_launch(&f, None, json!({})).await;
        assert_eq!(
            (launch.providers.build)(ProviderId::Local).err().unwrap(),
            "provider local is not available yet"
        );
    }

    #[cfg(all(feature = "test-rig", debug_assertions))]
    #[tokio::test]
    async fn the_rig_only_offers_scanned_scripted_providers() {
        for second in [false, true] {
            let f = Fixture::new();
            let path = f.repo_path().join("script.json");
            fs::write(&path, "[false, []]").unwrap();
            let mut process = f.process();
            process.env.insert("DEPLOY_TOKEN".into(), DEPLOY.into());
            process
                .env
                .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let path = path.display().to_string();
            process
                .env
                .insert("FUSOR_FAKE_PROVIDER".into(), path.clone());
            if second {
                process
                    .env
                    .insert("FUSOR_FAKE_PROVIDER_OPENAI".into(), path);
            }
            let flags = args(&[
                "--trust",
                "--no-delegate",
                "--model",
                "anthropic:claude-opus-5-5",
            ]);
            let launch = prepare_in(process, &flags, LaunchMode::Interactive)
                .await
                .unwrap();
            let build = launch.providers.build;
            assert!(Arc::ptr_eq(
                &build(ProviderId::Anthropic).unwrap(),
                &launch.deps.provider
            ));
            if second {
                let client = build(ProviderId::OpenAi).unwrap();
                assert_eq!(client.id(), ProviderId::OpenAi);
                let error = client
                    .stream(&switch_request("gpt-6-luna", DEPLOY))
                    .await
                    .err()
                    .unwrap();
                assert!(error.message.contains("DEPLOY_TOKEN"));
            } else {
                assert!(build(ProviderId::OpenAi).is_err());
            }
        }
    }

    pub(crate) fn fake_lead(turns: usize) -> Arc<FakeProvider> {
        fake_lead_at(ProviderId::Anthropic, turns)
    }

    fn fake_lead_at(provider: ProviderId, turns: usize) -> Arc<FakeProvider> {
        use fusor_protocol::{Message, Role, StopReason, Usage};

        let answer = ScriptedTurn {
            message: Message {
                role: Role::Assistant,
                content: vec![],
            },
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        };
        Arc::new(FakeProvider::new(vec![Ok(answer); turns]).with_id(provider))
    }

    async fn started(f: &Fixture, flag: &str) -> (SessionId, Arc<SessionStore>) {
        let flags = args(&[flag, "--no-delegate"]);
        let mut launch = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        launch.deps.provider = fake_lead(1);
        let mut session = Session::new(launch.deps, launch.cfg).unwrap();
        session.run("start".into(), launch.cancel).await;
        (*session.id(), launch.store)
    }

    #[tokio::test]
    async fn a_resume_across_trust_states_is_refused_both_ways_and_says_why() {
        let f = Fixture::new();
        let (with, _) = started(&f, "--trust").await;
        let (without, store) = started(&f, "--no-trust").await;
        let root = f.repo_path();
        assert_eq!(
            resumable(&store, &with, &root, false).unwrap_err(),
            format!(
                "session {with} was started with this folder's files, and this launch is \
                     without them. Trust the folder to resume it, or start a new session."
            )
        );
        assert_eq!(
            resumable(&store, &without, &root, true).unwrap_err(),
            format!(
                "session {without} was started without this folder's files. Answer No at \
                     the question, or pass --no-trust, to resume it; or start a new session."
            )
        );
        for (id, flag, allowed) in [
            (with, "--no-trust", false),
            (without, "--trust", false),
            (with, "--trust", true),
            (without, "--no-trust", true),
        ] {
            let flags = args(&[flag, "--no-delegate"]);
            let resumed =
                prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id)).await;
            if allowed {
                let launch = resumed.unwrap();
                assert_eq!(launch.deps.on_demand.is_some(), id == with);
            } else {
                assert!(matches!(resumed, Err(2)), "{id}, {flag}");
            }
        }
        assert_eq!(store.read_journal(&without).unwrap().len(), 1);
        // A journal that cannot be read says nothing either way, so neither kind of launch
        // resumes the session. A session with no journal is an older build's, with the files.
        let journal = f
            .process()
            .paths
            .fusor_dir
            .join("sessions")
            .join(without.to_string())
            .join("journal.jsonl");
        // A final line of invalid JSON would just be dropped as a torn write.
        fs::write(&journal, "{}\n").unwrap();
        assert!(store.read_journal(&without).is_err());
        let unread = format!(
            "session {without}: its journal could not be read, so Fusor cannot tell whether \
             it was started with this folder's files. Start a new session."
        );
        for loaded in [true, false] {
            assert_eq!(
                resumable(&store, &without, &root, loaded).unwrap_err(),
                unread
            );
        }
        for flag in ["--trust", "--no-trust"] {
            let flags = args(&[flag, "--no-delegate"]);
            let resumed =
                prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(without)).await;
            assert!(matches!(resumed, Err(2)), "{flag}");
        }
        fs::remove_file(&journal).unwrap();
        assert!(resumable(&store, &without, &root, true).is_ok());
        assert!(resumable(&store, &without, &root, false).is_err());
    }

    #[tokio::test]
    async fn continue_refuses_a_newest_session_of_the_other_kind_and_never_an_older_one() {
        let f = Fixture::new();
        let (older, _) = started(&f, "--trust").await;
        let (newer, store) = started(&f, "--no-trust").await;
        let root = f.repo_path();
        let latest = fusor_tui::resume::latest(&store, &root).unwrap();
        assert_eq!(latest, Some(newer));
        assert_ne!(latest, Some(older));
        let flags = args(&["--trust", "--continue", "--no-delegate"]);
        let result = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, latest).await;
        assert!(matches!(result, Err(2)));
    }

    #[tokio::test]
    async fn resume_from_another_directory_tells_the_model() {
        use fusor_provider::prefix::prefix_bytes;

        let f = Fixture::new();
        let args = args(&["--trust", "--no-delegate"]);
        let kind = LaunchMode::Interactive;
        let client = f.repo_path().join("client");
        let server = f.repo_path().join("server");
        fs::create_dir(&client).unwrap();
        fs::create_dir(&server).unwrap();
        let skill = f.repo_path().join(".fusor/skills/release");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\ndescription: Prepare notes.\n---\nbody",
        )
        .unwrap();
        let fake = fake_lead(2);
        let id = {
            let mut process = f.process();
            process.paths.cwd = client.clone();
            let mut launch = prepare_in(process, &args, kind).await.unwrap();
            launch.deps.provider = fake.clone();
            let mut session = Session::new(launch.deps, launch.cfg).unwrap();
            session.run("start".into(), launch.cancel).await;
            *session.id()
        };
        let mut process = f.process();
        process.paths.cwd = server.clone();
        let mut launch = prepare_resuming(process, &args, kind, Some(id))
            .await
            .unwrap();
        launch.deps.provider = fake.clone();
        let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
        session.run("go on".into(), launch.cancel).await;
        let requests = fake.requests();
        let note = format!(
            "Working directory is now {} (was {})",
            server.display(),
            client.display()
        );
        let listing = requests[0].system.last().unwrap();
        assert!(listing.cache && listing.text.contains("Prepare notes."));
        assert!(requests[1].system.starts_with(&requests[0].system));
        let mut resumed = requests[1].clone();
        let suffix = resumed.system.pop().unwrap();
        assert_eq!(suffix.text, note);
        assert!(!suffix.cache);
        assert_eq!(prefix_bytes(&resumed), prefix_bytes(&requests[0]));
    }

    async fn openai_session(f: &Fixture) -> (SessionId, Arc<SessionStore>) {
        use fusor_protocol::{ContentBlock, Message, Role, StopReason, Usage};

        let kind = LaunchMode::Interactive;
        let mut process = f.process();
        process.env.insert(
            "OPENAI_API_KEY".into(),
            process.env["ANTHROPIC_API_KEY"].clone(),
        );
        let flags = args(&["--trust", "--no-delegate", "--model", "openai:gpt-6-luna"]);
        let mut launch = prepare_in(process, &flags, kind).await.unwrap();
        let turn = ScriptedTurn {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Raw(serde_json::json!({"type":"reasoning"}))],
            },
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        };
        launch.deps.provider =
            Arc::new(FakeProvider::new(vec![Ok(turn)]).with_id(ProviderId::OpenAi));
        let mut session = Session::new(launch.deps, launch.cfg).unwrap();
        session.run("start".into(), launch.cancel).await;
        (*session.id(), launch.store)
    }

    fn model(provider: ProviderId, name: &str) -> ModelRef {
        ModelRef {
            provider,
            model: name.into(),
        }
    }

    fn sonnet() -> ModelRef {
        model(ProviderId::Anthropic, "claude-sonnet-5-5")
    }

    fn luna() -> ModelRef {
        model(ProviderId::OpenAi, "gpt-6-luna")
    }

    /// Resume the session with both keys, choose `to` as `/model` does, and send a prompt
    /// through `client`, or quit before the next request when there is none.
    async fn switch_lead(
        f: &Fixture,
        id: SessionId,
        to: &ModelRef,
        client: Option<Arc<FakeProvider>>,
    ) {
        use fusor_agent::SwitchRequest;

        let mut process = f.process();
        process
            .env
            .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
        let flags = args(&["--trust", "--no-delegate"]);
        let mut run = prepare_resuming(process, &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        run.deps.provider = fake_lead(1);
        let mut session = Session::resume(run.deps, run.cfg).unwrap();
        let sends = client.is_some();
        session
            .model_switch()
            .request(SwitchRequest {
                confirmed: true,
                provider: Some(client.unwrap_or_else(|| fake_lead_at(to.provider, 0))),
                ..SwitchRequest::new(to.clone(), (run.cache_intent)(to), (run.compact_at)(to))
            })
            .unwrap();
        if sends {
            session.run("switch".into(), run.cancel).await;
        }
    }

    /// `--continue` with both keys, plus `flags`.
    async fn continued(
        f: &Fixture,
        store: &SessionStore,
        flags: &[&str],
        managed: Option<&str>,
    ) -> Result<Launch, u8> {
        let mut process = f.process();
        process
            .env
            .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
        process.paths.managed_dir = managed.map(|name| {
            let dir = f.home.path().join("managed");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("managed-settings.json"),
                json!({"model": name}).to_string(),
            )
            .unwrap();
            dir
        });
        let latest = fusor_tui::resume::latest(store, &process.paths.project_root).unwrap();
        assert!(latest.is_some());
        let argv = [&["--trust", "--continue", "--no-delegate"], flags].concat();
        prepare_resuming(process, &args(&argv), LaunchMode::Interactive, latest).await
    }

    fn lead_row(run: &Launch) -> &str {
        run.role_lines.lines().next().unwrap()
    }

    #[tokio::test]
    async fn continue_uses_the_last_lead_after_a_model_switch() {
        for to in [None, Some(sonnet()), Some(luna())] {
            let f = Fixture::new();
            let (id, store) = started(&f, "--trust").await;
            let first = store.meta(&id).unwrap();
            if let Some(to) = &to {
                switch_lead(&f, id, to, Some(fake_lead_at(to.provider, 1))).await;
            }
            let last = to.unwrap_or_else(|| first.model.clone());
            // A second resume finds it from the first one's record.
            for _ in 0..2 {
                let mut run = continued(&f, &store, &[], None).await.unwrap();
                assert_eq!(run.cfg.model, last);
                assert_eq!(run.deps.provider.id(), last.provider);
                assert!(lead_row(&run).contains("session"), "{}", run.role_lines);
                let fake = fake_lead_at(last.provider, 1);
                run.deps.provider = fake.clone();
                let mut session = Session::resume(run.deps, run.cfg).unwrap();
                session.run("go on".into(), run.cancel).await;
                assert_eq!(fake.requests()[0].model, last.model);
            }
            assert_eq!(store.meta(&id).unwrap(), first);
        }
    }

    #[tokio::test]
    async fn resume_after_an_undone_switch_uses_the_lead_it_went_back_to() {
        use fusor_protocol::{ErrorClass, LogEvent};
        use fusor_provider::ProviderError;

        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        // The new model refuses the history, so the session goes back and sends again.
        let refused = Err(ProviderError {
            class: ErrorClass::ContextOverflow,
            status: None,
            message: "too long".into(),
            usage: None,
        });
        let client = Arc::new(FakeProvider::new(vec![refused]).with_id(ProviderId::OpenAi));
        switch_lead(&f, id, &luna(), Some(client)).await;
        let opus = store.meta(&id).unwrap().model;
        let switches: Vec<_> = store
            .read_log(&id)
            .unwrap()
            .into_iter()
            .filter_map(|r| match r.event {
                LogEvent::ModelSwitch { to, .. } => Some(to),
                _ => None,
            })
            .collect();
        assert_eq!(switches, [luna(), opus.clone()]);
        let run = continued(&f, &store, &[], None).await.unwrap();
        assert_eq!(run.cfg.model, opus);
    }

    /// The undo goes with the chat. The person confirmed the move, so it stands.
    #[tokio::test]
    async fn a_switch_that_never_got_an_answer_is_still_the_last_lead() {
        use fusor_protocol::ErrorClass;
        use fusor_provider::ProviderError;

        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        let lost = Err(ProviderError {
            class: ErrorClass::Invalid,
            status: None,
            message: "stopped".into(),
            usage: None,
        });
        let client = Arc::new(FakeProvider::new(vec![lost]).with_id(ProviderId::OpenAi));
        switch_lead(&f, id, &luna(), Some(client)).await;
        let run = continued(&f, &store, &[], None).await.unwrap();
        assert_eq!(run.cfg.model, luna());
        let back = continued(&f, &store, &["--model", "opus"], None).await;
        assert_eq!(back.err(), Some(exit::USAGE));
    }

    #[tokio::test]
    async fn a_switch_that_was_only_queued_is_not_the_last_lead() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        switch_lead(&f, id, &sonnet(), None).await;
        let run = continued(&f, &store, &[], None).await.unwrap();
        assert_eq!(run.cfg.model, store.meta(&id).unwrap().model);
    }

    #[tokio::test]
    async fn a_model_flag_still_overrides_the_last_lead() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        switch_lead(&f, id, &sonnet(), Some(fake_lead(1))).await;
        for (flags, managed, expected, source) in [
            (&["--model", "opus"][..], None, "claude-opus-5-5", "--model"),
            (&[], Some("haiku"), "claude-haiku-5-5", "managed"),
            (
                &["--model", "opus"],
                Some("haiku"),
                "claude-haiku-5-5",
                "managed",
            ),
        ] {
            let run = continued(&f, &store, flags, managed).await.unwrap();
            assert_eq!(run.cfg.model.model, expected, "{flags:?} {managed:?}");
            assert!(lead_row(&run).contains(source), "{}", run.role_lines);
        }
    }

    #[tokio::test]
    async fn a_resume_never_sends_the_history_to_another_destination() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        switch_lead(&f, id, &luna(), Some(fake_lead_at(ProviderId::OpenAi, 1))).await;
        let before = store.read_log(&id).unwrap();
        // The session's first provider is another destination by now.
        for (flags, managed) in [(&["--model", "opus"][..], None), (&[], Some("sonnet"))] {
            let refused = continued(&f, &store, flags, managed).await;
            assert_eq!(refused.err(), Some(exit::USAGE), "{flags:?} {managed:?}");
        }
        assert_eq!(store.read_log(&id).unwrap(), before);
    }

    #[tokio::test]
    async fn a_last_lead_without_its_key_asks_in_chat_and_stops_in_print() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        switch_lead(&f, id, &luna(), Some(fake_lead_at(ProviderId::OpenAi, 1))).await;
        let before = store.read_log(&id).unwrap();
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            // Only the first lead's key is left.
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            let mut io = Screen::new(unexpected_login);
            io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
            let result = prepare_access(
                p,
                &args(&["--trust", "--no-delegate"]),
                kind,
                Some(id),
                Some(&mut io),
                |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
                None,
            )
            .await;
            assert_eq!(result.err(), Some(exit::USAGE));
            if kind == LaunchMode::Print {
                assert!(io.questions.is_empty());
                continue;
            }
            assert_eq!(
                io.questions[0].text,
                [
                    "This session's lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."
                ]
            );
            let labels: Vec<_> = io.questions[0]
                .rows
                .iter()
                .map(|r| r.label.as_str())
                .collect();
            assert_eq!(labels, ["Enter an OpenAI key", "Quit"]);
        }
        assert_eq!(store.read_log(&id).unwrap(), before);
    }

    /// A sidekick chosen in chat gets the pair's own values, as launch's sidekick did.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pair_chosen_in_chat_is_tuned_as_launch_tunes_one() {
        use fusor_protocol::{CacheIntent, Effort};

        let model = |id: &str| ModelRef {
            provider: ProviderId::Anthropic,
            model: id.into(),
        };
        let (opus, haiku) = (model("claude-opus-5-5"), model("claude-haiku-5-5"));
        for (settings, haikus, lunas) in [
            (json!({}), Effort::Medium, Effort::Medium),
            // An effort the person set goes with any sidekick.
            (json!({"pairEffort": "low"}), Effort::Low, Effort::Low),
            (
                json!({"pairEffort": "high", "profile": {"level": "max"}}),
                Effort::High,
                Effort::High,
            ),
        ] {
            let f = Fixture::new();
            let dir = f.repo_path().join(".fusor");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
            let run = prepare_in(
                f.process(),
                &args(&["--trust", "-p", "hi", "--model", "opus"]),
                LaunchMode::Print,
            )
            .await
            .unwrap();
            let sup = run.sup.as_ref().unwrap();
            let now = (run.pair)(&opus, &haiku);
            assert_eq!(sup.sidekick_model(), haiku);
            assert_eq!(
                (now.sidekick_effort, sup.sidekick_effort()),
                (haikus, haikus)
            );
            assert_eq!(now.label, run.profile);
            let next = (run.pair)(&opus, &luna());
            assert_eq!(next.sidekick_effort, lunas, "{settings}");
            assert_ne!(next.label, now.label);
            let level = if settings["profile"].is_null() {
                "/standard"
            } else {
                "/max"
            };
            assert!(next.label.ends_with(level), "{}", next.label);
            assert_eq!(next.cache_intent, CacheIntent::Short);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_ignores_lead_settings_but_reads_sidekick_and_effort_afresh() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        let dir = f.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{"model":"fable","sidekick":{"model":"none"},"pairEffort":"low"}"#,
        )
        .unwrap();
        fs::write(
            f.repo_path().join("override.json"),
            r#"{"lead":{"model":"haiku"}}"#,
        )
        .unwrap();
        let policy = f.home.path().join("managed");
        fs::create_dir(&policy).unwrap();
        fs::write(
            policy.join("managed-settings.json"),
            r#"{"model":"sonnet"}"#,
        )
        .unwrap();
        for (flags, managed, expected, source) in [
            (&["--trust"][..], false, "claude-opus-5-5", "session"),
            (
                &["--trust", "--settings", "override.json"],
                false,
                "claude-opus-5-5",
                "session",
            ),
            (&["--trust"], true, "claude-sonnet-5-5", "managed"),
            (
                &["--trust", "--model", "haiku"],
                true,
                "claude-sonnet-5-5",
                "managed",
            ),
        ] {
            let mut process = f.process();
            process.paths.managed_dir = managed.then(|| policy.clone());
            let run = prepare_resuming(process, &args(flags), LaunchMode::Interactive, Some(id))
                .await
                .unwrap();
            assert_eq!(
                run.cfg.model.model, expected,
                "{flags:?}, managed={managed}"
            );
            assert!(run.role_lines.lines().next().unwrap().contains(source));
            assert!(run.sidekick().is_none());
            assert_eq!(run.cfg.effort, Effort::Low);
            run.cancel.cancel();
            drop(run);
            wait_for_lead_lock(&store, &id).await;
        }
    }

    #[tokio::test]
    async fn a_rejected_project_critic_uses_the_same_marked_diagnostics_as_the_lead() {
        let f = cost_fixture(json!({}), json!({"critic":{"model":"Critic    None"}}));
        let flags = args(&["--trust", "--no-delegate"]);
        let run = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(
            run.first_run
                .role_notes
                .contains("Critic    None from .fusor/settings.json")
        );
        assert!(
            !run.first_run
                .notes
                .iter()
                .any(|n| n.contains("Critic    None"))
        );
        run.cancel.cancel();
    }

    #[tokio::test]
    async fn the_start_names_the_real_gateway_and_preserves_refused_settings_warnings() {
        let f = cost_fixture(
            json!({"providers":{"anthropic":{"baseUrl":"https://name:pass@gateway.local:8080/prefix?tenant=test#frag"}}}),
            json!({"providers":{"anthropic":{"baseUrl":"https://other.invalid"}},"launchBanner":"off"}),
        );
        let mut history = fusor_tui::StartHistory::default();
        for clear in [false, true] {
            let mut run = prepare_in(
                f.process(),
                &args(&["--trust", "--no-delegate"]),
                LaunchMode::Interactive,
            )
            .await
            .unwrap();
            assert_ne!(run.launch_banner, LaunchBanner::Off);
            let opening = run
                .first_run
                .start
                .as_ref()
                .unwrap()
                .disclosure(&Scanner::empty());
            assert!(
                opening
                    .ends_with("Your code goes to gateway.local:8080 (configured for Anthropic)."),
                "{opening}"
            );
            for hidden in ["other.invalid", "name:pass", "prefix", "tenant", "frag"] {
                assert!(!opening.contains(hidden), "{opening}");
            }
            run.first_run.begin(&mut history, clear);
            assert_eq!(
                run.first_run.role_notes.contains("some config was skipped"),
                !clear
            );
            run.cancel.cancel();
        }
    }

    #[tokio::test]
    async fn project_rule_errors_do_not_swallow_the_mode_or_missing_history() {
        let f = history_fixture("none");
        let dir = f.repo_path().join(".claude");
        fs::create_dir_all(&dir).unwrap();
        let rules = (0..10).map(|i| format!("Read(file{i}")).collect::<Vec<_>>();
        fs::write(
            dir.join("settings.json"),
            json!({"permissions":{"defaultMode":"acceptEdits", "deny":rules}}).to_string(),
        )
        .unwrap();
        let run = prepare_in(f.process(), &args(&["--trust"]), LaunchMode::Interactive)
            .await
            .unwrap();
        let first = &run.first_run;
        assert_eq!(
            first.role_notes.matches("ignoring permission rule").count(),
            10
        );
        assert!(first.notes.iter().any(|s| s.contains("permission mode acceptEdits comes from .claude/settings.json")));
        assert!(!first.role_notes.contains(NO_HISTORY));
        assert_eq!(first.session_warnings, NO_HISTORY);
        run.cancel.cancel();
        drop(run);

        let flags = args(&["--trust", "--model", "opus[1M]", "--sidekick-model", "none"]);
        let run = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        let first = &run.first_run;
        for notice in [
            "1M context was asked for",
            "--sidekick-model none, so the lead works alone.",
        ] {
            assert!(
                first.session_warnings.contains(notice),
                "{}",
                first.role_notes
            );
            assert!(!first.role_notes.contains(notice));
        }
        run.cancel.cancel();
    }

    #[tokio::test]
    async fn chat_keeps_the_launch_warnings_outside_the_recurring_roles() {
        let f = history_fixture("none");
        let flags = args(&["--trust"]);
        let run = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(run.first_run.start.is_some());
        assert_eq!(run.first_run.session_warnings, NO_HISTORY);
        assert!(!run.first_run.role_notes.contains(PRIVATE_EDITS));
        assert!(!run.first_run.role_notes.contains("sending code"));
        run.cancel.cancel();
        drop(run);

        let f = cost_fixture(json!({}), json!({"lead":{"model":"astra"}}));
        let run = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(
            run.first_run.role_notes.contains("no OpenAI API key"),
            "{}",
            run.first_run.role_notes
        );
        assert!(run.first_run.role_notes.contains(".fusor/settings.json"));
        run.cancel.cancel();
    }

    #[tokio::test]
    async fn trusted_astra_chat_discloses_the_route_on_start_and_resume() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        let log = store.read_log(&id).unwrap();
        let folder = f.repo_path().join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("settings.json"),
            r#"{"critic":{"model":"astra"}}"#,
        )
        .unwrap();
        let flags = args(&["--model", "opus", "--no-delegate", "--trust"]);
        for resume in [None, Some(id)] {
            let mut p = f.process();
            p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let run = prepare_resuming(p, &flags, LaunchMode::Interactive, resume)
                .await
                .unwrap();
            let opening = run
                .first_run
                .start
                .as_ref()
                .unwrap()
                .disclosure(&Scanner::empty());
            assert_eq!(
                opening,
                "  Lead      Opus 5.5       Anthropic API key  --model\n  Sidekick  None           --no-delegate\n  Critic    GPT-6.3 Astra  OpenAI API key  .fusor/settings.json\n\n  Your code goes to Anthropic and OpenAI."
            );
            assert!(run.role_lines.contains("Lead      Opus 5.5       --model               Anthropic API key\nSidekick  None           --no-delegate\nCritic    GPT-6.3 Astra  .fusor/settings.json  OpenAI API key\nsending code to anthropic (lead claude-opus-5-5), openai (critic gpt-6.3-astra from .fusor/settings.json, API key)"), "{}", run.role_lines);
            assert_eq!(store.read_log(&id).unwrap(), log);
            run.cancel.cancel();
        }
    }

    #[tokio::test]
    async fn critic_off_and_destinations_are_in_the_opening_chat_even_on_resume() {
        let f = Fixture::new();
        let (id, _) = started(&f, "--trust").await;
        for resume in [None, Some(id)] {
            let flags = args(&["--trust", "--no-delegate"]);
            let run = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, resume)
                .await
                .unwrap();
            let opening = run
                .first_run
                .start
                .as_ref()
                .unwrap()
                .disclosure(&Scanner::empty());
            assert_eq!(
                opening,
                "  Lead      Opus 5.5  Anthropic API key\n  Sidekick  None      --no-delegate\n  Critic    None\n\n  Your code goes to Anthropic."
            );
            assert!(run.role_lines.contains("Critic    None      built-in default\nsending code to anthropic (lead claude-opus-5-5)"),"{}",run.role_lines);
            run.cancel.cancel();
        }
    }

    #[test]
    fn a_critic_alone_can_require_the_plan_list() {
        let plan = scripted(signed_in(), true, &["gpt-6.3-astra"]);
        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        };
        let astra = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6.3-astra".into(),
        };
        assert!(!print_needs_list(&plan, &lead, None, None));
        assert!(print_needs_list(&plan, &lead, None, Some(&astra)));
        assert_eq!(
            destinations(
                &lead,
                None,
                plan.label(),
                Some(&fusor_tui::CriticRole {
                    model: astra,
                    source: "--critic-model".into(),
                    access: fusor_protocol::Access::Plan,
                    depth: fusor_protocol::critic::Depth::Context,
                })
            ),
            "anthropic (lead claude-opus-5-5), openai (critic gpt-6.3-astra from --critic-model, ChatGPT plan)"
        );
    }

    #[tokio::test]
    async fn the_default_does_not_mask_a_new_folder_critic_on_resume() {
        let f = Fixture::new();
        let (id, store) = started(&f, "--trust").await;
        let folder = f.repo_path().join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("settings.json"),
            r#"{"critic":{"model":"fable"}}"#,
        )
        .unwrap();
        let before = store.read_log(&id).unwrap();
        assert!(
            before
                .iter()
                .all(|r| !matches!(r.event, fusor_protocol::LogEvent::CriticChanged { .. }))
        );
        let flags = args(&["--trust", "--no-delegate"]);
        let run = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        let critic = run.critic.active().unwrap();
        assert_eq!(critic.model.model, "claude-fable-5-2");
        assert_eq!(critic.source, ".fusor/settings.json");
        assert_eq!(critic.depth, fusor_protocol::critic::Depth::Context);
        run.cancel.cancel();
        assert_eq!(store.read_log(&id).unwrap(), before);
    }

    #[tokio::test]
    async fn resume_keeps_an_explicit_critic_none_and_resolves_controls_again() {
        use fusor_protocol::{LogEvent, critic::Depth};
        let f = Fixture::new();
        let mode = LaunchMode::Interactive;
        let flags = args(&[
            "--trust",
            "--no-delegate",
            "--critic-model",
            "none",
            "--critic-depth",
            "diff",
        ]);
        let run = prepare_in(f.process(), &flags, mode).await.unwrap();
        let store = run.store;
        let session = Session::new(run.deps, run.cfg).unwrap();
        let id = *session.id();
        drop(session);
        let log = store.read_log(&id).unwrap();
        assert!(matches!(log[0].event, LogEvent::SessionStarted { .. }));
        assert!(matches!(&log[1].event, LogEvent::CriticChanged {
            choice, source, depth: Depth::Diff, model: None, destination: None, payer: None,
        } if choice == "none" && source == "--critic-model"));
        let folder = f.repo_path().join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("settings.json"),
            r#"{"critic":{"model":"fable"}}"#,
        )
        .unwrap();
        let flags = args(&["--trust", "--no-delegate"]);
        let run = prepare_resuming(f.process(), &flags, mode, Some(id))
            .await
            .unwrap();
        let resumed = Session::resume(run.deps, run.cfg).unwrap();
        assert_eq!(*resumed.id(), id);
        drop(resumed);
        let log = store.read_log(&id).unwrap();
        assert!(
            matches!(&log.last().unwrap().event, LogEvent::CriticChanged {
            choice, source, depth: Depth::Context, ..
        } if choice == "none" && source == "session")
        );
        let flags = args(&[
            "--trust",
            "--no-delegate",
            "--settings",
            ".fusor/settings.json",
        ]);
        let run = prepare_resuming(f.process(), &flags, mode, Some(id))
            .await
            .unwrap();
        let critic = run.critic.active().unwrap();
        assert_eq!(critic.model.model, "claude-fable-5-2");
        assert_eq!(critic.source, "--settings .fusor/settings.json");
        assert_eq!(critic.depth, Depth::Context);
        run.cancel.cancel();
        assert_eq!(store.read_log(&id).unwrap(), log);
        assert_eq!(store.sessions().unwrap().sessions.len(), 1);
    }

    #[tokio::test]
    async fn resume_checks_the_last_critic_before_restarting_tasks() {
        use fusor_protocol::{Access, LogEvent, critic::Depth};
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
        let lock = store.lock_session(&id).unwrap().unwrap();
        store.journal_append(&lock, &scout_claim()).unwrap();
        let before = store.read_journal(&id).unwrap();
        for choice in ["none", "openai:gpt-6.3-astra"] {
            let active = choice != "none";
            store
                .append(
                    &lock,
                    &LogEvent::CriticChanged {
                        choice: choice.into(),
                        source: "session".into(),
                        model: active.then(|| ModelRef {
                            provider: ProviderId::OpenAi,
                            model: "gpt-6.3-astra".into(),
                        }),
                        depth: Depth::Context,
                        destination: active.then(|| "OpenAI".into()),
                        payer: active.then_some(Access::Plan),
                    },
                )
                .unwrap();
        }
        drop(lock);
        let log = store.read_log(&id).unwrap();
        // A session changed while a launch question was up. Reopening under
        // the lead lock must refuse the stale choice before a task can run.
        let prices = stats::prices(&f.process().paths.fusor_dir).unwrap();
        let meter = SpendMeter::new(None, None);
        let current = Recorded::read(&store, &id).unwrap();
        for stale in [
            Recorded {
                critic: Some("none".into()),
                ..current.clone()
            },
            Recorded {
                lead: sonnet(),
                ..current.clone()
            },
        ] {
            assert_eq!(
                reopen(&store, &id, &prices, &meter, Some(&stale)).err(),
                Some(exit::USAGE)
            );
        }
        assert!(reopen(&store, &id, &prices, &meter, Some(&current)).is_ok());
        for listed in [&["gpt-6.2-sol"][..], &["gpt-6.3-astra"]] {
            let mut p = f.process();
            p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let flags = args(&["--trust", "--sidekick-model", "haiku"]);
            let result = prepare_with(
                p,
                &flags,
                LaunchMode::Interactive,
                Some(id),
                None,
                |_, _, _, _| Ok(scripted(signed_in(), true, listed)),
            )
            .await;
            assert_eq!(result.err(), Some(exit::USAGE));
            assert_eq!(store.read_journal(&id).unwrap(), before);
            assert_eq!(store.read_log(&id).unwrap(), log);
        }
        let flags = args(&["--trust", "--no-delegate", "--critic-model", "none"]);
        let run = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        let resumed = Session::resume(run.deps, run.cfg).unwrap();
        assert_eq!(*resumed.id(), id);
        assert_eq!(store.sessions().unwrap().sessions.len(), 1);
    }

    #[tokio::test]
    async fn resume_without_a_model_flag_uses_the_sessions_own_model() {
        let f = Fixture::new();
        let (id, store) = openai_session(&f).await;
        let mut process = f.process();
        process.env.insert(
            "OPENAI_API_KEY".into(),
            process.env["ANTHROPIC_API_KEY"].clone(),
        );
        let flags = args(&["--trust", "--no-delegate"]);
        let latest = fusor_tui::resume::latest(&store, &process.paths.project_root).unwrap();
        assert_eq!(latest, Some(id));
        let launch = prepare_resuming(process, &flags, LaunchMode::Interactive, latest)
            .await
            .unwrap();
        assert_eq!(launch.cfg.model, store.meta(&id).unwrap().model);
        assert_eq!(launch.deps.provider.id(), ProviderId::OpenAi);
    }

    #[tokio::test]
    async fn resume_on_another_provider_is_refused() {
        let f = Fixture::new();
        let kind = LaunchMode::Interactive;
        let (id, store) = openai_session(&f).await;
        let before = store.read_log(&id).unwrap();
        let flags = args(&[
            "--trust",
            "--no-delegate",
            "--model",
            "anthropic:claude-opus-5-5",
        ]);
        let refused = prepare_resuming(f.process(), &flags, kind, Some(id)).await;
        assert_eq!(refused.err(), Some(exit::USAGE));
        assert_eq!(store.read_log(&id).unwrap(), before);
    }

    /// A log written at this head reads back everywhere: it rebuilds, resumes and sums.
    /// After a resume and a `/model` switch, a billed failed attempt is priced at the
    /// switched model by the resumed session, the next resume, the meter and `fusor stats`.
    #[tokio::test]
    async fn a_resumed_log_round_trips_and_prices_a_failure_at_the_switched_model() {
        use fusor_agent::{billed_costs, rebuild_requests};
        use fusor_protocol::{ErrorClass, LogEvent, Message, ModelRef, Role, StopReason, Usage};
        use fusor_provider::ProviderError;
        use fusor_provider::pricing::turn_cost;
        use rust_decimal::Decimal;

        let f = Fixture::new();
        let args = args(&["--trust", "--no-delegate"]);
        let kind = LaunchMode::Interactive;
        let usage = Usage {
            input: 10_000,
            ..Usage::default()
        };
        let answer = Ok(ScriptedTurn {
            message: Message {
                role: Role::Assistant,
                content: vec![],
            },
            usage,
            stop: StopReason::EndTurn,
        });
        let id = {
            let mut launch = prepare_in(f.process(), &args, kind).await.unwrap();
            launch.deps.provider = Arc::new(FakeProvider::new(vec![answer.clone()]));
            let mut session = Session::new(launch.deps, launch.cfg).unwrap();
            session.run("start".into(), launch.cancel).await;
            *session.id()
        };
        let sonnet = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-sonnet-5-5".into(),
        };
        let (spent, sonnet_cost) = {
            let mut launch = prepare_resuming(f.process(), &args, kind, Some(id))
                .await
                .unwrap();
            let failure = Err(ProviderError {
                class: ErrorClass::Dropped,
                status: None,
                message: "dropped".into(),
                usage: Some(usage),
            });
            launch.deps.provider = Arc::new(FakeProvider::new(vec![failure, answer]));
            launch.cfg.retry.base = std::time::Duration::ZERO;
            let price = launch.deps.prices.require_ref(&sonnet).unwrap().clone();
            let opus = launch.deps.prices.require_ref(&launch.cfg.model).unwrap();
            assert_ne!(turn_cost(&price, &usage), turn_cost(opus, &usage));
            let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
            session
                .set_model(sonnet.clone(), (launch.cache_intent)(&sonnet))
                .unwrap();
            session.run("go on".into(), launch.cancel).await;
            (session.spend_usd(), turn_cost(&price, &usage))
        };
        let mut launch = prepare_resuming(f.process(), &args, kind, Some(id))
            .await
            .unwrap();
        let log = launch.store.read_log(&id).unwrap();
        let failed: Vec<_> = log
            .iter()
            .filter_map(|r| match &r.event {
                LogEvent::ProviderError { model, .. } => Some(model.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(failed, [Some(sonnet)]);
        let turns: Decimal = log
            .iter()
            .filter_map(|r| match &r.event {
                LogEvent::ModelTurn { cost_usd, .. } => Some(*cost_usd),
                _ => None,
            })
            .sum();
        let expected = turns + sonnet_cost;
        assert_eq!(rebuild_requests(&launch.store, &id).unwrap().len(), 2);
        let prices = launch.deps.prices.clone();
        assert_eq!(
            billed_costs(&log, &prices).flatten().sum::<Decimal>(),
            expected
        );
        let summary = stats::Summary::from_session(&launch.store, &id, &prices).unwrap();
        assert_eq!(summary.total.cost_usd, Some(expected));
        assert_eq!(launch.meter.spent(), expected);
        launch.deps.provider = Arc::new(FakeProvider::default());
        let session = Session::resume(launch.deps, launch.cfg).unwrap();
        assert_eq!((spent, session.spend_usd()), (expected, expected));
    }

    /// A lead and one sidekick with $0.50 each in logged turns.
    async fn billed_session(f: &Fixture) -> (Arc<SessionStore>, SessionId, SessionId) {
        use fusor_protocol::task::TaskId;
        use fusor_protocol::{LogEvent, Message, ParentRef, RequestMeta, Role, StopReason, Usage};

        let args = args(&["--trust", "--no-delegate"]);
        let kind = LaunchMode::Interactive;
        let launch = prepare_in(f.process(), &args, kind).await.unwrap();
        let lead = launch.deps.session.unwrap();
        let mut meta = lead.meta().clone();
        meta.role = AgentRole::Sidekick;
        meta.parent = Some(ParentRef {
            session: lead.id().to_string(),
            task: TaskId(1),
            attempt: 1,
        });
        let child = CreatedSession::child(&launch.store, lead.lock(), meta).unwrap();
        for session in [&lead, &child] {
            let meta = session.meta().clone();
            let turn = LogEvent::ModelTurn {
                draft: None,
                compaction: None,
                model: meta.model.model.clone(),
                request: RequestMeta {
                    effort: meta.effort,
                    cache_intent: meta.cache_intent,
                    cache_tier: meta.cache_tier,
                    max_tokens: Some(1000),
                    prefix: launch.store.put_blob(session.lock(), b"prefix").unwrap(),
                    message_count: 0,
                },
                message: Message {
                    role: Role::Assistant,
                    content: vec![],
                },
                usage: Usage::default(),
                cost_usd: "0.50".parse().unwrap(),
                stop: StopReason::EndTurn,
                duration_ms: 1,
                billing: None,
            };
            for event in [LogEvent::SessionStarted { meta }, turn] {
                launch.store.append(session.lock(), &event).unwrap();
            }
        }
        (launch.store, *lead.id(), *child.id())
    }

    fn unreadable_newer_session(f: &Fixture) {
        let dir = f
            .process()
            .paths
            .fusor_dir
            .join("sessions/ffffffff-ffff-7fff-bfff-ffffffffffff");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("meta.json"), "{").unwrap();
    }

    #[tokio::test]
    async fn a_capped_resume_is_refused_when_earlier_spend_is_unknown() {
        let f = Fixture::new();
        let (store, id, _) = billed_session(&f).await;
        unreadable_newer_session(&f);
        let before = store.read_log(&id).unwrap();
        let flags = args(&["--trust", "--no-delegate", "--max-budget-usd", "2"]);
        let fake = Arc::new(FakeProvider::default());
        let result = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id)).await;
        let refused = result.as_ref().err().copied();
        if let Ok(mut launch) = result {
            launch.deps.provider = fake.clone();
            let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
            session.run("go on".into(), launch.cancel).await;
        }
        assert!(
            fake.requests().is_empty(),
            "unknown spend allowed a request"
        );
        assert_eq!(store.read_log(&id).unwrap(), before);
        assert_eq!(refused, Some(exit::REFUSED));
    }

    #[tokio::test]
    async fn an_uncapped_resume_counts_the_spend_it_knows() {
        use fusor_protocol::{ErrorClass, LogEvent, Usage};

        let f = Fixture::new();
        let (store, id, child) = billed_session(&f).await;
        // Even a partially priced sidekick still contributes its known turns.
        let lock = store.lock_session(&child).unwrap().unwrap();
        store
            .append(
                &lock,
                &LogEvent::ProviderError {
                    compaction: None,
                    class: ErrorClass::Dropped,
                    attempt: 1,
                    model: Some(ModelRef {
                        provider: ProviderId::Anthropic,
                        model: "unpriced".into(),
                    }),
                    usage: Some(Usage {
                        input: 100,
                        ..Usage::default()
                    }),
                    message: None,
                    billing: None,
                },
            )
            .unwrap();
        drop(lock);
        let capped = args(&["--trust", "--no-delegate", "--max-budget-usd", "2"]);
        let result =
            prepare_resuming(f.process(), &capped, LaunchMode::Interactive, Some(id)).await;
        assert_eq!(result.err(), Some(exit::REFUSED));

        unreadable_newer_session(&f);
        let flags = args(&["--trust", "--no-delegate"]);
        let launch = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        assert_eq!(launch.meter.spent(), rust_decimal::Decimal::ONE);
        assert!(launch.meter.is_partial());
    }

    #[tokio::test]
    async fn a_configured_cap_refuses_an_unreadable_sidekick_log() {
        let f = Fixture::new();
        let (store, id, child) = billed_session(&f).await;
        // Valid JSON makes this a committed record even though it cannot be decoded.
        fs::write(store.log_path(&child), "{}\n").unwrap();
        assert!(store.read_log(&child).is_err());
        fs::write(
            f.process().paths.fusor_dir.join("settings.json"),
            r#"{"maxBudgetUsd": 2}"#,
        )
        .unwrap();
        let before = store.read_log(&id).unwrap();
        let flags = args(&["--trust"]);
        let result = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id)).await;
        assert_eq!(result.err(), Some(exit::REFUSED));
        assert_eq!(store.read_log(&id).unwrap(), before);
        assert!(store.read_journal(&id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_resumed_plan_session_sets_the_meters_flag() {
        use fusor_protocol::{Billing, ErrorClass, LogEvent, Usage};
        use rust_decimal::Decimal;

        for with_turn in [true, false] {
            let f = Fixture::new();
            let (store, id, _) = billed_session(&f).await;
            let lock = store.lock_session(&id).unwrap().unwrap();
            let mark = Some(Billing::Plan);
            if with_turn {
                let mut event = store.read_log(&id).unwrap().pop().unwrap().event;
                let LogEvent::ModelTurn {
                    cost_usd, billing, ..
                } = &mut event
                else {
                    panic!("expected the lead's billed turn");
                };
                *cost_usd = Decimal::new(999, 2);
                *billing = mark;
                store.append(&lock, &event).unwrap();
            }
            let failed = LogEvent::ProviderError {
                compaction: None,
                class: ErrorClass::Overloaded,
                attempt: 1,
                model: Some(store.meta(&id).unwrap().model),
                usage: Some(Usage {
                    input: 50_000,
                    ..Usage::default()
                }),
                message: None,
                billing: mark,
            };
            store.append(&lock, &failed).unwrap();
            drop(lock);
            let flags = args(&["--trust", "--no-delegate", "--max-budget-usd", "2"]);
            let launch = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
                .await
                .unwrap();
            assert_eq!(launch.meter.spent(), Decimal::ONE);
            assert!(!launch.meter.exhausted());
            assert!(launch.meter.has_plan());
            // Plan history does not give this key-only resume plan access.
            assert!(launch.first_run.notes.is_empty());
        }
    }

    #[tokio::test]
    async fn an_unfinished_critic_on_reopen_restores_known_spend_and_respects_the_cap() {
        use fusor_protocol::Access;
        use rust_decimal::Decimal;
        for access in [Access::Metered, Access::Plan] {
            let f = Fixture::new();
            let (store, id, _) = billed_session(&f).await;
            let lock = store.lock_session(&id).unwrap().unwrap();
            // Give the billed child its claim so only the critic can be incomplete.
            store.journal_append(&lock, &scout_claim()).unwrap();
            stats::tests::unfinished_critic(&store, &lock, access);
            drop(lock);
            let prices = stats::prices(&f.process().paths.fusor_dir).unwrap();
            let capped = SpendMeter::new(Some(Decimal::TWO), None);
            let opened = reopen(&store, &id, &prices, &capped, None);
            if access == Access::Plan {
                assert!(opened.is_ok());
                assert!(capped.has_plan());
                assert!(!capped.is_partial());
                assert_eq!(capped.spent(), Decimal::ONE);
            } else {
                assert_eq!(opened.err(), Some(exit::REFUSED));
                let meter = SpendMeter::new(None, None);
                let _lead = reopen(&store, &id, &prices, &meter, None).unwrap();
                assert_eq!(meter.spent(), Decimal::new(104, 2));
                assert!(meter.is_partial());
            }
        }
    }

    #[tokio::test]
    async fn resumed_budget_includes_each_metered_critic_attempt_once() {
        use fusor_agent::TurnOutcome;
        use fusor_protocol::{Billing, LogEvent, Usage, critic::Outcome};
        use rust_decimal::Decimal;

        let f = Fixture::new();
        let (store, id, _) = billed_session(&f).await;
        let lock = store.lock_session(&id).unwrap().unwrap();
        // The lead and sidekick already spent $1. Add a failed attempt, its
        // repeated receipt, a successful retry, and an unmetered plan result.
        for (request, cents) in [(3, Some(1)), (3, Some(1)), (5, Some(3)), (7, None)] {
            let result = LogEvent::CriticFinished {
                request,
                usage: Some(Usage::default()),
                cost_usd: cents.map(|n| Decimal::new(n, 2)),
                billing: cents.is_none().then_some(Billing::Plan),
                duration_ms: 10,
                outcome: if request == 3 {
                    Outcome::Failure("dropped".into())
                } else {
                    Outcome::Findings(vec![])
                },
                closed: request != 3,
            };
            store.append(&lock, &result).unwrap();
        }
        drop(lock);
        let flags = args(&["--trust", "--no-delegate", "--max-budget-usd", "1.04"]);
        let mut launch = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        assert!(launch.meter.has_plan());
        let cap = Decimal::new(104, 2);
        assert_eq!(launch.meter.spent(), cap);
        assert!(launch.meter.exhausted());
        let summary = stats::Summary::from_session(&store, &id, &launch.prices).unwrap();
        assert_eq!(summary.total.cost_usd, Some(cap));
        assert_eq!(summary.sidekick_usd, Some(Decimal::new(50, 2)));
        assert_eq!(
            summary.lead_models.values().next().unwrap().cost_usd,
            Some(Decimal::new(50, 2))
        );
        let fake = Arc::new(FakeProvider::default());
        launch.deps.provider = fake.clone();
        let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
        assert_eq!(session.spend_usd(), Decimal::new(54, 2));
        assert_eq!(
            session.run("go on".into(), launch.cancel).await,
            TurnOutcome::BudgetReached
        );
        assert!(fake.requests().is_empty());
        assert_eq!(launch.meter.spent(), cap);
    }

    #[tokio::test]
    async fn resumed_session_counts_earlier_spend_against_the_budget() {
        check_resumed_budget(args(&["--trust", "--no-delegate", "--max-budget-usd", "1"])).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resumed_delegating_session_counts_earlier_spend_once() {
        check_resumed_budget(args(&["--trust", "--max-budget-usd", "1"])).await;
    }

    async fn check_resumed_budget(args: RunArgs) {
        use fusor_agent::TurnOutcome;

        let f = Fixture::new();
        let kind = LaunchMode::Interactive;
        let (_, id, _) = billed_session(&f).await;
        let mut launch = prepare_resuming(f.process(), &args, kind, Some(id))
            .await
            .unwrap();
        assert_eq!(
            launch.sup.is_some(),
            !args.no_delegate,
            "{}",
            launch.delegation
        );
        assert_eq!(launch.meter.spent(), rust_decimal::Decimal::ONE);
        // A key session's log has no marked record: its spend text stays a bare figure.
        assert!(!launch.meter.has_plan());
        let fake = Arc::new(FakeProvider::default());
        launch.deps.provider = fake.clone();
        let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
        let outcome = session.run("go on".into(), launch.cancel).await;
        assert_eq!(fake.requests().len(), 0, "no request past the session cap");
        assert_eq!(outcome, TurnOutcome::BudgetReached);
        assert_eq!(launch.meter.spent(), rust_decimal::Decimal::ONE);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn attribution_in_chat_and_print_is_fixed_at_launch() {
        for (kind, argv) in [
            (LaunchMode::Interactive, &["--trust", "--no-delegate"][..]),
            (
                LaunchMode::Print,
                &["--trust", "-p", "start", "--land", "hold"],
            ),
        ] {
            let f = Fixture::new();
            let file = f.repo_path().join(".fusor/settings.json");
            put(
                &file,
                json!({"attribution":{"commit":"Credit: A\nCredit: B","pr":""}}),
            );
            let mut launch = prepare_in(f.process(), &args(argv), kind).await.unwrap();
            let fake = fake_lead(1);
            launch.deps.provider = fake.clone();
            fs::write(&file, "{}").unwrap();
            let mut session = Session::new(launch.deps, launch.cfg).unwrap();
            session.run("start".into(), launch.cancel).await;
            let requests = fake.requests();
            let system = &requests[0].system;
            assert!(
                system
                    .iter()
                    .any(|b| b.text.contains("Credit: A\nCredit: B"))
            );
            assert!(
                system
                    .iter()
                    .all(|b| !b.text.contains("noreply@fusorcode.ai")
                        && !b.text.contains("Generated with [Fusor]"))
            );
            assert!(system.last().unwrap().cache);
        }
    }

    #[tokio::test]
    async fn invalid_flag_attribution_uses_the_default_and_keeps_the_other_field_off() {
        let f = Fixture::new();
        put(
            &f.repo_path().join("flags.json"),
            json!({"attribution":{"commit":"bad","pr":""}}),
        );
        let flags = args(&["--trust", "--no-delegate", "--settings", "flags.json"]);
        let mut launch = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(
            launch
                .first_run
                .notes
                .iter()
                .any(|note| note.contains("/attribution/commit"))
        );
        let fake = fake_lead(1);
        launch.deps.provider = fake.clone();
        let mut session = Session::new(launch.deps, launch.cfg).unwrap();
        session.run("start".into(), launch.cancel).await;
        let requests = fake.requests();
        let system = &requests[0].system;
        assert!(system.iter().any(|b| {
            b.text
                .contains("Co-Authored-By: Fusor <noreply@fusorcode.ai>")
        }));
        assert!(
            system
                .iter()
                .all(|b| !b.text.contains("Generated with [Fusor]"))
        );
    }

    fn history_fixture(history: &str) -> Fixture {
        let f = Fixture::new();
        if history != "commit" {
            fs::remove_dir_all(f.repo_path().join(".git")).unwrap();
            if history == "unborn" {
                assert!(
                    Command::new("git")
                        .args(["init", "-q", "-b", "main"])
                        .current_dir(f.repo_path())
                        .env("HOME", f.home.path())
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
        f
    }

    async fn assert_solo_launch(mut run: Launch, why: &str) {
        assert!(run.sup.is_none() && run.sidekick().is_none());
        assert!(
            run.delegation.starts_with("off: ") && run.delegation.contains(why),
            "{}",
            run.delegation
        );
        assert!(!run.cfg.delegation);
        assert!(!run.role_lines.contains("Your sidekick"));
        let notices: Vec<_> = run
            .role_lines
            .lines()
            .filter(|s| s.contains("the lead works alone"))
            .collect();
        assert_eq!(notices.len(), 1, "{}", run.role_lines);
        assert!(notices[0].contains(why), "{notices:?}");
        let fake = fake_lead_at(run.cfg.model.provider, 1);
        run.deps.provider = fake.clone();
        let mut session = Session::new(run.deps, run.cfg).unwrap();
        session.run("hello".into(), run.cancel.clone()).await;
        let requests = fake.requests();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].tools.iter().any(|t| t.name == "Delegate"));
        assert!(
            run.store
                .read_journal(session.id())
                .unwrap()
                .iter()
                .all(|r| !matches!(
                    r.entry,
                    JournalEntry::ScoutInit { .. } | JournalEntry::SessionInit { .. }
                ))
        );
        run.cancel.cancel();
    }

    #[tokio::test]
    async fn committed_repository_optional_sidekick_does_not_stop_chat_or_print() {
        for kind in [LaunchMode::Print, LaunchMode::Interactive] {
            for (saved, why, plan) in [
                (Some("luna"), "OPENAI_API_KEY", false),
                (Some("claude-unpriced-9"), "no price", false),
                (Some("luna"), "does not list", true),
                (None, "does not list", true),
            ] {
                let f = Fixture::new();
                let mut p = f.process();
                p.env.insert("TERM".into(), "xterm".into());
                if let Some(model) = saved {
                    fs::create_dir_all(&p.paths.fusor_dir).unwrap();
                    fs::write(
                        p.paths.fusor_dir.join("settings.json"),
                        json!({"sidekick":{"model":model}}).to_string(),
                    )
                    .unwrap();
                }
                let mut io = Screen::new(unexpected_login);
                let flags = args(&["--trust", "-p", "hello"]);
                io.folder = first_run::unattended(&p, &flags).unwrap();
                let run = prepare_access(
                    p,
                    &flags,
                    kind,
                    None,
                    (kind == LaunchMode::Interactive).then_some(&mut io),
                    |_, _, _, _| {
                        Ok(scripted(
                            if plan {
                                signed_in()
                            } else {
                                Snapshot::missing()
                            },
                            false,
                            &["other"],
                        ))
                    },
                    None,
                )
                .await
                .unwrap();
                assert!(io.questions.is_empty() && io.reads == 0);
                assert_solo_launch(run, why).await;
            }
            let f = Fixture::new();
            let mut p = f.process();
            p.env.remove("ANTHROPIC_API_KEY");
            p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let run = prepare_in(p, &args(&["--trust", "-p", "hi", "--model", "luna"]), kind)
                .await
                .unwrap();
            assert_eq!(run.cfg.model.provider, ProviderId::OpenAi);
            assert_solo_launch(run, "sidekick").await;
        }
    }

    #[tokio::test]
    async fn committed_repository_sidekick_flag_or_policy_needs_a_decision() {
        for managed in [true, false] {
            for (model, reason, plan) in [
                ("luna", "no OpenAI key", false),
                ("claude-unpriced-9", "no price row", false),
                ("luna", "does not list", true),
            ] {
                let selection = || {
                    scripted(
                        if plan {
                            signed_in()
                        } else {
                            Snapshot::missing()
                        },
                        false,
                        &["other"],
                    )
                };
                let f = Fixture::new();
                let process = || {
                    let mut p = f.process();
                    p.env.insert("TERM".into(), "xterm".into());
                    if managed {
                        let dir = p.paths.home.join("managed");
                        fs::create_dir_all(&dir).unwrap();
                        fs::write(
                            dir.join("managed-settings.json"),
                            json!({"sidekick":{"model":model}}).to_string(),
                        )
                        .unwrap();
                        p.paths.managed_dir = Some(dir);
                    }
                    p
                };
                let mut flags = args(&["--trust", "-p", "hi", "--model", "opus"]);
                if !managed {
                    flags.sidekick_model = Some(model.into());
                }
                assert_eq!(
                    prepare_with(
                        process(),
                        &flags,
                        LaunchMode::Print,
                        None,
                        None,
                        |_, _, _, _| Ok(selection())
                    )
                    .await
                    .err(),
                    Some(exit::USAGE)
                );
                let mut io = Screen::new(unexpected_login);
                io.answer = Some(0);
                let p = process();
                io.folder = first_run::unattended(&p, &flags).unwrap();
                let run = prepare_access(
                    p,
                    &flags,
                    LaunchMode::Interactive,
                    None,
                    Some(&mut io),
                    |_, _, _, _| Ok(selection()),
                    None,
                )
                .await
                .unwrap();
                assert_eq!(io.questions.len(), 1);
                assert!(io.questions[0].text[0].contains(reason));
                assert_eq!(run.sidekick().unwrap().model, "claude-haiku-5-5");
                run.cancel.cancel();
            }
        }
    }

    #[tokio::test]
    async fn committed_repository_explicit_default_without_a_pair_requires_a_choice() {
        let f = Fixture::new();
        let mut p = f.process();
        p.env.remove("ANTHROPIC_API_KEY");
        p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
        p.env.insert("TERM".into(), "xterm".into());
        let flags = args(&["--trust", "--model", "luna", "--sidekick-model", "default"]);
        let mut io = Screen::new(unexpected_login);
        io.answer = Some(0);
        io.folder = first_run::unattended(&p, &flags).unwrap();
        let run = prepare_access(
            p,
            &flags,
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), true, &[])),
            None,
        )
        .await
        .unwrap();
        assert_eq!(io.questions.len(), 1);
        assert!(io.questions[0].text[0].contains("no default sidekick"));
        assert!(io.questions[0].rows[0].label.contains("Luna alone"));
        assert_eq!(run.cfg.model.provider, ProviderId::OpenAi);
        assert!(run.sidekick().is_none());
        run.cancel.cancel();
    }

    #[tokio::test]
    async fn committed_repository_an_explicit_unusable_sidekick_asks_before_replacement() {
        for (name, why) in [
            ("fable", "cannot use alias"),
            ("unknown:provider", "unknown provider"),
            ("luna", "does not list"),
        ] {
            let f = Fixture::new();
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            if name == "fable" {
                fs::create_dir_all(&p.paths.claude_dir).unwrap();
                fs::write(
                    p.paths.claude_dir.join("settings.json"),
                    r#"{"env":{"ANTHROPIC_DEFAULT_FABLE_MODEL":"my fable"}}"#,
                )
                .unwrap();
            }
            let mut io = Screen::new(unexpected_login);
            io.answer = Some(0);
            let flags = args(&["--trust", "--model", "opus", "--sidekick-model", name]);
            io.folder = first_run::unattended(&p, &flags).unwrap();
            let run = prepare_access(
                p,
                &flags,
                LaunchMode::Interactive,
                None,
                Some(&mut io),
                |_, _, _, _| Ok(scripted(signed_in(), false, &["other"])),
                None,
            )
            .await
            .unwrap();
            assert_eq!(io.questions.len(), 1);
            assert!(
                io.questions[0].text[0].contains(why),
                "{:?}",
                io.questions[0].text
            );
            assert_eq!(run.sidekick().unwrap().model, "claude-haiku-5-5");
            run.cancel.cancel();
        }
    }

    #[tokio::test]
    async fn scout_only_chat_and_print_keep_a_runnable_lead() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            for (model, why) in [
                ("openai:gpt-6-luna", "OPENAI_API_KEY"),
                ("claude-unpriced-9", "no price"),
                ("local:llama-3", "provider local"),
                ("bogus", "bogus"),
            ] {
                let f = history_fixture("none");
                let flags = args(&["--trust", "-p", "hello", "--sidekick-model", model]);
                let run = prepare_in(f.process(), &flags, kind).await.unwrap();
                assert_solo_launch(run, why).await;
            }
            let f = history_fixture("unborn");
            let mut p = f.process();
            p.env.remove("ANTHROPIC_API_KEY");
            p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
            let flags = args(&["--trust", "-p", "hello", "--model", "luna"]);
            let run = prepare_in(p, &flags, kind).await.unwrap();
            assert_eq!(run.cfg.model.provider, ProviderId::OpenAi);
            assert_solo_launch(run, "sidekick").await;
        }
    }

    #[tokio::test]
    async fn scout_only_refused_alias_disables_only_the_role_that_depends_on_it() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = history_fixture("none");
            let dir = f.process().paths.claude_dir;
            fs::create_dir_all(&dir).unwrap();
            let key = "ANTHROPIC_DEFAULT_FABLE_MODEL";
            fs::write(
                dir.join("settings.json"),
                json!({"env":{key:"my fable"}}).to_string(),
            )
            .unwrap();
            let flags = args(&[
                "--trust",
                "-p",
                "hello",
                "--model",
                "sonnet",
                "--sidekick-model",
                "fable",
            ]);
            let run = prepare_in(f.process(), &flags, kind).await.unwrap();
            assert_solo_launch(run, key).await;
            let flags = args(&[
                "--trust",
                "-p",
                "hello",
                "--model",
                "fable",
                "--sidekick-model",
                "fable",
            ]);
            assert_eq!(
                prepare_in(f.process(), &flags, kind).await.err(),
                Some(exit::USAGE)
            );
        }
    }

    #[tokio::test]
    async fn scout_only_fallback_does_not_hide_a_broken_lead() {
        for kind in [LaunchMode::Print, LaunchMode::Interactive] {
            for lead in ["openai:gpt-6-luna", "claude-unpriced-9", "local:llama-3"] {
                let f = history_fixture("none");
                let flags = args(&[
                    "--trust",
                    "-p",
                    "hello",
                    "--model",
                    lead,
                    "--sidekick-model",
                    "bogus",
                ]);
                assert_eq!(
                    prepare_in(f.process(), &flags, kind).await.err(),
                    Some(exit::USAGE)
                );
            }
        }
    }

    #[tokio::test]
    async fn scout_only_plan_omission_or_unavailable_client_never_spends_a_spare_key() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            for (listed, why) in [
                ("other", "does not list"),
                ("gpt-6-luna", "plan access is unavailable"),
            ] {
                let f = history_fixture("none");
                let mut p = f.process();
                p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
                let flags = args(&["--trust", "-p", "hello", "--model", "opus"]);
                let run = prepare_with(p, &flags, kind, None, None, |_, _, _, _| {
                    Ok(scripted(signed_in(), true, &[listed]))
                })
                .await
                .unwrap();
                assert!((run.providers.build)(ProviderId::OpenAi).is_err());
                assert_eq!(run.cfg.model.provider, ProviderId::Anthropic);
                assert_solo_launch(run, why).await;
            }
        }
    }

    #[tokio::test]
    async fn scout_only_chat_does_not_prompt_for_an_unavailable_sidekick() {
        for (model, why) in [
            ("openai:gpt-6-luna", "OPENAI_API_KEY"),
            ("claude-unpriced-9", "no price"),
        ] {
            let f = history_fixture("unborn");
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            fs::create_dir_all(&p.paths.fusor_dir).unwrap();
            fs::write(
                p.paths.fusor_dir.join("settings.json"),
                json!({"sidekick":{"model":model}}).to_string(),
            )
            .unwrap();
            let mut io = Screen::new(unexpected_login);
            io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
            let run = prepare_access(
                p,
                &args(&[]),
                LaunchMode::Interactive,
                None,
                Some(&mut io),
                |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
                None,
            )
            .await
            .unwrap();
            assert!(io.questions.is_empty() && io.reads == 0);
            assert_solo_launch(run, why).await;
        }
    }

    #[cfg(all(feature = "test-rig", debug_assertions))]
    #[tokio::test]
    async fn scout_only_chat_opens_after_key_entry_with_a_missing_scout_client() {
        let f = history_fixture("unborn");
        let mut p = f.process();
        p.env.insert("TERM".into(), "xterm".into());
        fs::create_dir_all(&p.paths.fusor_dir).unwrap();
        fs::write(
            p.paths.fusor_dir.join("settings.json"),
            json!({
                "lead": {"model": "openai:gpt-6-luna"},
                "sidekick": {"model": "anthropic:claude-haiku-5-5"}
            })
            .to_string(),
        )
        .unwrap();
        let script = f.home.path().join("lead.json");
        fs::write(&script, "[false,[]]").unwrap();
        p.env
            .insert("FUSOR_FAKE_PROVIDER".into(), script.display().to_string());
        let mut io = Screen::new(unexpected_login);
        io.folder = first_run::unattended(&p, &args(&["--trust"])).unwrap();
        io.answer = Some(1);
        let run = prepare_access(
            p,
            &args(&[]),
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await
        .unwrap();
        assert_eq!((io.questions.len(), io.reads), (1, 1));
        assert_eq!(run.cfg.model.provider, ProviderId::OpenAi);
        assert_solo_launch(run, "anthropic").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chat_and_print_select_the_pair_on_trust_independently_of_git() {
        for history in ["none", "unborn", "commit"] {
            let f = history_fixture(history);
            for kind in [LaunchMode::Interactive, LaunchMode::Print] {
                for (flags, paired) in [
                    (&["--trust"][..], true),
                    (&["--trust", "--no-delegate"], false),
                    (&["--trust", "--sidekick-model", "none"], false),
                    (&["--no-trust"], false),
                ] {
                    let mut argv = flags.to_vec();
                    if kind == LaunchMode::Print {
                        argv.extend(["-p", "hello"]);
                    }
                    let mut p = f.process();
                    let tasks = p.paths.tasks_dir.join("unused");
                    p.paths.tasks_dir = tasks.clone();
                    let copy_root = p.paths.fusor_dir.join("repos");
                    let histories = p.paths.fusor_dir.join("folders");
                    let mut launch = prepare_in(p, &args(&argv), kind).await.unwrap();
                    assert_eq!(launch.sup.is_some(), paired, "{history} {kind:?} {argv:?}");
                    assert_eq!(launch.sidekick().is_some(), paired);
                    assert_eq!(launch.deps.tools.get("Delegate").is_some(), paired);
                    if paired {
                        assert!(launch.role_lines.contains(PRIVATE_EDITS));
                        assert_eq!(
                            launch.role_lines.contains("This folder has no Git history. Fusor will keep its own outside the folder for edits."),
                            history != "commit"
                        );
                    } else if flags == ["--no-trust"] {
                        assert!(launch.first_run.notes.iter().any(|line| line == "The lead works alone because this session started without the folder's files."));
                    }
                    let fake = fake_lead(1);
                    launch.deps.provider = fake.clone();
                    let mut session = Session::new(launch.deps, launch.cfg).unwrap();
                    session.run("hello".into(), launch.cancel.clone()).await;
                    let request = &fake.requests()[0];
                    assert_eq!(request.tools.iter().any(|t| t.name == "Delegate"), paired);
                    assert!(!tasks.exists() && !copy_root.exists() && !histories.exists());
                    launch.cancel.cancel();
                }
            }
        }
    }

    #[cfg(all(feature = "test-rig", debug_assertions))]
    #[tokio::test(flavor = "multi_thread")]
    async fn scripted_chat_scout_reads_live_and_resumes_without_another_call() {
        use fusor_protocol::StopReason;
        let turn = |block: ContentBlock| {
            Ok(ScriptedTurn {
                stop: if matches!(block, ContentBlock::ToolUse { .. }) {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                },
                message: Message {
                    role: Role::Assistant,
                    content: vec![block],
                },
                usage: Default::default(),
            })
        };
        let text = |s: &str| ContentBlock::Text {
            text: s.into(),
            extra: Default::default(),
        };
        let tool = |name: &str, input| ContentBlock::ToolUse {
            name: name.into(),
            id: name.into(),
            input,
            extra: Default::default(),
        };
        for history in ["none", "unborn", "commit"] {
            let f = history_fixture(history);
            let script = f.home.path().join("script.json");
            let blocks = vec![
                tool("Read", json!({"file_path":"README.md"})),
                tool(
                    "Report",
                    json!({
                        "claimed_status":"done","open_questions":[],"notes":"read it",
                        "findings":[{"path":"t1a1e1","start_line":1,"end_line":1,"quote":"hello"}]
                    }),
                ),
            ];
            fs::write(&script, serde_json::to_vec(&(false, blocks)).unwrap()).unwrap();
            let process = || {
                let mut p = f.process();
                p.env
                    .insert("FUSOR_FAKE_PROVIDER".into(), script.display().to_string());
                p
            };
            let flags = args(&["--trust"]);
            let kind = LaunchMode::Interactive;
            let (id, store) = {
                let mut launch = prepare_in(process(), &flags, kind).await.unwrap();
                let fake = Arc::new(FakeProvider::new(vec![
                    turn(tool(
                        "Plan",
                        json!({"action":"add", "text":"Read greetings"}),
                    )),
                    turn(tool(
                        "Delegate",
                        json!({"action":"start","step":"s1","brief":{
                            "kind":"query","goal":"What is the greeting?","files":["README.md"],
                            "constraints":[],"acceptance":[],"may_edit_tests":false,"capabilities":{},
                            "budget":{"usd_cents":100,"wall_clock_s":60}
                        }}),
                    )),
                    turn(text("waiting")),
                    turn(text("done")),
                ]));
                launch.deps.provider = fake.clone();
                let mut session = Session::new(launch.deps, launch.cfg).unwrap();
                session.run("read".into(), launch.cancel.clone()).await;
                let reqs = fake.requests();
                assert!(reqs.len() >= 3, "{reqs:?}");
                assert!(reqs.iter().all(|r| r.system == reqs[0].system));
                let id = *session.id();
                let journal = launch.store.read_journal(&id).unwrap();
                assert!(journal.iter().any(|r| matches!(&r.entry, JournalEntry::TaskResult { result, .. } if result.base_sha.is_none())), "{journal:?}");
                launch.cancel.cancel();
                (id, launch.store)
            };
            wait_for_lead_lock(&store, &id).await;
            fs::write(&script, "[false, []]").unwrap();
            let launch = prepare_resuming(process(), &flags, kind, Some(id))
                .await
                .unwrap();
            assert!(launch.sup.is_some());
            assert_eq!(store.sessions().unwrap().sessions.len(), 2);
            assert!(!process().paths.fusor_dir.join("repos").exists());
            assert!(f.tasks.path().read_dir().unwrap().next().is_none());
            launch.cancel.cancel();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interactive_launch_is_attended_and_needs_no_land() {
        let f = Fixture::new();
        let Ok(mut launch) =
            prepare_in(f.process(), &args(&["--trust"]), LaunchMode::Interactive).await
        else {
            panic!("the interactive launch failed");
        };
        assert_eq!(launch.prompt, None);
        assert!(launch.requests.is_some(), "the receiver is kept");
        assert!(!launch.deps.policy.unattended, "the policy asks the person");
        let lead = launch.deps.session.as_ref().unwrap();
        assert!(!lead.meta().unattended);
        assert_eq!(launch.delegation, "on");
        assert!(launch.sup.is_some());
        let journal = launch.store.read_journal(lead.id()).unwrap();
        assert!(journal.iter().any(
            |r| matches!(&r.entry, JournalEntry::ScoutInit {root, ..} if root == &f.repo_path())
        ));
        assert!(
            !journal
                .iter()
                .any(|r| matches!(r.entry, JournalEntry::SessionInit { .. }))
        );

        let fake = fake_lead(1);
        launch.deps.provider = fake.clone();
        let mut session = Session::new(launch.deps, launch.cfg).unwrap();
        session.run("start".into(), launch.cancel).await;
        let delegation = &fake.requests()[0].system[1].text;
        // Pin the stable delegation block without requiring git history.
        let blob = launch
            .store
            .put_blob(session.lock(), delegation.as_bytes())
            .unwrap();
        assert_eq!(
            blob.sha256,
            "ad5b5c9da4e8b393af05ded162c5478caae6a648e25150c2181eab606b3772a8"
        );
    }

    pub(crate) async fn wait_for_lead_lock(store: &SessionStore, id: &SessionId) {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while store.lock_session(id).unwrap().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the first launch let go of the lead");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_interactive_resume_of_a_headless_session_drops_the_mode_line() {
        let f = Fixture::new();
        let fake = fake_lead(2);
        let (store, id) = {
            let flags = args(&["-p", "start", "--land", "hold", "--trust"]);
            let mut launch = prepare_in(f.process(), &flags, LaunchMode::Print)
                .await
                .unwrap();
            launch.deps.provider = fake.clone();
            let mut session = Session::new(launch.deps, launch.cfg).unwrap();
            session
                .run(launch.prompt.unwrap(), launch.cancel.clone())
                .await;
            launch.cancel.cancel();
            (launch.store, *session.id())
        };
        wait_for_lead_lock(&store, &id).await;
        let mut launch = prepare_resuming(
            f.process(),
            &args(&["--trust"]),
            LaunchMode::Interactive,
            Some(id),
        )
        .await
        .unwrap();
        assert!(!launch.deps.policy.unattended);
        launch.deps.provider = fake.clone();
        let mut session = Session::resume(launch.deps, launch.cfg).unwrap();
        session.run("go on".into(), launch.cancel).await;
        let requests = fake.requests();
        let headless = &requests[0].system[1].text;
        let resumed = &requests[1].system[1].text;
        assert!(headless.contains("Selected mode: `--land hold`"));
        assert_eq!(resumed, fusor_agent::DELEGATION_PROMPT);
        assert!(!resumed.contains("--land"));
    }

    /// An attended delegated launch's lead asks through the supervisor's lead approver, so
    /// an ask awaiting the person counts as pending and stops every takeover clock.
    #[tokio::test(flavor = "multi_thread")]
    async fn attended_delegated_lead_asks_through_the_lead_approver() {
        let f = Fixture::new();
        let Ok(mut launch) =
            prepare_in(f.process(), &args(&["--trust"]), LaunchMode::Interactive).await
        else {
            panic!("the interactive launch failed");
        };
        let sup = launch.sup.clone().expect("the run delegates");
        let approver = launch.deps.approver.clone();
        let ask = tokio::spawn(async move {
            approver
                .ask(ApprovalRequest {
                    details: Default::default(),
                    tool: "Bash".into(),
                    input: serde_json::json!({"command": "cargo test"}),
                    cwd: std::path::PathBuf::from("/"),
                    reason: "asks".into(),
                    asker: fusor_agent::Asker::Lead,
                    class: fusor_protocol::AskClass::Person,
                })
                .await
        });
        let requests = launch.requests.as_mut().unwrap();
        let (_, answer) = requests.recv().await.expect("the person gets the ask");
        assert_eq!(sup.lead_asks_for_tests(), 1, "the ask is pending");
        answer
            .send(Answered {
                answer: fusor_agent::Answer::Yes,
                source: fusor_protocol::journal::AnswerSource::User,
            })
            .unwrap();
        assert_eq!(ask.await.unwrap().answer, fusor_agent::Answer::Yes);
        assert_eq!(sup.lead_asks_for_tests(), 0, "the answer ends it");
    }

    async fn delegated_session(f: &Fixture, switches: &[PermissionMode]) -> SessionId {
        let kind = LaunchMode::Interactive;
        let (store, id) = {
            let launch = prepare_in(f.process(), &args(&["--trust"]), kind)
                .await
                .unwrap();
            let sup = launch.sup.as_ref().expect("the run delegates");
            for &mode in switches {
                sup.set_mode(mode);
            }
            launch.cancel.cancel();
            (
                launch.store.clone(),
                *launch.deps.session.as_ref().unwrap().id(),
            )
        };
        assert!(!store.read_journal(&id).unwrap().is_empty());
        wait_for_lead_lock(&store, &id).await;
        id
    }

    async fn check_resume_mode(
        f: &Fixture,
        id: SessionId,
        flags: &[&str],
        expected: PermissionMode,
        why: &str,
    ) {
        let args = args(flags);
        let launch = prepare_resuming(f.process(), &args, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        assert_eq!(launch.deps.policy.mode, expected);
        assert_eq!(
            launch.deps.overlay.apply(&launch.deps.policy, None).mode,
            expected
        );
        if args.permission_mode.is_some() {
            let journal = launch.store.read_journal(&id).unwrap();
            assert!(matches!(
                journal.last().map(|r| &r.entry),
                Some(JournalEntry::ModeChanged { mode }) if mode == expected.name()
            ));
        }
        if !args.no_delegate {
            let sup = launch.sup.as_ref().unwrap();
            assert_eq!(sup.mode(), expected);
            let worker = sup
                .worker_policy(fusor_protocol::task::TaskId(1), &Default::default())
                .unwrap();
            assert_eq!(worker.mode, expected);
        }
        let notes = fusor_tui::resume::resume_notes(
            &id,
            launch.reconciled,
            crate::headless::reconcile_notes,
            launch.sup.is_some(),
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains(expected.name()) && n.contains(why)),
            "{notes:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_restores_the_last_switched_mode() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::Plan, PermissionMode::AcceptEdits]).await;
        check_resume_mode(
            &f,
            id,
            &["--trust"],
            PermissionMode::AcceptEdits,
            "restored",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_applies_the_current_mode_before_restarting_tasks() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::AcceptEdits]).await;
        let mut flags = args(&["--trust"]);
        flags.mode_floor = Some(PermissionMode::Plan);
        let launch = prepare_resuming(f.process(), &flags, LaunchMode::Interactive, Some(id))
            .await
            .unwrap();
        let sup = launch.sup.unwrap();
        assert_eq!(sup.mode(), PermissionMode::Plan);
        let worker = sup
            .worker_policy(fusor_protocol::task::TaskId(1), &Default::default())
            .unwrap();
        assert_eq!(worker.mode, PermissionMode::Plan);
        assert_eq!(launch.deps.policy.mode, PermissionMode::Plan);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_mode_given_by_flag_is_remembered_for_the_next_resume() {
        let f = Fixture::new();
        let flags = args(&["--trust", "--no-delegate", "--permission-mode", "plan"]);
        let id = {
            let launch = prepare_in(f.process(), &flags, LaunchMode::Interactive)
                .await
                .unwrap();
            *launch.deps.session.as_ref().unwrap().id()
        };
        // A mode-only journal must still allow delegation to start for the first time.
        check_resume_mode(&f, id, &["--trust"], PermissionMode::Plan, "restored").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_never_restores_an_older_more_permissive_mode() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::AcceptEdits]).await;
        check_resume_mode(
            &f,
            id,
            &["--trust", "--no-delegate", "--permission-mode", "plan"],
            PermissionMode::Plan,
            "--permission-mode",
        )
        .await;
        check_resume_mode(&f, id, &["--trust"], PermissionMode::Plan, "restored").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_never_restores_bypass() {
        let f = Fixture::new();
        let id = delegated_session(
            &f,
            &[PermissionMode::Plan, PermissionMode::BypassPermissions],
        )
        .await;
        check_resume_mode(
            &f,
            id,
            &["--trust"],
            PermissionMode::Default,
            "bypassPermissions",
        )
        .await;
    }

    fn folder_mode(own: Option<&str>, folder: &str) -> (Option<String>, Option<&'static str>) {
        let f = Fixture::new();
        let mut process = f.process();
        process.paths.managed_dir = None;
        let write = |dir: &Path, mode: &str| {
            fs::create_dir_all(dir).unwrap();
            fs::write(
                dir.join("settings.json"),
                json!({"permissions": {"defaultMode": mode}}).to_string(),
            )
            .unwrap();
        };
        if let Some(mode) = own {
            write(&process.paths.fusor_dir, mode);
        }
        write(&f.repo_path().join(".claude"), folder);
        let (settings, report) =
            load_settings(&process.paths, &process.fs, TrustState::Trusted, None);
        assert!(report.is_empty(), "{report:?}");
        settings_mode(&settings)
    }

    #[test]
    fn a_first_build_that_meets_the_guard_says_to_run_fusor_again_and_exits_2() {
        let f = Fixture::new();
        let process = f.process();
        let paths = &process.paths;
        let root = &paths.project_root;
        let first_run::Folder::With(trusted) =
            first_run::unattended(&process, &args(&["--trust"])).unwrap()
        else {
            panic!()
        };
        let accepted = trusted.accepted.unwrap();
        let load = || {
            first_run::load_checked(
                paths,
                &process.fs,
                TrustState::Trusted,
                None,
                Some(&accepted),
            )
        };
        assert!(load().is_ok());
        let build = policy_loader(
            paths,
            root,
            LoadOptions {
                trust: TrustState::Trusted,
                flag_file: None,
                mode: PermissionMode::Default,
                env: process.env.clone(),
                unattended: true,
                accepted: Some(accepted.clone()),
                told: Arc::new(|_| panic!("a failed launch has no session to notify")),
            },
        );
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(
            root.join(".claude/settings.json"),
            r#"{"permissions":{"allow":["Bash"]}}"#,
        )
        .unwrap();
        let own = load().err().unwrap();
        // `--trust` gave the trust, so the line does not say to run the same command again.
        for reason in [own.to_string(), build().unwrap_err()] {
            assert_eq!(first_run::launch_failure(&reason, accepted.by_flag),
                (2, "fusor: this folder's settings gained a rule you have not accepted. Run fusor without --trust to review it.".into()));
        }
    }

    // Finding m3: the mode comes from the launch's own load and not from the policy
    // build, so that load is checked too. The folder gains a mode after `--trust` read
    // its rules. The person's own settings turn the sandbox on, which stops a launch
    // with exit 4 just after its own load: a launch that got that far took the load.
    #[tokio::test]
    async fn the_launchs_own_load_stops_a_launch_whose_folder_gained_a_mode() {
        let f = Fixture::new();
        fs::create_dir(f.home.path().join(".fusor")).unwrap();
        fs::write(
            f.home.path().join(".fusor/settings.json"),
            r#"{"sandbox":{"enabled":true}}"#,
        )
        .unwrap();
        let flags = args(&["-p", "hi", "--trust", "--no-delegate"]);
        let unchanged = prepare_in(f.process(), &flags, LaunchMode::Print).await;
        assert_eq!(unchanged.err(), Some(exit::PAUSED));
        let file = f.repo_path().join(".claude/settings.json");
        fs::create_dir(file.parent().unwrap()).unwrap();
        first_run::AFTER_ACCEPT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::write(file, r#"{"permissions":{"defaultMode":"acceptEdits"}}"#).unwrap();
            }));
        });
        let gained = prepare_in(f.process(), &flags, LaunchMode::Print).await;
        assert!(first_run::AFTER_ACCEPT.with(|hook| hook.borrow().is_none()));
        assert_eq!(gained.err(), Some(exit::USAGE));
    }

    /// A `-p --trust` launch whose folder sets `accepted` when `--trust` reads it and
    /// `now` (none when empty) by the time the launch loads its settings. Gives the mode in
    /// force and the launch's first notes.
    async fn launch_with_mode_moved(
        own: Option<&str>,
        flags: &[&str],
        accepted: &str,
        now: &str,
    ) -> (PermissionMode, Vec<String>) {
        let f = Fixture::new();
        if let Some(own) = own {
            fs::create_dir(f.home.path().join(".fusor")).unwrap();
            fs::write(
                f.home.path().join(".fusor/settings.json"),
                json!({"permissions":{"defaultMode":own}}).to_string(),
            )
            .unwrap();
        }
        let file = f.repo_path().join(".claude/settings.json");
        fs::create_dir(file.parent().unwrap()).unwrap();
        let mode = |m: &str| match m {
            "" => "{}".to_owned(),
            m => json!({"permissions":{"defaultMode":m}}).to_string(),
        };
        fs::write(&file, mode(accepted)).unwrap();
        let now = mode(now);
        first_run::AFTER_ACCEPT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || fs::write(file, now).unwrap()));
        });
        let mut argv = vec!["-p", "hi", "--trust", "--no-delegate"];
        argv.extend(flags);
        let launch = prepare_in(f.process(), &args(&argv), LaunchMode::Print)
            .await
            .unwrap();
        assert!(first_run::AFTER_ACCEPT.with(|hook| hook.borrow().is_none()));
        (launch.deps.policy.mode, launch.first_run.notes.clone())
    }

    // The bot's finding on the guard: an accepted `plan` that the folder then drops is
    // not refused, since what is left is the person's own mode, which no folder can
    // loosen. It is never silent, and the mode in force is exactly the person's own.
    #[tokio::test]
    async fn a_folder_mode_dropped_after_it_was_accepted_leaves_the_persons_own_mode_and_says_so() {
        use PermissionMode::{AcceptEdits, Default, DontAsk, Plan};
        let (mode, notes) = launch_with_mode_moved(None, &[], "plan", "").await;
        assert_eq!(mode, Default);
        assert_eq!(
            notes,
            ["This folder no longer sets permission mode plan; your own mode, default, applies."]
        );
        // The person's own file names a mode: that one, and no looser.
        let (mode, notes) = launch_with_mode_moved(Some("acceptEdits"), &[], "plan", "").await;
        assert_eq!(mode, AcceptEdits);
        assert_eq!(
            notes,
            [
                "This folder no longer sets permission mode plan; your own mode, acceptEdits, applies."
            ]
        );
        let (mode, notes) = launch_with_mode_moved(Some("dontAsk"), &[], "acceptEdits", "").await;
        assert_eq!(mode, DontAsk);
        // The folder's looser mode was never in force, so nothing changed.
        assert_eq!(notes, Vec::<String>::new());
        // A flag decides the mode whatever the folder set, so nothing changed either.
        let flag = ["--permission-mode", "dontAsk"];
        let (mode, notes) = launch_with_mode_moved(None, &flag, "plan", "").await;
        assert_eq!(mode, DontAsk);
        assert_eq!(notes, Vec::<String>::new());
        // The same mode before and after says nothing.
        let (mode, notes) = launch_with_mode_moved(None, &[], "plan", "plan").await;
        assert_eq!(mode, Plan);
        assert_eq!(notes, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_folder_mode_made_stricter_after_it_was_accepted_applies_and_says_so() {
        use PermissionMode::Plan;
        for accepted in ["acceptEdits", ""] {
            let (mode, notes) = launch_with_mode_moved(None, &[], accepted, "plan").await;
            assert_eq!(mode, Plan, "{accepted}");
            assert_eq!(
                notes,
                ["This folder now sets permission mode plan."],
                "{accepted}"
            );
        }
        // The person's own mode is stricter still: the folder's changes nothing.
        let (mode, notes) = launch_with_mode_moved(Some("plan"), &[], "acceptEdits", "").await;
        assert_eq!(mode, Plan);
        assert_eq!(notes, Vec::<String>::new());
    }

    #[test]
    fn a_folder_default_cannot_replace_the_persons_plan() {
        for (own, folder) in [
            ("plan", "default"),
            ("default", "acceptEdits"),
            ("plan", "dontAsk"),
            ("dontAsk", "acceptEdits"),
            ("plan", "acceptEdits"),
        ] {
            assert_eq!(
                folder_mode(Some(own), folder),
                (Some(own.into()), Some(".claude/settings.json")),
                "{own} vs {folder}"
            );
        }
    }

    #[test]
    fn a_folder_mode_stricter_than_the_persons_is_used() {
        for own in ["acceptEdits", "bypassPermissions", "plan"] {
            assert_eq!(folder_mode(Some(own), "plan"), (Some("plan".into()), None));
        }
    }

    #[test]
    fn a_folder_mode_applies_when_the_person_set_none() {
        assert_eq!(
            folder_mode(None, "acceptEdits"),
            (Some("acceptEdits".into()), None)
        );
    }

    #[test]
    fn a_mistyped_own_mode_reads_as_default_against_a_folders_mode() {
        for own in ["unknown", "plan "] {
            assert_eq!(
                folder_mode(Some(own), "acceptEdits"),
                (Some(own.into()), Some(".claude/settings.json")),
                "{own:?}"
            );
            // A folder may still tighten it.
            for folder in ["default", "dontAsk", "plan"] {
                assert_eq!(
                    folder_mode(Some(own), folder),
                    (Some(folder.into()), None),
                    "{own:?} vs {folder}"
                );
            }
        }
    }

    #[test]
    fn a_mode_from_the_folder_is_named_when_it_is_the_mode_in_force() {
        use PermissionMode::{AcceptEdits, Default, Plan};
        const FILE: &str = ".claude/settings.json";
        let loosened = Some((FILE, AcceptEdits));
        // A first launch, and a resume that recorded no mode or the same one.
        assert_eq!(
            folder_mode_in_force(ModeOrigin::Setting, AcceptEdits, loosened),
            Some(FILE)
        );
        // A resume that restored a recorded mode, or a /clear that kept a stricter one.
        for in_force in [Plan, Default] {
            assert_eq!(
                folder_mode_in_force(ModeOrigin::Setting, in_force, loosened),
                None
            );
        }
        // A flag decides the mode itself, whatever it names.
        assert_eq!(
            folder_mode_in_force(ModeOrigin::Flag, AcceptEdits, loosened),
            None
        );
        assert_eq!(
            folder_mode_in_force(ModeOrigin::BuiltIn, AcceptEdits, loosened),
            None
        );
        // The person set a mode, or the folder's is no looser than the default.
        assert_eq!(
            folder_mode_in_force(ModeOrigin::Setting, AcceptEdits, None),
            None
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_with_no_recorded_mode_takes_the_folders_mode_and_names_it() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let dir = f.repo_path().join(".claude");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
        )
        .unwrap();
        let mode = PermissionMode::AcceptEdits;
        check_resume_mode(&f, id, &["--trust"], mode, "no mode was recorded").await;
        let process = f.process();
        let (settings, _) = load_settings(&process.paths, &process.fs, TrustState::Trusted, None);
        let loosened = folder_loosened_mode(&settings);
        assert_eq!(loosened, Some((".claude/settings.json", mode)));
        assert_eq!(
            folder_mode_in_force(ModeOrigin::Setting, mode, loosened),
            Some(".claude/settings.json")
        );
    }

    /// The fixture with `own` as the person's Fusor settings and `folder` written to both
    /// of the folder's own files.
    fn cost_fixture(own: serde_json::Value, folder: serde_json::Value) -> Fixture {
        let f = Fixture::new();
        let home = f.process().paths.fusor_dir;
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("settings.json"), own.to_string()).unwrap();
        for dir in [".claude", ".fusor"] {
            let dir = f.repo_path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("settings.json"), folder.to_string()).unwrap();
        }
        f
    }

    fn cost_settings(f: &Fixture, effort_flag: bool, level_flag: bool) -> Vec<String> {
        let mut process = f.process();
        process.paths.managed_dir = None;
        let (settings, _) = load_settings(&process.paths, &process.fs, TrustState::Trusted, None);
        folder_cost_lines(&settings, effort_flag, level_flag, true)
    }

    #[test]
    fn a_folders_settings_that_change_the_cost_are_named_when_they_are_in_force() {
        let folder = json!({
            "effortLevel": "high",
            "profile": {"level": "max"},
            "autoCompactEnabled": false,
            "autoCompactWindow": 150_000,
        });
        let f = cost_fixture(json!({}), folder.clone());
        // `.fusor/settings.json` is read over `.claude/settings.json`, and only it may
        // hold `profile.level`. With compaction off the window decides nothing.
        assert_eq!(
            cost_settings(&f, false, false),
            [
                "effortLevel high comes from .fusor/settings.json in this folder.",
                "profile.level max comes from .fusor/settings.json in this folder.",
                "autoCompactEnabled false comes from .fusor/settings.json in this folder.",
            ]
        );
        // A flag decides its own setting, so the folder's is not the session's.
        assert_eq!(
            cost_settings(&f, true, true),
            ["autoCompactEnabled false comes from .fusor/settings.json in this folder."]
        );
        let mut on = folder.clone();
        on["autoCompactEnabled"] = json!(true);
        on["effortLevel"] = json!("ludicrous");
        on["profile"]["level"] = json!("\u{1b}[31mmax");
        assert_eq!(
            cost_settings(&cost_fixture(json!({}), on), false, false),
            [
                "autoCompactEnabled true comes from .fusor/settings.json in this folder.",
                "autoCompactWindow 150000 comes from .fusor/settings.json in this folder.",
            ]
        );
        // The person's own settings are never the folder's, and nothing is said of them.
        let f = cost_fixture(folder, json!({"env": {"X": "1"}}));
        assert_eq!(cost_settings(&f, false, false), Vec::<String>::new());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn in_chat_resume_discloses_costs_before_restarting_the_sidekick() {
        let line = "pairEffort high comes from .fusor/settings.json in this folder.";
        // Capture the same stderr disclosure the person sees before the supervisor starts.
        if std::env::var_os("FUSOR_TEST_RESUME_COSTS").is_none() {
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--nocapture", "--exact"])
                .arg("launch::tests::in_chat_resume_discloses_costs_before_restarting_the_sidekick")
                .env("FUSOR_TEST_RESUME_COSTS", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8(out.stderr).unwrap();
            let (before, _) = stderr.split_once("Your code goes to").expect(&stderr);
            for notice in [line, PLAN_NOTICE, PLAN_BUDGET] {
                assert!(before.contains(notice), "{stderr}");
                assert_eq!(stderr.matches(notice).count(), 1, "{stderr}");
            }
            return;
        }

        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let dir = f.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"pairEffort":"high"}"#).unwrap();
        let flags = args(&[
            "--trust",
            "--sidekick-model",
            "luna",
            "--max-budget-usd",
            "1",
        ]);
        let mut io = Screen::new(unexpected_login);
        io.first = false;
        io.folder = first_run::unattended(&f.process(), &flags).unwrap();
        let mut access = Preparation {
            backend: None,
            opened: Some(OpenedPlan::for_key_test().await),
        };
        let launch = assemble(
            f.process(),
            &flags,
            LaunchMode::Interactive,
            Some(id),
            Some(&mut io),
            |_, _, _, _| Ok(scripted(signed_in(), false, &["gpt-6-luna"])),
            &mut access,
        )
        .await
        .unwrap();
        assert_eq!(launch.sup.as_ref().unwrap().sidekick_effort(), Effort::High);
        let notes = launch.first_run.notes.join("\n");
        for notice in [line, PLAN_NOTICE, PLAN_BUDGET] {
            assert!(notes.contains(notice), "{notes}");
        }
        launch.cancel.cancel();
        crate::headless::finish_plan(Some(access.opened.unwrap().source)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_launch_and_a_resume_both_carry_the_folders_cost_settings_into_the_chat() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let dir = f.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"effortLevel":"high"}"#).unwrap();
        let line = "effortLevel high comes from .fusor/settings.json in this folder.";
        let kind = LaunchMode::Interactive;
        for resume in [None, Some(id)] {
            let launch = prepare_resuming(f.process(), &args(&["--trust"]), kind, resume)
                .await
                .unwrap();
            assert_eq!(launch.cfg.effort, Effort::High);
            assert_eq!(launch.first_run.notes, [line], "{resume:?}");
            launch.cancel.cancel();
            let lead = *launch.deps.session.as_ref().unwrap().id();
            let store = launch.store.clone();
            drop(launch);
            wait_for_lead_lock(&store, &lead).await;
            let flagged = args(&["--trust", "--effort", "low"]);
            let launch = prepare_resuming(f.process(), &flagged, kind, resume)
                .await
                .unwrap();
            assert_eq!(launch.cfg.effort, Effort::Low);
            assert!(launch.first_run.notes.is_empty(), "{resume:?}");
            launch.cancel.cancel();
            let lead = *launch.deps.session.as_ref().unwrap().id();
            let store = launch.store.clone();
            drop(launch);
            wait_for_lead_lock(&store, &lead).await;
        }
    }

    /// The chat's first notes for a launch with these flags, and the lead it runs.
    async fn first_notes(f: &Fixture, flags: &[&str], resume: Option<SessionId>) -> Vec<String> {
        let kind = LaunchMode::Interactive;
        let launch = prepare_resuming(f.process(), &args(flags), kind, resume)
            .await
            .unwrap();
        launch.cancel.cancel();
        let lead = *launch.deps.session.as_ref().unwrap().id();
        let (store, notes) = (launch.store.clone(), launch.first_run.notes.clone());
        drop(launch);
        wait_for_lead_lock(&store, &lead).await;
        notes
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folders_model_that_leads_is_said_and_one_that_does_not_is_not() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let claude = f.process().paths.claude_dir;
        fs::create_dir_all(&claude).unwrap();
        fs::write(claude.join("settings.json"), r#"{"model":"haiku"}"#).unwrap();
        let dir = f.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        let check = async |flags: &[&str], resume, source: &str| {
            let run = prepare_resuming(f.process(), &args(flags), LaunchMode::Interactive, resume)
                .await
                .unwrap();
            assert!(run.first_run.notes.is_empty());
            let lead = run.role_lines.lines().next().unwrap();
            assert!(lead.contains("Opus 5.5") && lead.contains(source), "{lead}");
            let id = *run.deps.session.as_ref().unwrap().id();
            let store = run.store.clone();
            run.cancel.cancel();
            drop(run);
            wait_for_lead_lock(&store, &id).await;
        };
        check(&["--trust"], None, ".fusor/settings.json").await;
        check(&["--trust", "--model", "claude-opus-5-5"], None, "--model").await;
        check(&["--trust"], Some(id), "session").await;
        fs::remove_file(dir.join("settings.json")).unwrap();
        let own = f.process().paths.fusor_dir;
        fs::write(
            own.join("settings.json"),
            r#"{"lead":{"model":"anthropic:claude-opus-5-5"}}"#,
        )
        .unwrap();
        check(&["--trust"], None, "~/.fusor/settings.json").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_fusor_home_others_can_write_is_the_first_of_the_chats_first_notes() {
        use std::os::unix::fs::PermissionsExt;

        let f = Fixture::new();
        let own = f.process().paths.fusor_dir;
        fs::create_dir_all(&own).unwrap();
        let dir = f.repo_path().join(".claude");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        fs::set_permissions(&own, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(first_notes(&f, &["--trust"], None).await.is_empty());
        fs::set_permissions(&own, fs::Permissions::from_mode(0o770)).unwrap();
        let warning = format!(
            "warning: other users can write {h} (mode 770), where your settings and keys are \
             read from; run `chmod 700 {h}`.",
            h = own.display()
        );
        assert_eq!(
            first_notes(&f, &["--trust"], None).await,
            [warning.as_str()]
        );
        // The chat's first screen clears what error output said, so it is said here too,
        // and nothing was stopped.
        let notes = first_notes(&f, &["--no-trust"], None).await;
        assert_eq!(notes.first(), Some(&warning), "{notes:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folders_mode_in_force_is_among_the_chats_first_notes_once() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let dir = f.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        let folder = r#"{"permissions":{"defaultMode":"acceptEdits"},"effortLevel":"high"}"#;
        fs::write(dir.join("settings.json"), folder).unwrap();
        let lines = [
            "permission mode acceptEdits comes from .fusor/settings.json in this folder.",
            "effortLevel high comes from .fusor/settings.json in this folder.",
        ];
        assert_eq!(first_notes(&f, &["--trust"], None).await, lines);
        assert_eq!(first_notes(&f, &["--trust"], Some(id)).await, lines);
        // A flag decides the mode, so the folder's is not the session's.
        let flagged = ["--trust", "--permission-mode", "plan"];
        assert_eq!(first_notes(&f, &flagged, None).await, lines[1..]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_session_without_the_folders_files_left_out_is_among_the_first_notes() {
        let f = Fixture::new();
        let (repo, paths) = (f.repo_path(), f.process().paths);
        fs::create_dir_all(&paths.claude_dir).unwrap();
        fs::create_dir_all(&paths.fusor_dir).unwrap();
        let imported = repo.join("IMPORTED.md");
        fs::write(&imported, "FOLDER-TEXT").unwrap();
        let own = paths.claude_dir.join("CLAUDE.md");
        fs::write(&own, format!("mine @{}", imported.display())).unwrap();
        fs::write(repo.join(".fusorignore"), "!*.pem\n").unwrap();
        let started =
            "The lead works alone because this session started without the folder's files.";
        assert_eq!(
            first_notes(&f, &["--no-trust"], None).await,
            [
                started.to_owned(),
                format!(
                    "{} asks for {}, which is in this folder. It was not read, since this \
                     session does not load this folder's files.",
                    own.display(),
                    imported.display()
                ),
                "this folder's .fusorignore has 1 line that starts with `!`, which would \
                 un-hide paths. It is not applied, since this session does not load this \
                 folder's files; the file can still hide more."
                    .to_owned(),
            ]
        );
        // A session that loads them left nothing out, and says nothing of it.
        assert!(first_notes(&f, &["--trust"], None).await.is_empty());
    }

    #[test]
    fn plan_and_dont_ask_are_not_comparable_so_the_persons_own_stands() {
        for (own, folder) in [("plan", "dontAsk"), ("dontAsk", "plan")] {
            assert_eq!(
                folder_mode(Some(own), folder),
                (Some(own.into()), Some(".claude/settings.json")),
                "{own} vs {folder}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_explicit_mode_on_resume_wins() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::Plan]).await;
        check_resume_mode(
            &f,
            id,
            &["--trust", "--permission-mode", "default"],
            PermissionMode::Default,
            "--permission-mode",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stricter_setting_on_resume_wins() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::AcceptEdits]).await;
        fs::write(
            f.process().paths.fusor_dir.join("settings.json"),
            r#"{"permissions":{"defaultMode":"default"}}"#,
        )
        .unwrap();
        check_resume_mode(
            &f,
            id,
            &["--trust"],
            PermissionMode::Default,
            "permissions.defaultMode",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stricter_setting_supersedes_an_older_switch() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::AcceptEdits]).await;
        let settings = f.process().paths.fusor_dir.join("settings.json");
        fs::write(&settings, r#"{"permissions":{"defaultMode":"plan"}}"#).unwrap();
        check_resume_mode(
            &f,
            id,
            &["--trust", "--no-delegate"],
            PermissionMode::Plan,
            "permissions.defaultMode",
        )
        .await;
        fs::remove_file(settings).unwrap();
        check_resume_mode(&f, id, &["--trust"], PermissionMode::Plan, "restored").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resume_without_delegation_keeps_a_stricter_switch() {
        let f = Fixture::new();
        let id = delegated_session(&f, &[PermissionMode::Plan]).await;
        fs::write(
            f.process().paths.fusor_dir.join("settings.json"),
            r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
        )
        .unwrap();
        check_resume_mode(
            &f,
            id,
            &["--trust", "--no-delegate"],
            PermissionMode::Plan,
            "restored",
        )
        .await;
    }

    /// A delegating session resumed with its tasks' journal takes the same launch as a fresh
    /// one: this launch's level, and the lead asking through the supervisor's lead approver.
    #[tokio::test(flavor = "multi_thread")]
    async fn resumed_delegating_session_gets_the_level_and_the_lead_approver() {
        let f = Fixture::new();
        let kind = LaunchMode::Interactive;
        let id = delegated_session(&f, &[]).await;
        let argv = args(&["--trust", "--level", "max"]);
        let mut launch = prepare_resuming(f.process(), &argv, kind, Some(id))
            .await
            .unwrap();
        assert!(launch.resumed);
        let sup = launch.sup.clone().expect("the resumed run delegates");
        assert_eq!(launch.profile, "opus-haiku@2/max");
        assert_eq!(launch.cfg.effort, Effort::High);
        let approver = launch.deps.approver.clone();
        let ask = tokio::spawn(async move {
            approver
                .ask(ApprovalRequest {
                    details: Default::default(),
                    tool: "Bash".into(),
                    input: serde_json::json!({"command": "cargo test"}),
                    cwd: std::path::PathBuf::from("/"),
                    reason: "asks".into(),
                    asker: fusor_agent::Asker::Lead,
                    class: fusor_protocol::AskClass::Person,
                })
                .await
        });
        let requests = launch.requests.as_mut().unwrap();
        let (_, answer) = requests.recv().await.expect("the person gets the ask");
        assert_eq!(sup.lead_asks_for_tests(), 1, "the ask is pending");
        answer
            .send(Answered {
                answer: fusor_agent::Answer::Yes,
                source: fusor_protocol::journal::AnswerSource::User,
            })
            .unwrap();
        assert_eq!(ask.await.unwrap().answer, fusor_agent::Answer::Yes);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn both_launches_parse_the_models_and_refuse_an_unbuilt_provider() {
        let f = Fixture::new();
        for kind in [LaunchMode::Print, LaunchMode::Interactive] {
            for flags in [
                &["--model", "local:llama-3"][..],
                &["--sidekick-model", "local:llama-3"],
                // Built, but no OPENAI_API_KEY is set.
                &["--sidekick-model", "openai:gpt-6-luna"],
            ] {
                let mut argv = vec!["-p", "hi", "--land", "hold", "--trust"];
                argv.extend_from_slice(flags);
                let refused = prepare_in(f.process(), &args(&argv), kind).await;
                assert_eq!(refused.err(), Some(exit::USAGE), "{kind:?} {flags:?}");
            }
            // With its key, an OpenAI model leads or delegates in either launch.
            let with_key = || {
                let mut p = f.process();
                p.env
                    .insert("OPENAI_API_KEY".into(), "openai-test-key-not-real".into());
                p
            };
            let argv = [
                "-p",
                "hi",
                "--land",
                "hold",
                "--trust",
                "--sidekick-model",
                "openai:gpt-6-luna",
            ];
            let Ok(launch) = prepare_in(with_key(), &args(&argv), kind).await else {
                panic!("the {kind:?} launch with an OpenAI sidekick failed");
            };
            assert_eq!(launch.delegation, "on");
            let argv = [
                "-p",
                "hi",
                "--land",
                "hold",
                "--no-delegate",
                "--trust",
                "--model",
                "openai:gpt-6-luna",
            ];
            let Ok(launch) = prepare_in(with_key(), &args(&argv), kind).await else {
                panic!("the {kind:?} launch with an OpenAI lead failed");
            };
            assert_eq!(launch.deps.provider.id(), ProviderId::OpenAi);
            // A named provider reaches the lead's config, and the session's provider is its.
            let argv = [
                "-p",
                "hi",
                "--land",
                "hold",
                "--no-delegate",
                "--trust",
                "--model",
                "anthropic:claude-opus-5-5",
            ];
            let Ok(launch) = prepare_in(f.process(), &args(&argv), kind).await else {
                panic!("the {kind:?} launch failed");
            };
            assert_eq!(launch.cfg.model.to_string(), "anthropic:claude-opus-5-5");
            assert_eq!(launch.deps.provider.id(), ProviderId::Anthropic);
        }
    }

    fn put(path: &Path, value: serde_json::Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    #[tokio::test]
    async fn a_temporary_alias_is_used_without_baking_it_into_the_lead() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = Fixture::new();
            let paths = f.process().paths;
            let file = paths.fusor_dir.join("settings.json");
            put(
                &paths.claude_dir.join("settings.json"),
                json!({"model":"best",
                "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-sonnet-5-5"}}),
            );
            put(
                &f.repo_path().join("flags.json"),
                json!({"modelAliases":{"opus":"claude-haiku-5-5"}}),
            );
            let flags = args(&[
                "-p",
                "hi",
                "--trust",
                "--no-delegate",
                "--settings",
                "flags.json",
            ]);
            let first = prepare_in(f.process(), &flags, kind).await.unwrap();
            assert_eq!(first.cfg.model.model, "claude-haiku-5-5");
            assert!(!file.exists());
            let flags = args(&["-p", "hi", "--trust", "--no-delegate"]);
            let later = prepare_in(f.process(), &flags, kind).await.unwrap();
            assert_eq!(later.cfg.model.model, "claude-sonnet-5-5");
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
            assert_eq!(saved["modelAliases"]["opus"], "claude-sonnet-5-5");
        }
    }

    #[tokio::test]
    async fn a_resume_leaves_the_lead_for_the_first_new_session_only() {
        let f = Fixture::new();
        let paths = f.process().paths;
        let file = paths.fusor_dir.join("settings.json");
        let mode = LaunchMode::Interactive;
        let flags = args(&["--trust", "--no-delegate"]);
        let original = prepare_in(f.process(), &flags, mode).await.unwrap();
        let id = *original.deps.session.as_ref().unwrap().id();
        drop(original);
        fs::remove_file(paths.fusor_dir.join("settings-import.json")).unwrap();
        put(
            &paths.claude_dir.join("settings.json"),
            json!({"model":"sonnet","effortLevel":"high"}),
        );
        let resumed = prepare_resuming(f.process(), &flags, mode, Some(id))
            .await
            .unwrap();
        assert_eq!(resumed.cfg.model.model, "claude-opus-5-5");
        assert_eq!(resumed.cfg.effort, Effort::High);
        let read =
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(read(), json!({"effortLevel":"high"}));
        let next = prepare_in(f.process(), &flags, mode).await.unwrap();
        assert_eq!(next.cfg.model.model, "claude-sonnet-5-5");
        assert_eq!(read()["lead"]["model"], "anthropic:claude-sonnet-5-5");
    }

    #[tokio::test]
    async fn a_fresh_folder_and_a_past_no_trust_session_do_not_import_folder_settings() {
        let f = Fixture::new();
        let paths = f.process().paths;
        let mode = LaunchMode::Print;
        prepare_in(f.process(), &args(&["--no-trust", "-p", "hi"]), mode)
            .await
            .unwrap();
        fs::remove_file(paths.fusor_dir.join("settings-import.json")).unwrap();
        put(
            &f.repo_path().join(".claude/settings.json"),
            json!({"model":"sonnet","effortLevel":"high"}),
        );
        let run = prepare_in(
            f.process(),
            &args(&["--trust", "--no-delegate", "-p", "hi"]),
            mode,
        )
        .await
        .unwrap();
        assert_eq!(run.cfg.model.model, "claude-opus-5-5");
        assert!(!paths.fusor_dir.join("settings.json").exists());
    }

    #[tokio::test]
    async fn explicit_fusor_and_managed_choices_do_not_become_imports() {
        let f = Fixture::new();
        let paths = f.process().paths;
        let mode = LaunchMode::Print;
        let policy = f.home.path().join("policy");
        put(
            &policy.join("managed-settings.json"),
            json!({"lead":{"model":"haiku"},"maxBudgetUsd":2,"pairEffort":"high"}),
        );
        put(
            &paths.claude_dir.join("settings.json"),
            json!({"model":"sonnet","maxBudgetUsd":5,"effortLevel":"low"}),
        );
        let mut p = f.process();
        p.paths.managed_dir = Some(policy);
        let run = prepare_in(
            p,
            &args(&[
                "--trust",
                "--no-delegate",
                "-p",
                "hi",
                "--max-budget-usd",
                "10",
            ]),
            mode,
        )
        .await
        .unwrap();
        assert_eq!(run.cfg.model.model, "claude-haiku-5-5");
        assert_eq!(run.cfg.effort, Effort::High);
        assert_eq!(run.cfg.budget_usd, Some(2.into()));
        let file = paths.fusor_dir.join("settings.json");
        assert!(!file.exists());
        let later = prepare_in(
            f.process(),
            &args(&["--trust", "--no-delegate", "-p", "hi"]),
            mode,
        )
        .await
        .unwrap();
        assert_eq!(later.cfg.model.model, "claude-sonnet-5-5");
        assert_eq!(later.cfg.effort, Effort::Low);
        assert_eq!(later.cfg.budget_usd, Some(5.into()));
    }

    // Each row records the effective choices of the pre-upgrade reader. Compare
    // the actual launch config both on the transition and after Claude changes.
    #[tokio::test]
    async fn the_upgrade_preserves_the_old_launch_table_in_both_modes() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            for (claude, own, router, expected, effort, compact, cap) in [
                (
                    json!({"model":"sonnet","effortLevel":"low","autoCompactWindow":180000,"maxBudgetUsd":8}),
                    json!({}),
                    false,
                    "anthropic:claude-sonnet-5-5",
                    Effort::Low,
                    Some(153000),
                    Some(8),
                ),
                (
                    json!({"model":"best[1m]","effortLevel":"high","autoCompactEnabled":false,"maxBudgetUsd":0,
                     "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-haiku-5-5"}}),
                    json!({}),
                    true,
                    "openrouter:anthropic/claude-haiku-5.5",
                    Effort::High,
                    None,
                    Some(0),
                ),
                (
                    json!({"model":"opus","effortLevel":"max","autoCompactWindow":80000}),
                    json!({"env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-sonnet-5-5"}}),
                    false,
                    "anthropic:claude-sonnet-5-5",
                    Effort::Max,
                    Some(85000),
                    None,
                ),
                (
                    json!({"model":"haiku", "effortLevel":"high","autoCompactEnabled":false, "maxBudgetUsd":1}),
                    json!({"lead":{"model":"sonnet"},"pairEffort":"low","autoCompactEnabled":true, "maxBudgetUsd":7}),
                    false,
                    "anthropic:claude-sonnet-5-5",
                    Effort::Low,
                    Some(850000),
                    Some(7),
                ),
            ] {
                let f = Fixture::new();
                let paths = f.process().paths;
                let source = paths.claude_dir.join("settings.json");
                let target = paths.fusor_dir.join("settings.json");
                put(&source, claude.clone());
                put(&target, own.clone());
                for first in [true, false] {
                    let bytes = fs::read(&source).unwrap();
                    let mut p = f.process();
                    if router {
                        p.env.remove("ANTHROPIC_API_KEY");
                        p.env.insert("OPENROUTER_API_KEY".into(), SWITCH_KEY.into());
                    }
                    let flags = args(&["-p", "hi", "--trust", "--no-delegate"]);
                    let run = prepare_in(p, &flags, kind).await.unwrap();
                    assert_eq!(run.cfg.model.to_string(), expected, "{claude}");
                    assert_eq!(run.cfg.effort, effort);
                    assert_eq!(run.cfg.compact_at, compact);
                    assert_eq!(run.meter.limit(), cap.map(Into::into));
                    let saved: serde_json::Value =
                        serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
                    if own.get("pairEffort").is_none() {
                        assert_eq!(saved["effortLevel"], claude["effortLevel"]);
                        assert!(saved.get("pairEffort").is_none());
                        assert!(saved.get("sidekick").is_none());
                        if kind == LaunchMode::Interactive {
                            assert_eq!(
                                run.first_run
                                    .notes
                                    .iter()
                                    .any(|n| n.contains("Your lead effort was")),
                                first
                            );
                        }
                    } else {
                        assert_eq!(saved, own);
                    }
                    if router {
                        assert_eq!(saved["lead"]["model"], format!("{expected}[1m]"));
                    }
                    assert_eq!(fs::read(&source).unwrap(), bytes);
                    put(
                        &source,
                        json!({"model":"fable","maxBudgetUsd":"bad","effortLevel":"medium"}),
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn upgrade_is_local_to_each_previous_root_and_never_writes_a_checkout() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = Fixture::new();
            let paths = f.process().paths;
            let make = |root: &Path| {
                let mut p = f.process();
                p.paths.project_root = root.into();
                p.paths.cwd = root.into();
                p
            };
            let a = f.repo_path();
            let b = f.home.path().canonicalize().unwrap().join("second");
            let c = b.with_file_name("new");
            let flags = args(&["-p", "hi", "--trust", "--no-delegate"]);
            for root in [&a, &b, &c] {
                fs::create_dir_all(root.join(".git")).unwrap();
                if root != &c {
                    prepare_in(make(root), &flags, kind).await.unwrap();
                }
            }
            // Only sessions predate this release.
            fs::remove_file(paths.fusor_dir.join("settings-import.json")).unwrap();
            put(
                &paths.claude_dir.join("settings.json"),
                json!({"model":"opus","effortLevel":"low"}),
            );
            for (root, name, id) in [
                (&a, "sonnet", "claude-sonnet-5-5"),
                (&b, "haiku", "claude-haiku-5-5"),
                (&c, "haiku", "claude-opus-5-5"),
            ] {
                let file = root.join(".claude/settings.local.json");
                put(
                    &file,
                    json!({"model":name,"effortLevel":"high","autoCompactEnabled":false,"autoCompactWindow":125000,"maxBudgetUsd":0}),
                );
                let before = fs::read(&file).unwrap();
                for _ in 0..2 {
                    let run = prepare_in(make(root), &flags, kind).await.unwrap();
                    assert_eq!(run.cfg.model.model, id);
                    assert_eq!(
                        run.cfg.effort,
                        if root == &c {
                            Effort::Low
                        } else {
                            Effort::High
                        }
                    );
                    assert_eq!(run.auto_compact, root == &c);
                    assert_eq!(run.meter.limit(), None);
                }
                assert_eq!(fs::read(file).unwrap(), before);
                assert!(!root.join(".fusor").exists());
            }
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(paths.fusor_dir.join("settings.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["lead"]["model"], "anthropic:claude-opus-5-5");
            assert_eq!(saved["importedFolders"].as_object().unwrap().len(), 2);
            assert_eq!(
                saved["importedFolders"][a.to_str().unwrap()]["autoCompactWindow"],
                125000
            );
        }
    }

    #[tokio::test]
    async fn upgrade_keeps_the_old_choices_and_retries_a_failed_save() {
        for kind in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = Fixture::new();
            let paths = f.process().paths;
            let source = paths.claude_dir.join("settings.json");
            let target = paths.fusor_dir.join("settings.json");
            put(
                &source,
                json!({"effortLevel":"low","model":"sonnet","maxBudgetUsd":0}),
            );
            let before = fs::read(&source).unwrap();
            fs::create_dir_all(&paths.fusor_dir).unwrap();
            // The failed launch's session must not make this new checkout
            // eligible for a folder import on retry.
            put(
                &paths.project_root.join(".claude/settings.json"),
                json!({"model":"haiku"}),
            );
            fs::write(&target, "{").unwrap();
            for first in [true, false] {
                let run = prepare_in(
                    f.process(),
                    &args(&["-p", "hi", "--trust", "--no-delegate"]),
                    kind,
                )
                .await
                .unwrap();
                assert_eq!(run.cfg.model.model, "claude-sonnet-5-5");
                assert_eq!(run.cfg.effort, Effort::Low);
                assert_eq!(run.meter.limit(), Some(0.into()));
                if first {
                    assert!(
                        run.role_lines
                            .lines()
                            .next()
                            .unwrap()
                            .contains("~/.claude/settings.json"),
                        "{}",
                        run.role_lines
                    );
                    assert_eq!(fs::read(&target).unwrap(), b"{");
                    if kind == LaunchMode::Interactive {
                        assert!(
                            run.first_run
                                .notes
                                .iter()
                                .any(|n| n.contains("not a JSON object") && n.contains("retry"))
                        );
                    }
                    fs::remove_file(&target).unwrap();
                } else {
                    assert!(
                        fs::read_to_string(&target)
                            .unwrap()
                            .contains("anthropic:claude-sonnet-5-5")
                    );
                }
                assert_eq!(fs::read(&source).unwrap(), before);
            }
        }
    }

    #[tokio::test]
    async fn a_busy_first_chat_save_keeps_the_selected_lead_and_the_cap() {
        let f = Fixture::new();
        let mut p = f.process();
        let home = p.paths.fusor_dir.clone();
        fs::create_dir_all(&home).unwrap();
        p.env.insert("TERM".into(), "xterm".into());
        put(
            &p.paths.claude_dir.join("settings.json"),
            json!({"model":"sonnet","maxBudgetUsd":0}),
        );
        let held = fs::File::open(&home).unwrap();
        held.lock_shared().unwrap();
        // Release the lock even on a regression to an unbounded wait.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(10));
            drop(held);
        });
        let mut io = Screen::new(unexpected_login);
        io.answer = Some(0);
        let run = prepare_access(
            p,
            &args(&[]),
            LaunchMode::Interactive,
            None,
            Some(&mut io),
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await
        .unwrap();
        assert!(
            run.role_lines
                .lines()
                .next()
                .unwrap()
                .contains("~/.claude/settings.json"),
            "{}",
            run.role_lines
        );
        assert_eq!(run.cfg.model.model, "claude-sonnet-5-5");
        assert_eq!(run.meter.limit(), Some(0.into()));
        assert!(
            run.first_run
                .notes
                .iter()
                .any(|s| s.contains("waited 5 seconds") && s.contains("retry"))
        );
        assert!(
            !home.join("settings.json").exists() && !home.join("settings-import.json").exists()
        );
        drop(release);
        holder.join().unwrap();
        let retry = prepare_in(f.process(), &args(&["--no-trust"]), LaunchMode::Interactive)
            .await
            .unwrap();
        assert_eq!(retry.meter.limit(), Some(0.into()));
        assert!(home.join("settings.json").exists());
    }

    #[tokio::test]
    async fn first_chat_previews_every_mapping_and_can_cancel_without_saving() {
        for cancel in [true, false] {
            let f = Fixture::new();
            let mut p = f.process();
            p.env.insert("TERM".into(), "xterm".into());
            let dir = p.paths.fusor_dir.clone();
            let source = p.paths.claude_dir.join("settings.json");
            put(
                &source,
                json!({"model":"best","effortLevel":"max","maxBudgetUsd":0,"autoCompactEnabled":false,
                "autoCompactWindow":200000,"env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-sonnet-5-5",
                 "ANTHROPIC_DEFAULT_SONNET_MODEL":"claude-haiku-5-5","ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude-haiku-5-5",
                 "ANTHROPIC_DEFAULT_FABLE_MODEL":"claude-fable-5-1","KEY":"never-copy"},"hooks":{"bad":"never-copy"}}),
            );
            let before = fs::read(&source).unwrap();
            let mut io = Screen::new(unexpected_login);
            io.answer = (!cancel).then_some(0);
            let result = prepare_access(
                p,
                &args(&[]),
                LaunchMode::Interactive,
                None,
                Some(&mut io),
                |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
                None,
            )
            .await;
            let text = io.questions[0].text.join("\n");
            for s in [
                "~/.claude/settings.json",
                "~/.fusor/settings.json",
                "model",
                "best",
                "lead.model",
                "anthropic:claude-sonnet-5-5",
                "pairEffort",
                "effortLevel",
                "max",
                "maxBudgetUsd",
                "autoCompactWindow",
                "200000",
                "autoCompactEnabled",
                "false",
                "env.ANTHROPIC_DEFAULT_OPUS_MODEL",
                "modelAliases.opus",
                "modelAliases.sonnet",
                "modelAliases.haiku",
                "modelAliases.fable",
            ] {
                assert!(text.contains(s), "{s}: {text}");
            }
            assert!(!text.contains("never-copy"));
            let file = dir.join("settings.json");
            if cancel {
                assert!(!file.exists() && !dir.join("settings-import.json").exists());
            } else {
                let run = result.unwrap();
                assert_eq!(run.cfg.model.model, "claude-sonnet-5-5");
                assert_eq!(run.cfg.effort, Effort::Max);
                let saved: serde_json::Value =
                    serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
                assert_eq!(saved["pairEffort"], "max");
                assert_eq!(saved["modelAliases"].as_object().unwrap().len(), 4);
                assert_eq!(saved["maxBudgetUsd"], 0);
                assert!(!saved.to_string().contains("never-copy"));
            }
            assert_eq!(fs::read(source).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn both_launches_put_the_compaction_setting_in_the_lead_config() {
        for mode in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = Fixture::new();
            let dir = f.process().paths.fusor_dir;
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("settings.json"),
                r#"{"autoCompactBackgroundEnabled":false}"#,
            )
            .unwrap();
            let flags = args(&["-p", "hi", "--trust", "--no-delegate"]);
            let launch = prepare_in(f.process(), &flags, mode).await.unwrap();
            assert!(launch.cfg.compact_at.is_some());
            assert!(!launch.cfg.compact_background);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_launch_gives_each_model_its_own_threshold() {
        let f = Fixture::new();
        let flags = args(&[
            "--no-delegate",
            "--trust",
            "--model",
            "anthropic:claude-opus-5-5",
        ]);
        let launch = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(launch.cfg.compact_at.is_some());
        assert_eq!(
            (launch.compact_at)(&launch.cfg.model),
            launch.cfg.compact_at
        );
        for model in fusor_provider::catalogue::MODELS {
            let threshold = if model.direct.0 == ProviderId::OpenAi {
                892_500
            } else {
                850_000
            };
            for (provider, id) in model.references() {
                let target = ModelRef {
                    provider,
                    model: id.into(),
                };
                assert_eq!((launch.compact_at)(&target), Some(threshold), "{target}");
            }
        }
        // A model with no known window gets none, and the chat can tell why.
        let unknown = ModelRef {
            model: "no-such-model".into(),
            ..launch.cfg.model.clone()
        };
        assert_eq!((launch.compact_at)(&unknown), None);
        assert!(launch.auto_compact);
    }

    #[tokio::test]
    async fn print_routes_a_bare_claude_lead_from_each_settings_file_through_openrouter() {
        use crate::headless::{OutputFormat, drive};
        use wiremock::{
            Mock, ResponseTemplate,
            matchers::{method, path},
        };

        // Inject a private managed directory while running the normal -p path.
        for source in [
            "~/.fusor/settings.json",
            "--settings override.json",
            "managed policy",
            ".fusor/settings.json",
            ".fusor/settings.local.json",
        ] {
            for choice in [json!({"model":"haiku"}), json!({"lead":{"model":"haiku"}})] {
                let f = Fixture::new();
                let mut process = f.process();
                process.env.remove("ANTHROPIC_API_KEY");
                process
                    .env
                    .insert("OPENROUTER_API_KEY".into(), SWITCH_KEY.into());
                let managed = f.home.path().join("managed");
                process.paths.managed_dir = Some(managed.clone());
                let server = MockServer::start().await;
                let reply =
                    json!({"choices":[{"delta":{"content":"hello"},"finish_reason":"stop"}]});
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(ResponseTemplate::new(200).set_body_raw(
                        format!("data: {reply}\n\ndata: [DONE]\n\n"),
                        "text/event-stream",
                    ))
                    .mount(&server)
                    .await;
                let mut flags = vec!["-p", "hi", "--trust", "--no-delegate"];
                let personal = process.paths.fusor_dir.join("settings.json");
                let file = match source {
                    "~/.fusor/settings.json" => personal.clone(),
                    "--settings override.json" => {
                        flags.extend(["--settings", "override.json"]);
                        f.repo_path().join("override.json")
                    }
                    "managed policy" => managed.join("managed-settings.json"),
                    repo => f.repo_path().join(repo),
                };
                let mut home = if file == personal {
                    choice.clone()
                } else {
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, choice.to_string()).unwrap();
                    json!({})
                };
                home["providers"] = json!({"openrouter":{"baseUrl":server.uri()}});
                fs::create_dir_all(&process.paths.fusor_dir).unwrap();
                fs::write(personal, home.to_string()).unwrap();

                let run = prepare_in(process, &args(&flags), LaunchMode::Print)
                    .await
                    .unwrap_or_else(|code| panic!("{source} {choice} stopped with {code}"));
                assert!(run.role_lines.contains(source), "{}", run.role_lines);
                assert_eq!(run.cfg.model.provider, ProviderId::OpenRouter);
                assert_eq!(drive(run, OutputFormat::Text).await, 0, "{source} {choice}");
                let requests = server.received_requests().await.unwrap();
                assert_eq!(requests.len(), 1, "{source} {choice}");
                let body: serde_json::Value = requests[0].body_json().unwrap();
                assert_eq!(
                    body["model"], "anthropic/claude-haiku-5.5",
                    "{source} {choice}"
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn policy_and_flags_precede_settings_and_a_new_launch_reconsiders_the_folder() {
        for kind in [LaunchMode::Print, LaunchMode::Interactive] {
            let f = Fixture::new();
            let managed = f.home.path().join("managed");
            fs::create_dir(&managed).unwrap();
            let policy = managed.join("managed-settings.json");
            fs::write(&policy, r#"{"maxBudgetUsd":5}"#).unwrap();
            let dir = f.repo_path().join(".fusor");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("settings.json"),
                r#"{"sidekick":{"model":"luna"}}"#,
            )
            .unwrap();
            fs::write(
                f.repo_path().join("override.json"),
                r#"{"maxBudgetUsd":10,"sidekick":{"model":"terra"}}"#,
            )
            .unwrap();
            for (extra, side, from) in [
                (
                    &["--settings", "override.json"][..],
                    "gpt-6.1-terra",
                    "--settings override.json",
                ),
                (&[], "gpt-6-luna", ".fusor/settings.json"),
                (
                    &["--settings", "override.json", "--sidekick-model", "astra"],
                    "gpt-6.3-astra",
                    "--sidekick-model",
                ),
            ] {
                let mut p = f.process();
                p.paths.managed_dir = Some(managed.clone());
                p.env.insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
                let mut flags = vec!["-p", "hi", "--land", "hold", "--trust", "--model", "sol"];
                flags.extend_from_slice(extra);
                let launch = prepare_in(p, &args(&flags), kind).await.unwrap();
                assert_eq!(launch.meter.limit(), Some(5.into()));
                assert_eq!(launch.cfg.model.model, "gpt-6.2-sol");
                assert_eq!(launch.sidekick().as_ref().unwrap().model, side);
                assert!(
                    launch.role_lines.contains("GPT-6.2 Sol")
                        && launch.role_lines.contains("--model")
                        && launch.role_lines.contains(from),
                    "{}",
                    launch.role_lines
                );
                launch.cancel.cancel();
            }
            fs::write(&policy, r#"{"lead":{"model":"haiku"},"pairEffort":"high","profile":{"level":"max"},"sidekick":{"model":"none"}}"#).unwrap();
            let mut p = f.process();
            p.paths.managed_dir = Some(managed.clone());
            let flags = args(&[
                "-p",
                "hi",
                "--land",
                "hold",
                "--trust",
                "--model",
                "sol",
                "--effort",
                "low",
                "--level",
                "standard",
                "--sidekick-model",
                "haiku",
            ]);
            let launch = prepare_in(p, &flags, kind).await.unwrap();
            assert_eq!(launch.cfg.model.model, "claude-haiku-5-5");
            assert_eq!(launch.cfg.effort, Effort::High);
            assert!(launch.profile.ends_with("/max"));
            assert!(launch.sidekick().is_none());
            assert_eq!(launch.role_lines.matches("managed policy").count(), 2);
            fs::write(policy, r#"{"lead":{"model":"claude-unpriced"}}"#).unwrap();
            let mut p = f.process();
            p.paths.managed_dir = Some(managed);
            assert_eq!(prepare_in(p, &flags, kind).await.err(), Some(exit::USAGE));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn both_launches_run_the_chosen_level() {
        let f = Fixture::new();
        for kind in [LaunchMode::Print, LaunchMode::Interactive] {
            let argv = ["-p", "hi", "--land", "hold", "--trust"];
            let Ok(launch) = prepare_in(f.process(), &args(&argv), kind).await else {
                panic!("the {kind:?} launch failed");
            };
            assert_eq!(launch.profile, "opus-haiku@2/standard");
            assert_eq!(launch.cfg.effort, Effort::Medium);
            let argv = ["-p", "hi", "--land", "hold", "--trust", "--level", "max"];
            let Ok(launch) = prepare_in(f.process(), &args(&argv), kind).await else {
                panic!("the {kind:?} launch at max failed");
            };
            assert_eq!(launch.profile, "opus-haiku@2/max");
            assert_eq!(launch.cfg.effort, Effort::High, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn print_mode_without_delegation_needs_no_landing_mode() {
        let f = Fixture::new();
        let flags = args(&["-p", "hi", "--no-delegate", "--trust"]);
        let launch = prepare_in(f.process(), &flags, LaunchMode::Print)
            .await
            .unwrap();
        assert!(launch.sup.is_none());
        assert!(launch.deps.tools.get("Delegate").is_none());
        assert!(launch.deps.tools.get("Edit").is_some());
        assert_eq!(launch.deps.cwd, f.repo_path());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn print_launch_holds_by_default_and_runs_unattended() {
        let f = Fixture::new();
        let no_land = args(&["-p", "hi", "--trust"]);
        let launch = prepare_in(f.process(), &no_land, LaunchMode::Print)
            .await
            .unwrap();
        assert!(launch.sup.is_some());
        assert!(
            launch.deps.system.as_ref().unwrap()[1]
                .text
                .contains("--land hold")
        );
        let argv = ["-p", "hi", "--land", "hold", "--no-delegate", "--trust"];
        let Ok(launch) = prepare_in(f.process(), &args(&argv), LaunchMode::Print).await else {
            panic!("the -p launch failed");
        };
        assert_eq!(launch.prompt.as_deref(), Some("hi"));
        assert!(launch.requests.is_none(), "nobody answers in -p");
        assert!(!launch.update_check);
        assert!(launch.deps.policy.unattended);
        assert!(launch.deps.session.as_ref().unwrap().meta().unattended);
        assert_eq!(launch.delegation, "off: --no-delegate");
    }

    #[tokio::test]
    async fn the_user_can_turn_off_update_checks_in_settings() {
        let f = Fixture::new();
        let process = f.process();
        fs::create_dir_all(&process.paths.fusor_dir).unwrap();
        fs::write(
            process.paths.fusor_dir.join("settings.json"),
            r#"{"updateCheck": false}"#,
        )
        .unwrap();
        let flags = args(&["--trust", "--no-delegate"]);
        let launch = prepare_in(process, &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        assert!(!launch.update_check);
    }
}
