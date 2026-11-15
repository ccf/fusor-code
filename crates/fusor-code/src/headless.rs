//! `fusor -p`: one unattended lead session. When the repo allows it, the lead delegates to
//! sidekicks through the supervisor, and the run ends with the end-of-run landing (Rulings
//! 34, 43 and 77); otherwise, or with `--no-delegate`, it is M0's lead.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use fusor_agent::{
    Approver, ChannelApprover, CreatedSession, DenyAll, Inbox, LeadConfig, ScanningProvider,
    Session, SessionDeps, SessionError, SpendMeter, TurnOutcome, check_input,
};
use fusor_config::{
    ConfigPaths, MergedSettings, OnDemand, StdFs, TrustState, load_launch_instructions,
    load_settings,
};
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::{BorrowerFactory, CheckoutFactory, GitError, HarnessRepo, TasksRoot, UserRepo};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::journal::{HoldReason, LandMode, NotLanded};
use fusor_protocol::task::Flag;
use fusor_protocol::{AgentRole, CacheTtl, Effort, ModelRef, ProviderId, SessionMeta};
use fusor_provider::Provider;
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::models::{Choice, OverrideError, choose, opusplan_note};
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::{RetryPolicy, SystemClock};
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_store::{SessionId, SessionStore, StoreError};
use fusor_supervisor::landing::{self, LandingState, PendingMerge};
use fusor_supervisor::queue::QueueDeps;
use fusor_supervisor::reconcile::{self, ReconcileReport};
use fusor_supervisor::{
    Limits, PREPARING_COPY, ReloadPolicy, RunEnd, RunReport, SidekickConfig, Supervisor,
    SupervisorDeps, SupervisorError,
};
use fusor_tools::envelope::Nonces;
use fusor_tools::{IgnoreMatcher, LocalExec, ProcessGroups, StoredBlobs, ToolRegistry};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config_cmd::report_text;
use crate::output::RunInfo;
use crate::stats::{self, Summary};
use crate::{Launch, exit, output, trust_cmd};

/// The lead model when neither `--model` nor the `model` setting names one.
const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// The lead model a run uses.
pub struct LeadModel {
    /// The full model id.
    pub id: String,
    /// The name asked for the 1M context window with `[1m]`.
    pub one_m: bool,
    /// Why the named model was not used, when it names an unsupported mode.
    pub unsupported: Option<String>,
}

/// The lead model: `--model`, else the `model` setting, else the default, with aliases
/// resolved. An alias's override variable counts only from the user-level settings `env`
/// or, failing that, the process environment.
pub fn lead_model(
    flag: Option<&str>,
    settings: &MergedSettings,
    env: &BTreeMap<String, String>,
) -> Result<LeadModel, OverrideError> {
    let lookup = |var: &str| settings.user_env(var).or_else(|| env.get(var).cloned());
    let setting = settings.model();
    let mut lead = LeadModel {
        id: DEFAULT_MODEL.to_owned(),
        one_m: false,
        unsupported: None,
    };
    match flag
        .or(setting.as_deref())
        .map(|m| choose(m, &lookup))
        .transpose()?
    {
        Some(Choice::Model(r)) => {
            lead.id = r.id;
            lead.one_m = r.one_m;
        }
        Some(Choice::OpusPlan) => {
            lead.unsupported = Some(opusplan_note(DEFAULT_MODEL));
        }
        Some(Choice::Default) | None => {}
    }
    Ok(lead)
}
/// The sidekick model when neither `--sidekick-model` nor the `sidekick.model` setting names
/// one (Ruling 10).
const DEFAULT_SIDEKICK: &str = "claude-haiku-5-5";

/// The sidekick model: `--sidekick-model`, else the `sidekick.model` setting, else
/// [`DEFAULT_SIDEKICK`], with aliases resolved as the lead's are.
fn sidekick_model(
    flag: Option<&str>,
    settings: &MergedSettings,
    env: &BTreeMap<String, String>,
) -> Result<String, OverrideError> {
    let lookup = |var: &str| settings.user_env(var).or_else(|| env.get(var).cloned());
    let setting = settings.sidekick_model();
    let chosen = flag
        .or(setting.as_deref())
        .map(|m| choose(m, &lookup))
        .transpose()?;
    Ok(match chosen {
        Some(Choice::Model(r)) => r.id,
        Some(Choice::OpusPlan | Choice::Default) | None => DEFAULT_SIDEKICK.to_owned(),
    })
}

/// The endpoint when `~/.fusor/settings.json` sets no `providers.anthropic.baseUrl`.
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// How often `stream-json` checks the log for new events.
const TAIL_EVERY: Duration = Duration::from_millis(100);

#[derive(Args)]
pub struct RunArgs {
    /// Run one prompt unattended and print the result. The prompt is read from stdin when
    /// it is not given and stdin is not a terminal.
    #[arg(short = 'p', long = "print", value_name = "PROMPT", num_args = 0..=1)]
    pub print: Option<Option<String>>,
    /// Where the run's work lands: `in-place` writes it into the working tree at the end of
    /// the run; `hold` runs the same final gates and holds it for `fusor land apply`.
    #[arg(long, value_enum)]
    land: Option<Land>,
    /// Run the lead alone, as M0 does: no delegation tools and no delegation prompt.
    #[arg(long)]
    no_delegate: bool,
    /// The sidekick model (default `claude-haiku-5-5`, or the `sidekick.model` setting).
    #[arg(long, value_name = "ID")]
    sidekick_model: Option<String>,
    /// Approve executable-config changes (build scripts, hooks, CI config) up front, so an
    /// unattended run merges and lands them. For eval and CI runs only; needs -p. Deny rules,
    /// removed tests and gate overrides still stop it.
    #[arg(long)]
    pub approve_exec_config: bool,
    /// text: the final message. json: one result object. stream-json: one line per
    /// session log event as it is written, then the result object.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    output_format: OutputFormat,
    /// The lead model (default `claude-opus-5-5`, or the `model` setting).
    #[arg(long)]
    model: Option<String>,
    /// Reasoning effort (default `medium`, or the `effortLevel` setting).
    #[arg(long, value_enum)]
    effort: Option<EffortArg>,
    /// Stop after this many model turns.
    #[arg(long)]
    max_turns: Option<u32>,
    /// Stop before a request once the session has spent this many US dollars.
    #[arg(long, value_parser = parse_budget)]
    max_budget_usd: Option<Decimal>,
    /// default, acceptEdits, plan, dontAsk or bypassPermissions (ASCII case ignored).
    #[arg(long)]
    permission_mode: Option<String>,
    /// A settings file applied over user and project settings.
    #[arg(long, value_name = "FILE")]
    settings: Option<PathBuf>,
    /// Trust the project for this run only, without recording it.
    #[arg(long)]
    trust: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Land {
    InPlace,
    Hold,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

#[derive(Clone, Copy, ValueEnum)]
enum EffortArg {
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

fn parse_budget(s: &str) -> Result<Decimal, String> {
    let d: Decimal = s.parse().map_err(|e| format!("{e}"))?;
    if d.is_sign_negative() {
        return Err("the budget cannot be negative".into());
    }
    Ok(d)
}

/// Everything decided before the session starts.
struct Plan {
    deps: SessionDeps,
    cfg: LeadConfig,
    prompt: String,
    format: OutputFormat,
    prices: PriceTable,
    store: Arc<SessionStore>,
    /// The lead's cancel token, which only the signal handler cancels (Ruling 64).
    cancel: CancellationToken,
    /// The supervisor, when the run delegates.
    sup: Option<Arc<Supervisor>>,
    /// `on`, `off: --no-delegate` or `off: <reason>`.
    delegation: String,
    approve_exec_config: bool,
    /// The session ceiling's meter: the lead's spend and, through every sidekick's meter
    /// chain, the sidekicks' (Ruling 17).
    meter: Arc<SpendMeter>,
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
        match prepare(args).await {
            Ok(plan) => drive(plan).await,
            Err(code) => code,
        }
    });
    rt.shutdown_timeout(Duration::from_secs(5));
    code
}

/// Checks the arguments, the trust, the config, the prices and the key, in that order, then
/// starts delegation (or falls back from it) and creates the lead session. No request is
/// sent and no session is created before all the checks pass.
async fn prepare(args: RunArgs) -> Result<Plan, u8> {
    let Some(prompt) = args.print else {
        return Err(exit::USAGE);
    };
    let land = match args.land {
        Some(Land::InPlace) => LandMode::InPlace,
        Some(Land::Hold) => LandMode::Hold,
        None => {
            eprintln!("fusor: -p needs --land in-place or --land hold");
            return Err(exit::USAGE);
        }
    };
    let flag_mode = match &args.permission_mode {
        None => None,
        Some(s) => match PermissionMode::parse(s) {
            Some(m) => Some(m),
            None => {
                eprintln!(
                    "fusor: unknown permission mode {s:?}: use default, acceptEdits, plan, \
                     dontAsk or bypassPermissions"
                );
                return Err(exit::USAGE);
            }
        },
    };

    let launch = Launch::here()?;
    let paths = &launch.paths;
    let root = &paths.project_root;
    let view = trust_cmd::for_run(paths, args.trust)?;
    let state = view.state_for(root);
    if state != TrustState::Trusted {
        eprintln!(
            "fusor: {r} is not trusted, so Fusor will not load its config or run in it. Run \
             `fusor trust {r}` to trust it, or pass --trust to trust it for this run only.",
            r = root.display()
        );
        return Err(exit::UNTRUSTED);
    }

    let (settings, mut report) = load_settings(paths, &launch.fs, state, args.settings.as_deref());
    if let Some(flag) = &args.settings {
        let flag = paths.cwd.join(flag);
        if let Some((_, e)) = report.file_errors.iter().find(|(f, _)| *f == flag) {
            eprintln!("fusor: --settings {}: {e}", flag.display());
            return Err(exit::USAGE);
        }
    }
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
    let (instructions, skipped) = load_launch_instructions(paths, &launch.fs, &view.as_fn());
    report.merge(skipped);
    if !report.is_empty() {
        eprintln!(
            "fusor: some config was skipped or is not supported yet; run `fusor config report` \
             for details"
        );
    }

    let lead = lead_model(args.model.as_deref(), &settings, &launch.env).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    if let Some(note) = &lead.unsupported {
        eprintln!("fusor: {note}");
    }
    if lead.one_m {
        eprintln!(
            "fusor: 1M context was asked for; Fusor uses the model's standard window for now"
        );
    }
    let model = lead.id;
    let effort = args
        .effort
        .map(Effort::from)
        .or_else(|| settings.effort())
        .unwrap_or(Effort::Medium);
    let perms = settings.permissions();
    let mode = flag_mode.unwrap_or_else(|| {
        if let Some(m) = &perms.default_mode
            && PermissionMode::parse(m).is_none()
        {
            eprintln!("fusor: ignoring unknown permissions.defaultMode {m:?}");
        }
        PermissionMode::from_setting(perms.default_mode.as_deref())
    });
    // The policy is built by the closure that rebuilds it after a policy file changes, so a
    // rebuild builds it exactly as this first build did (Ruling 87).
    let reload = policy_loader(
        paths,
        root,
        LoadOptions {
            trust: state,
            flag_file: args.settings.clone(),
            mode,
            env: launch.env.clone(),
        },
    );
    let policy = reload().map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    for e in &policy.invalid_rules {
        eprintln!("fusor: ignoring {e}");
    }

    let prices = stats::prices(&paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    // An unattended run never starts on a model it cannot price, the sidekick's included.
    if let Err(e) = prices.require(&model) {
        eprintln!("fusor: {e}");
        return Err(exit::USAGE);
    }
    // A lead-only run never uses the sidekick model, so it is not resolved or priced; a run
    // that may delegate checks it here, before any fallback is known.
    let sidekick = if args.no_delegate {
        None
    } else {
        let m = sidekick_model(args.sidekick_model.as_deref(), &settings, &launch.env).map_err(
            |e| {
                eprintln!("fusor: {e}");
                exit::USAGE
            },
        )?;
        if let Err(e) = prices.require(&m) {
            eprintln!("fusor: the sidekick model: {e}");
            return Err(exit::USAGE);
        }
        Some(m)
    };
    let Some(key) = launch
        .env
        .get("ANTHROPIC_API_KEY")
        .filter(|k| !k.is_empty())
        .cloned()
    else {
        eprintln!("fusor: set ANTHROPIC_API_KEY to an Anthropic API key");
        return Err(exit::USAGE);
    };
    let base_url = settings
        .provider_base_url()
        .unwrap_or_else(|| Url::parse(DEFAULT_BASE_URL).expect("the default URL parses"));

    let prompt = match prompt {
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
    // The run's one scanner: the launch environment's secret values and the provider key
    // (Ruling S9). A prompt holding one is refused before anything is logged or sent
    // (Ruling S10).
    let scanner = Arc::new(Scanner::new(KnownSecrets::from_env(
        &launch.env,
        &[("ANTHROPIC_API_KEY", key.as_str())],
    )));
    if let Err(e) = check_input(&scanner, &prompt) {
        eprintln!("fusor: the prompt was refused: {e}");
        return Err(exit::USAGE);
    }

    // `.fusorignore` is read before anything else runs, delegation or not (Ruling S12): one
    // that exists and cannot be read safely stops the run, since a lead without the matcher
    // would read the paths it lists.
    let discovered = UserRepo::discover(root);
    let user_root = discovered.as_ref().map_or(root.as_path(), |u| u.root());
    let fusorignore =
        SessionIgnore::load(user_root, &paths.fusor_dir, Some(&paths.tasks_dir), None)
            .map(Arc::new)
            .map_err(|e| {
                eprintln!("fusor: {e}; fix or remove it");
                exit::USAGE
            })?;
    let store = SessionStore::open(&paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    let store = Arc::new(store);
    // Listening before any session or sidekick exists, so an early signal still ends the
    // run cleanly. Only the handler cancels this token: a normal end never does (Ruling 64).
    let cancel = CancellationToken::new();
    if let Err(e) = cancel_on_signals(cancel.clone()) {
        eprintln!("fusor: cannot listen for signals: {e}");
        return Err(exit::FAILED);
    }
    // Every request, the lead's and each sidekick's, passes the backstop (Ruling S10).
    let provider: Arc<dyn Provider> = Arc::new(ScanningProvider {
        inner: Arc::new(AnthropicProvider::new(base_url, SecretString::from(key))),
        scanner: scanner.clone(),
    });
    let mut cfg = LeadConfig {
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model,
        },
        effort,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        cache_ttl: CacheTtl::OneHour,
        max_turns: args.max_turns,
        budget_usd: args.max_budget_usd,
        retry: RetryPolicy::default(),
        cap_chars: settings.cap_chars(),
        final_tool: None,
        role: AgentRole::Lead,
        delegation: false,
    };
    // Recorded with `--no-delegate` too, where nothing merges, so runs stay comparable.
    let mut meta = cfg.meta(
        &paths.cwd,
        root,
        true,
        chrono::Utc::now(),
        AgentRole::Lead,
        None,
    );
    meta.approve_exec_config = args.approve_exec_config;
    // The lead's meter is the session ceiling, the end of every sidekick's meter chain.
    let meter = Arc::new(SpendMeter::new(args.max_budget_usd, None));
    let overlay = Arc::new(PolicyOverlay::new());
    // The lead is denied what `.fusorignore` lists in every mode, delegation on or off
    // (Ruling S13); with delegation off nothing refreshes it. Its tools share this matcher
    // through the overlay, and the supervisor's sidekicks share it too.
    overlay.set_ignored(Some(Arc::new(IgnoreMatcher::new(fusorignore.clone()))));

    let mut delegation = if let Some(sidekick) = sidekick {
        let input = DelegationIn {
            store: store.clone(),
            paths: paths.clone(),
            env: launch.env.clone(),
            provider: provider.clone(),
            prices: prices.clone(),
            policy: policy.clone(),
            reload,
            overlay: overlay.clone(),
            meta: meta.clone(),
            sidekick: SidekickConfig {
                model: ModelRef {
                    provider: ProviderId::Anthropic,
                    model: sidekick,
                },
                effort: Effort::Medium,
                keep_remote: settings.keep_remote_credentials(),
            },
            land,
            approve_exec_config: args.approve_exec_config,
            meter: meter.clone(),
            budget: args.max_budget_usd,
            cancel: cancel.clone(),
            settings_flag: args.settings.clone(),
            scanner: scanner.clone(),
            fusorignore,
        };
        let d = start_delegation(&input, discovered, run_limits(&launch.env)).await?;
        if d.on.is_none() {
            eprintln!("fusor: delegation {}", d.status);
        }
        d
    } else {
        Delegation::off("--no-delegate", None)
    };
    let lead_session = match delegation.lead.take() {
        Some(l) => l,
        None => CreatedSession::lead(&store, meta).map_err(|e| {
            eprintln!("fusor: {e}");
            exit::FAILED
        })?,
    };
    let tools = delegation.tools();
    let on_demand = (view.state_for(root) == TrustState::Trusted)
        .then(|| OnDemand::new(paths, &instructions, &launch.fs));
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
        session: Some(lead_session),
        // Unattended: the policy turns every Ask into a Deny, except a reviewable ask in
        // `auto`, which reaches this and is refused.
        approver: Arc::new(DenyAll),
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
        scanner: Some(scanner),
    };
    let sup = match delegation.on {
        Some(on) => {
            deps.approver = on.approver;
            deps.inbox = Some(on.inbox);
            deps.stored = Some(on.stored);
            deps.nonces = Some(on.nonces);
            cfg.delegation = true;
            // The prompt reaches the lead as its first message; the journal records it once.
            on.sup.record_human_message(&prompt);
            Some(on.sup)
        }
        None => None,
    };
    Ok(Plan {
        deps,
        cfg,
        prompt,
        format: args.output_format,
        prices,
        store,
        cancel,
        sup,
        delegation: delegation.status,
        approve_exec_config: args.approve_exec_config,
        meter,
    })
}

/// The supervisor's limits for this run: the defaults, and in a test build the free-space
/// floor `FUSOR_TEST_MIN_FREE_BYTES` sets, since a CI runner may have little disk.
fn run_limits(env: &BTreeMap<String, String>) -> Limits {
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
}

/// Reads the settings files and builds the unattended lead policy each time it is called
/// (Ruling 87): `prepare` builds the first policy with it and hands the same closure to the
/// supervisor to rebuild it. A `--settings` file that cannot be read is an error, never a
/// policy without its rules, so a rebuild fails and the last good policy stays in force.
pub(crate) fn policy_loader(
    paths: &ConfigPaths,
    project_root: &Path,
    o: LoadOptions,
) -> ReloadPolicy {
    let (paths, root) = (paths.clone(), project_root.to_path_buf());
    Arc::new(move || {
        let fs = StdFs::new(&o.env);
        let (settings, report) = load_settings(&paths, &fs, o.trust, o.flag_file.as_deref());
        if let Some(flag) = &o.flag_file {
            let flag = paths.cwd.join(flag);
            if let Some((_, e)) = report.file_errors.iter().find(|(f, _)| *f == flag) {
                return Err(format!("--settings {}: {e}", flag.display()));
            }
        }
        Ok(Policy::from_settings(
            &settings.permissions(),
            o.mode,
            true,
            &root,
            &paths.home,
            &paths.fusor_dir,
        ))
    })
}

/// What starting delegation needs from `prepare`.
struct DelegationIn {
    store: Arc<SessionStore>,
    paths: ConfigPaths,
    env: BTreeMap<String, String>,
    provider: Arc<dyn Provider>,
    prices: PriceTable,
    /// The lead's base policy, from `reload`.
    policy: Policy,
    reload: ReloadPolicy,
    overlay: Arc<PolicyOverlay>,
    /// The lead session's meta, created once reconcile has run.
    meta: SessionMeta,
    sidekick: SidekickConfig,
    land: LandMode,
    approve_exec_config: bool,
    meter: Arc<SpendMeter>,
    /// `--max-budget-usd`, the session ceiling.
    budget: Option<Decimal>,
    cancel: CancellationToken,
    settings_flag: Option<PathBuf>,
    /// The run's one scanner, the lead's too (Ruling S10).
    scanner: Arc<Scanner>,
    /// The session's `.fusorignore` matcher (Ruling S12).
    fusorignore: Arc<SessionIgnore>,
}

/// The supervisor's side of the lead session, when the run delegates.
struct On {
    sup: Arc<Supervisor>,
    inbox: Arc<dyn Inbox>,
    approver: Arc<dyn Approver>,
    nonces: Arc<Nonces>,
    stored: Arc<StoredBlobs>,
}

/// Whether the run delegates, and the lead session if it has been created.
struct Delegation {
    /// `on`, or `off: <reason>`, as `fusor.delegation` records it.
    status: String,
    lead: Option<CreatedSession>,
    on: Option<On>,
}

impl Delegation {
    fn off(reason: impl Display, lead: Option<CreatedSession>) -> Self {
        Self {
            status: format!("off: {reason}"),
            lead,
            on: None,
        }
    }

    /// The lead's tools: M0's, and the five lead tools when the run delegates.
    fn tools(&self) -> ToolRegistry {
        let m0 = ToolRegistry::m0_default();
        match &self.on {
            Some(on) => on.sup.lead_tools().into_iter().fold(m0, |r, t| r.with(t)),
            None => m0,
        }
    }
}

/// Starts delegation for the repo `user` (as [`UserRepo::discover`] found it), or falls back
/// from it (Ruling 77): a repo that cannot be found or is refused, a harness repo that
/// cannot be made (Ruling 91) and a first snapshot that fails (Ruling 85) each turn
/// delegation off. A misplaced tasks root is not a fallback: it exits 2 naming the setting
/// (Ruling 76). Before the lead session is created, reconcile settles the sessions a crash
/// left and finishes their merge queues (Task 19).
async fn start_delegation(
    d: &DelegationIn,
    user: Result<UserRepo, GitError>,
    limits: Limits,
) -> Result<Delegation, u8> {
    let user = match user {
        Ok(u) => u,
        Err(e) => return Ok(Delegation::off(e, None)),
    };
    let tasks = d.paths.check_tasks_dir(user.root()).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    let copy = d
        .paths
        .fusor_dir
        .join("repos")
        .join(format!("{}.git", user.repo_hash()));
    if !copy.exists() {
        eprintln!("{PREPARING_COPY}");
    }
    let (fusor_dir, u) = (d.paths.fusor_dir.clone(), user.clone());
    let made =
        tokio::task::spawn_blocking(move || HarnessRepo::open_or_create(&fusor_dir, &u)).await;
    let harness = match made {
        Ok(Ok(h)) => Arc::new(h),
        Ok(Err(e)) => {
            return Ok(Delegation::off(
                format_args!("the harness repo cannot be made: {e}"),
                None,
            ));
        }
        Err(e) => {
            return Ok(Delegation::off(
                format_args!("the harness repo cannot be made: {e}"),
                None,
            ));
        }
    };
    let root = TasksRoot::open(&tasks).map_err(|e| {
        eprintln!("fusor: the tasks root {}: {e}", tasks.display());
        exit::FAILED
    })?;
    let queue = QueueDeps {
        store: d.store.clone(),
        harness: harness.clone(),
        exec: Arc::new(LocalExec),
        checkouts: Arc::new(
            BorrowerFactory::new(harness.clone(), &root).with_ignore(d.fusorignore.clone()),
        ) as Arc<dyn CheckoutFactory>,
        limits: limits.clone(),
        tasks: root,
        user: user.clone(),
        parent_env: d.env.clone(),
        keep_remote: d.sidekick.keep_remote,
        scanner: d.scanner.clone(),
        gate_reap_for_tests: None,
    };
    let reconciled = reconcile::run(&d.store, &d.paths, &user, Some(&queue)).await;
    for line in reconcile_notes(&reconciled) {
        eprintln!("fusor: {line}");
    }
    let lead = CreatedSession::lead(&d.store, d.meta.clone()).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    // Nobody answers in `-p`: a merge-time approval parks its task, unless
    // `--approve-exec-config` answered it up front (Rulings 53 and 68).
    let (approver, requests) = ChannelApprover::new();
    drop(requests);
    let approver: Arc<dyn Approver> = Arc::new(approver);
    let nonces = Arc::new(Nonces::default());
    let stored = Arc::new(StoredBlobs::default());
    let mut limits = limits;
    limits.session_ceiling_cents = d
        .budget
        .and_then(|b| (b * Decimal::ONE_HUNDRED).floor().to_u32());
    let deps = SupervisorDeps {
        store: d.store.clone(),
        lead: lead.clone(),
        harness,
        user,
        paths: d.paths.clone(),
        provider: d.provider.clone(),
        prices: d.prices.clone(),
        base_policy: d.policy.clone(),
        reload_policy: d.reload.clone(),
        lead_overlay: d.overlay.clone(),
        approver: approver.clone(),
        reviewer: None,
        exec: Arc::new(LocalExec),
        checkouts: None,
        clock: Arc::new(SystemClock),
        limits,
        sidekick: d.sidekick.clone(),
        attended: false,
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
    match Supervisor::start(deps).await {
        Ok((sup, inbox)) => Ok(Delegation {
            status: "on".into(),
            lead: Some(lead),
            on: Some(On {
                sup,
                inbox,
                approver,
                nonces,
                stored,
            }),
        }),
        Err(SupervisorError::Snapshot(e)) => Ok(Delegation::off(
            format_args!("the first snapshot failed: {e}"),
            Some(lead),
        )),
        Err(SupervisorError::TasksDir(e)) => {
            eprintln!("fusor: {e}");
            Err(exit::USAGE)
        }
        Err(e) => {
            eprintln!("fusor: delegation could not start: {e}");
            Err(exit::FAILED)
        }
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

/// Why a run did not land what it merged.
fn not_landed(why: Option<NotLanded>) -> &'static str {
    match why {
        Some(NotLanded::FinalGatesFailed) => "its run's final gates failed",
        Some(NotLanded::FinalRefused) => "its run's final landing was refused",
        Some(NotLanded::Interrupted) => "its run was interrupted",
        None => "its run ended before landing it",
    }
}

/// How the lead's run ended, as `end_run` takes it. A lead that did not finish (a failure,
/// a refusal, a pause) ends as at a limit: live work is stopped, never landed unfinished.
fn run_end(o: &TurnOutcome) -> RunEnd {
    match o {
        TurnOutcome::Interrupted => RunEnd::Interrupted,
        TurnOutcome::Completed { .. } | TurnOutcome::Reported { .. } => RunEnd::Done,
        _ => RunEnd::Limit,
    }
}

async fn drive(plan: Plan) -> u8 {
    let Plan {
        deps,
        cfg,
        prompt,
        format,
        prices,
        store,
        cancel,
        sup,
        delegation,
        approve_exec_config,
        meter,
    } = plan;
    let started = Instant::now();
    let mut session = match Session::new(deps, cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fusor: {e}");
            return match e {
                SessionError::Price(_) => exit::USAGE,
                SessionError::Store(_) => exit::FAILED,
            };
        }
    };
    let id = *session.id();
    let tail = (format == OutputFormat::StreamJson).then(|| {
        let stop = CancellationToken::new();
        let task = tokio::spawn(tail_log(store.log_path(&id), stop.clone()));
        (task, stop)
    });

    // A signal cancels the run, which then kills the commands still running and logs
    // `SessionEnded`; the run is always awaited to its end, never dropped.
    let mut outcome = session.run(prompt, cancel.clone()).await;
    // The supervisor ends the run: it parks or cancels what is live, finishes the merge
    // queue and lands or holds the work (Rulings 34, 55 and 64). A signal that came after
    // the lead's session returned is an interrupt all the same.
    let report = match &sup {
        Some(sup) => {
            let why = if cancel.is_cancelled() {
                RunEnd::Interrupted
            } else {
                run_end(&outcome)
            };
            Some(sup.end_run(why).await)
        }
        None => None,
    };
    // A signal during the end of the run, or after the lead finished, interrupted the run:
    // it exits 130 and reports itself interrupted, whatever the lead's own outcome was.
    if cancel.is_cancelled() {
        outcome = TurnOutcome::Interrupted;
    }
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
    let run = RunInfo {
        delegation: &delegation,
        approve_exec_config,
        report: report.as_ref(),
        landings: &landings,
        pending: &pending,
    };
    print_result(format, &outcome, &id, duration_ms, &summary, &prices, &run);
    if let (Some(r), Some(sup)) = (&report, &sup) {
        for line in report_notes(r, sup, &id.tag(), &pending) {
            eprintln!("fusor: {line}");
        }
    }
    output::exit_code(&outcome, report.as_ref())
}

/// The merges the session `id`'s journal records with no landing to cover them, as `fusor
/// land list` lists them. None when the journal cannot be read: the run's own notes then
/// still say why nothing landed.
fn pending_merges(store: &SessionStore, id: &SessionId) -> Vec<PendingMerge> {
    let Ok(records) = store.read_journal(id) else {
        return Vec::new();
    };
    let entries: Vec<_> = records.into_iter().map(|r| r.entry).collect();
    landing::journal_landings(&entries)
        .map(|j| j.pending)
        .unwrap_or_default()
}

/// What the run left for a person, one line each, for stderr.
/// `tag` is the lead session's, which addresses its landings (Ruling 60). `pending`: the
/// merges no landing records.
fn report_notes(
    r: &RunReport,
    sup: &Supervisor,
    tag: &str,
    pending: &[PendingMerge],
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
    if !r.parked.is_empty() {
        out.push(format!(
            "parked for you: {}; their task directories are kept",
            ids(&r.parked)
        ));
    }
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
    for l in sup.landings().list() {
        let reported = r.held.contains(&l.id) || r.tree_moved.contains(&l.id);
        let why = match &l.state {
            _ if !reported => continue,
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

/// Why a landing is held, in a few words. Paths are quoted, since a sidekick chose them.
fn hold_reason(h: &HoldReason) -> String {
    match h {
        HoldReason::Flagged(flags) => {
            let f: Vec<String> = flags.iter().map(flag_text).collect();
            format!("flagged: {}", f.join(", "))
        }
        HoldReason::GateOverride => "a gate failure was overridden".into(),
        HoldReason::TreeMoved { paths, .. } => format!("the tree changed under it at {paths:?}"),
        HoldReason::WriteFailed { error, .. } => format!("a write failed: {error}"),
        HoldReason::SnapshotFailed { reason } => format!("its snapshot failed: {reason}"),
        HoldReason::BranchChanged { .. } => "the branch changed".into(),
        HoldReason::Requested => "--land hold".into(),
        HoldReason::Reconciled {
            not_landed: why, ..
        } => format!("finished by reconcile; {}", not_landed(*why)),
    }
}

/// A flag's kind, and its path when it has one.
fn flag_text(f: &Flag) -> String {
    let v = serde_json::to_value(f).unwrap_or_default();
    let kind = v["kind"].as_str().unwrap_or("flag").to_owned();
    match v.get("path").and_then(serde_json::Value::as_str) {
        Some(p) => format!("{kind} {p:?}"),
        None => kind,
    }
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
            Summary::unread(run.spent())
        }
    }
}

fn print_result(
    format: OutputFormat,
    outcome: &TurnOutcome,
    id: &SessionId,
    duration_ms: u64,
    summary: &Summary,
    prices: &PriceTable,
    run: &RunInfo<'_>,
) {
    let mut stdout = std::io::stdout().lock();
    match format {
        OutputFormat::Text => {
            if let TurnOutcome::Completed { text } = outcome {
                let _ = writeln!(stdout, "{text}");
            }
        }
        OutputFormat::Json | OutputFormat::StreamJson => {
            let v = output::result_json(outcome, id, duration_ms, summary, prices, run);
            let _ = writeln!(stdout, "{v}");
        }
    }
    let _ = stdout.flush();
    if !matches!(outcome, TurnOutcome::Completed { .. }) {
        eprintln!("fusor: session {id}: {}", output::describe(outcome));
    }
}

/// Cancels `cancel` on the first SIGINT or SIGTERM, and exits 130 at once on a second.
fn cancel_on_signals(cancel: CancellationToken) -> std::io::Result<()> {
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

/// Prints each log record as one JSON line as it is written, until `stop`, then prints
/// whatever is left. It follows the file by byte offset and prints only complete lines,
/// each a committed record, exactly as written. The file IO runs off the async workers.
async fn tail_log(path: PathBuf, stop: CancellationToken) {
    let mut offset = 0;
    loop {
        let last = stop.is_cancelled();
        let p = path.clone();
        if let Ok(Ok(next)) = tokio::task::spawn_blocking(move || print_new_lines(&p, offset)).await
        {
            offset = next;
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Value, json};

    use super::*;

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
            delegation: "off: --no-delegate",
            approve_exec_config: false,
            report: None,
            landings: &[],
            pending: &[],
        };
        let v = output::result_json(&outcome, &id, 5, &s, &prices, &run);
        assert_eq!(v["total_cost_usd"], json!(0.0123), "{v:#}");
        assert_eq!(v["fusor"]["total_cost_usd"], "0.0123");
        assert_eq!(v["num_turns"], Value::Null);
        assert_eq!(v["usage"], Value::Null);
        assert_eq!(v["fusor"]["model_usage"], Value::Null);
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

    use fusor_git::UserEnv;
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
                    model: DEFAULT_MODEL.into(),
                },
                effort: Effort::Medium,
                max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
                cache_ttl: CacheTtl::OneHour,
                max_turns: None,
                budget_usd: None,
                retry: RetryPolicy::default(),
                cap_chars: 30_000,
                final_tool: None,
                role: AgentRole::Lead,
                delegation: false,
            };
            let meta = cfg.meta(
                &self.repo,
                &self.repo,
                true,
                chrono::Utc::now(),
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
                provider: Arc::new(AnthropicProvider::new(
                    Url::parse("http://127.0.0.1:9").unwrap(),
                    SecretString::from("unused".to_owned()),
                )),
                prices: stats::prices(Path::new("/nonexistent-fusor-home")).unwrap(),
                policy,
                reload,
                overlay: Arc::new(PolicyOverlay::new()),
                meta,
                sidekick: SidekickConfig {
                    model: ModelRef {
                        provider: ProviderId::Anthropic,
                        model: DEFAULT_SIDEKICK.into(),
                    },
                    effort: Effort::Medium,
                    keep_remote: false,
                },
                land: LandMode::InPlace,
                approve_exec_config: false,
                meter: Arc::new(SpendMeter::new(None, None)),
                budget: None,
                cancel: CancellationToken::new(),
                settings_flag: None,
                scanner: Arc::new(Scanner::empty()),
                fusorignore: Arc::new(
                    SessionIgnore::load(&self.repo, &self.paths.fusor_dir, None, None).unwrap(),
                ),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn falls_back_without_delegation_when_the_first_snapshot_fails() {
        let fx = Fixture::new();
        // Untracked bytes past the capture cap: the first snapshot is refused (Ruling 85).
        std::fs::write(fx.repo.join("big.bin"), vec![b'x'; 8192]).unwrap();
        let mut limits = Limits {
            min_free_bytes: 1,
            ..Limits::default()
        };
        limits.capture.total_streamed = 1024;
        let user = UserRepo::discover_with(&fx.repo, UserEnv::isolated(&fx.home));
        let d = start_delegation(&fx.input(), user, limits).await.unwrap();
        assert!(d.on.is_none());
        assert!(d.status.starts_with("off: "), "{}", d.status);
        assert!(d.status.contains("1024-byte total cap"), "{}", d.status);
        let names: Vec<String> = d.tools().specs().into_iter().map(|s| s.name).collect();
        let m0: Vec<String> = ToolRegistry::m0_default()
            .specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, m0);
        // The lead session was made before the snapshot, and the M0 path runs in it.
        assert!(d.lead.is_some());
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
                mode: PermissionMode::Default,
                env: BTreeMap::new(),
            },
        );
        assert_eq!(load().unwrap().deny.len(), 1);
        std::fs::write(&flag, "{ not json").unwrap();
        let e = load().unwrap_err();
        assert!(e.contains("--settings"), "{e}");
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
