//! Linux cgroup v2 membership for task processes (Rulings S26 and S27).
//!
//! Where Linux allows it, every task mark gets a child cgroup of Fusor's own,
//! `fusor-<session>-<task>`, and every command of the mark joins it in `pre_exec`, through a
//! descriptor on its `cgroup.procs` opened before the fork. `/proc/<pid>/cgroup` stays
//! readable for a non-dumpable process, so a scan attributes a process in a task cgroup to
//! that cgroup's mark ([`crate::reap`]), and a kill reaches every member (`cgroup.kill`).
//!
//! It needs cgroup v2 and a cgroup delegated to the user, which [`probe`] checks by creating
//! a child and moving a process into it. Without one, [`crate::reap`]'s plan 1 rule stays
//! (Ruling S26), and the probe's reason is kept ([`session`], [`TaskMark::cgroup_unavailable`]).
//! A process can still leave a delegated cgroup by writing its pid into another one the user
//! owns: neither the mark nor the cgroup is a security boundary.
//!
//! [`TaskMark::cgroup_unavailable`]: crate::reap::TaskMark::cgroup_unavailable

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::lock;

/// Where the cgroup v2 hierarchy is mounted.
pub const MOUNT: &str = "/sys/fs/cgroup";

/// What every task cgroup's name starts with.
pub const PREFIX: &str = "fusor-";

/// How long [`TaskCgroup::remove`] retries a cgroup whose last process has only just exited,
/// and [`TaskCgroup::kill_each`] keeps killing.
const SETTLE: Duration = Duration::from_secs(5);

/// The cgroup v2 path in `/proc/<pid>/cgroup` text: its one line, `0::<path>`. `None` for
/// cgroup v1 or a hybrid system (lines for v1 hierarchies beside the unified one), a path
/// that is not absolute, or anything else. Pure.
pub fn parse_self(text: &str) -> Option<PathBuf> {
    let mut lines = text.lines().filter(|l| !l.is_empty());
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let path = line.strip_prefix("0::")?;
    path.starts_with('/').then(|| PathBuf::from(path))
}

/// Whether the process whose `/proc/<pid>/cgroup` text is `proc_cgroup` is in `group` or a
/// cgroup below it, compared by whole path components: `/a/fusor-x-t10` is not in
/// `/a/fusor-x-t1`. Pure.
pub fn member_of(proc_cgroup: &str, group: &Path) -> bool {
    parse_self(proc_cgroup).is_some_and(|p| p.starts_with(group))
}

/// The name of the cgroup for `mark` (`<session>/<task>`): `fusor-<session>-<task>`.
pub fn name_for(mark: &str) -> String {
    format!("{PREFIX}{}", mark.replace('/', "-"))
}

/// Fusor's own cgroup, under which task cgroups are made: one that [`probe`] showed a child
/// can be made in and a process moved into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupRoot {
    /// The cgroup's directory under the mount.
    dir: PathBuf,
    /// Its path as `/proc/<pid>/cgroup` shows it.
    path: PathBuf,
}

impl CgroupRoot {
    /// The cgroup's directory, under [`MOUNT`].
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Its path as `/proc/<pid>/cgroup` shows it.
    pub fn cgroup_path(&self) -> &Path {
        &self.path
    }

    /// Makes the child cgroup `name` and opens its `cgroup.procs` for writing. An existing
    /// cgroup of that name is an error, never adopted.
    pub fn create(&self, name: &str) -> io::Result<TaskCgroup> {
        if name.is_empty()
            || name.contains('/')
            || name.starts_with('.')
            || name.starts_with("cgroup.")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name:?} is not a cgroup name"),
            ));
        }
        let dir = self.dir.join(name);
        std::fs::create_dir(&dir)?;
        match TaskCgroup::open(dir.clone(), self.path.join(name)) {
            Ok(cg) => Ok(cg),
            Err(e) => {
                let _ = std::fs::remove_dir(&dir);
                Err(e)
            }
        }
    }
}

/// A task mark's cgroup. Dropping it removes the cgroup and any below it when they are empty,
/// without waiting; one whose processes are still running stays, for a later kill or
/// reconcile.
#[derive(Debug)]
pub struct TaskCgroup {
    dir: PathBuf,
    path: PathBuf,
    /// `cgroup.procs`, open for writing, close-on-exec: a command joins in `pre_exec`.
    procs: File,
    /// The mark whose cgroup it is, once registered.
    mark: Option<String>,
}

/// The task cgroups this process holds, by `/proc` path, with their marks, so a scan can
/// name the mark of a process in one it was not asked about.
static LIVE: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

impl TaskCgroup {
    fn open(dir: PathBuf, path: PathBuf) -> io::Result<Self> {
        let procs = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("cgroup.procs"))?;
        Ok(Self {
            dir,
            path,
            procs,
            mark: None,
        })
    }

    /// Adopts the cgroup a crashed run journalled for `mark` (`MarkCreated.cgroup`), for
    /// reconcile. `None` when it is gone, when its name is not the one `mark` gives
    /// ([`name_for`]), when it is not a directory under [`MOUNT`] holding `cgroup.procs`, or
    /// when it holds this process.
    pub fn adopt(dir: &Path, mark: &str) -> io::Result<Option<Self>> {
        let Ok(rel) = dir.strip_prefix(MOUNT) else {
            return Ok(None);
        };
        if !rel.components().all(|c| matches!(c, Component::Normal(_)))
            || dir.file_name().and_then(|n| n.to_str()) != Some(name_for(mark).as_str())
        {
            return Ok(None);
        }
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let path = Path::new("/").join(rel);
        let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        if parse_self(&own).is_none_or(|p| p.starts_with(&path)) {
            return Ok(None);
        }
        let mut cg = match Self::open(dir.to_path_buf(), path) {
            Ok(cg) => cg,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        cg.register(mark);
        Ok(Some(cg))
    }

    /// Records `mark` as this cgroup's, for scans that meet its processes.
    pub(crate) fn register(&mut self, mark: &str) {
        self.mark = Some(mark.to_owned());
        let mut live = lock(&LIVE);
        live.retain(|(p, _)| *p != self.path);
        live.push((self.path.clone(), mark.to_owned()));
    }

    /// The mark whose cgroup it is.
    pub fn mark(&self) -> Option<&str> {
        self.mark.as_deref()
    }

    /// The cgroup's directory, under [`MOUNT`]: what `MarkCreated.cgroup` journals.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Its path as `/proc/<pid>/cgroup` shows it.
    pub fn cgroup_path(&self) -> &Path {
        &self.path
    }

    /// The descriptor of its `cgroup.procs`, for [`join`] in `pre_exec`.
    pub fn procs_fd(&self) -> RawFd {
        self.procs.as_raw_fd()
    }

    /// The pids in it and in any cgroup below it.
    pub fn members(&self) -> io::Result<Vec<i32>> {
        let mut pids = Vec::new();
        let mut dirs = vec![self.dir.clone()];
        while let Some(d) = dirs.pop() {
            match std::fs::read_to_string(d.join("cgroup.procs")) {
                Ok(t) => pids.extend(t.lines().filter_map(|l| l.trim().parse::<i32>().ok())),
                // Gone, or removed while it was read: nothing in it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
            let entries = match std::fs::read_dir(&d) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for e in entries {
                let e = e?;
                if e.file_type()?.is_dir() {
                    dirs.push(e.path());
                }
            }
        }
        pids.sort_unstable();
        pids.dedup();
        Ok(pids)
    }

    /// Sends `SIGKILL` to every process in it, those below included: by writing `1` to
    /// `cgroup.kill` (Linux 5.14 and later), else to each member ([`TaskCgroup::kill_each`]).
    /// It never kills this process: a cgroup holding it is refused.
    pub fn kill(&self) -> io::Result<()> {
        self.refuse_own()?;
        match std::fs::OpenOptions::new()
            .write(true)
            .open(self.dir.join("cgroup.kill"))
        {
            Ok(mut f) => return io::Write::write_all(&mut f, b"1"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.kill_each()
    }

    /// [`TaskCgroup::kill`] where `cgroup.kill` is missing: `SIGKILL` to each member, through
    /// a pidfd where there is one, until none is left. An error when a signal is refused, or
    /// when members are left after a few seconds: the cgroup was not emptied (task 32 PR bot
    /// round 1). It never kills this process.
    pub fn kill_each(&self) -> io::Result<()> {
        self.refuse_own()?;
        signal_until_empty(
            &self.dir,
            || self.members(),
            |pid| os::kill_member(pid, &self.path),
            SETTLE,
        )
    }

    /// An error when this process is in it.
    fn refuse_own(&self) -> io::Result<()> {
        if self.members()?.contains(&(std::process::id() as i32)) {
            return Err(io::Error::other(format!(
                "{} holds this process",
                self.dir.display()
            )));
        }
        Ok(())
    }

    /// Removes it, and any cgroup below it, deepest first. A cgroup whose last process has
    /// only just exited can be busy for a moment; that is retried for a few seconds. One
    /// already gone is not an error.
    pub fn remove(&self) -> io::Result<()> {
        remove_tree(&self.dir, SETTLE)
    }
}

/// Removes `dir` and every directory below it, deepest first, retrying one that is busy
/// until `settle` passes. One already gone is not an error.
fn remove_tree(dir: &Path, settle: Duration) -> io::Result<()> {
    let mut dirs = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        match std::fs::read_dir(&d) {
            Ok(entries) => {
                for e in entries.flatten() {
                    if e.file_type().is_ok_and(|t| t.is_dir()) {
                        stack.push(e.path());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        dirs.push(d);
    }
    let end = Instant::now() + settle;
    for d in dirs.iter().rev() {
        loop {
            match std::fs::remove_dir(d) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) && Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// Sends `signal` to every pid `members` lists, again and again, until it lists none (`Ok`).
/// A refused signal is an error at once (one already gone, `ESRCH`, is not); pids still
/// listed once `settle` has passed are an error. `dir` names the cgroup in either.
fn signal_until_empty(
    dir: &Path,
    mut members: impl FnMut() -> io::Result<Vec<i32>>,
    mut signal: impl FnMut(i32) -> io::Result<()>,
    settle: Duration,
) -> io::Result<()> {
    let end = Instant::now() + settle;
    loop {
        let pids = members()?;
        if pids.is_empty() {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(io::Error::other(format!(
                "{} still holds {pids:?} after {settle:?} of SIGKILL",
                dir.display()
            )));
        }
        for pid in pids {
            match signal(pid) {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("SIGKILL to pid {pid} in {}: {e}", dir.display()),
                    ));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for TaskCgroup {
    fn drop(&mut self) {
        lock(&LIVE).retain(|(p, _)| *p != self.path);
        // Only an empty cgroup can go; one still holding processes stays for a later kill.
        // Those below it too: a command may have made one (task 32 PR bot round 1).
        let _ = remove_tree(&self.dir, Duration::ZERO);
    }
}

/// Moves the calling process into the cgroup whose `cgroup.procs` is open on `fd`. For a
/// `pre_exec` hook: it calls only `write`, which is async-signal-safe.
pub(crate) fn join(fd: RawFd) -> io::Result<()> {
    // SAFETY: a write of one byte from a static buffer to a descriptor the child holds.
    if unsafe { libc::write(fd, b"0".as_ptr().cast(), 1) } == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `pid`'s `/proc/<pid>/cgroup` text, `None` when it cannot be read (it has exited) or not
/// on Linux.
pub(crate) fn of_pid(pid: i32) -> Option<String> {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
    } else {
        None
    }
}

/// The mark of the task cgroup a process with `/proc/<pid>/cgroup` text `text` is in, among
/// those this process holds; `Some(None)` for a task cgroup of Fusor's own cgroup it does not
/// hold (another Fusor's in the same cgroup, or one of this run's already let go); `None`
/// when it is in no task cgroup.
pub(crate) fn task_group_of(text: &str) -> Option<Option<String>> {
    let p = parse_self(text)?;
    if let Some((_, mark)) = lock(&LIVE).iter().find(|(g, _)| p.starts_with(g)) {
        return Some(Some(mark.clone()));
    }
    let root = session().ok()?;
    let first = p.strip_prefix(&root.path).ok()?.components().next()?;
    match first {
        Component::Normal(n) if n.to_str().is_some_and(|n| n.starts_with(PREFIX)) => Some(None),
        _ => None,
    }
}

/// Whether task cgroups can be made here (Ruling S26): cgroup v2 at [`MOUNT`], Fusor's own
/// cgroup from `/proc/self/cgroup`, and a child of it made, a process moved into it, and the
/// child removed. The error is the reason, to record. Elsewhere than Linux, `Err("not
/// Linux")`.
pub fn probe() -> Result<CgroupRoot, String> {
    if !cfg!(target_os = "linux") {
        return Err("not Linux".into());
    }
    let text = std::fs::read_to_string("/proc/self/cgroup")
        .map_err(|e| format!("/proc/self/cgroup: {e}"))?;
    probe_at(Path::new(MOUNT), &text)
}

/// [`probe`] against `mount` and this process's `/proc/self/cgroup` text `self_cgroup`.
pub fn probe_at(mount: &Path, self_cgroup: &str) -> Result<CgroupRoot, String> {
    if !cfg!(target_os = "linux") {
        return Err("not Linux".into());
    }
    let path = parse_self(self_cgroup).ok_or_else(|| {
        format!(
            "not a cgroup v2 system (/proc/self/cgroup: {:?})",
            self_cgroup.trim_end()
        )
    })?;
    if path.to_str().is_none() {
        return Err(format!("the cgroup path {} is not UTF-8", path.display()));
    }
    if !os::is_cgroup2(mount) {
        return Err(format!("{} is not a cgroup v2 mount", mount.display()));
    }
    let rel = path.strip_prefix("/").unwrap_or(&path);
    let root = CgroupRoot {
        dir: mount.join(rel),
        path: path.clone(),
    };
    // One name per probe, so probes running at once in one process never meet.
    static PROBES: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "{PREFIX}probe-{}-{}",
        std::process::id(),
        PROBES.fetch_add(1, Ordering::Relaxed)
    );
    let cg = root.create(&name).map_err(|e| {
        format!(
            "cannot make a cgroup in {} (not delegated to this user?): {e}",
            root.dir.display()
        )
    })?;
    let moved = move_one(&cg);
    let removed = cg.remove();
    moved.map_err(|e| format!("cannot move a process into {}: {e}", cg.dir.display()))?;
    removed.map_err(|e| format!("cannot remove {}: {e}", cg.dir.display()))?;
    Ok(root)
}

/// Starts `/bin/sh -c :` in `cg`, joined in `pre_exec`, and waits for it.
fn move_one(cg: &TaskCgroup) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let fd = cg.procs_fd();
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(["-c", ":"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `join` only writes to a descriptor the child holds.
    unsafe {
        cmd.pre_exec(move || join(fd));
    }
    let status = cmd.spawn()?.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("the moved process {status}")))
    }
}

/// The probe for this process, run once: the root task cgroups are made under, or the
/// reason there is none, kept for whoever records it.
pub fn session() -> Result<&'static CgroupRoot, &'static str> {
    static SESSION: OnceLock<Result<CgroupRoot, String>> = OnceLock::new();
    SESSION.get_or_init(probe).as_ref().map_err(String::as_str)
}

#[cfg(target_os = "linux")]
mod os {
    use std::io;
    use std::path::Path;

    /// `CGROUP2_SUPER_MAGIC`.
    const CGROUP2_MAGIC: i64 = 0x6367_7270;

    pub(super) fn is_cgroup2(mount: &Path) -> bool {
        let Ok(c) = std::ffi::CString::new(mount.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: `c` is NUL-terminated and `st` is written by statfs.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        #[allow(clippy::unnecessary_cast)]
        let is =
            unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0 && st.f_type as i64 == CGROUP2_MAGIC;
        is
    }

    /// Sends `SIGKILL` to `pid` if it is still in `group`. Through a pidfd where there is
    /// one, so a pid reused since the check is never signalled. The signal's error, if it
    /// was refused; one to a pid no longer in `group` is not sent, and is `Ok`.
    pub(super) fn kill_member(pid: i32, group: &Path) -> io::Result<()> {
        let member = || super::of_pid(pid).is_some_and(|t| super::member_of(&t, group));
        let sent = |r: libc::c_long| {
            if r == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        };
        // SAFETY: pidfd_open takes a pid and flags and returns a descriptor we own.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
        if pidfd < 0 {
            if !member() {
                return Ok(());
            }
            // SAFETY: a signal to a process just shown to be in the task's cgroup.
            return sent(unsafe { libc::kill(pid, libc::SIGKILL) }.into());
        }
        let pidfd = pidfd as libc::c_int;
        let r = if member() {
            // SAFETY: a signal through the pidfd we hold, with no siginfo.
            sent(unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0 as libc::c_uint,
                )
            })
        } else {
            Ok(())
        };
        // SAFETY: closing the pidfd we opened.
        unsafe { libc::close(pidfd) };
        r
    }
}

#[cfg(not(target_os = "linux"))]
mod os {
    use std::io;
    use std::path::Path;

    pub(super) fn is_cgroup2(_mount: &Path) -> bool {
        false
    }

    pub(super) fn kill_member(_pid: i32, _group: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 32 PR bot round 1, finding 1: a member whose `SIGKILL` is refused is an error,
    /// never a kill that went through.
    #[test]
    fn a_refused_signal_is_an_error() {
        let r = signal_until_empty(
            Path::new("/cg"),
            || Ok(vec![42]),
            |_| Err(io::Error::from_raw_os_error(libc::EPERM)),
            Duration::from_millis(50),
        );
        let e = r.expect_err("a refused signal is not a kill");
        assert!(e.to_string().contains("pid 42"), "{e}");
    }

    /// Finding 1: members still there when the time is up are an error.
    #[test]
    fn members_left_at_the_deadline_are_an_error() {
        let r = signal_until_empty(
            Path::new("/cg"),
            || Ok(vec![7, 8]),
            |_| Ok(()),
            Duration::from_millis(50),
        );
        let e = r.expect_err("a cgroup that did not empty is not a kill");
        assert!(e.to_string().contains("/cg"), "{e}");
        assert!(e.to_string().contains("[7, 8]"), "{e}");
    }

    /// Finding 2: the removal reaches every directory below, deepest first, even when it
    /// does not wait (as on drop).
    #[test]
    fn remove_tree_removes_every_empty_directory_below() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("fusor-s-t1");
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::create_dir_all(dir.join("c")).unwrap();
        remove_tree(&dir, Duration::ZERO).unwrap();
        assert!(!dir.exists());
        // Already gone is not an error.
        remove_tree(&dir, Duration::ZERO).unwrap();
    }

    /// A cgroup that empties is a kill; a member already gone (`ESRCH`) is not an error.
    #[test]
    fn a_cgroup_that_empties_is_killed() {
        let mut left = vec![7, 8];
        let mut sent = Vec::new();
        let r = signal_until_empty(
            Path::new("/cg"),
            || Ok(std::mem::take(&mut left)),
            |pid| {
                sent.push(pid);
                if pid == 8 {
                    Err(io::Error::from_raw_os_error(libc::ESRCH))
                } else {
                    Ok(())
                }
            },
            Duration::from_secs(5),
        );
        r.unwrap();
        assert_eq!(sent, [7, 8]);
    }
}
