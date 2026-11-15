//! The process groups a session's commands run in, so every one can be stopped.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpid, kill_process_group, test_kill_process_group};
use tokio::process::{Child, Command};

use crate::lock;
use crate::reap::TaskMark;

/// How long a process group has to exit after SIGTERM before it gets SIGKILL.
pub(crate) const GRACE: Duration = Duration::from_secs(2);
/// How often a group is checked while it is given time to exit.
pub(crate) const POLL: Duration = Duration::from_millis(20);

/// Every process group the session has started and not yet seen end.
///
/// A command's group is registered from its spawn until the group is gone, so `kill_all`
/// reaches everything still running. Cancel and signal handling call `kill_all`, which leaves
/// the set open; session end calls [`ProcessGroups::close`], after which a group registered by
/// a command still being spawned is killed at once and refused (Ruling S32). Dropping the last
/// reference signals the groups too, without blocking, but only as a best-effort fallback.
///
/// Only the group is signalled. A process that leaves it with `setsid` or `setpgid` is not
/// reached; the task's mark ([`crate::reap::kill_marked`]) and the OS sandbox are what reach
/// such a process.
///
/// A set built with [`ProcessGroups::guarded`] also starts a guard for each group, which kills
/// the group if Fusor dies (Ruling 39). Sidekick and gate groups are guarded; the lead's stay
/// unguarded, as in M0.
#[derive(Debug, Default)]
pub struct ProcessGroups {
    groups: Mutex<Registered>,
    guarded: bool,
    /// The guard of each registered group, when guarded.
    guards: Mutex<HashMap<Pid, Pid>>,
    /// Runs before each guard starts (tests).
    before_guard: Option<Hook>,
}

/// The registered groups, and whether the set has been closed: one lock, so a group cannot be
/// registered after [`ProcessGroups::close`] has taken the list.
#[derive(Debug, Default)]
struct Registered {
    set: HashSet<Pid>,
    closed: bool,
}

/// A hook run while a group is registered.
#[derive(Clone)]
struct Hook(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hook")
    }
}

impl ProcessGroups {
    /// A set whose groups have no guard: the lead's.
    pub fn new() -> Self {
        Self::default()
    }

    /// A set that starts a guard for every group it registers: a sidekick's or the gates'.
    pub fn guarded() -> Self {
        Self {
            groups: Mutex::default(),
            guarded: true,
            guards: Mutex::default(),
            before_guard: None,
        }
    }

    /// Runs `hook` before each guard starts, standing in for a slow guard (tests).
    #[doc(hidden)]
    pub fn before_guard(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.before_guard = Some(Hook(hook));
        self
    }

    /// Tracks group `pgid` and, in a guarded set, starts its guard. If the guard cannot be
    /// started the group is killed and not tracked, so no guarded group runs unguarded.
    ///
    /// On a closed set the group is sent SIGKILL at once and not tracked, and the error's kind
    /// is [`io::ErrorKind::Interrupted`]: the command was cancelled by the session's end.
    pub fn register(&self, pgid: Pid) -> io::Result<()> {
        if lock(&self.groups).closed {
            return Err(refuse(pgid));
        }
        if self.guarded {
            if let Some(Hook(hook)) = &self.before_guard {
                hook();
            }
            match crate::guard::spawn_guard(getpid(), pgid) {
                Ok(guard) => {
                    lock(&self.guards).insert(pgid, guard);
                }
                Err(e) => {
                    let _ = kill_process_group(pgid, Signal::KILL);
                    return Err(e);
                }
            }
        }
        {
            let mut registered = lock(&self.groups);
            if !registered.closed {
                registered.set.insert(pgid);
                return Ok(());
            }
        }
        // Closed while the guard started. The guard exits by itself once the group is empty.
        lock(&self.guards).remove(&pgid);
        Err(refuse(pgid))
    }

    /// Stops tracking `pgid`. Its guard, if any, exits by itself once the group is empty.
    pub fn unregister(&self, pgid: Pid) {
        lock(&self.groups).set.remove(&pgid);
        lock(&self.guards).remove(&pgid);
    }

    /// The groups registered now.
    pub fn registered(&self) -> Vec<Pid> {
        lock(&self.groups).set.iter().copied().collect()
    }

    /// The guards of the groups registered now.
    pub fn guards(&self) -> Vec<Pid> {
        lock(&self.guards).values().copied().collect()
    }

    /// How many groups are registered.
    pub fn len(&self) -> usize {
        lock(&self.groups).set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Stops every registered group: SIGTERM, up to 2 seconds for the groups to exit, then
    /// SIGKILL to any left. Blocks until done. The set stays open, so a mid-session cancel or
    /// signal can go on using it; a group registered after the list is taken is not reached.
    pub fn kill_all(&self) {
        self.stop(false);
    }

    /// Closes the set and stops every registered group as [`ProcessGroups::kill_all`] does.
    /// Every later [`ProcessGroups::register`] kills its group at once and is refused, so a
    /// command still being spawned cannot outlive the close. Session end must call this;
    /// dropping the set is only a fallback.
    pub fn close(&self) {
        self.stop(true);
    }

    /// Takes the list and sends it SIGTERM under the list's lock, closing the set first when
    /// `close`, then waits out the grace period and sends SIGKILL to the groups left.
    fn stop(&self, close: bool) {
        let groups: Vec<Pid> = {
            let mut registered = lock(&self.groups);
            if close {
                registered.closed = true;
            }
            let groups: Vec<Pid> = registered.set.drain().collect();
            terminate(&groups);
            groups
        };
        lock(&self.guards).clear();
        if groups.is_empty() {
            return;
        }
        wait_then_kill(groups);
    }
}

/// SIGKILL to `pgid`, refused by a closed set, and the error [`ProcessGroups::register`]
/// returns for it.
fn refuse(pgid: Pid) -> io::Error {
    let _ = kill_process_group(pgid, Signal::KILL);
    io::Error::new(
        io::ErrorKind::Interrupted,
        "the session has ended; the command's processes were killed",
    )
}

impl Drop for ProcessGroups {
    /// A fallback for when [`ProcessGroups::kill_all`] was not called. It sends SIGTERM now
    /// and leaves the wait and the SIGKILL to a detached thread, so dropping never blocks an
    /// async worker. The SIGKILL is best-effort: the thread dies with the process if the
    /// process exits within the grace period, so a group that ignores SIGTERM survives.
    fn drop(&mut self) {
        let groups: Vec<Pid> = {
            let mut registered = lock(&self.groups);
            registered.closed = true;
            registered.set.drain().collect()
        };
        lock(&self.guards).clear();
        if groups.is_empty() {
            return;
        }
        terminate(&groups);
        std::thread::spawn(move || wait_then_kill(groups));
    }
}

/// Waits up to [`GRACE`] for `groups` to exit, checking every [`POLL`], then sends SIGKILL to
/// those left. Checking often keeps short the window in which an emptied group's id could be
/// reused by an unrelated group and then signalled.
pub(crate) fn wait_then_kill(mut groups: Vec<Pid>) {
    let end = Instant::now() + GRACE;
    loop {
        groups.retain(|&g| alive(g));
        if groups.is_empty() || Instant::now() >= end {
            break;
        }
        std::thread::sleep(POLL);
    }
    for g in groups {
        let _ = kill_process_group(g, Signal::KILL);
    }
}

/// SIGTERM to each group, then SIGCONT, so a stopped process receives the SIGTERM now rather
/// than only the SIGKILL after the grace period.
pub(crate) fn terminate(groups: &[Pid]) {
    for &g in groups {
        let _ = kill_process_group(g, Signal::TERM);
        let _ = kill_process_group(g, Signal::CONT);
    }
}

/// Whether any process is still in group `pgid`. A group whose leader is an unreaped zombie
/// counts as alive.
pub(crate) fn alive(pgid: Pid) -> bool {
    !matches!(test_kill_process_group(pgid), Err(Errno::SRCH))
}

/// A command's process group, registered while it may be running. If dropped before
/// [`Running::done`], the group is killed at once.
pub(crate) struct Running<'a> {
    groups: &'a ProcessGroups,
    pgid: Pid,
    armed: bool,
}

impl<'a> Running<'a> {
    /// Registers `pgid` with `groups` (starting its guard in a guarded set). On a closed set
    /// the group has been killed and the error's kind is [`io::ErrorKind::Interrupted`].
    pub(crate) fn new(groups: &'a ProcessGroups, pgid: Pid) -> io::Result<Self> {
        groups.register(pgid)?;
        Ok(Self {
            groups,
            pgid,
            armed: true,
        })
    }

    /// SIGTERM and SIGCONT, up to [`GRACE`] for the group to exit while reaping `child`, then
    /// SIGKILL.
    pub(crate) async fn kill(&self, child: &mut Child) {
        terminate(&[self.pgid]);
        let end = Instant::now() + GRACE;
        while Instant::now() < end {
            // An exited leader stays a zombie, and keeps the group alive, until reaped.
            let _ = child.try_wait();
            if !alive(self.pgid) {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
        let _ = kill_process_group(self.pgid, Signal::KILL);
        let _ = child.wait().await;
    }

    /// The command has ended and its group has been stopped.
    pub(crate) fn done(mut self) {
        self.armed = false;
        self.groups.unregister(self.pgid);
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = kill_process_group(self.pgid, Signal::KILL);
            self.groups.unregister(self.pgid);
        }
    }
}

/// One command for [`Exec::run`]: gates use it, and plan 2 wraps it with the sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecSpec {
    /// The program and its arguments; the program is looked up on the `PATH` in `env`.
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// The whole environment: nothing else is inherited.
    pub env: BTreeMap<String, String>,
    /// How long before the command's group is killed.
    pub timeout: Duration,
    /// Where stdout goes: a new file, created with `O_EXCL | O_NOFOLLOW` and mode 0600. The
    /// create refuses only a link or an existing file at the last component; it does not walk
    /// from the tasks root. So never point it into a task directory or anywhere else a
    /// sidekick can write: write there afterwards through `task_fs::write_new` (Ruling 71).
    pub stdout: PathBuf,
    /// Where stderr goes, created the same way; the same path as `stdout` shares the file.
    pub stderr: PathBuf,
    /// The run's marker, installed on [`crate::reap::MARK_FD`] in the command (Ruling 73).
    pub mark: Option<Arc<TaskMark>>,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecOutcome {
    Exited(i32),
    /// The timeout passed, and the command's group was killed.
    TimedOut,
    /// The command was killed by this signal.
    Signalled(i32),
    /// The command never ran: an empty `argv`, a log that could not be created, a program
    /// that could not be started, or a guard that could not be started.
    SpawnFailed(String),
}

/// Runs one command as the leader of a new process group registered in `groups`.
#[async_trait]
pub trait Exec: Send + Sync {
    async fn run(&self, spec: ExecSpec, groups: &ProcessGroups) -> ExecOutcome;
}

/// [`Exec`] on this machine, with no sandbox. The command runs in a new session, so its group
/// id is its pid. Whatever it leaves running in its group when it exits is killed with it.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalExec;

/// A new log file at `p`, never through a link and never over an existing file.
fn create_log(p: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
}

#[async_trait]
impl Exec for LocalExec {
    async fn run(&self, spec: ExecSpec, groups: &ProcessGroups) -> ExecOutcome {
        let Some((program, args)) = spec.argv.split_first() else {
            return ExecOutcome::SpawnFailed("no program given".into());
        };
        let logs = create_log(&spec.stdout).and_then(|out| {
            let err = if spec.stderr == spec.stdout {
                out.try_clone()?
            } else {
                create_log(&spec.stderr)?
            };
            Ok((out, err))
        });
        let (out, err) = match logs {
            Ok(l) => l,
            Err(e) => return ExecOutcome::SpawnFailed(format!("log: {e}")),
        };
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .kill_on_drop(true);
        // A new session: its process group id is the command's pid. The run's marker goes on
        // its fixed descriptor.
        let mark_fd = spec.mark.as_ref().map(|m| m.raw_fd());
        // SAFETY: setsid, dup2 and fcntl are async-signal-safe and touch no memory of the
        // parent.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(fd) = mark_fd {
                    crate::reap::install_mark(fd)?;
                }
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return ExecOutcome::SpawnFailed(format!("{program}: {e}")),
        };
        drop(cmd);
        let Some(pgid) = child.id().and_then(|id| Pid::from_raw(id as i32)) else {
            return ExecOutcome::SpawnFailed("the command has no process id".into());
        };
        let running = match Running::new(groups, pgid) {
            Ok(r) => r,
            Err(e) => {
                let _ = child.wait().await;
                return ExecOutcome::SpawnFailed(format!("guard: {e}"));
            }
        };
        let outcome = match tokio::time::timeout(spec.timeout, child.wait()).await {
            Err(_) => {
                running.kill(&mut child).await;
                ExecOutcome::TimedOut
            }
            Ok(waited) => {
                if alive(pgid) {
                    running.kill(&mut child).await;
                }
                match waited {
                    Ok(s) => match (s.code(), s.signal()) {
                        (Some(code), _) => ExecOutcome::Exited(code),
                        (None, Some(sig)) => ExecOutcome::Signalled(sig),
                        (None, None) => ExecOutcome::SpawnFailed(format!("odd status {s}")),
                    },
                    Err(e) => ExecOutcome::SpawnFailed(format!("wait: {e}")),
                }
            }
        };
        running.done();
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    /// A group whose only member is an orphaned `sleep`, so init reaps it once it dies.
    fn orphan_group() -> Pid {
        orphan_running("sleep 100 >/dev/null 2>&1 & echo $!")
    }

    /// An orphan group like [`orphan_group`] whose `sleep` ignores SIGTERM, so only a SIGKILL
    /// ends it.
    fn stubborn_orphan_group() -> Pid {
        orphan_running("trap '' TERM; sleep 100 >/dev/null 2>&1 & echo $!")
    }

    /// The group of the process whose pid `script` prints, started in a new group.
    fn orphan_running(script: &str) -> Pid {
        let sh = Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .output()
            .unwrap();
        let sleeper: i32 = String::from_utf8_lossy(&sh.stdout).trim().parse().unwrap();
        rustix::process::getpgid(Some(Pid::from_raw(sleeper).unwrap())).unwrap()
    }

    /// Whether group `g` is gone within [`GRACE`].
    fn gone_within_grace(g: Pid) -> bool {
        let end = Instant::now() + GRACE;
        while alive(g) && Instant::now() < end {
            std::thread::sleep(POLL);
        }
        !alive(g)
    }

    #[test]
    fn grace_period_ends_as_soon_as_the_groups_exit() {
        let g = orphan_group();
        terminate(&[g]);
        let start = Instant::now();
        wait_then_kill(vec![g]);
        // The group exits on SIGTERM, so the wait ends long before the grace period.
        assert!(start.elapsed() < GRACE / 2, "{:?}", start.elapsed());
        assert!(!alive(g));
    }

    #[test]
    fn register_on_a_closed_set_kills_the_group_and_refuses() {
        let groups = ProcessGroups::new();
        // It ignores SIGTERM, so only the refusal's SIGKILL ends it within the bound.
        let g = stubborn_orphan_group();
        groups.close();
        let err = groups.register(g).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(groups.is_empty());
        // The orphan's SIGKILL lands at once; init reaps it soon after.
        assert!(
            gone_within_grace(g),
            "group {g:?} survived the refused register"
        );
    }

    /// A guarded set closed while a group's guard is starting, between `register`'s two
    /// checks, still refuses the group: the insert-time check kills it and drops its guard.
    #[test]
    fn close_while_the_guard_starts_kills_the_group_and_refuses() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let release_rx = Mutex::new(release_rx);
        let groups = Arc::new(ProcessGroups::guarded().before_guard(Arc::new(move || {
            let _ = lock(&entered_tx).send(());
            let _ = lock(&release_rx).recv();
        })));
        let g = stubborn_orphan_group();
        let registering = {
            let groups = groups.clone();
            std::thread::spawn(move || groups.register(g))
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("register never reached the guard");
        groups.close();
        release_tx.send(()).unwrap();
        let err = registering.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(groups.is_empty());
        assert!(groups.guards().is_empty());
        assert!(
            gone_within_grace(g),
            "group {g:?} survived the refused register"
        );
    }
}
