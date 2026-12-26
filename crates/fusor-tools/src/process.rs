//! The process groups a session's commands run in, so every one can be stopped.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpid, kill_process_group, test_kill_process_group};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

use crate::lock;
use crate::reap::TaskMark;

/// Wait for input without consuming it. A closed terminal can be reported as
/// both readable and hung up, in which case a read would keep returning EOF.
pub fn poll_input(fd: &impl AsFd, timeout: Duration) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: fd.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: p is a single valid pollfd and fd stays borrowed across poll.
    if unsafe { libc::poll(&mut p, 1, ms) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(err);
    }
    if p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(p.revents & libc::POLLIN != 0)
}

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
    /// Groups off the list that a thread is still killing.
    killing: Arc<Mutex<HashSet<Pid>>>,
    /// Runs before each guard starts (tests).
    before_guard: Option<Hook>,
    /// Makes every kill thread fail to start (tests).
    #[cfg(test)]
    no_kill_thread: bool,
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
            killing: Arc::default(),
            before_guard: None,
            #[cfg(test)]
            no_kill_thread: false,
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
            return Err(self.refuse(pgid));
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
                    self.kill_now(pgid, None);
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
        Err(self.refuse(pgid))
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
    /// SIGKILL to any left. Waits for the group of a command dropped before it ended too. Blocks
    /// until done. The set stays open, so a mid-session cancel or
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
        // One deadline for every SIGKILL, so the phases do not add up.
        let end = if groups.is_empty() {
            Instant::now() + GRACE
        } else {
            wait_then_kill(groups)
        };
        while !lock(&self.killing).is_empty() && Instant::now() < end {
            std::thread::sleep(POLL);
        }
    }

    /// Takes `pgid` off the list and sends it SIGKILL now, and again on a thread until the group is gone, so the caller
    /// never blocks. [`ProcessGroups::kill_all`] and [`ProcessGroups::close`] wait for it.
    ///
    /// The thread also reaps `child`, the group's leader. Tokio reaps a dropped child only
    /// when its driver next turns, which on Linux may be long after the child has died, and
    /// an unreaped leader keeps its group alive.
    ///
    /// If no thread can be started, the group goes back on the list for `kill_all` or
    /// `close`; a set already closed has sent its one SIGKILL.
    fn kill_now(&self, pgid: Pid, child: Option<Child>) {
        // On one list before it leaves the other, so a `kill_all` meanwhile misses neither.
        lock(&self.killing).insert(pgid);
        self.unregister(pgid);
        if kill_process_group(pgid, Signal::KILL) == Err(Errno::SRCH) {
            lock(&self.killing).remove(&pgid);
            return;
        }
        let killing = self.killing.clone();
        let started = self.kill_thread(move || {
            kill_until_gone(vec![pgid], child, Instant::now() + GRACE);
            lock(&killing).remove(&pgid);
        });
        if started.is_err() {
            let mut registered = lock(&self.groups);
            if !registered.closed {
                registered.set.insert(pgid);
            }
            drop(registered);
            lock(&self.killing).remove(&pgid);
        }
    }

    fn kill_thread(&self, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
        #[cfg(test)]
        if self.no_kill_thread {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        std::thread::Builder::new()
            .name("fusor-kill".into())
            .spawn(run)
            .map(drop)
    }

    /// Kills `pgid`, refused by a closed set, and returns the error
    /// [`ProcessGroups::register`] gives for it.
    fn refuse(&self, pgid: Pid) -> io::Error {
        self.kill_now(pgid, None);
        io::Error::new(
            io::ErrorKind::Interrupted,
            "the session has ended; the command's processes were killed",
        )
    }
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
        std::thread::spawn(move || {
            wait_then_kill(groups);
        });
    }
}

/// Waits up to [`GRACE`] for `groups` to exit, checking every [`POLL`], then sends SIGKILL to
/// those left until they are gone, for up to [`GRACE`] more. Checking often keeps short the
/// window in which an emptied group's id could be reused by an unrelated group and then
/// signalled. Returns when the SIGKILLs end at the latest.
pub(crate) fn wait_then_kill(mut groups: Vec<Pid>) -> Instant {
    let end = Instant::now() + GRACE;
    loop {
        groups.retain(|&g| alive(g));
        if groups.is_empty() || Instant::now() >= end {
            break;
        }
        std::thread::sleep(POLL);
    }
    let end = Instant::now() + GRACE;
    kill_until_gone(groups, None, end);
    end
}

/// SIGKILL to `groups`, sent again every [`POLL`] until each is gone, but never past `end`,
/// reaping `child` meanwhile. Once is not enough: on macOS a process that is being forked as
/// its group is signalled misses the signal and runs on. It is in the group before its parent
/// can die, so a group that is gone has left none behind.
///
/// `end` is checked after each sleep: if this process was stopped meanwhile, the group may be
/// long gone and its id another's.
fn kill_until_gone(mut groups: Vec<Pid>, mut child: Option<Child>, end: Instant) {
    loop {
        groups.retain(|&g| kill_process_group(g, Signal::KILL) != Err(Errno::SRCH));
        if let Some(child) = &mut child {
            let _ = child.try_wait();
        }
        if groups.is_empty() {
            break;
        }
        std::thread::sleep(POLL);
        if Instant::now() >= end {
            break;
        }
    }
}

/// Kills process group `pgid` with SIGKILL, sent again until no process is left in it, for up
/// to 2 seconds. It blocks. The caller reaps the group's leader first, if it is its child.
pub fn kill_group(pgid: Pid) {
    kill_until_gone(vec![pgid], None, Instant::now() + GRACE);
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

/// A command and its process group, registered while it may be running. If dropped before
/// [`Running::done`], the group is killed at once, and its leader reaped.
pub(crate) struct Running<'a> {
    groups: &'a ProcessGroups,
    pgid: Pid,
    /// The command: the group's leader. `None` once done.
    child: Option<Child>,
}

impl<'a> Running<'a> {
    /// Registers `child`, which leads group `pgid`, with `groups` (starting its guard in a
    /// guarded set). On an error the group has been killed and the command reaped; on a closed
    /// set the error's kind is [`io::ErrorKind::Interrupted`].
    pub(crate) async fn new(
        groups: &'a ProcessGroups,
        pgid: Pid,
        child: Child,
    ) -> io::Result<Self> {
        let registered = groups.register(pgid);
        let mut running = Self {
            groups,
            pgid,
            child: Some(child),
        };
        if let Err(e) = registered {
            let _ = running.child().wait().await;
            running.done();
            return Err(e);
        }
        Ok(running)
    }

    /// The command.
    pub(crate) fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("only `done` takes the child")
    }

    /// SIGTERM and SIGCONT, up to [`GRACE`] for the group to exit while reaping the command,
    /// then SIGKILL until it is gone, as [`kill_until_gone`] does.
    pub(crate) async fn kill(&mut self) {
        terminate(&[self.pgid]);
        let end = Instant::now() + GRACE;
        while Instant::now() < end {
            // An exited leader stays a zombie, and keeps the group alive, until reaped.
            let _ = self.child().try_wait();
            if !alive(self.pgid) {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
        let _ = kill_process_group(self.pgid, Signal::KILL);
        let end = Instant::now() + GRACE;
        let _ = self.child().wait().await;
        while Instant::now() < end {
            if kill_process_group(self.pgid, Signal::KILL) == Err(Errno::SRCH) {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// The command has ended and its group has been stopped.
    pub(crate) fn done(mut self) {
        self.child = None;
        self.groups.unregister(self.pgid);
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            self.groups.kill_now(self.pgid, Some(child));
        }
    }
}

/// One command for [`Exec::run`]: gates use it, and plan 2 wraps it with the sandbox.
#[derive(Debug, Clone)]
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
    /// The most bytes of output each log file keeps (Ruling S30). With a cap, the command
    /// writes to a pipe (one for both streams when they share a file) that is copied into
    /// the log up to the cap and then read and dropped, so the command neither blocks nor
    /// fills the disk; a cut log ends with [`log_cut_note`]. `None` gives the command the
    /// files themselves.
    pub log_cap: Option<u64>,
    /// Redacts the command's output before its first write to a log (Ruling S10). With it,
    /// the output always goes through a pipe, capped or not, and through a
    /// [`fusor_secrets::StreamRedactor`] before the cap is counted, so no log ever holds a
    /// secret it knows, not even for a moment.
    pub scanner: Option<Arc<fusor_secrets::Scanner>>,
}

/// What a log capped at `cap` bytes ends with once output past the cap was dropped.
pub fn log_cut_note(cap: u64) -> String {
    format!("\n[log cut at {cap} bytes]\n")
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
    /// The command ran, but its capped log could not be written whole (Ruling S30): the log
    /// on disk is short and says nothing of it, so the run counts for nothing. It replaces
    /// how the command ended.
    LogFailed(String),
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
        let (out, err, pumps) = match open_logs(&spec) {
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
        // its fixed descriptor, and the command joins the run's cgroup where it has one
        // (Ruling S26): a command that cannot join does not run.
        let mark_fd = spec.mark.as_ref().map(|m| m.raw_fd());
        let cgroup_fd = spec.mark.as_ref().and_then(|m| m.cgroup_fd());
        // SAFETY: setsid, write, dup2 and fcntl are async-signal-safe and touch no memory of
        // the parent.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(fd) = cgroup_fd {
                    crate::cgroup::join(fd)?;
                }
                if let Some(fd) = mark_fd {
                    crate::reap::install_mark(fd)?;
                }
                Ok(())
            });
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return ExecOutcome::SpawnFailed(format!("{program}: {e}")),
        };
        drop(cmd);
        let Some(pgid) = child.id().and_then(|id| Pid::from_raw(id as i32)) else {
            return ExecOutcome::SpawnFailed("the command has no process id".into());
        };
        let mut running = match Running::new(groups, pgid, child).await {
            Ok(r) => r,
            Err(e) => return ExecOutcome::SpawnFailed(format!("guard: {e}")),
        };
        let outcome = match tokio::time::timeout(spec.timeout, running.child().wait()).await {
            Err(_) => {
                running.kill().await;
                ExecOutcome::TimedOut
            }
            Ok(waited) => {
                if alive(pgid) {
                    running.kill().await;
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
        match pumps.finish().await {
            Ok(()) => outcome,
            Err(e) => ExecOutcome::LogFailed(format!("log: {e}")),
        }
    }
}

/// The command's stdout and stderr, and the copies that fill capped logs from their pipes.
fn open_logs(spec: &ExecSpec) -> io::Result<(Stdio, Stdio, Pumps)> {
    let shared = spec.stderr == spec.stdout;
    let out = create_log(&spec.stdout)?;
    let err = if shared {
        None
    } else {
        Some(create_log(&spec.stderr)?)
    };
    // A scanner needs the output to pass through Fusor before it reaches the file, so it
    // gets a pipe even without a cap.
    let scanner = spec.scanner.as_deref();
    let cap = match (spec.log_cap, scanner) {
        (Some(cap), _) => cap,
        (None, Some(_)) => u64::MAX,
        (None, None) => {
            let err = match err {
                Some(e) => e,
                None => out.try_clone()?,
            };
            return Ok((out.into(), err.into(), Pumps::default()));
        }
    };
    let mut pumps = Pumps::default();
    let out_w = pumps.pipe(out, cap, scanner)?;
    let err_w = match err {
        Some(e) => pumps.pipe(e, cap, scanner)?,
        None => out_w.try_clone()?,
    };
    Ok((out_w.into(), err_w.into(), pumps))
}

/// The copies from a command's pipes into its capped logs. Dropping it stops them.
#[derive(Default)]
struct Pumps(Vec<Pump>);

/// One pipe's copy: a task that reads the pipe to its end, and a thread that writes the log.
struct Pump {
    reader: tokio::task::JoinHandle<()>,
    written: tokio::sync::oneshot::Receiver<io::Result<()>>,
}

/// How long a run waits, once its pipes are done, for their logs' pending writes to finish.
const LOG_WRITE_WAIT: Duration = Duration::from_secs(30);

impl Pumps {
    /// A new pipe whose read end is copied into `log` up to `cap` bytes, redacted by
    /// `scanner` if given; returns its write end, for the command. The pipe is read on the
    /// runtime, and the log is written on a thread of its own, so a slow disk holds no async
    /// worker.
    fn pipe<W: Write + Send + 'static>(
        &mut self,
        log: W,
        cap: u64,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> io::Result<io::PipeWriter> {
        let (r, w) = io::pipe()?;
        let r = tokio::net::unix::pipe::Receiver::from_owned_fd(OwnedFd::from(r))?;
        let (chunks_tx, chunks_rx) = std::sync::mpsc::channel();
        let (written_tx, written) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("fusor-log".into())
            .spawn(move || {
                let _ = written_tx.send(write_log(&chunks_rx, log, cap));
            })?;
        let redactor = scanner.map(fusor_secrets::Scanner::stream_without_hits);
        let reader = tokio::spawn(read_pipe(r, chunks_tx, cap, redactor));
        self.0.push(Pump { reader, written });
        Ok(w)
    }

    /// Waits for every copy to reach the end of its pipe, once the command's group is gone,
    /// and then for its log's pending writes. A process that left the group may still hold
    /// a pipe open, so the wait for the pipes lasts at most [`GRACE`]; a copy still reading
    /// then is stopped, and its log keeps what was read. The wait for the writes lasts at
    /// most [`LOG_WRITE_WAIT`]. Returns the first error writing a log; a write still running
    /// at the end of its wait is an error too.
    async fn finish(self) -> io::Result<()> {
        self.finish_within(GRACE, LOG_WRITE_WAIT).await
    }

    async fn finish_within(mut self, read: Duration, write: Duration) -> io::Result<()> {
        let end = tokio::time::Instant::now() + read;
        for p in &mut self.0 {
            let _ = tokio::time::timeout_at(end, &mut p.reader).await;
            // Stopping the copy drops its sender, which ends the log's writer.
            p.reader.abort();
        }
        let end = tokio::time::Instant::now() + write;
        let mut first = Ok(());
        for p in &mut self.0 {
            let r = match tokio::time::timeout_at(end, &mut p.written).await {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => Err(io::Error::other("the log's writer stopped")),
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("the log was not written within {write:?}"),
                )),
            };
            first = first.and(r);
        }
        first
    }
}

impl Drop for Pumps {
    fn drop(&mut self) {
        for p in &self.0 {
            p.reader.abort();
        }
    }
}

/// Reads `pipe` to its end, so the command never blocks on it, and sends what it reads to
/// the log's writer, through `redactor` first when there is one (Ruling S10), so the cap
/// counts redacted bytes and the writer never sees a secret the scanner knows. Past the
/// first `cap` bytes it sends one chunk more, enough for the writer to see the cut, and
/// drops the rest; it also stops sending once the writer has stopped. Never waits on the
/// writer.
///
/// The redactor holds back what a later read could still make part of a secret. At the end
/// of the pipe it sends that too; once sending has stopped, or if this copy is stopped
/// before the end, it is dropped, so a value the cut or the stop falls inside never reaches
/// the log, not even its first part.
async fn read_pipe(
    mut pipe: tokio::net::unix::pipe::Receiver,
    chunks: std::sync::mpsc::Sender<Vec<u8>>,
    cap: u64,
    mut redactor: Option<fusor_secrets::StreamRedactor>,
) {
    let mut buf = vec![0u8; 64 << 10];
    let mut sent = 0u64;
    let mut sending = true;
    loop {
        let n = match pipe.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        if sending {
            // Linear in the chunk, and only up to the cap: past it nothing is redacted.
            let chunk = match &mut redactor {
                Some(r) => r.push(&buf[..n]),
                None => buf[..n].to_vec(),
            };
            sent += chunk.len() as u64;
            sending = chunks.send(chunk).is_ok() && sent <= cap;
        }
    }
    if sending && let Some(r) = redactor {
        let (tail, _) = r.finish();
        let _ = chunks.send(tail);
    }
}

/// Writes the `chunks` a pipe's reader sends into `log`, up to `cap` bytes, and then, if
/// more came, [`log_cut_note`]. Every write to a capped log is here. Returns the first error
/// writing, and then writes no more; dropping `chunks` tells the reader to stop sending.
fn write_log<W: Write>(
    chunks: &std::sync::mpsc::Receiver<Vec<u8>>,
    mut log: W,
    cap: u64,
) -> io::Result<()> {
    let mut kept = 0u64;
    for chunk in chunks {
        let take = usize::try_from(cap - kept).map_or(chunk.len(), |room| room.min(chunk.len()));
        log.write_all(&chunk[..take])?;
        kept += take as u64;
        if take < chunk.len() {
            log.write_all(log_cut_note(cap).as_bytes())?;
            return Ok(());
        }
    }
    Ok(())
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

    /// A log whose every write takes `delay`, then appends to `bytes`.
    struct SlowLog {
        bytes: Arc<Mutex<Vec<u8>>>,
        delay: Duration,
    }

    impl Write for SlowLog {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            std::thread::sleep(self.delay);
            lock(&self.bytes).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn slow_log(delay: Duration) -> (SlowLog, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let log = SlowLog {
            bytes: bytes.clone(),
            delay,
        };
        (log, bytes)
    }

    /// A slow log write holds no async worker: on this current-thread runtime, a timer still
    /// fires on time while the write runs. The run still waits for the write before it
    /// returns, so the log is whole.
    #[tokio::test]
    async fn a_slow_log_write_holds_no_async_worker() {
        let (log, bytes) = slow_log(Duration::from_millis(500));
        let mut pumps = Pumps::default();
        let mut w = pumps.pipe(log, 1 << 20, None).unwrap();
        w.write_all(b"hello").unwrap();
        drop(w);
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let slept = start.elapsed();
        pumps
            .finish_within(Duration::from_secs(5), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(slept < Duration::from_millis(250), "{slept:?}");
        assert_eq!(*lock(&bytes), b"hello");
    }

    /// A write that stalls past the write bound fails the run, and the run still returns
    /// within its bounds while a process holds the pipe open.
    #[tokio::test]
    async fn a_stalled_log_write_fails_the_run_within_its_bound() {
        let (log, bytes) = slow_log(Duration::from_secs(3));
        let mut pumps = Pumps::default();
        let mut w = pumps.pipe(log, 1 << 20, None).unwrap();
        w.write_all(b"hello").unwrap();
        // `w` stays open, as an escaped process would hold it.
        let start = Instant::now();
        let r = pumps
            .finish_within(Duration::from_millis(200), Duration::from_millis(300))
            .await;
        let took = start.elapsed();
        drop(w);
        let e = r.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert!(lock(&bytes).is_empty());
    }

    /// Whether group `g` is gone within [`GRACE`].
    fn gone_within_grace(g: Pid) -> bool {
        let end = Instant::now() + GRACE;
        while alive(g) && Instant::now() < end {
            std::thread::sleep(POLL);
        }
        !alive(g)
    }

    /// A `sleep 60` that ignores SIGTERM, in `group`, or leading its own when that is 0.
    fn stubborn(group: i32) -> std::process::Command {
        let mut cmd = Command::new("sleep");
        cmd.arg("60").stdout(Stdio::null());
        // SAFETY: signal and setpgid are async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                // Before it joins the group, where a SIGTERM can already be on its way.
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
                if libc::setpgid(0, group) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd
    }

    /// A process that joins `group` once a SIGKILL has reached it, as one does on macOS when
    /// it is being forked as its group is killed. The first member, unreaped, keeps the group
    /// and its id until the late one has ended.
    struct Late(std::thread::JoinHandle<Option<i32>>);

    impl Late {
        fn after_the_kill(group: Pid) -> Self {
            let group = group.as_raw_nonzero().get();
            let mut first = stubborn(group).spawn().unwrap();
            Self(std::thread::spawn(move || {
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                // SAFETY: waits for our own child, leaving it unreaped, and fills a local.
                let r = unsafe {
                    let flags = libc::WEXITED | libc::WNOWAIT;
                    libc::waitid(libc::P_PID, first.id(), &mut info, flags)
                };
                assert_eq!(r, 0);
                let mut late = stubborn(group).spawn().unwrap();
                let end = Instant::now() + GRACE * 3;
                while late.try_wait().unwrap().is_none() && Instant::now() < end {
                    std::thread::sleep(POLL);
                }
                let _ = late.kill();
                let ended = Instant::now() < end;
                let signal = late.wait().unwrap().signal();
                first.wait().unwrap();
                signal.filter(|_| ended)
            }))
        }

        fn assert_killed(self) {
            let signal = self.0.join().unwrap();
            assert_eq!(signal, Some(libc::SIGKILL), "the late process survived");
        }
    }

    /// A command that ignores SIGTERM, registered with `groups`.
    async fn running(groups: &ProcessGroups) -> Running<'_> {
        let child = tokio::process::Command::from(stubborn(0)).spawn().unwrap();
        let pgid = Pid::from_raw(child.id().unwrap() as i32).unwrap();
        Running::new(groups, pgid, child).await.unwrap()
    }

    #[tokio::test]
    async fn a_process_forked_as_a_dropped_command_is_killed_does_not_survive() {
        let groups = ProcessGroups::new();
        let command = running(&groups).await;
        let late = Late::after_the_kill(command.pgid);
        drop(command);
        late.assert_killed();
    }

    /// As after a timeout.
    #[tokio::test]
    async fn a_process_forked_as_a_stopped_command_is_killed_does_not_survive() {
        let groups = ProcessGroups::new();
        let mut command = running(&groups).await;
        let late = Late::after_the_kill(command.pgid);
        command.kill().await;
        command.done();
        late.assert_killed();
    }

    #[test]
    fn a_process_forked_as_a_registered_group_is_killed_does_not_survive() {
        let mut leader = stubborn(0).spawn().unwrap();
        let pgid = Pid::from_raw(leader.id() as i32).unwrap();
        let late = Late::after_the_kill(pgid);
        wait_then_kill(vec![pgid]);
        late.assert_killed();
        leader.wait().unwrap();
    }

    /// The session answers an interrupted call after `kill_all`, so nothing of the command
    /// may be left then. The runtime's only thread is blocked here, so its driver cannot reap
    /// the shell, as on Linux when the driver sleeps through the shell's end. It runs in a
    /// process of its own, where no other test's runtime can reap the shell either.
    #[tokio::test]
    async fn kill_all_ends_a_dropped_command_without_the_runtimes_help() {
        const ALONE: &str = "FUSOR_TEST_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let name = "process::tests::kill_all_ends_a_dropped_command_without_the_runtimes_help";
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let groups = ProcessGroups::new();
        let command = running(&groups).await;
        let pgid = command.pgid;
        drop(command);
        assert!(groups.is_empty());
        groups.kill_all();
        assert!(!alive(pgid), "the group was still there after kill_all");
    }

    #[tokio::test]
    async fn a_dropped_command_stays_registered_when_no_thread_can_kill_it() {
        let mut groups = ProcessGroups::new();
        groups.no_kill_thread = true;
        let command = running(&groups).await;
        let pgid = command.pgid;
        let late = Late::after_the_kill(pgid);
        drop(command);
        assert_eq!(groups.registered(), [pgid]);
        tokio::task::spawn_blocking(move || {
            groups.kill_all();
            assert!(groups.is_empty());
        })
        .await
        .unwrap();
        // It ignores SIGTERM and joined after the first SIGKILL.
        late.assert_killed();
    }

    /// One that cannot be killed, here an unreaped leader, holds `kill_all` for the two grace
    /// periods at most, however many kills it waits for.
    #[test]
    fn the_phases_of_kill_all_share_one_deadline() {
        let groups = ProcessGroups::new();
        let mut leader = stubborn(0).spawn().unwrap();
        let pgid = Pid::from_raw(leader.id() as i32).unwrap();
        groups.register(pgid).unwrap();
        // A kill that never ends.
        lock(&groups.killing).insert(rustix::process::getpid());
        let start = Instant::now();
        groups.kill_all();
        let took = start.elapsed();
        leader.wait().unwrap();
        assert!(took >= GRACE * 2 && took < GRACE * 3, "{took:?}");
    }

    /// Past its end nothing more is signalled: the group's id may be another's by then.
    #[test]
    fn a_kill_past_its_end_is_not_repeated() {
        let mut leader = stubborn(0).spawn().unwrap();
        let pgid = Pid::from_raw(leader.id() as i32).unwrap();
        let start = Instant::now();
        // The first SIGKILL ends the leader; only the unreaped zombie is left.
        kill_until_gone(vec![pgid], None, start);
        assert!(start.elapsed() < GRACE, "{:?}", start.elapsed());
        assert!(alive(pgid));
        leader.wait().unwrap();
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
