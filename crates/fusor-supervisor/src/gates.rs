//! Gates: a task's acceptance commands, run in a fresh checkout outside every task directory,
//! judged against the same commands at a baseline commit (Rulings 20 to 22, 66, 71 and 83).
//!
//! Gate commands run code from the repo and from the sidekick's change, so a gate run fails
//! closed: anything the harness cannot set up, write or read the way it intends is `Infra`,
//! and the run's directories, pin and processes are cleaned up whatever happened. Every
//! blocking step (git, the reap, log copies and removal) runs on a blocking thread, so a gate
//! run never stalls the async runtime's workers.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fusor_agent::critic::{Command, CommandStatus};
use fusor_git::task_fs::{self, TasksRoot};
use fusor_git::{CheckoutFactory, GitError, HARNESS_IDENT, HarnessRepo, diff};
use fusor_protocol::BlobRef;
use fusor_protocol::task::{AcceptanceCommand, CheckOutcome, Flag, GitSha};
use fusor_secrets::Scanner;
use fusor_tools::reap::{Found, TaskMark, Unreadable, kill_marked};
use fusor_tools::task_env::sidekick_env;
use fusor_tools::{Exec, ExecOutcome, ExecSpec, ProcessGroups};

use crate::protected::restores_base;

/// The commands a gate run runs: the brief's acceptance commands, then the standard gates,
/// which stay empty until plan 4. Build it with [`GateSet::new`], which keeps only the first
/// of each command, since outcomes are keyed by the command's text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateSet {
    pub acceptance: Vec<AcceptanceCommand>,
    pub standard: Vec<AcceptanceCommand>,
}

impl GateSet {
    /// The set, keeping the first occurrence of each command text across both lists.
    pub fn new(acceptance: Vec<AcceptanceCommand>, standard: Vec<AcceptanceCommand>) -> GateSet {
        let mut seen = BTreeSet::new();
        let mut keep = |cmds: Vec<AcceptanceCommand>| -> Vec<AcceptanceCommand> {
            cmds.into_iter()
                .filter(|c| seen.insert(c.command.clone()))
                .collect()
        };
        let acceptance = keep(acceptance);
        let standard = keep(standard);
        GateSet {
            acceptance,
            standard,
        }
    }

    /// Every distinct command, with whether it is an acceptance command, in run order. A
    /// repeated command (in a set not built by [`GateSet::new`]) runs once.
    fn commands(&self) -> Vec<(&AcceptanceCommand, bool)> {
        let mut seen = BTreeSet::new();
        self.acceptance
            .iter()
            .map(|c| (c, true))
            .chain(self.standard.iter().map(|c| (c, false)))
            .filter(|(c, _)| seen.insert(c.command.as_str()))
            .collect()
    }
}

/// Each command's outcome at the baseline commit: `base_sha` for a task, the tip for
/// merge-queue gates. A [`GateMode::Baseline`] run at `at` fills it; a
/// [`GateMode::Compare`] run compares with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Baseline {
    pub at: GitSha,
    pub outcomes: BTreeMap<String, CheckOutcome>,
}

impl Baseline {
    /// An empty baseline at `at`, to be filled by a baseline run there.
    pub fn new(at: GitSha) -> Baseline {
        Baseline {
            at,
            outcomes: BTreeMap::new(),
        }
    }

    /// Whether every acceptance command of `set` has an outcome here. When not, the
    /// supervisor runs the baseline again (a new gate run) before a compare run with `set`,
    /// which would otherwise judge the missing commands `Infra`.
    pub fn covers(&self, set: &GateSet) -> bool {
        set.acceptance
            .iter()
            .all(|c| self.outcomes.contains_key(&c.command))
    }
}

/// What a gate run is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// Fills the baseline; it must run at `baseline.at`.
    Baseline,
    /// Judges a commit against the baseline.
    Compare,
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

/// Journals a gate run's marker, its identity and its cgroup, as `MarkCreated` once it is
/// made and before anything can hold it (Rulings 73 and S26): reconcile after a restart
/// matches only that. An `Err` (the journal failed) runs no command.
pub type MarkJournal<'a> = &'a (dyn Fn(&TaskMark) -> Result<(), String> + Sync);

/// What a [`CleanupHook`] runs: given the run's staging directory.
pub type CleanupFn = Arc<dyn Fn(&Path) + Send + Sync>;

/// Run with a gate run's staging directory just before the run cleans it up, so a test can
/// read the staged logs while they still exist.
#[derive(Clone)]
pub struct CleanupHook(pub CleanupFn);

impl std::fmt::Debug for CleanupHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CleanupHook")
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
    pub mode: GateMode,
    /// `Limits.gate_log_bytes`: the most bytes of one log kept.
    pub log_bytes: u64,
    /// The task's cancel token, if any: once it fires, the command running is killed by the
    /// run's mark and no later command runs (each is `Infra`); cleanup runs as usual.
    pub cancel: Option<tokio_util::sync::CancellationToken>,
    /// Redacts every log before its first byte reaches the staged file, and again as it is
    /// copied to `logs` (Ruling S10).
    pub scanner: Arc<Scanner>,
    /// Run with the staging directory just before the clean-up (tests).
    pub cleanup_hook: Option<CleanupHook>,
}

impl GateRun {
    /// Whether the run's cancel token has fired.
    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.is_cancelled())
    }

    /// Resolves once the run's cancel token fires; never without one.
    async fn on_cancel(&self) {
        match &self.cancel {
            Some(c) => c.cancelled().await,
            None => std::future::pending().await,
        }
    }
}

impl GateRun {
    /// Where the commands' output is staged before it is copied to `logs`:
    /// `<tasks root>/<session>/.gates/logs/<n>/`, outside the run directory, so outside
    /// `TMPDIR` and the checkout.
    pub fn staging_dir(&self) -> PathBuf {
        let gates = self.run_dir.parent().unwrap_or(Path::new(""));
        gates.join("logs").join(self.n.to_string())
    }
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
    /// The cap the log was cut at (`log_bytes`) when the command wrote more than that. Then
    /// only its first `log_bytes` bytes are kept, followed by
    /// [`fusor_tools::log_cut_note`]; the lead is told so in a trusted note. The command's
    /// own length is not known: past the cap its output is read and dropped (Ruling S30).
    pub truncated: Option<u64>,
}

/// What a gate run decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateVerdict {
    Pass,
    Fail,
    /// Flaky, Timeout or Infra: "Gates once more" (Ruling 22).
    Retry,
}

/// The processes the run's reap could not kill or could not inspect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unreaped {
    /// Marked processes whose signal could not be sent, with the reason.
    pub failed: Vec<(Found, String)>,
    /// Processes of the current user whose marks could not be read.
    pub unreadable: Vec<Unreadable>,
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
    /// What the reap could not kill or inspect; the supervisor journals the failed kills too.
    pub unreaped: Unreaped,
    /// What the run could not clean up (its pin, its run or staging directory), each with
    /// the error. The supervisor journals them; reconcile removes what is left (Ruling 83).
    pub cleanup_errors: Vec<String>,
    /// `AcceptancePassesOnBase` for each acceptance command that passed at the baseline
    /// (Pass or Flaky) too.
    pub flags: Vec<Flag>,
    pub verdict: GateVerdict,
}

/// Match the lead's check numbers, including on recovery from a pending
/// result. Only the recorded outcomes at this head count. Never read logs,
/// reuse a baseline or reconstruct a Bash invocation for a gate.
pub(crate) fn review_checks<'a>(
    root: &'a Path,
    acceptance: &'a [AcceptanceCommand],
    checks: &'a BTreeMap<String, CheckOutcome>,
) -> Vec<Command<'a>> {
    let mut seen = BTreeSet::new();
    acceptance
        .iter()
        .map(|c| &c.command)
        .chain(checks.keys())
        .filter(|command| seen.insert(*command))
        .filter_map(|command| {
            Some(Command {
                cwd: root,
                command,
                status: CommandStatus::Gate(*checks.get(command)?),
                output: "",
                invocation: None,
            })
        })
        .collect()
}

/// The commit gates run at, held by a temporary ref until [`GateCommit::release`], so it
/// stays reachable until the gate checkout has pinned it.
#[derive(Debug)]
pub struct GateCommit {
    pub sha: GitSha,
    held: Option<String>,
}

impl GateCommit {
    /// The temporary ref holding the commit, if one was made.
    pub fn held_by(&self) -> Option<&str> {
        self.held.as_deref()
    }

    /// Drops the temporary ref. Call it after the gate runs at `sha` have pinned it.
    pub fn release(self, h: &HarnessRepo) -> Result<(), GitError> {
        match &self.held {
            Some(r) => h.unpin(r),
            None => Ok(()),
        }
    }
}

/// The commit gates run at (Ruling 21): `head` with each changed path that
/// [`restores_base`] names put back to its base version (its base blob, or removed when it is
/// new), built in the harness repo and held by a temporary `refs/fusor/tmp/` ref. Other new
/// files stay. With nothing to restore it is `head` itself, holding nothing. The same inputs
/// give the same commit.
pub fn gate_commit(
    h: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    may_edit_tests: bool,
) -> Result<GateCommit, GitError> {
    let resets: Vec<(PathBuf, Option<(u32, String)>)> = diff::changes(h, base, head)?
        .into_iter()
        .filter(|c| restores_base(&c.path, may_edit_tests, c.before.is_some()))
        .map(|c| (c.path, c.before))
        .collect();
    if resets.is_empty() {
        return Ok(GateCommit {
            sha: head.clone(),
            held: None,
        });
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
    for (path, before) in &resets {
        match before {
            Some((mode, sha)) => s.extend_from_slice(format!("M {mode:o} {sha} ").as_bytes()),
            None => s.extend_from_slice(b"D "),
        }
        quote(path.as_os_str(), &mut s);
        s.push(b'\n');
    }
    h.fast_import(&s)?;
    match h.resolve(&tmp) {
        Ok(Some(sha)) => Ok(GateCommit {
            sha,
            held: Some(tmp),
        }),
        other => {
            let _ = h.unpin(&tmp);
            Err(other
                .err()
                .unwrap_or_else(|| GitError::Refused(format!("{tmp} was not written"))))
        }
    }
}

/// Runs `set` at `at` in a fresh checkout under `run.run_dir` (Rulings 21, 22 and 83).
///
/// - **[`GateMode::Baseline`]** must run at `baseline.at` (otherwise every check is `Infra`
///   and nothing runs). It fills `baseline.outcomes`; its verdict is `Retry` only on `Infra`,
///   since commands are expected to fail there.
/// - **[`GateMode::Compare`]**: an acceptance command must pass. One that passed at the
///   baseline too (Pass or Flaky) is flagged `AcceptancePassesOnBase`, not failed. A standard
///   gate that failed at the baseline (Fail or Timeout) does not count. An acceptance command
///   with no baseline outcome is `Infra`: run the baseline (again) first.
///
/// A failing command is re-run at once in the same checkout; passing then makes it `Flaky`.
/// `Timeout` is the command's own `timeout_s` passing; `Infra` is anything else that stopped
/// it from running as intended: an existing run or staging directory, a failed or panicking
/// checkout, a signal we did not send, a log that could not be read, written or stored, or a
/// reap that did not finish. Any `Fail` makes the verdict `Fail`; otherwise any `Flaky`,
/// `Timeout` or `Infra` makes it `Retry`.
///
/// Each command runs as `/bin/sh -c` in `<run_dir>/work`, pinned as `run.pin`, with
/// `sidekick_env` pointed at the run directory and the run's mark on its environment and its
/// marker descriptor. Its output is staged in [`GateRun::staging_dir`] and copied to
/// `run.logs`, capped at `run.log_bytes`. After the last command every process carrying the
/// mark, wherever it runs, is killed and listed in `leftovers`; then the run and staging
/// directories and the pin are removed. A directory or pin the run did not make is never
/// removed.
#[allow(clippy::too_many_arguments)]
pub async fn run_gates(
    set: &GateSet,
    at: &GitSha,
    baseline: &mut Baseline,
    h: Arc<HarnessRepo>,
    f: Arc<dyn CheckoutFactory>,
    exec: &dyn Exec,
    run: &GateRun,
    on_mark: Option<MarkJournal<'_>>,
) -> GateReport {
    let commands = set.commands();
    let mut checks = BTreeMap::new();
    let mut logs = Vec::new();
    let mut leftovers = Vec::new();
    let mut unreaped = Unreaped::default();
    let mut cleanup_errors = Vec::new();
    let all_infra = |checks: &mut BTreeMap<String, CheckOutcome>| {
        for (c, _) in &commands {
            checks.insert(c.command.clone(), CheckOutcome::Infra);
        }
    };
    let wrong_commit = run.mode == GateMode::Baseline && *at != baseline.at;
    let made = if wrong_commit {
        Err(io::Error::other(
            "a baseline run must be at the baseline commit",
        ))
    } else {
        let r = run.clone();
        blocking(move || make_dirs(&r)).await
    };
    match made {
        Err(_) => all_infra(&mut checks),
        Ok(()) => {
            let r = run.clone();
            match blocking(move || TaskMark::create(&r.root, &r.run_dir, &r.mark)).await {
                Err(_) => all_infra(&mut checks),
                Ok(mark) => {
                    let mark = Arc::new(mark);
                    // Journalled before any command can hold it; a failure runs none.
                    let journalled = match on_mark {
                        Some(j) => j(&mark),
                        None => Ok(()),
                    };
                    let work = run.run_dir.join("work");
                    let (f2, at2, work2, pin) =
                        (f.clone(), at.clone(), work.clone(), run.pin.clone());
                    let checked_out =
                        tokio::task::spawn_blocking(move || f2.checkout(&at2, &work2, &pin)).await;
                    match &checked_out {
                        Ok(Ok(_)) if journalled.is_ok() => {
                            let groups = ProcessGroups::guarded();
                            for (i, (c, _)) in commands.iter().enumerate() {
                                if run.cancelled() {
                                    checks.insert(c.command.clone(), CheckOutcome::Infra);
                                    continue;
                                }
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
                        _ => all_infra(&mut checks),
                    }
                    // The run's last reap, then its cgroup (and any a command made below
                    // it) goes; one that cannot is a cleanup error.
                    let (m, held) = (run.mark.clone(), mark.clone());
                    let reaped = tokio::task::spawn_blocking(move || {
                        (kill_marked(&m, &[&held]), held.remove_cgroup())
                    })
                    .await;
                    match reaped {
                        Ok((kills, removed)) => {
                            leftovers = kills.killed;
                            unreaped.failed = kills.failed;
                            unreaped.unreadable = kills.unreadable;
                            cleanup_errors.extend(removed.err());
                        }
                        Err(_) => all_infra(&mut checks),
                    }
                    drop(mark);
                    if matches!(checked_out, Ok(Ok(_))) {
                        let (h, pin) = (h.clone(), run.pin.clone());
                        let pin2 = pin.clone();
                        match tokio::task::spawn_blocking(move || h.unpin_checkout(&pin2)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => cleanup_errors.push(format!("unpin {pin}: {e}")),
                            Err(e) => cleanup_errors.push(format!("unpin {pin}: {e}")),
                        }
                    }
                }
            }
            let (root, dir, staging) = (run.root.clone(), run.run_dir.clone(), run.staging_dir());
            if let Some(CleanupHook(hook)) = &run.cleanup_hook {
                hook(&staging);
            }
            let removed = tokio::task::spawn_blocking(move || {
                [dir, staging]
                    .into_iter()
                    .filter_map(|d| {
                        task_fs::remove_tree_at(&root, &d)
                            .err()
                            .map(|e| format!("remove {}: {e}", d.display()))
                    })
                    .collect::<Vec<_>>()
            })
            .await;
            match removed {
                Ok(errors) => cleanup_errors.extend(errors),
                Err(e) => cleanup_errors.push(format!("remove the run directories: {e}")),
            }
        }
    }
    let (flags, verdict) = judge(&commands, run.mode, baseline, &mut checks);
    GateReport {
        checks,
        logs,
        leftovers,
        unreaped,
        cleanup_errors,
        flags,
        verdict,
    }
}

/// Runs `f` on a blocking thread; a panic there is an error.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(io::Error::other(format!("blocking step failed: {e}"))))
}

/// Makes the run directory and the staging directory, `.gates/` and `.gates/logs/` above them
/// if missing, and the run directory's `tmp/` and `cache/`. Fails if the run or staging
/// directory exists in any form, or if any directory above it is a link. A failure removes
/// only what this call made.
fn make_dirs(run: &GateRun) -> io::Result<()> {
    let gates = run
        .run_dir
        .parent()
        .ok_or_else(|| io::Error::other("the run directory has no parent"))?;
    let name = file_name(&run.run_dir)?;
    if let (Some(session), Ok(g)) = (gates.parent(), file_name(gates)) {
        create_if_missing(&run.root, session, g)?;
    }
    create_if_missing(&run.root, gates, "logs")?;
    // The staging directory first: if it is planted, the run directory is never made, so
    // nothing of this run exists to clean up but nothing planted is removed either.
    task_fs::create_private_dir(&run.root, &gates.join("logs"), &run.n.to_string())?;
    if let Err(e) = task_fs::create_private_dir(&run.root, gates, name) {
        let _ = task_fs::remove_tree_at(&run.root, &run.staging_dir());
        return Err(e);
    }
    let subs = ["tmp", "cache"]
        .into_iter()
        .try_for_each(|sub| task_fs::create_private_dir(&run.root, &run.run_dir, sub).map(drop));
    if let Err(e) = subs {
        let _ = task_fs::remove_tree_at(&run.root, &run.run_dir);
        let _ = task_fs::remove_tree_at(&run.root, &run.staging_dir());
        return Err(e);
    }
    Ok(())
}

fn create_if_missing(root: &TasksRoot, parent: &Path, name: &str) -> io::Result<()> {
    match task_fs::create_private_dir(root, parent, name) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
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
    if first != CheckOutcome::Fail || run.cancelled() {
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
    let staged = run.staging_dir().join(format!("{i}-{try_no}.log"));
    let spec = ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), c.command.clone()],
        cwd: work.to_path_buf(),
        env: sidekick_env(&run.parent_env, &run.run_dir, &run.mark, run.keep_remote),
        timeout: Duration::from_secs(u64::from(c.timeout_s)),
        stdout: staged.clone(),
        stderr: staged,
        mark: Some(mark.clone()),
        log_cap: Some(run.log_bytes),
        // Redacted before the first byte reaches the staged log (Ruling S10).
        scanner: Some(run.scanner.clone()),
    };
    // Nothing is started once the run is cancelled.
    if run.cancelled() {
        return CheckOutcome::Infra;
    }
    let fut = exec.run(spec, groups);
    tokio::pin!(fut);
    let ended = tokio::select! {
        o = &mut fut => o,
        _ = run.on_cancel() => {
            // Kill the command by the run's mark, and again on every tick until it ends: it
            // may still be starting when the cancel fires, and a kill then finds nothing
            // (review N1).
            loop {
                let (m, held) = (run.mark.clone(), mark.clone());
                let _ = tokio::task::spawn_blocking(move || kill_marked(&m, &[&held])).await;
                tokio::select! {
                    o = &mut fut => break o,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    };
    let outcome = match ended {
        ExecOutcome::Exited(0) => CheckOutcome::Pass,
        ExecOutcome::Exited(_) => CheckOutcome::Fail,
        ExecOutcome::TimedOut => CheckOutcome::Timeout,
        ExecOutcome::Signalled(_) | ExecOutcome::SpawnFailed(_) | ExecOutcome::LogFailed(_) => {
            CheckOutcome::Infra
        }
    };
    let r = run.clone();
    let copied = blocking(move || copy_log(&r, i, try_no)).await;
    match copied {
        Ok((at, truncated)) => {
            logs.push(GateLog {
                command: c.command.clone(),
                try_no,
                at,
                truncated,
            });
            outcome
        }
        Err(_) => CheckOutcome::Infra,
    }
}

/// Copies one staged log (opened without following a link) to the run's sink, redacted with
/// the run's scanner (Ruling S10) and cut at `log_bytes` as [`GateLog::truncated`] says.
/// Returns where it went and, when cut, the cap.
///
/// `LocalExec` already cut and redacted the staged log (Rulings S10 and S30): it is at most
/// `log_bytes` bytes, or exactly the first `log_bytes` bytes and the cut note, so the copy is
/// that log whole. A staged log over `log_bytes`, or holding a secret, by any other route
/// (an `Exec` that does not redact) is redacted and cut the same way here, without leaving
/// any part of a value the cut falls inside (see [`copy_head`]).
fn copy_log(run: &GateRun, i: usize, try_no: u8) -> io::Result<(LogAt, Option<u64>)> {
    let staged = format!("{i}-{try_no}.log");
    let mut src = task_fs::open_read(&run.root, &run.staging_dir(), Path::new(&staged))?;
    match &run.logs {
        LogSink::TaskNotes(notes) => {
            let name = format!("gate-{}-{i}-{try_no}.log", run.n);
            let mut out = task_fs::create_new(&run.root, notes, Path::new(&name))?;
            let cut = copy_head(&mut src, run.log_bytes, &run.scanner, &mut out)?;
            Ok((LogAt::File(notes.join(name)), cut.then_some(run.log_bytes)))
        }
        LogSink::LeadBlobs(blobs) => {
            let mut bytes = Vec::new();
            let cut = copy_head(&mut src, run.log_bytes, &run.scanner, &mut bytes)?;
            let at = LogAt::Blob(blobs.store(&bytes, "gate_log")?);
            Ok((at, cut.then_some(run.log_bytes)))
        }
    }
}

/// Copies `src` to `out` through `scanner`'s redactor, keeping the first `cap` redacted
/// bytes and then, if there were more, the cut note; returns whether it cut. It reads no
/// further than it needs, so at most the cap and a chunk past it.
///
/// A source that was already cut (over `cap` and ending with the cut note) is the start of
/// output whose rest is gone: its end is a cut, not the end of the output, so the
/// redactor's undecidable tail (from where a value could begin and run past the cut) is
/// withheld, not emitted, and the copy is marked cut. Where this copy itself cuts, past the
/// cap, the redactor's held bytes are dropped, as `LocalExec` does. Either way no first part
/// of a value the cut falls inside reaches the copy.
fn copy_head(src: &mut File, cap: u64, scanner: &Scanner, out: &mut dyn Write) -> io::Result<bool> {
    let note = fusor_tools::log_cut_note(cap);
    let len = src.metadata()?.len();
    let staged_cut = len > cap && len >= note.len() as u64 && {
        let mut end = vec![0u8; note.len()];
        src.seek(io::SeekFrom::Start(len - note.len() as u64))?;
        src.read_exact(&mut end)?;
        src.seek(io::SeekFrom::Start(0))?;
        end == note.as_bytes()
    };
    let body = if staged_cut {
        len - note.len() as u64
    } else {
        len
    };
    let mut redactor = scanner.stream_without_hits();
    let mut kept = 0u64;
    // Writes `chunk` up to the cap; returns whether it passed the cap, having written the note.
    let mut keep = |chunk: &[u8], out: &mut dyn Write| -> io::Result<bool> {
        let room = usize::try_from(cap - kept).map_or(chunk.len(), |r| r.min(chunk.len()));
        out.write_all(&chunk[..room])?;
        kept += room as u64;
        if room < chunk.len() {
            out.write_all(note.as_bytes())?;
            return Ok(true);
        }
        Ok(false)
    };
    let mut body_src = Read::by_ref(src).take(body);
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = match body_src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if keep(&redactor.push(&buf[..n]), out)? {
            return Ok(true);
        }
    }
    if staged_cut {
        if !keep(&redactor.finish_cut(), out)? {
            out.write_all(note.as_bytes())?;
        }
        return Ok(true);
    }
    keep(&redactor.finish().0, out)
}

/// The flags and verdict of a run's `checks`, filling `baseline` in a baseline run. In a
/// compare run, an acceptance command with no baseline outcome is `Infra`.
fn judge(
    commands: &[(&AcceptanceCommand, bool)],
    mode: GateMode,
    baseline: &mut Baseline,
    checks: &mut BTreeMap<String, CheckOutcome>,
) -> (Vec<Flag>, GateVerdict) {
    if mode == GateMode::Baseline {
        let infra = checks.values().any(|o| *o == CheckOutcome::Infra);
        if !infra {
            baseline
                .outcomes
                .extend(checks.iter().map(|(k, v)| (k.clone(), *v)));
        }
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
    for (c, acceptance) in commands {
        // Whether it passed at the baseline cannot be told: the baseline runs (again) first.
        if *acceptance && !baseline.outcomes.contains_key(&c.command) {
            checks.insert(c.command.clone(), CheckOutcome::Infra);
        }
        let outcome = checks
            .get(&c.command)
            .copied()
            .unwrap_or(CheckOutcome::Infra);
        let base = baseline.outcomes.get(&c.command).copied();
        if *acceptance {
            if matches!(base, Some(CheckOutcome::Pass | CheckOutcome::Flaky)) {
                flags.push(Flag::AcceptancePassesOnBase {
                    command: c.command.clone(),
                });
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
