//! Gates: a task's acceptance commands, run in a fresh checkout outside every task directory,
//! judged against the same commands at a baseline commit (Rulings 20 to 22, 66, 71 and 83).
//!
//! Gate commands run code from the repo and from the sidekick's change, so a gate run fails
//! closed: anything the harness cannot set up, write or read the way it intends is `Infra`,
//! and the run's directory, pin and processes are cleaned up whatever happened.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fusor_git::task_fs::{self, TasksRoot};
use fusor_git::{CheckoutFactory, GitError, HARNESS_IDENT, HarnessRepo, diff};
use fusor_protocol::BlobRef;
use fusor_protocol::task::{AcceptanceCommand, CheckOutcome, Flag, GitSha};
use fusor_tools::reap::{Found, TaskMark, kill_marked};
use fusor_tools::task_env::sidekick_env;
use fusor_tools::{Exec, ExecOutcome, ExecSpec, ProcessGroups};

use crate::protected::{classify, resets_in_gates};

/// The commands a gate run runs: the brief's acceptance commands, then the standard gates,
/// which stay empty until plan 4.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateSet {
    pub acceptance: Vec<AcceptanceCommand>,
    pub standard: Vec<AcceptanceCommand>,
}

impl GateSet {
    /// Every command, with whether it is an acceptance command, in run order.
    fn commands(&self) -> impl Iterator<Item = (&AcceptanceCommand, bool)> {
        self.acceptance
            .iter()
            .map(|c| (c, true))
            .chain(self.standard.iter().map(|c| (c, false)))
    }
}

/// Each command's outcome at the baseline commit: `base_sha` for a task, the tip for
/// merge-queue gates. A [`run_gates`] call at `at` fills it; a call at any other commit
/// compares with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Baseline {
    pub at: GitSha,
    pub outcomes: BTreeMap<String, CheckOutcome>,
}

impl Baseline {
    /// An empty baseline at `at`, to be filled by a run there.
    pub fn new(at: GitSha) -> Baseline {
        Baseline {
            at,
            outcomes: BTreeMap::new(),
        }
    }
}

/// Stores a final gate run's logs in the lead session as blobs labelled `gate_log`. The
/// supervisor implements it over the lead's store, `LiveLock` and `StoredBlobs`.
pub trait LogBlobs: Send + Sync {
    fn store(&self, bytes: &[u8], source: &str) -> io::Result<BlobRef>;
}

/// Where a gate run's logs go (Ruling 83).
#[derive(Clone)]
pub enum LogSink {
    /// The task's `notes/` directory: each log is `gate-<n>-<i>-<try>.log`.
    TaskNotes(PathBuf),
    /// The lead session's blobs, for final gates, which have no task.
    LeadBlobs(Arc<dyn LogBlobs>),
}

impl std::fmt::Debug for LogSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogSink::TaskNotes(p) => f.debug_tuple("TaskNotes").field(p).finish(),
            LogSink::LeadBlobs(_) => f.write_str("LeadBlobs"),
        }
    }
}

/// One gate run, built by the supervisor from the next `<n>` after journalling `GateRun`
/// (Ruling 83).
#[derive(Debug, Clone)]
pub struct GateRun {
    /// The run's number, never reused in the session.
    pub n: u32,
    /// The process mark, `<session>/g<n>`.
    pub mark: String,
    /// The environment the gate environment is built from (Ruling 66).
    pub parent_env: BTreeMap<String, String>,
    /// `sidekick.keepRemoteCredentials` (Ruling 16).
    pub keep_remote: bool,
    /// The tasks root every path below is under.
    pub root: TasksRoot,
    /// `<tasks root>/<session>/.gates/<n>/`, which must not exist yet.
    pub run_dir: PathBuf,
    /// `refs/fusor/gate/<session>/<n>`.
    pub pin: String,
    pub logs: LogSink,
}

/// Where one log went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogAt {
    File(PathBuf),
    Blob(BlobRef),
}

/// One try of one command's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateLog {
    pub command: String,
    pub try_no: u8,
    pub at: LogAt,
}

/// What a gate run decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateVerdict {
    Pass,
    Fail,
    /// Flaky, Timeout or Infra: "Gates once more" (Ruling 22).
    Retry,
}

/// What a gate run found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateReport {
    /// Each command's outcome at this run's commit.
    pub checks: BTreeMap<String, CheckOutcome>,
    pub logs: Vec<GateLog>,
    /// The processes the run left behind, killed after its last command; the supervisor
    /// journals each as `ProcessLeftover`.
    pub leftovers: Vec<Found>,
    /// `AcceptancePassesOnBase` for each acceptance command that passed at the baseline too.
    pub flags: Vec<Flag>,
    pub verdict: GateVerdict,
}

/// The commit gates run at (Ruling 21): `head` with its tests and snapshots (unless
/// `may_edit_tests`) and its lint and type config (except `pyproject.toml`) reset to their
/// base blobs, where they exist at base, built in the harness repo. Files the change added
/// stay. With nothing to reset it is `head` itself. The same inputs give the same commit.
pub fn gate_commit(
    h: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    may_edit_tests: bool,
) -> Result<GitSha, GitError> {
    let resets: Vec<(PathBuf, u32, String)> = diff::changes(h, base, head)?
        .into_iter()
        .filter_map(|c| {
            let (mode, sha) = c.before?;
            let class = classify(&c.path)?;
            resets_in_gates(&c.path, class, may_edit_tests).then_some((c.path, mode, sha))
        })
        .collect();
    if resets.is_empty() {
        return Ok(head.clone());
    }
    let tmp = format!(
        "refs/fusor/tmp/gate-commit-{}-{:016x}",
        std::process::id(),
        random_u64()
    );
    let (name, email) = HARNESS_IDENT;
    let message = "fusor gate commit\n";
    let mut s = format!(
        "commit {tmp}\ncommitter {name} <{email}> 0 +0000\ndata {}\n{message}from {head}\n",
        message.len()
    )
    .into_bytes();
    for (path, mode, sha) in &resets {
        s.extend_from_slice(format!("M {mode:o} {sha} ").as_bytes());
        quote(path.as_os_str(), &mut s);
        s.push(b'\n');
    }
    h.fast_import(&s)?;
    let made = h.resolve(&tmp);
    let _ = h.unpin(&tmp);
    made?.ok_or_else(|| GitError::Refused(format!("{tmp} was not written")))
}

/// Runs `set` at `at` in a fresh checkout under `run.run_dir`, and judges it against
/// `baseline` (Rulings 21, 22 and 83).
///
/// - **At the baseline commit** (`at == baseline.at`) it fills `baseline.outcomes`; the
///   verdict is `Retry` only on `Infra`, since commands are expected to fail there.
/// - **At any other commit** an acceptance command must pass. One that passed at the
///   baseline too is flagged `AcceptancePassesOnBase`, not failed. A standard gate that failed
///   at the baseline (Fail or Timeout) does not count.
///
/// A failing command is re-run at once in the same checkout; passing then makes it `Flaky`.
/// `Timeout` is the command's own `timeout_s` passing; `Infra` is anything else that stopped
/// it from running as intended: an existing run directory, a failed checkout, a signal we did
/// not send, or a log that could not be read or written. Any `Fail` makes the verdict `Fail`;
/// otherwise any `Flaky`, `Timeout` or `Infra` makes it `Retry`.
///
/// Each command runs as `/bin/sh -c` in `<run_dir>/work`, pinned as `run.pin`, with
/// `sidekick_env` pointed at the run directory and the run's mark on its environment and its
/// marker descriptor. After the last command every process carrying the mark, wherever it
/// runs, is killed and listed in `leftovers`; then the run directory and the pin are removed.
/// A run directory or pin the run did not make is never removed.
pub async fn run_gates(
    set: &GateSet,
    at: &GitSha,
    baseline: &mut Baseline,
    h: &HarnessRepo,
    f: &dyn CheckoutFactory,
    exec: &dyn Exec,
    run: &GateRun,
) -> GateReport {
    let mut checks = BTreeMap::new();
    let mut logs = Vec::new();
    let mut leftovers = Vec::new();
    match make_run_dir(run) {
        Err(_) => {
            // Not ours: never touched again.
            for (c, _) in set.commands() {
                checks.insert(c.command.clone(), CheckOutcome::Infra);
            }
        }
        Ok(()) => {
            match prepare(run) {
                Err(_) => {
                    for (c, _) in set.commands() {
                        checks.insert(c.command.clone(), CheckOutcome::Infra);
                    }
                }
                Ok(mark) => {
                    let mark = Arc::new(mark);
                    let work = run.run_dir.join("work");
                    let checked_out = f.checkout(at, &work, &run.pin);
                    match &checked_out {
                        Err(_) => {
                            for (c, _) in set.commands() {
                                checks.insert(c.command.clone(), CheckOutcome::Infra);
                            }
                        }
                        Ok(_) => {
                            let groups = ProcessGroups::guarded();
                            for (i, (c, _)) in set.commands().enumerate() {
                                let outcome = run_command(
                                    run,
                                    exec,
                                    &groups,
                                    &mark,
                                    &work,
                                    i + 1,
                                    c,
                                    &mut logs,
                                )
                                .await;
                                checks.insert(c.command.clone(), outcome);
                            }
                            groups.kill_all();
                        }
                    }
                    let (m, held) = (run.mark.clone(), mark.clone());
                    let kills =
                        tokio::task::spawn_blocking(move || kill_marked(&m, &[&held])).await;
                    if let Ok(kills) = kills {
                        leftovers.extend(kills.killed);
                        leftovers.extend(kills.failed.into_iter().map(|(f, _)| f));
                    }
                    drop(mark);
                    if checked_out.is_ok() {
                        let _ = h.unpin(&run.pin);
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&run.run_dir);
        }
    }
    let (flags, verdict) = judge(set, at, baseline, &checks);
    GateReport {
        checks,
        logs,
        leftovers,
        flags,
        verdict,
    }
}

/// Makes the run directory, and `.gates/` above it if missing. Fails if the run directory
/// exists in any form, or if any directory above it is a link.
fn make_run_dir(run: &GateRun) -> io::Result<()> {
    let gates = run
        .run_dir
        .parent()
        .ok_or_else(|| io::Error::other("the run directory has no parent"))?;
    let name = file_name(&run.run_dir)?;
    if let (Some(session), Ok(g)) = (gates.parent(), file_name(gates)) {
        match task_fs::create_private_dir(&run.root, session, g) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    task_fs::create_private_dir(&run.root, gates, name)?;
    Ok(())
}

/// Makes the run directory's `tmp/`, `cache/` and `logs/`, and its marker.
fn prepare(run: &GateRun) -> io::Result<TaskMark> {
    for sub in ["tmp", "cache", "logs"] {
        task_fs::create_private_dir(&run.root, &run.run_dir, sub)?;
    }
    TaskMark::create(&run.root, &run.run_dir, &run.mark)
}

fn file_name(p: &Path) -> io::Result<&str> {
    p.file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other(format!("{} has no plain name", p.display())))
}

/// Runs one command, once more if it fails, and records each try's log.
#[allow(clippy::too_many_arguments)]
async fn run_command(
    run: &GateRun,
    exec: &dyn Exec,
    groups: &ProcessGroups,
    mark: &Arc<TaskMark>,
    work: &Path,
    i: usize,
    c: &AcceptanceCommand,
    logs: &mut Vec<GateLog>,
) -> CheckOutcome {
    let first = run_try(run, exec, groups, mark, work, i, 1, c, logs).await;
    if first != CheckOutcome::Fail {
        return first;
    }
    match run_try(run, exec, groups, mark, work, i, 2, c, logs).await {
        CheckOutcome::Pass => CheckOutcome::Flaky,
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_try(
    run: &GateRun,
    exec: &dyn Exec,
    groups: &ProcessGroups,
    mark: &Arc<TaskMark>,
    work: &Path,
    i: usize,
    try_no: u8,
    c: &AcceptanceCommand,
    logs: &mut Vec<GateLog>,
) -> CheckOutcome {
    let log_dir = run.run_dir.join("logs");
    let log_name = format!("{i}-{try_no}.log");
    let spec = ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), c.command.clone()],
        cwd: work.to_path_buf(),
        env: sidekick_env(&run.parent_env, &run.run_dir, &run.mark, run.keep_remote),
        timeout: Duration::from_secs(u64::from(c.timeout_s)),
        stdout: log_dir.join(&log_name),
        stderr: log_dir.join(&log_name),
        mark: Some(mark.clone()),
    };
    let outcome = match exec.run(spec, groups).await {
        ExecOutcome::Exited(0) => CheckOutcome::Pass,
        ExecOutcome::Exited(_) => CheckOutcome::Fail,
        ExecOutcome::TimedOut => CheckOutcome::Timeout,
        ExecOutcome::Signalled(_) | ExecOutcome::SpawnFailed(_) => CheckOutcome::Infra,
    };
    let bytes = match read_log(&run.root, &log_dir, &log_name) {
        Ok(b) => b,
        Err(_) => return CheckOutcome::Infra,
    };
    let at = match &run.logs {
        LogSink::TaskNotes(notes) => {
            let name = format!("gate-{}-{i}-{try_no}.log", run.n);
            match task_fs::write_new(&run.root, notes, Path::new(&name), &bytes) {
                Ok(()) => LogAt::File(notes.join(name)),
                Err(_) => return CheckOutcome::Infra,
            }
        }
        LogSink::LeadBlobs(blobs) => match blobs.store(&bytes, "gate_log") {
            Ok(r) => LogAt::Blob(r),
            Err(_) => return CheckOutcome::Infra,
        },
    };
    logs.push(GateLog {
        command: c.command.clone(),
        try_no,
        at,
    });
    outcome
}

/// A log the command wrote, read without following a link.
fn read_log(root: &TasksRoot, dir: &Path, name: &str) -> io::Result<Vec<u8>> {
    let mut f = task_fs::open_read(root, dir, Path::new(name))?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The flags and verdict of a run's `checks`, filling `baseline` when `at` is its commit.
fn judge(
    set: &GateSet,
    at: &GitSha,
    baseline: &mut Baseline,
    checks: &BTreeMap<String, CheckOutcome>,
) -> (Vec<Flag>, GateVerdict) {
    if *at == baseline.at {
        baseline
            .outcomes
            .extend(checks.iter().map(|(k, v)| (k.clone(), *v)));
        let infra = checks.values().any(|o| *o == CheckOutcome::Infra);
        return (
            Vec::new(),
            if infra {
                GateVerdict::Retry
            } else {
                GateVerdict::Pass
            },
        );
    }
    let mut flags = Vec::new();
    let (mut fail, mut retry) = (false, false);
    for (c, acceptance) in set.commands() {
        let outcome = checks
            .get(&c.command)
            .copied()
            .unwrap_or(CheckOutcome::Infra);
        let base = baseline.outcomes.get(&c.command).copied();
        if acceptance {
            let flag = Flag::AcceptancePassesOnBase {
                command: c.command.clone(),
            };
            if base == Some(CheckOutcome::Pass) && !flags.contains(&flag) {
                flags.push(flag);
            }
        } else {
            let failed = |o: Option<CheckOutcome>| {
                matches!(o, Some(CheckOutcome::Fail | CheckOutcome::Timeout))
            };
            if failed(Some(outcome)) && failed(base) {
                continue;
            }
        }
        match outcome {
            CheckOutcome::Pass => {}
            CheckOutcome::Fail => fail = true,
            CheckOutcome::Flaky | CheckOutcome::Timeout | CheckOutcome::Infra => retry = true,
        }
    }
    let verdict = if fail {
        GateVerdict::Fail
    } else if retry {
        GateVerdict::Retry
    } else {
        GateVerdict::Pass
    };
    (flags, verdict)
}

/// Appends `path` C-quoted, as `fast-import` reads it, so no byte of it can end the line.
fn quote(path: &OsStr, out: &mut Vec<u8>) {
    use std::os::unix::ffi::OsStrExt;
    out.push(b'"');
    for &b in path.as_bytes() {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x20..=0x7e => out.push(b),
            _ => out.extend_from_slice(format!("\\{b:03o}").as_bytes()),
        }
    }
    out.push(b'"');
}

/// A random number for a temporary ref's name.
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::SystemTime::now())
}
