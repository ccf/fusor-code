//! `fusor -p`: one unattended lead session.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use fusor_agent::{
    DenyAll, LeadConfig, Session, SessionDeps, SessionError, SpendMeter, TurnOutcome,
};
use fusor_config::{MergedSettings, OnDemand, TrustState, load_launch_instructions, load_settings};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::{AgentRole, CacheTtl, Effort, ModelRef, ProviderId};
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::models::{Choice, OverrideError, choose, opusplan_note};
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::{RetryPolicy, SystemClock};
use fusor_store::{LogRecord, SessionId, SessionStore, StoreError};
use fusor_tools::{ProcessGroups, ToolRegistry};
use rust_decimal::Decimal;
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config_cmd::report_text;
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
        session: None,
        // Unattended: the policy turns every Ask into a Deny, so this is never consulted.
        approver: Arc::new(DenyAll),
        overlay: Arc::new(PolicyOverlay::new()),
        inbox: None,
        // The lead's meter is the only budget the session reads.
        meter: Arc::new(SpendMeter::new(args.max_budget_usd, None)),
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: None,
        nonces: None,
        on_demand_fs: None,
        task_mark: None,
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
        final_tool: None,
        role: AgentRole::Lead,
        delegation: false,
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
        let task = tokio::spawn(tail_log(store.log_path(&id), stop.clone()));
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
    let spend = session.spend_usd();
    drop(session);

    let summary = summarize(store.read_log(&id), spend, &prices);
    print_result(format, &outcome, &id, duration_ms, &summary, &prices);
    output::exit_code(&outcome)
}

/// The run's summary from its log. If the log cannot be read, only the spend the session
/// counted is known, so counts and per-model figures are reported as unknown, never zero.
fn summarize(
    log: Result<Vec<LogRecord>, StoreError>,
    spend_usd: Decimal,
    prices: &PriceTable,
) -> Summary {
    match log {
        Ok(records) => Summary::from_log(&records, prices),
        Err(e) => {
            eprintln!("fusor: reading the session log: {e}");
            Summary::unread(spend_usd)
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
        let s = summarize(
            Err(StoreError::Corrupt("bad line".into())),
            Decimal::new(123, 4),
            &prices,
        );
        let id: SessionId = "01a1c359-100f-733b-a26c-b7b62539dd4b".parse().unwrap();
        let outcome = TurnOutcome::Completed { text: "hi".into() };
        let v = output::result_json(&outcome, &id, 5, &s, &prices);
        assert_eq!(v["total_cost_usd"], json!(0.0123), "{v:#}");
        assert_eq!(v["fusor"]["total_cost_usd"], "0.0123");
        assert_eq!(v["num_turns"], Value::Null);
        assert_eq!(v["usage"], Value::Null);
        assert_eq!(v["fusor"]["model_usage"], Value::Null);
    }
}
