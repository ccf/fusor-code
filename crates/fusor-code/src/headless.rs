//! `fusor -p`: one unattended lead session.

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use fusor_agent::{LeadConfig, Session, SessionDeps, SessionError, TurnOutcome};
use fusor_config::{OnDemand, TrustState, load_launch_instructions, load_settings};
use fusor_policy::{PermissionMode, Policy};
use fusor_protocol::{CacheTtl, Effort, ModelRef, ProviderId};
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::{RetryPolicy, SystemClock};
use fusor_store::{SessionId, SessionStore};
use fusor_tools::{ProcessGroups, ToolRegistry};
use rust_decimal::Decimal;
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config_cmd::report_text;
use crate::stats::{self, Summary};
use crate::{Launch, exit, output, trust_cmd};

/// The lead model when neither `--model` nor the `model` setting names one.
const DEFAULT_MODEL: &str = "claude-opus-5-5";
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
    /// Where the lead's edits land. M0 has one mode: `in-place`, the working directory.
    #[arg(long, value_enum)]
    land: Option<Land>,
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
}

pub fn run(args: RunArgs) -> u8 {
    let plan = match prepare(args) {
        Ok(p) => p,
        Err(code) => return code,
    };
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
    let code = rt.block_on(drive(plan));
    rt.shutdown_timeout(Duration::from_secs(5));
    code
}

/// Checks the arguments, the trust, the config, the price and the key, in that order. No
/// request is sent and no session is created before all of them pass.
fn prepare(args: RunArgs) -> Result<Plan, u8> {
    let Some(prompt) = args.print else {
        return Err(exit::USAGE);
    };
    if args.land != Some(Land::InPlace) {
        eprintln!("fusor: -p needs --land in-place, the only landing mode in M0");
        return Err(exit::USAGE);
    }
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
    let (instructions, skipped) = load_launch_instructions(paths, &launch.fs, &view.as_fn());
    report.merge(skipped);
    if !report.is_empty() {
        eprintln!(
            "fusor: some config was skipped or is not supported yet; run `fusor config report` \
             for details"
        );
    }

    let model = args
        .model
        .or_else(|| settings.model())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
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
    let policy = Policy::from_settings(&perms, mode, true, root, &paths.home, &paths.fusor_dir);
    for e in &policy.invalid_rules {
        eprintln!("fusor: ignoring {e}");
    }

    let prices = stats::prices(&paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    // An unattended run never starts on a model it cannot price.
    if let Err(e) = prices.require(&model) {
        eprintln!("fusor: {e}");
        return Err(exit::USAGE);
    }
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

    let store = SessionStore::open(&paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    let store = Arc::new(store);
    let on_demand = (view.state_for(root) == TrustState::Trusted)
        .then(|| OnDemand::new(paths, &instructions, &launch.fs));
    let deps = SessionDeps {
        provider: Arc::new(AnthropicProvider::new(base_url, SecretString::from(key))),
        tools: ToolRegistry::m0_default(),
        policy,
        store: store.clone(),
        prices: prices.clone(),
        instructions,
        on_demand,
        groups: Arc::new(ProcessGroups::new()),
        clock: Arc::new(SystemClock),
        cwd: paths.cwd.clone(),
        project_root: root.clone(),
    };
    let cfg = LeadConfig {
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
    };
    Ok(Plan {
        deps,
        cfg,
        prompt,
        format: args.output_format,
        prices,
        store,
    })
}

async fn drive(plan: Plan) -> u8 {
    let Plan {
        deps,
        cfg,
        prompt,
        format,
        prices,
        store,
    } = plan;
    // Listening before the session exists, so an early signal still ends it cleanly.
    let cancel = CancellationToken::new();
    if let Err(e) = cancel_on_signals(cancel.clone()) {
        eprintln!("fusor: cannot listen for signals: {e}");
        return exit::FAILED;
    }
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
        let task = tokio::spawn(tail_log(store.clone(), id, stop.clone()));
        (task, stop)
    });

    // A signal cancels the run, which then kills the commands still running and logs
    // `SessionEnded`; the run is always awaited to its end, never dropped.
    let outcome = session.run(prompt, cancel).await;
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

    let summary = match store.read_log(&id) {
        Ok(records) => Summary::from_log(&records, &prices),
        Err(e) => {
            eprintln!("fusor: reading the session log: {e}");
            Summary::default()
        }
    };
    print_result(format, &outcome, &id, duration_ms, &summary, &prices);
    output::exit_code(&outcome)
}

fn print_result(
    format: OutputFormat,
    outcome: &TurnOutcome,
    id: &SessionId,
    duration_ms: u64,
    summary: &Summary,
    prices: &PriceTable,
) {
    let mut stdout = std::io::stdout().lock();
    match format {
        OutputFormat::Text => {
            if let TurnOutcome::Completed { text } = outcome {
                let _ = writeln!(stdout, "{text}");
            }
        }
        OutputFormat::Json | OutputFormat::StreamJson => {
            let v = output::result_json(outcome, id, duration_ms, summary, prices);
            let _ = writeln!(stdout, "{v}");
        }
    }
    let _ = stdout.flush();
    if !matches!(outcome, TurnOutcome::Completed { .. }) {
        eprintln!("fusor: session {id}: {}", output::describe(outcome));
    }
}

/// Cancels `cancel` on the first SIGINT or SIGTERM. Later signals are ignored while the
/// session shuts down, which takes at most the process-group grace period.
fn cancel_on_signals(cancel: CancellationToken) -> std::io::Result<()> {
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = int.recv() => {}
            _ = term.recv() => {}
        }
        cancel.cancel();
    });
    Ok(())
}

/// Prints each log record as one JSON line as it is written, until `stop`, then prints
/// whatever is left.
async fn tail_log(store: Arc<SessionStore>, id: SessionId, stop: CancellationToken) {
    let mut next = 0;
    loop {
        let last = stop.is_cancelled();
        if let Ok(records) = store.read_log(&id) {
            let mut stdout = std::io::stdout().lock();
            let from = next;
            for r in records.iter().filter(|r| r.seq >= from) {
                if let Ok(line) = serde_json::to_string(r) {
                    let _ = writeln!(stdout, "{line}");
                }
                next = r.seq + 1;
            }
            let _ = stdout.flush();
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
