//! Running tasks: the testbed a task runs in, the agent process, local tasks and the run as
//! a whole.
//!
//! An [`AgentSpec`] says how every task's agent runs: `fusor --print=<prompt> --trust
//! --output-format json --model <m>` and the arm's own flags, with a fresh Fusor home whose
//! `settings.json` is the permission profile, a tasks root beside it (`FUSOR_TASKS_DIR`), the
//! environment `child_env` leaves, and, of the provider keys, only those the arm names.
//! Setup and acceptance commands get `child_env` alone, as the agent's own tools do.
//!
//! SIGINT, SIGTERM and SIGHUP stop the run cleanly: the running agent's process group gets
//! SIGTERM, then SIGKILL after a grace period, its spend is recovered from its log, the
//! scratch directories and containers are removed, and the rows so far and the summary are
//! written. On Linux the agent also gets SIGTERM if this process dies outright.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use fusor_config::PROJECT_SETTINGS_FILES;
use fusor_protocol::{LogEvent, Timestamp};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use fusor_store::SessionStore;
use fusor_tools::{child_env, kill_group};
use rust_decimal::Decimal;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::manifest::{LocalTask, Task, TaskKind, load_manifest};
use crate::results::{ResultRow, summarize, write_atomic, write_results};
use crate::swebench;

/// The arm that runs the lead alone, with `--no-delegate`.
pub const LEAD_ONLY: &str = "lead-only";
/// The only provider key an agent of `fusor-eval run` receives.
const AGENT_KEY: &str = "ANTHROPIC_API_KEY";
/// How long a timed-out process group has after SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(5);
/// The file SWE-bench predictions are written to, in the directory of their run.
const PREDICTIONS: &str = "predictions.jsonl";
const POLL: Duration = Duration::from_millis(20);

/// Set by SIGINT, SIGTERM or SIGHUP.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
/// How many of those signals have arrived.
static SIGNALS: AtomicUsize = AtomicUsize::new(0);
/// The signal count at which the run gives up cleaning up and exits at once.
const SIGNALS_TO_EXIT: usize = 3;
/// The exit code after a signal stopped the run.
pub const INTERRUPTED_EXIT: u8 = 130;

extern "C" fn on_signal(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
    if SIGNALS.fetch_add(1, Ordering::SeqCst) + 1 >= SIGNALS_TO_EXIT {
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(libc::c_int::from(INTERRUPTED_EXIT)) };
    }
}

/// Makes SIGINT, SIGTERM and SIGHUP set the flag [`interrupted`] reads, instead of killing
/// the process with its agent still running. The third such signal exits at once, with
/// code 130, skipping the cleanup the first one started.
pub fn install_signal_handlers() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

/// Whether the run has been asked to stop.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Where a task's commands run: a directory on this host, or a container.
pub trait Testbed {
    /// A command that runs `argv` in the repo with `env` added to the testbed's base
    /// environment (`child_env` of the host's) and the host variables named in `pass`
    /// passed through.
    fn command(&self, argv: &[String], env: &[(String, String)], pass: &[&str]) -> Command;
    /// Makes a fresh agent home whose user-level `settings.json` is `profile`. Returns the
    /// variables that point the agent at it.
    fn install_home(&mut self, profile: &[u8]) -> io::Result<Vec<(String, String)>>;
    /// Copies the agent's Fusor home to `dest` on the host, for the logs.
    fn save_home(&self, dest: &Path) -> io::Result<()>;
    /// Stops whatever a timed-out or interrupted agent left running.
    fn kill_leftovers(&self);
}

/// A repo directory on this host.
pub struct LocalTestbed {
    dir: PathBuf,
    host: BTreeMap<String, String>,
    home: Option<TempDir>,
}

impl LocalTestbed {
    /// A testbed whose host environment is this process's.
    pub fn new(dir: &Path) -> Self {
        Self::with_env(dir, host_env())
    }

    /// A testbed whose host environment is `host`.
    pub fn with_env(dir: &Path, host: BTreeMap<String, String>) -> Self {
        Self {
            dir: dir.to_owned(),
            host,
            home: None,
        }
    }
}

impl Testbed for LocalTestbed {
    fn command(&self, argv: &[String], env: &[(String, String)], pass: &[&str]) -> Command {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&self.dir)
            .env_clear()
            .envs(child_env(&self.host))
            .envs(env.iter().cloned());
        for name in pass {
            if let Some(v) = self.host.get(*name) {
                cmd.env(name, v);
            }
        }
        cmd
    }

    fn install_home(&mut self, profile: &[u8]) -> io::Result<Vec<(String, String)>> {
        let home = tempfile::Builder::new()
            .prefix("fusor-eval-home-")
            .tempdir()?;
        let fusor = home.path().join("fusor");
        let claude = home.path().join("claude");
        for d in [&fusor, &claude] {
            fs::DirBuilder::new().mode(0o700).create(d)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(fusor.join("settings.json"))?
            .write_all(profile)?;
        let vars = home_vars(&fusor.to_string_lossy(), &claude.to_string_lossy());
        self.home = Some(home);
        Ok(vars)
    }

    fn save_home(&self, dest: &Path) -> io::Result<()> {
        match &self.home {
            Some(h) => copy_dir(&h.path().join("fusor"), dest),
            None => Ok(()),
        }
    }

    fn kill_leftovers(&self) {}
}

/// The agent's home variables. `CLAUDE_CONFIG_DIR` points at an empty directory, so the
/// host's own `~/.claude` settings do not change the arm's permissions. The tasks root is
/// `tasks` beside the Fusor home, so it is outside the task repo and goes with the home.
pub(crate) fn home_vars(fusor_home: &str, claude_dir: &str) -> Vec<(String, String)> {
    let tasks = Path::new(fusor_home)
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .join("tasks");
    vec![
        ("FUSOR_HOME".into(), fusor_home.into()),
        ("CLAUDE_CONFIG_DIR".into(), claude_dir.into()),
        (
            "FUSOR_TASKS_DIR".into(),
            tasks.to_string_lossy().into_owned(),
        ),
    ]
}

/// This process's environment, as UTF-8 pairs.
pub fn host_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let ty = e.file_type()?;
        let dest = to.join(e.file_name());
        if ty.is_dir() {
            copy_dir(&e.path(), &dest)?;
        } else if ty.is_file() {
            fs::copy(e.path(), dest)?;
        }
    }
    Ok(())
}

/// How a timed process ended.
#[derive(Debug)]
pub enum Exit {
    /// It exited; the code is `None` when a signal ended it.
    Exited(Option<i32>),
    TimedOut,
    /// The run was interrupted and the process stopped.
    Interrupted,
    SpawnFailed(io::Error),
}

impl Exit {
    pub fn success(&self) -> bool {
        matches!(self, Self::Exited(Some(0)))
    }
}

/// Runs `cmd` in its own process group with stdin closed and output going to `stdout` and
/// `stderr`. Past `timeout`, or when the run is interrupted, the group gets SIGTERM, then
/// SIGKILL after a grace period. On Linux the process gets SIGTERM if this one dies.
pub fn run_timed(mut cmd: Command, stdout: File, stderr: File, timeout: Duration) -> Exit {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Exit::SpawnFailed(io::Error::other(format!(
            "the timeout {timeout:?} is too large"
        )));
    };
    if interrupted() {
        return Exit::Interrupted;
    }
    cmd.stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0);
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // SAFETY: prctl and getppid are async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The parent died before the prctl took effect. No allocation after fork.
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Exit::SpawnFailed(e),
    };
    match wait_until(&mut child, deadline) {
        Some(status) => Exit::Exited(status.code()),
        None => {
            let group = Pid::from_child(&child);
            let _ = kill_process_group(group, Signal::TERM);
            let _ = kill_process_group(group, Signal::CONT);
            if wait_grace(&mut child).is_none() {
                let _ = kill_process_group(group, Signal::KILL);
                let _ = child.wait();
            }
            // Whatever is left in the group after its leader exited.
            kill_group(group);
            if interrupted() {
                Exit::Interrupted
            } else {
                Exit::TimedOut
            }
        }
    }
}

/// Waits for `child` until `deadline` or an interrupt; `None` if it is still running.
fn wait_until(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if Instant::now() < deadline && !interrupted() => sleep(POLL),
            _ => return None,
        }
    }
}

/// Waits out the kill grace period for a group already sent SIGTERM; interrupts do not
/// shorten it.
fn wait_grace(child: &mut Child) -> Option<ExitStatus> {
    let deadline = Instant::now() + KILL_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if Instant::now() < deadline => sleep(POLL),
            _ => return None,
        }
    }
}

/// Runs `cmd` as [`run_timed`] does, appending its stdout to `out` and its stderr to `err`
/// (which may be the same file).
pub(crate) fn run_to_files(cmd: Command, out: &Path, err: &Path, timeout: Duration) -> Exit {
    let files = (|| {
        let o = OpenOptions::new().create(true).append(true).open(out)?;
        let e = if out == err {
            o.try_clone()?
        } else {
            OpenOptions::new().create(true).append(true).open(err)?
        };
        Ok::<_, io::Error>((o, e))
    })();
    match files {
        Ok((o, e)) => run_timed(cmd, o, e, timeout),
        Err(e) => Exit::SpawnFailed(e),
    }
}

/// The error class for a step that failed: `interrupted` when the run has been stopped,
/// since the stop is what made it fail, and `class` otherwise.
pub(crate) fn failure_class(class: &str) -> &str {
    if interrupted() { "interrupted" } else { class }
}

/// Runs `argv` in `tb` with `child_env`, appending its output to the log at `log` under a
/// `$ command` header.
fn run_logged(tb: &dyn Testbed, argv: &[String], log: &Path, timeout: Duration) -> Exit {
    let open = || {
        let mut f = OpenOptions::new().create(true).append(true).open(log)?;
        writeln!(f, "$ {}", argv.join(" "))?;
        let g = f.try_clone()?;
        Ok::<_, io::Error>((f, g))
    };
    match open() {
        Ok((out, err)) => run_timed(tb.command(argv, &[], &[]), out, err, timeout),
        Err(e) => Exit::SpawnFailed(e),
    }
}

fn shell(command: &str) -> Vec<String> {
    vec!["/bin/bash".into(), "-c".into(), command.into()]
}

/// The sidekick of an arm that delegates.
#[derive(Clone)]
pub struct Sidekick {
    /// `--sidekick-model`.
    pub model: String,
    /// `--level`, which sets both efforts.
    pub level: String,
}

/// How every task's agent runs.
#[derive(Clone)]
pub struct AgentSpec {
    /// The `fusor` binary, as the testbed sees it.
    pub bin: String,
    pub model: String,
    /// `--effort`; `None` when a level sets it.
    pub effort: Option<String>,
    /// The permission profile's bytes: the agent's user-level `settings.json`.
    pub profile: Vec<u8>,
    pub timeout: Duration,
    /// Passed as `--max-budget-usd`.
    pub budget_usd: Decimal,
    /// `--land in-place`.
    pub land_in_place: bool,
    /// `None` runs the lead alone, with `--no-delegate`.
    pub sidekick: Option<Sidekick>,
    /// `--critic-model`; `None` leaves the flag out.
    pub critic_model: Option<String>,
    /// The provider keys the agent receives, by variable name.
    pub keys: Vec<&'static str>,
    /// `--approve-exec-config`, for every agent run of the arm (Ruling 68).
    pub approve_exec_config: bool,
}

/// A project settings file as the agent would find it in the task repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoFile {
    Absent,
    /// There, but it could not be read; Fusor skips such a file.
    Unreadable,
    Bytes(Vec<u8>),
}

/// The SHA-256 of everything that sets the agent's permissions: the profile, then each of
/// [`PROJECT_SETTINGS_FILES`] in that order, since `--trust` makes Fusor load them from the
/// task repo. Each part is its label (`profile` or the repo-relative path) and a newline,
/// then `absent` or `unreadable` and a newline, or the byte length, a newline, the bytes
/// and a newline. `repo` holds the files in [`PROJECT_SETTINGS_FILES`] order.
pub fn permissions_sha256(profile: &[u8], repo: &[RepoFile]) -> String {
    let mut h = Sha256::new();
    let mut part = |label: &str, file: &RepoFile| {
        h.update(format!("{label}\n"));
        match file {
            RepoFile::Absent => h.update("absent\n"),
            RepoFile::Unreadable => h.update("unreadable\n"),
            RepoFile::Bytes(b) => {
                h.update(format!("{}\n", b.len()));
                h.update(b);
                h.update("\n");
            }
        }
    };
    part("profile", &RepoFile::Bytes(profile.to_vec()));
    for ((_, rel), file) in PROJECT_SETTINGS_FILES.iter().zip(repo) {
        part(rel, file);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Each of [`PROJECT_SETTINGS_FILES`] as the testbed's repo holds it now.
fn repo_settings(tb: &dyn Testbed) -> Vec<RepoFile> {
    // Exit 3 marks a missing file (a dangling link too, which Fusor finds missing as well).
    const READ: &str = r#"[ -e "$1" ] || exit 3; exec cat -- "$1""#;
    PROJECT_SETTINGS_FILES
        .iter()
        .map(|(_, rel)| {
            let argv = ["/bin/sh", "-c", READ, "sh", rel].map(str::to_owned);
            match tb
                .command(&argv, &[], &[])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                Ok(o) if o.status.success() => RepoFile::Bytes(o.stdout),
                Ok(o) if o.status.code() == Some(3) => RepoFile::Absent,
                _ => RepoFile::Unreadable,
            }
        })
        .collect()
}

impl AgentSpec {
    /// A not-yet-run row for task `id` with this spec's settings. Its permissions hash is
    /// the profile's with no repo settings; [`run_agent`] replaces it with the repo's own
    /// as the agent starts.
    pub fn row(&self, id: &str, arm: &str) -> ResultRow {
        let mut r = ResultRow::new(id, arm);
        r.model = self.model.clone();
        r.effort = self.effort.clone();
        if let Some(s) = &self.sidekick {
            r.sidekick_model = Some(s.model.clone());
            r.level = Some(s.level.clone());
        }
        // What the agent was asked to run with, until its result says.
        r.approve_exec_config = self.approve_exec_config;
        r.permissions_sha256 = permissions_sha256(
            &self.profile,
            &vec![RepoFile::Absent; PROJECT_SETTINGS_FILES.len()],
        );
        r
    }

    fn argv(&self, prompt: &str) -> Vec<String> {
        // `--print=` keeps a prompt that starts with `-` from being read as a flag.
        let mut v = vec![self.bin.clone(), format!("--print={prompt}")];
        let mut add = |args: &[&str]| v.extend(args.iter().map(|a| (*a).to_owned()));
        if self.land_in_place {
            add(&["--land", "in-place"]);
        }
        add(&["--trust", "--output-format", "json", "--model", &self.model]);
        if let Some(effort) = &self.effort {
            add(&["--effort", effort]);
        }
        add(&["--max-budget-usd", &self.budget_usd.to_string()]);
        if let Some(critic) = &self.critic_model {
            add(&["--critic-model", critic]);
        }
        match &self.sidekick {
            Some(s) => add(&["--sidekick-model", &s.model, "--level", &s.level]),
            None => add(&["--no-delegate"]),
        }
        if self.approve_exec_config {
            add(&["--approve-exec-config"]);
        }
        v
    }
}

/// Marks `row` as failed before the agent started, so nothing was spent.
pub(crate) fn failed_before_agent(row: &mut ResultRow, class: &str) {
    row.error_class = Some(class.into());
    row.cost_usd = Some(Decimal::ZERO);
}

/// Runs the agent on `prompt` in `tb` and records it in `row`. Returns whether the agent
/// ran to its own exit: false when it could not start or timed out, and then the task
/// should not be graded.
pub fn run_agent(
    spec: &AgentSpec,
    tb: &mut dyn Testbed,
    prompt: &str,
    logs: &Path,
    row: &mut ResultRow,
) -> bool {
    if let Ok(out) = tb
        .command(&[spec.bin.clone(), "--version".into()], &[], &[])
        .stdin(Stdio::null())
        .output()
        && let Some((v, sha)) = parse_version(&String::from_utf8_lossy(&out.stdout))
    {
        row.fusor_version = Some(v);
        row.fusor_git_sha = sha;
    }
    // After setup, which may have written settings, and before the agent can change them.
    row.permissions_sha256 = permissions_sha256(&spec.profile, &repo_settings(tb));
    let home = match tb.install_home(&spec.profile) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("fusor-eval: {}: cannot make the agent home: {e}", row.id);
            failed_before_agent(row, "agent_home_failed");
            return false;
        }
    };
    let files = File::create(logs.join("agent.stdout"))
        .and_then(|o| Ok((o, File::create(logs.join("agent.stderr"))?)));
    let (out, err) = match files {
        Ok(f) => f,
        Err(e) => {
            eprintln!("fusor-eval: {}: cannot write the agent logs: {e}", row.id);
            failed_before_agent(row, "agent_spawn_failed");
            return false;
        }
    };
    let cmd = tb.command(&spec.argv(prompt), &home, &spec.keys);
    let start = Instant::now();
    let exit = run_timed(cmd, out, err, spec.timeout);
    row.wall_clock_s = Some(start.elapsed().as_secs_f64());
    if matches!(exit, Exit::TimedOut | Exit::Interrupted) {
        tb.kill_leftovers();
    }
    let _ = tb.save_home(&logs.join("fusor-home"));
    match exit {
        Exit::SpawnFailed(e) => {
            eprintln!("fusor-eval: {}: cannot start {}: {e}", row.id, spec.bin);
            failed_before_agent(row, "agent_spawn_failed");
            row.wall_clock_s = None;
            false
        }
        Exit::TimedOut => {
            // The session log has what it spent up to the kill; without it the spend is
            // unknown, not 0.
            record_logged_spend(row, logs);
            row.error_class = Some("timeout".into());
            false
        }
        Exit::Interrupted => {
            record_logged_spend(row, logs);
            row.error_class = Some("interrupted".into());
            false
        }
        Exit::Exited(code) => {
            row.exit_code = code;
            let stdout = fs::read_to_string(logs.join("agent.stdout")).unwrap_or_default();
            match parse_result(&stdout) {
                Some(v) => record_result(row, &v),
                None => {
                    // It ran, so it may have spent: the log says how much.
                    record_logged_spend(row, logs);
                    row.error_class = Some("invalid_agent_output".into());
                }
            }
            true
        }
    }
}

/// What the run in `fusor_home` spent, summed as `fusor stats` sums it (Ruling 35): the
/// latest lead session and each of its sidekick sessions, each log on its own, with every
/// metered turn and critic attempt at the `cost_usd` it logged. Billed failed lead and
/// sidekick attempts use their own model's price (the session model for older logs).
/// `None` when there is no readable lead, a log
/// cannot be read, a session made after the lead cannot be read (it may be one of its
/// sidekicks), an attempt has no price, or the sum overflows.
pub fn logged_spend(fusor_home: &Path) -> Option<Decimal> {
    log_spend(fusor_home)?.total()
}

struct LoggedSpend {
    known: Decimal,
    incomplete: bool,
}

impl LoggedSpend {
    fn total(&self) -> Option<Decimal> {
        (!self.incomplete).then_some(self.known)
    }
}

fn record_logged_spend(row: &mut ResultRow, logs: &Path) {
    let spend = log_spend(&logs.join("fusor-home"));
    row.cost_usd = spend.as_ref().and_then(LoggedSpend::total);
    row.known_cost_usd = spend
        .filter(|s| s.incomplete && !s.known.is_zero())
        .map(|s| s.known);
}

fn log_spend(fusor_home: &Path) -> Option<LoggedSpend> {
    let store = SessionStore::open(fusor_home).ok()?;
    let lead = store.latest_lead().ok()??;
    let children = store.children(&lead).ok()?;
    if children.unreadable.iter().any(|u| *u > lead) {
        return None;
    }
    let prices = load_price_table(BUILTIN_PRICES, Some(&fusor_home.join("prices.json"))).ok()?;
    let mut known = Decimal::ZERO;
    let mut incomplete = false;
    for id in std::iter::once(lead).chain(children.ids) {
        let records = store.read_log(&id).ok()?;
        known = fusor_agent::billed_costs(&records, &prices)
            .try_fold(known, |sum, cost| sum.checked_add(cost?))?;
        known = fusor_agent::critic_costs(&records).try_fold(known, Decimal::checked_add)?;
        // Eval reads these saved logs only after the agent has stopped.
        incomplete |= fusor_agent::unfinished_critic_requests(&records, false)
            .any(|(_, request)| request.access == fusor_protocol::Access::Metered)
            || fusor_agent::critic_receipts(&records).any(|r| {
                matches!(
                    r.event,
                    LogEvent::CriticFinished {
                        billing: None,
                        cost_usd: None,
                        ..
                    }
                )
            });
    }
    Some(LoggedSpend { known, incomplete })
}

/// The version and optional commit printed by `fusor --version`.
pub fn parse_version(s: &str) -> Option<(String, Option<String>)> {
    let rest = s.trim().strip_prefix("fusor ")?;
    match rest.split_once(" (") {
        Some((v, sha)) => Some((v.to_owned(), Some(sha.strip_suffix(')')?.to_owned()))),
        None if !rest.contains(char::is_whitespace) => Some((rest.to_owned(), None)),
        None => None,
    }
}

/// The `--output-format json` result object: the whole output, or its last line.
fn parse_result(stdout: &str) -> Option<Value> {
    let parsed = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .or_else(|| serde_json::from_str(stdout.trim().lines().last()?).ok())?;
    (parsed.get("type").and_then(Value::as_str) == Some("result")).then_some(parsed)
}

/// Fills `row` from Fusor's result: cost as Fusor reports it, turns, per-model usage, and
/// how the session ended when it did not complete.
fn record_result(row: &mut ResultRow, v: &Value) {
    let fusor = v.get("fusor");
    row.cost_usd = match fusor.and_then(|f| f.get("total_cost_usd")) {
        // The exact decimal.
        Some(Value::String(s)) => Decimal::from_str(s).ok(),
        Some(_) => None,
        // An older result without it: the documented number.
        None => v
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .and_then(|f| Decimal::from_str(&f.to_string()).ok()),
    };
    row.known_cost_usd = fusor
        .and_then(|f| f.get("known_cost_usd"))
        .and_then(Value::as_str)
        .and_then(|s| Decimal::from_str(s).ok())
        .filter(|known| row.cost_usd.is_none() && !known.is_zero());
    row.num_turns = v.get("num_turns").and_then(Value::as_u64);
    if let Some(a) = fusor
        .and_then(|f| f.get("approve_exec_config"))
        .and_then(Value::as_bool)
    {
        row.approve_exec_config = a;
    }
    row.delegation = fusor
        .and_then(|f| f.get("delegation"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    row.usage_by_model = fusor
        .and_then(|f| f.get("model_usage"))
        .cloned()
        .unwrap_or(Value::Null);
    let outcome = fusor.and_then(|f| f.get("outcome"));
    let class = outcome
        .and_then(|o| o.get("error_class"))
        .and_then(Value::as_str);
    let kind = outcome.and_then(|o| o.get("kind")).and_then(Value::as_str);
    row.needs_you = outcome
        .and_then(|o| o.get("needs_you"))
        .and_then(Value::as_bool);
    row.error_class = match (class, kind) {
        (Some(c), _) => Some(c.to_owned()),
        (None, Some(k)) if k != "completed" => Some(k.to_owned()),
        _ => None,
    };
}

/// Runs one local task: a fresh clone at its commit, setup, the agent, the acceptance
/// files, then acceptance. The clone and the agent's home are deleted afterwards; the logs
/// in `logs` stay.
pub fn run_local_task(
    spec: &AgentSpec,
    arm: &str,
    id: &str,
    task: &LocalTask,
    host: &BTreeMap<String, String>,
    logs: &Path,
) -> ResultRow {
    let mut row = spec.row(id, arm);
    let scratch = match tempfile::Builder::new().prefix("fusor-eval-").tempdir() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fusor-eval: {id}: cannot make a scratch directory: {e}");
            failed_before_agent(&mut row, "clone_failed");
            return row;
        }
    };
    let repo = scratch.path().join("repo");
    let mut tb = LocalTestbed::with_env(scratch.path(), host.clone());
    // The task timeout is the agent's. The steps before it get at least the fixed step bound,
    // so a short task timeout on a slow host does not end the task as a clone or setup failure.
    let step_timeout = spec.timeout.max(swebench::STEP_TIMEOUT);
    let setup_log = logs.join("setup.log");
    let clone = [
        vec![
            "git",
            "clone",
            "--quiet",
            // Copies objects rather than hard-linking or borrowing them through alternates,
            // so the history strip can remove the fix's objects.
            "--no-local",
            "--no-checkout",
            "--",
            &task.repo,
            "repo",
        ],
        vec![
            "git",
            "-C",
            "repo",
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            &task.commit,
            "--",
        ],
    ];
    for argv in clone {
        let argv: Vec<String> = argv.into_iter().map(str::to_owned).collect();
        let exit = run_logged(&tb, &argv, &setup_log, step_timeout);
        if !exit.success() {
            failed_before_agent(&mut row, stage_class(&exit, "clone_failed"));
            return row;
        }
    }
    tb.dir = repo.clone();
    // As for SWE-bench: no commit after `commit` is left for the agent to find.
    if let Err(e) = swebench::prepare_history(&tb, &task.commit, &[], &setup_log) {
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&setup_log)
            .and_then(|mut f| writeln!(f, "{e}"));
        failed_before_agent(&mut row, failure_class("clone_failed"));
        return row;
    }
    for cmd in &task.setup {
        let exit = run_logged(&tb, &shell(cmd), &setup_log, step_timeout);
        if !exit.success() {
            failed_before_agent(&mut row, stage_class(&exit, "setup_failed"));
            return row;
        }
    }

    if !run_agent(spec, &mut tb, &task.prompt, logs, &mut row) {
        return row;
    }

    for f in &task.acceptance_files {
        let dest = repo.join(&f.path);
        let copied = dest
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|_| fs::copy(&f.from, &dest));
        if let Err(e) = copied {
            eprintln!(
                "fusor-eval: {id}: cannot copy {} to {}: {e}",
                f.from.display(),
                f.path.display()
            );
            row.error_class = Some("acceptance_files_failed".into());
            return row;
        }
    }
    let log = logs.join("acceptance.log");
    row.resolved = true;
    for a in &task.acceptance {
        let exit = run_logged(
            &tb,
            &shell(&a.command),
            &log,
            Duration::from_secs(a.timeout_s),
        );
        if !exit.success() {
            row.resolved = false;
            if matches!(exit, Exit::Interrupted) {
                row.error_class = Some("interrupted".into());
            }
            break;
        }
    }
    row
}

/// The error class for a stage that did not succeed: `interrupted` when the run was
/// stopped, `class` otherwise.
fn stage_class<'a>(exit: &Exit, class: &'a str) -> &'a str {
    if matches!(exit, Exit::Interrupted) {
        "interrupted"
    } else {
        class
    }
}

/// The settings of one `fusor-eval run`, which runs the [`LEAD_ONLY`] arm.
pub struct RunConfig {
    pub tasks: PathBuf,
    pub permissions: PathBuf,
    pub out: PathBuf,
    pub fusor_bin: String,
    pub container_fusor_bin: Option<PathBuf>,
    pub limit: Option<usize>,
    pub task_timeout: Duration,
    pub task_budget_usd: Decimal,
    /// The Python with the pinned swebench installed, for SWE-bench tasks.
    pub python: String,
    pub model: String,
    pub effort: String,
    /// `--approve-exec-config` for every agent run (Ruling 68); off by default.
    pub approve_exec_config: bool,
}

/// How a run ended.
pub struct RunOutcome {
    pub summary: Value,
    /// Stopped by a signal: the summary covers the tasks that ran.
    pub interrupted: bool,
}

/// What every arm of a run shares: the tasks, the permission profile and the host.
pub(crate) struct Bench {
    pub(crate) tasks: Vec<Task>,
    /// The dataset of the SWE-bench tasks, if there are any.
    pub(crate) dataset: Option<String>,
    pub(crate) profile: Vec<u8>,
    pub(crate) host: BTreeMap<String, String>,
    python: String,
    dataset_rows: HashMap<String, Value>,
}

impl Bench {
    /// Reads the manifest and the profile, and starts nothing.
    pub(crate) fn load(
        tasks: &Path,
        limit: Option<usize>,
        permissions: &Path,
        python: &str,
    ) -> Result<Self, String> {
        let mut tasks = load_manifest(tasks).map_err(|e| e.to_string())?;
        if let Some(n) = limit {
            tasks.truncate(n);
        }
        let mut datasets: Vec<&str> = tasks
            .iter()
            .filter_map(|t| match &t.kind {
                TaskKind::Swebench(s) => Some(s.dataset.as_str()),
                TaskKind::Local(_) => None,
            })
            .collect();
        datasets.sort_unstable();
        datasets.dedup();
        if datasets.len() > 1 {
            return Err(format!(
                "the SWE-bench tasks name more than one dataset ({}); run each dataset separately",
                datasets.join(", ")
            ));
        }
        let dataset = datasets.first().map(|d| (*d).to_owned());
        let profile = fs::read(permissions)
            .map_err(|e| format!("cannot read {}: {e}", permissions.display()))?;
        if !serde_json::from_slice::<Value>(&profile).is_ok_and(|v| v.is_object()) {
            return Err(format!(
                "{} is not a JSON settings object",
                permissions.display()
            ));
        }
        Ok(Self {
            tasks,
            dataset,
            profile,
            host: host_env(),
            python: python.to_owned(),
            dataset_rows: HashMap::new(),
        })
    }

    /// Checks the harness and loads the SWE-bench tasks' rows, when there are any.
    pub(crate) fn load_dataset(&mut self) -> Result<(), String> {
        let Some(d) = &self.dataset else {
            return Ok(());
        };
        swebench::check_harness_version(&self.python, &self.host)?;
        let ids: Vec<String> = self
            .tasks
            .iter()
            .filter_map(|t| match &t.kind {
                TaskKind::Swebench(s) => Some(s.instance_id.clone()),
                TaskKind::Local(_) => None,
            })
            .collect();
        self.dataset_rows = swebench::load_rows(&self.python, d, &ids, &self.host)?;
        Ok(())
    }
}

/// One arm over the tasks of a [`Bench`].
pub(crate) struct ArmRunner<'a> {
    pub(crate) arm: &'a str,
    bench: &'a Bench,
    local: AgentSpec,
    container: AgentSpec,
    container_bin: Option<PathBuf>,
}

impl<'a> ArmRunner<'a> {
    /// `spec` runs local tasks as it is, and SWE-bench tasks with `container_bin`, which
    /// must be there when the bench has any.
    pub(crate) fn new(
        bench: &'a Bench,
        arm: &'a str,
        spec: AgentSpec,
        container_bin: Option<PathBuf>,
    ) -> Self {
        Self {
            arm,
            bench,
            container: AgentSpec {
                bin: swebench::CONTAINER_FUSOR.into(),
                ..spec.clone()
            },
            local: spec,
            container_bin,
        }
    }

    /// Runs task `index`, with its logs and any prediction in `dir`.
    pub(crate) fn run_task(
        &self,
        index: usize,
        run_id: &str,
        dir: &Path,
    ) -> Result<ResultRow, String> {
        let task = &self.bench.tasks[index];
        let logs = dir.join("logs").join(&task.id);
        fs::create_dir_all(&logs).map_err(|e| format!("cannot make {}: {e}", logs.display()))?;
        Ok(match &task.kind {
            TaskKind::Local(t) => {
                run_local_task(&self.local, self.arm, &task.id, t, &self.bench.host, &logs)
            }
            TaskKind::Swebench(s) => {
                let name = format!("{run_id}-{index}");
                self.run_swebench_task(task, s, &name, &logs, &dir.join(PREDICTIONS))
            }
        })
    }

    fn run_swebench_task(
        &self,
        task: &Task,
        s: &crate::manifest::SwebenchRef,
        name: &str,
        logs: &Path,
        predictions: &Path,
    ) -> ResultRow {
        let spec = &self.container;
        let Some(data) = self.bench.dataset_rows.get(&s.instance_id) else {
            let mut row = spec.row(&task.id, self.arm);
            eprintln!(
                "fusor-eval: {}: {} is not in {}",
                task.id, s.instance_id, s.dataset
            );
            failed_before_agent(&mut row, "dataset_row_missing");
            return row;
        };
        let bin = self
            .container_bin
            .as_deref()
            .expect("checked before the run");
        match swebench::DockerTestbed::start(&s.image, Some(swebench::PLATFORM), bin, name) {
            Ok(mut tb) => {
                swebench::run_instance(spec, self.arm, task, data, &mut tb, logs, predictions)
            }
            Err(e) => {
                let mut row = spec.row(&task.id, self.arm);
                eprintln!("fusor-eval: {}: {e}", task.id);
                failed_before_agent(&mut row, failure_class("testbed_failed"));
                row
            }
        }
    }

    /// Grades the predictions in `dir` into `rows`. After a signal it only marks them
    /// `not_graded`: grading takes long, and they stay for a later harness run.
    pub(crate) fn grade(&self, rows: &mut [ResultRow], run_id: &str, dir: &Path) {
        let predictions = dir.join(PREDICTIONS);
        if interrupted() {
            swebench::mark_not_graded(rows, &swebench::predicted_ids(&predictions), &Value::Null);
        } else if let (Some(d), true) = (&self.bench.dataset, predictions.exists()) {
            swebench::grade_rows(
                &self.bench.python,
                rows,
                d,
                &predictions,
                run_id,
                &model_name(self.arm),
                dir,
                &self.bench.host,
            );
        }
    }
}

/// How a task went, for the progress line.
pub(crate) fn outcome_text(row: &ResultRow) -> String {
    format!(
        "{}{}",
        if row.resolved {
            "resolved"
        } else {
            "unresolved"
        },
        row.error_class
            .as_deref()
            .map(|c| format!(" ({c})"))
            .unwrap_or_default()
    )
}

/// Runs every task, grades the SWE-bench ones, and writes `results.jsonl` (rewritten after
/// each task) and `summary.json` into the output directory. A signal stops the run after
/// cleaning up the current task; the rows so far and the summary are still written, and
/// grading is skipped.
pub fn run(cfg: &RunConfig) -> Result<RunOutcome, String> {
    install_signal_handlers();
    let mut bench = Bench::load(&cfg.tasks, cfg.limit, &cfg.permissions, &cfg.python)?;
    if bench.dataset.is_some() && cfg.container_fusor_bin.is_none() {
        return Err("SWE-bench tasks need --container-fusor-bin".into());
    }
    fs::create_dir_all(cfg.out.join("logs"))
        .map_err(|e| format!("cannot make {}: {e}", cfg.out.display()))?;
    let results_path = cfg.out.join("results.jsonl");
    if results_path.exists() {
        return Err(format!(
            "{} already holds a run; use a new --out directory",
            cfg.out.display()
        ));
    }
    let run_id = format!("fusor-eval-{LEAD_ONLY}-{}", Timestamp::now().eval_stamp());
    bench.load_dataset()?;

    let spec = AgentSpec {
        bin: cfg.fusor_bin.clone(),
        model: cfg.model.clone(),
        effort: Some(cfg.effort.clone()),
        profile: bench.profile.clone(),
        timeout: cfg.task_timeout,
        budget_usd: cfg.task_budget_usd,
        land_in_place: true,
        sidekick: None,
        critic_model: None,
        keys: vec![AGENT_KEY],
        approve_exec_config: cfg.approve_exec_config,
    };
    let runner = ArmRunner::new(&bench, LEAD_ONLY, spec, cfg.container_fusor_bin.clone());
    let write = |rows: &[ResultRow]| {
        write_results(&results_path, rows)
            .map_err(|e| format!("cannot write {}: {e}", results_path.display()))
    };
    let mut rows: Vec<ResultRow> = Vec::new();
    for (i, task) in bench.tasks.iter().enumerate() {
        if interrupted() {
            break;
        }
        let row = runner.run_task(i, &run_id, &cfg.out)?;
        eprintln!(
            "fusor-eval: [{}/{}] {}: {}",
            i + 1,
            bench.tasks.len(),
            task.id,
            outcome_text(&row)
        );
        rows.push(row);
        write(&rows)?;
    }

    if interrupted() {
        eprintln!("fusor-eval: interrupted; writing the results so far");
    }
    runner.grade(&mut rows, &run_id, &cfg.out);
    write(&rows)?;

    let summary = summarize(LEAD_ONLY, &rows, Timestamp::now());
    let text = serde_json::to_string_pretty(&summary).expect("a summary serializes") + "\n";
    write_atomic(&cfg.out.join("summary.json"), text.as_bytes())
        .map_err(|e| format!("cannot write the summary: {e}"))?;
    // Read again: a signal during grading stops the run too.
    Ok(RunOutcome {
        summary,
        interrupted: interrupted(),
    })
}

/// The predictions' `model_name_or_path` for an arm.
pub fn model_name(arm: &str) -> String {
    format!("fusor-{arm}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_with_and_without_a_commit() {
        assert_eq!(parse_version("fusor 0.1.0\n"), Some(("0.1.0".into(), None)));
        assert_eq!(
            parse_version("fusor 0.1.0 (0123456789ab)\n"),
            Some(("0.1.0".into(), Some("0123456789ab".into())))
        );
        assert!(parse_version("fusor 0.1.0 (incomplete\n").is_none());
    }

    #[test]
    fn a_partial_result_keeps_known_charges_separate_in_rows_and_summary() {
        let mut partial = ResultRow::new("partial", "arm");
        record_result(
            &mut partial,
            &json!({"fusor":{"total_cost_usd":null,"known_cost_usd":"0.29"}}),
        );
        let mut complete = ResultRow::new("complete", "arm");
        record_result(&mut complete, &json!({"fusor":{"total_cost_usd":"0.10"}}));
        assert_eq!(json!(partial)["cost_usd"], Value::Null);
        assert_eq!(json!(partial)["known_cost_usd"], 0.29);
        assert!(json!(complete).get("known_cost_usd").is_none());
        let summary = crate::results::summarize("arm", &[partial, complete], Timestamp::now());
        assert_eq!(summary["known_cost_usd"], 0.39);
        assert_eq!(summary["total_cost_usd"], Value::Null);
        assert_eq!(summary["mean_cost_usd"], Value::Null);
        assert_eq!(summary["unknown_cost_rows"], 1);
    }

    #[test]
    fn a_result_that_needs_you_says_so_on_the_row() {
        // Final review m4: a completed run that landed nothing has no error class, so the row
        // keeps `needs_you` to say it.
        let v = json!({
            "type": "result",
            "subtype": "success",
            "fusor": {"outcome": {"kind": "completed", "exit_code": 7, "needs_you": true}},
        });
        let mut row = ResultRow::new("t", "arm");
        record_result(&mut row, &v);
        assert_eq!(row.error_class, None);
        assert_eq!(row.needs_you, Some(true));
        let lead_only = json!({"type": "result", "fusor": {"outcome": {"kind": "completed"}}});
        let mut row = ResultRow::new("t", "arm");
        record_result(&mut row, &lead_only);
        assert_eq!(row.needs_you, None);
    }
}
