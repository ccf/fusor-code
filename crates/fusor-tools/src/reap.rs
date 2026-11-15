//! Finding and killing the processes a task left behind (Rulings 39, 73, 83 and 88).
//!
//! A process belongs to a task when it carries the task's mark, `<session>/<task>` (or
//! `<session>/g<n>` for a gate run), in either of two forms (Ruling 73):
//!
//! - **The environment mark:** `FUSOR_TASK=<mark>` in the environment it was started with.
//!   macOS hides the environment of its own platform binaries (`/bin/sh`, `/bin/bash`,
//!   `/bin/sleep`, ...), so there this mark is unreadable for them.
//! - **The descriptor mark:** an open descriptor on the task's marker file, a [`TaskMark`],
//!   installed on [`MARK_FD`] without close-on-exec in every task process, and so inherited by
//!   everything they start. It is matched by the file's device and inode, never by path.
//!
//! A process carrying either is marked. Only marked processes are ever killed. A process
//! found in a task directory with neither (a user's shell or editor, or a process that both
//! scrubbed its environment and closed its descriptors) is reported and left alone. Both
//! marks are lost by a process that drops them, and both can be forged by a process that
//! wants to be killed; neither is a security boundary.

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use fusor_git::TasksRoot;
use fusor_git::task_fs::{create_new, open_read};
use rustix::process::{Pid, getpid};

use crate::cgroup::{self, CgroupRoot, TaskCgroup};
use crate::lock;

/// The variable that marks a process as a task's.
pub const MARK_VAR: &str = "FUSOR_TASK";

/// The descriptor a task process holds its marker on. Below 256, so it fits the common
/// smallest descriptor limit, and not 255, which bash keeps for itself; shells move their own
/// saved descriptors to 10 and up from the lowest free, so they do not reach it. Under a lower
/// limit, or when 250 is already open in the command, the marker goes on the lowest free
/// from 10 up.
pub const MARK_FD: RawFd = 250;

/// The marker file's name in its run directory.
pub const MARK_FILE: &str = "mark";

/// How long [`kill_marked`] keeps killing and re-scanning before it gives up on a process that
/// will not die (one in uninterruptible sleep). What it leaves is still found by the next scan.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// A pause between kill passes, so a killed process has time to die before the re-scan.
const KILL_PASS: Duration = Duration::from_millis(10);

/// A file's identity: its device and inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(m: &std::fs::Metadata) -> Self {
        Self {
            // macOS reports a vnode's device as 32 bits; std widens `dev_t` with its sign.
            #[cfg(target_os = "macos")]
            dev: u64::from(m.dev() as u32),
            #[cfg(not(target_os = "macos"))]
            dev: m.dev(),
            ino: m.ino(),
        }
    }
}

/// The identity `TaskMark::open` sees for a file: the file's own, or, in a test, the one the
/// test makes every file show (as a filesystem that reuses a freed inode at once would).
fn seen(id: FileId) -> FileId {
    #[cfg(test)]
    if let Some(forced) = tests::forced_id() {
        return forced;
    }
    id
}

/// A task's or gate run's marker file, held open while its processes may run.
///
/// Hold it until the last reap of its mark has ended: while it is open its inode cannot be
/// reused, so no unrelated file can take on its identity.
pub struct TaskMark {
    mark: String,
    file: File,
    id: FileId,
    /// When the file was made: its birth time where the platform gives one (`statx` on
    /// Linux, `st_birthtime` on macOS), else its ctime.
    born: (i64, u32),
    /// The mark's cgroup, where Linux allows one (Ruling S26): every command of the mark
    /// joins it, and a scan attributes its members to the mark.
    cgroup: Option<TaskCgroup>,
    /// Why the mark has no cgroup, when one was tried: the probe's reason, or the create's
    /// error. Scans then keep plan 1's rule for it.
    no_cgroup: Option<String>,
}

/// A file's birth time, or, where the platform gives none, its ctime, as seconds and
/// nanoseconds. A marker is never changed after it is made, so either is stable; a file made
/// later at its path, even one given the same inode, has a later one (PR #54).
///
/// On the ctime fallback, anything that changes the marker's ctime after it was made makes
/// reconcile miss it: a security module rewriting extended attributes on close, a chmod, a
/// link or a rename. Missing it is the safe direction: its processes are reported, never
/// killed.
fn born(m: &std::fs::Metadata) -> (i64, u32) {
    match m
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
    {
        Some(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            d.subsec_nanos(),
        ),
        None => (m.ctime(), u32::try_from(m.ctime_nsec()).unwrap_or(0)),
    }
}

impl TaskMark {
    /// Creates `<run_dir>/`[`MARK_FILE`] holding `mark`, through `root` with Ruling 71's
    /// create-only, no-link rules, and keeps it open. `run_dir` is the task directory for a
    /// sidekick and the gate run's directory for a gate (Ruling 66).
    ///
    /// Task processes get it read-only: after writing, it is reopened `O_RDONLY` through
    /// `root`, and the reopened file must be the one created.
    ///
    /// Where this process's cgroup probe passed ([`cgroup::session`]), the mark also gets its
    /// cgroup ([`TaskMark::create_in`]).
    pub fn create(root: &TasksRoot, run_dir: &Path, mark: &str) -> io::Result<Self> {
        Self::create_in(root, run_dir, mark, cgroup::session())
    }

    /// [`TaskMark::create`], with the cgroup made under `cgroups` when it is a root, named
    /// [`cgroup::name_for`] the mark (Ruling S26). When `cgroups` is the probe's reason, or
    /// the cgroup cannot be made, the mark has none and keeps why
    /// ([`TaskMark::cgroup_unavailable`]): its scans fall back to plan 1's rule.
    pub fn create_in(
        root: &TasksRoot,
        run_dir: &Path,
        mark: &str,
        cgroups: Result<&CgroupRoot, &str>,
    ) -> io::Result<Self> {
        let mut made = create_new(root, run_dir, Path::new(MARK_FILE))?;
        made.write_all(mark.as_bytes())?;
        let meta = made.metadata()?;
        let (id, made_at) = (FileId::of(&meta), born(&meta));
        drop(made);
        let file = open_read(root, run_dir, Path::new(MARK_FILE))?;
        if FileId::of(&file.metadata()?) != id {
            return Err(io::Error::other(format!(
                "{}: the marker was replaced as it was made",
                run_dir.join(MARK_FILE).display()
            )));
        }
        let name = cgroup::name_for(mark);
        let (cgroup, no_cgroup) = match cgroups.map(|r| r.create(&name)) {
            Ok(Ok(mut cg)) => {
                cg.register(mark);
                (Some(cg), None)
            }
            Ok(Err(e)) => (None, Some(format!("cannot make the cgroup {name}: {e}"))),
            Err(reason) => (None, Some(reason.to_owned())),
        };
        Ok(Self {
            mark: mark.to_owned(),
            file,
            id,
            born: made_at,
            cgroup,
            no_cgroup,
        })
    }

    /// Reopens a marker a crashed run left, for reconcile (Ruling 73, Task 19):
    /// `<run_dir>/`[`MARK_FILE`] through `root`, read-only and not following a link, only
    /// while `lstat` of it shows the identity `id` journalled when it was made, as a regular
    /// file with a link count of 1, and the opened file is that same one. Its contents are
    /// never read, and nothing is adopted by its path alone. `None` when the file is gone or
    /// is not that marker; `mark` is the journalled mark. `born` is the birth time (or
    /// ctime) journalled with the identity: the opened file must show it too, so a file made
    /// at the path later is not taken for the marker even where the filesystem has given it
    /// the freed inode (PR #54's Linux failure). With none journalled (a journal from before),
    /// nothing is adopted.
    pub fn open(
        root: &TasksRoot,
        run_dir: &Path,
        mark: &str,
        id: (u64, u64),
        born_at: Option<(i64, u32)>,
    ) -> io::Result<Option<Self>> {
        let Some(born_at) = born_at else {
            return Ok(None);
        };
        let want = FileId {
            dev: id.0,
            ino: id.1,
        };
        let one = |m: &std::fs::Metadata| {
            m.file_type().is_file() && m.nlink() == 1 && seen(FileId::of(m)) == want
        };
        // The run directory, opened from `root` one name at a time with `O_DIRECTORY`,
        // `O_NOFOLLOW` and `O_NONBLOCK`, so a link is refused and a FIFO put where a
        // directory should be is never waited on (re-review N1).
        let rel = run_dir.strip_prefix(root.path()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not under the tasks root {}",
                    run_dir.display(),
                    root.path().display()
                ),
            )
        })?;
        let dir_flags = libc::O_RDONLY
            | libc::O_DIRECTORY
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | libc::O_CLOEXEC;
        let mut dir = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
                .open(root.path())?
        };
        for c in rel.components() {
            let std::path::Component::Normal(n) = c else {
                return Ok(None);
            };
            let n = std::ffi::CString::new(n.as_encoded_bytes()).map_err(io::Error::other)?;
            // SAFETY: `dir` is an open directory and `n` NUL-terminated.
            let fd = unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), dir_flags) };
            if fd < 0 {
                let e = io::Error::last_os_error();
                return match e.raw_os_error() {
                    Some(libc::ENOENT) | Some(libc::ELOOP) | Some(libc::ENOTDIR) => Ok(None),
                    _ => Err(e),
                };
            }
            // SAFETY: `fd` was just returned by `openat`.
            dir = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        }
        let c_name = std::ffi::CString::new(MARK_FILE).map_err(io::Error::other)?;
        // `lstat` first, so a file that is not the marker (a FIFO among them) is never opened.
        // SAFETY: `dir` is an open directory, `c_name` NUL-terminated and `st` writable.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if r != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(e)
            };
        }
        #[cfg(target_os = "macos")]
        let st_dev = u64::from(st.st_dev as u32);
        #[cfg(not(target_os = "macos"))]
        #[allow(clippy::unnecessary_cast)]
        let st_dev = st.st_dev as u64;
        #[allow(clippy::unnecessary_cast)]
        let lstat_ok = (st.st_mode & libc::S_IFMT) == libc::S_IFREG
            && st.st_nlink as u64 == 1
            && seen(FileId {
                dev: st_dev,
                ino: st.st_ino as u64,
            }) == want;
        if !lstat_ok {
            return Ok(None);
        }
        #[cfg(test)]
        tests::between_lstat_and_open(run_dir);
        // `O_NONBLOCK`, so a FIFO put there since the `lstat` never blocks the open (Task 19
        // review m5); `O_NOFOLLOW`, so a link put there is refused.
        // SAFETY: as above; the descriptor returned is owned by nothing else.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ENOENT) | Some(libc::ELOOP) | Some(libc::ENXIO) => Ok(None),
                _ => Err(e),
            };
        }
        // SAFETY: `fd` was just returned by `openat`.
        let file = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        // Checked again on what was opened: the path may have changed between the two.
        let meta = file.metadata()?;
        if !one(&meta) || born(&meta) != born_at {
            return Ok(None);
        }
        Ok(Some(Self {
            mark: mark.to_owned(),
            file,
            id: FileId::of(&meta),
            born: born_at,
            cgroup: None,
            no_cgroup: None,
        }))
    }

    /// The mark with `cg`, the cgroup a crashed run journalled for it
    /// ([`TaskCgroup::adopt`]), for reconcile.
    pub fn with_cgroup(mut self, mut cg: TaskCgroup) -> Self {
        cg.register(&self.mark);
        self.cgroup = Some(cg);
        self.no_cgroup = None;
        self
    }

    /// The mark's cgroup, if it has one.
    pub fn cgroup(&self) -> Option<&TaskCgroup> {
        self.cgroup.as_ref()
    }

    /// Why the mark has no cgroup, when one was tried and could not be had: the probe's
    /// reason or the create's error, to record.
    pub fn cgroup_unavailable(&self) -> Option<&str> {
        self.no_cgroup.as_deref()
    }

    /// Removes the mark's cgroup, and any a command made below it, after the mark's last
    /// reap; `Ok` for a mark without one. The error says which cgroup is left, for the
    /// caller's cleanup errors. It may wait seconds on a member still exiting; call it from
    /// a blocking context.
    pub fn remove_cgroup(&self) -> Result<(), String> {
        let Some(cg) = &self.cgroup else {
            return Ok(());
        };
        cg.remove()
            .map_err(|e| format!("removing the cgroup {}: {e}", cg.dir().display()))
    }

    /// The descriptor of its cgroup's `cgroup.procs`, joined in a command's `pre_exec`.
    pub(crate) fn cgroup_fd(&self) -> Option<RawFd> {
        self.cgroup.as_ref().map(TaskCgroup::procs_fd)
    }

    /// The marker's identity, `(device, inode)`, for the journal: reconcile after a restart
    /// matches only this (Ruling 73).
    pub fn id(&self) -> (u64, u64) {
        (self.id.dev, self.id.ino)
    }

    /// When the marker was made, for the journal with [`TaskMark::id`]: its birth time where
    /// the platform gives one, else its ctime, as seconds and nanoseconds.
    pub fn born(&self) -> (i64, u32) {
        self.born
    }

    /// The mark: `<session>/<task>` or `<session>/g<n>`.
    pub fn mark(&self) -> &str {
        &self.mark
    }

    /// The descriptor to install on [`MARK_FD`] in a task process.
    pub(crate) fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl fmt::Debug for TaskMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskMark")
            .field("mark", &self.mark)
            .field("dev", &self.id.dev)
            .field("ino", &self.id.ino)
            .field("cgroup", &self.cgroup.as_ref().map(TaskCgroup::dir))
            .finish()
    }
}

impl PartialEq for TaskMark {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.mark == other.mark
    }
}

impl Eq for TaskMark {}

/// Puts the marker `fd` on [`MARK_FD`] without close-on-exec, or, when the descriptor limit
/// does not reach 250 or 250 is already open in the child, on the lowest free descriptor from
/// 10 up. The check runs in the child itself, just before the exec: by then 250 may hold a
/// descriptor opened after any check in the parent, such as the spawn's own error pipe, which
/// must not be overwritten. Matching is by the file's identity, so the number does not matter.
/// For a `pre_exec` hook: it calls only `dup2` and `fcntl`, which are async-signal-safe.
pub(crate) fn install_mark(fd: RawFd) -> io::Result<()> {
    // SAFETY: descriptor calls on descriptors the child holds.
    unsafe {
        let target = if fd == MARK_FD {
            fd
        } else if libc::fcntl(MARK_FD, libc::F_GETFD) == -1 && libc::dup2(fd, MARK_FD) != -1 {
            MARK_FD
        } else {
            // 250 is taken, or above the limit: the lowest free from 10 up.
            let n = libc::fcntl(fd, libc::F_DUPFD, 10);
            if n == -1 {
                return Err(io::Error::last_os_error());
            }
            n
        };
        let flags = libc::fcntl(target, libc::F_GETFD);
        if flags == -1 || libc::fcntl(target, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A process found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub pid: Pid,
    /// Its command line, or its name when the command line cannot be read.
    pub cmd: String,
    /// Its mark: the `FUSOR_TASK` value it was started with, or else the mark of a marker it
    /// holds.
    pub marked: Option<String>,
    /// When it started, so a kill can tell it from a later process given the same pid.
    start: u64,
}

/// A process of the current user whose open files (and so its working directory and marks)
/// cannot be read: on Linux, a non-dumpable process. Whether it is a task's cannot be shown,
/// so it is never killed; a capture that finds one started since the task began, and that
/// may be the task's ([`Unreadable::may_be_task`]), is refused as for an unmarked process
/// (Rulings 73 and 87, amended 2026-11-15). A non-dumpable child still in its task's process
/// group is reached by the group kill; without a cgroup, one that has also left the group is
/// merely reported. In its task's cgroup (Ruling S26) it is the task's, and killed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub pid: Pid,
    /// When it started.
    pub start: SystemTime,
    /// Whether it counts against the task ([`may_be_task`]): a descendant of this Fusor, a
    /// possible orphan of a task, or a process whose place cannot be decided; always on
    /// macOS. `false` for an unrelated process, such as another Fusor of the same user: it
    /// may be reported, but it never parks a task, refuses a capture or counts as a task's
    /// leftover.
    pub may_be_task: bool,
}

/// What [`processes_in`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InDir {
    /// Processes whose working directory or an open file is inside the directory.
    pub found: Vec<Found>,
    /// Processes of the current user that may or may not be inside it.
    pub unreadable: Vec<Unreadable>,
}

/// What [`kill_marked`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kills {
    /// Processes sent `SIGKILL`.
    pub killed: Vec<Found>,
    /// Processes whose signal could not be sent, with the reason.
    pub failed: Vec<(Found, String)>,
    /// Processes that changed between the scan and the kill (their start time or mark), or
    /// were gone: not signalled.
    pub skipped: Vec<Found>,
    /// Processes of the current user whose marks could not be read: not signalled.
    pub unreadable: Vec<Unreadable>,
}

/// What [`kill_marked_in`] killed, and what it found in the directory and left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaped {
    pub killed: Vec<Found>,
    pub failed: Vec<(Found, String)>,
    pub skipped: Vec<Found>,
    /// Processes still in the directory: unmarked, marked for something else, or a marked one
    /// that would not die. None of them was signalled.
    pub spared: Vec<Found>,
    /// Processes of the current user whose marks or directory could not be read.
    pub unreadable: Vec<Unreadable>,
}

/// The guards this process started, by pid and start time, so a reused pid is not mistaken
/// for one.
static GUARDS: Mutex<Vec<(i32, u64)>> = Mutex::new(Vec::new());

/// Records a guard [`crate::guard::spawn_guard`] started, so scans skip it.
pub(crate) fn remember_guard(pid: Pid) {
    let pid = pid.as_raw_nonzero().get();
    if let Some(info) = os::info(pid) {
        lock(&GUARDS).push((pid, info.start));
    }
}

/// The guards still running, dropping those that have exited.
fn live_guards() -> HashSet<i32> {
    let mut guards = lock(&GUARDS);
    guards.retain(|&(pid, start)| os::info(pid).is_some_and(|i| i.start == start));
    guards.iter().map(|&(pid, _)| pid).collect()
}

/// Every process whose working directory or an open file is inside `dir`, with its mark, the
/// descriptor mark read against `markers`, and every process of the current user whose open
/// files cannot be read at all, so whether it is inside `dir` is unknown (Linux non-dumpable
/// processes). Fusor's own pid and every guard it started are skipped (Ruling 88), as are
/// zombies. It reads every process's details, so it blocks; call it from a blocking context.
///
/// A process in a task cgroup (Ruling S26) is that cgroup's: one in the cgroup of one of
/// `markers` carries its mark, and is found even as an unexecuted fork of Fusor's own
/// binary; one in another task's cgroup carries that task's mark (or none, when the cgroup is
/// not this process's), never one of `markers` by a marker it holds. An unreadable process
/// may be the task's exactly when it is in a cgroup of `markers`, when they all have one; one
/// in such a cgroup is reported whatever its uid.
pub fn processes_in(dir: &Path, markers: &[&TaskMark]) -> InDir {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let skip = skipped();
    let uid = rustix::process::geteuid().as_raw();
    let mut scan = os::Scanner::new();
    let mut out = InDir::default();
    let chain = scan_chain();
    for pid in os::all_pids() {
        if skip.contains(&pid) {
            continue;
        }
        let Some(info) = os::info(pid).filter(|i| !i.zombie) else {
            continue;
        };
        let place = place(pid, markers);
        let member = member(&place, markers);
        // Read before the descriptors: a fork that executes between the two reads then shows
        // only its new program's descriptors.
        let fusor_fork = runs_fusor(pid, &info);
        let Some(files) = os::open_files(pid) else {
            out.unreadable
                .extend(unreadable(pid, &info, uid, &chain, member));
            continue;
        };
        let touches = |files: &[(i32, Option<std::path::PathBuf>, FileId)]| {
            os::cwd(pid).is_some_and(|c| c.starts_with(&dir))
                || files
                    .iter()
                    .any(|(_, p, _)| p.as_ref().is_some_and(|p| p.starts_with(&dir)))
        };
        if !touches(&files) {
            continue;
        }
        #[cfg(test)]
        tests::after_files(pid, &dir);
        let (cmd, env_mark) = scan.cmd_and_mark(pid);
        #[cfg(test)]
        let env_mark = tests::env_mark_for(pid).or(env_mark);
        if skips_fork(fusor_fork, &place, env_mark.as_deref(), &files, markers) {
            continue;
        }
        // A fork that executed while it was scanned: its descriptors were read before its
        // exec, while it still held every descriptor Fusor had open (any task's marker among
        // them), and its mark after. It is judged by what it holds now (PR #43's CI flake:
        // another run's `sh -c` reported as foreign to a task it never touched).
        let files = if fusor_fork && !runs_fusor(pid, &info) {
            let now = os::open_files(pid);
            #[cfg(test)]
            let now = now.filter(|_| !tests::reread_fails(pid));
            match now {
                Some(now) if touches(&now) => now,
                Some(_) => continue,
                // Unreadable now, as on a first read: unknown, so never a clean scan
                // (Rulings 73 and 87).
                None => {
                    out.unreadable
                        .extend(unreadable(pid, &info, uid, &chain, member));
                    continue;
                }
            }
        } else {
            files
        };
        let marked = match place {
            Place::Scanned(m) => Some(m.mark.clone()),
            Place::Other(m) => m,
            Place::Outside | Place::Unknown => env_mark.or_else(|| {
                markers
                    .iter()
                    .find(|m| files.iter().any(|(_, _, id)| *id == m.id))
                    .map(|m| m.mark.clone())
            }),
        };
        out.found.extend(Pid::from_raw(pid).map(|p| Found {
            pid: p,
            cmd,
            marked,
            start: info.start,
        }));
    }
    out
}

/// `pid` as unreadable, if it belongs to the current user (or, whatever its uid, is a member
/// of a scanned mark's cgroup: `member` is `Some(true)`) and is still the process `info`
/// describes (not one that exited while it was read), with whether it may be the task's
/// ([`may_be_task`]; `chain` is this Fusor's, from [`scan_chain`], and `member` the cgroup
/// membership answer, from [`member`]).
fn unreadable(
    pid: i32,
    info: &Info,
    uid: u32,
    chain: &Chain,
    member: Option<bool>,
) -> Option<Unreadable> {
    // A member of a scanned mark's cgroup counts whatever its uid (Ruling S26).
    if (info.uid != uid && member != Some(true))
        || os::info(pid).is_none_or(|now| now.start != info.start || now.zombie)
    {
        return None;
    }
    let may_be_task = match chain {
        // macOS lists a same-user process's files, so what it cannot read stays counted.
        Chain::Unused => member.unwrap_or(true),
        Chain::Read(chain) => may_be_task(
            pid,
            getpid().as_raw_nonzero().get(),
            chain.as_deref(),
            &os_proc,
            member,
        ),
    };
    Some(Unreadable {
        pid: Pid::from_raw(pid)?,
        start: os::start_wall(info.start),
        may_be_task,
    })
}

/// This Fusor's ancestor chain for one scan, read once.
enum Chain {
    /// Not used: every unreadable process counts (macOS).
    Unused,
    /// Linux: the chain, `None` when it cannot be read (every unreadable process counts).
    Read(Option<Vec<i32>>),
}

/// The chain [`unreadable`] judges against during one scan.
fn scan_chain() -> Chain {
    if cfg!(target_os = "linux") {
        Chain::Read(fusor_chain(getpid().as_raw_nonzero().get(), &os_proc))
    } else {
        Chain::Unused
    }
}

/// Where a process stands with respect to the task cgroups (Ruling S26).
enum Place<'a> {
    /// In the cgroup of this scanned mark.
    Scanned(&'a TaskMark),
    /// In another task's cgroup, with its mark when this process holds that cgroup.
    Other(Option<String>),
    /// In no task cgroup.
    Outside,
    /// Not known: no cgroups here, or its cgroup could not be read.
    Unknown,
}

/// Where `pid` stands, for a scan of `markers`.
fn place<'a>(pid: i32, markers: &[&'a TaskMark]) -> Place<'a> {
    if markers.iter().all(|m| m.cgroup.is_none()) && cgroup::session().is_err() {
        return Place::Unknown;
    }
    let Some(text) = cgroup::of_pid(pid) else {
        return Place::Unknown;
    };
    let scanned = markers.iter().find(|m| {
        m.cgroup
            .as_ref()
            .is_some_and(|c| cgroup::member_of(&text, c.cgroup_path()))
    });
    match (scanned, cgroup::task_group_of(&text)) {
        (Some(m), _) => Place::Scanned(m),
        (None, Some(mark)) => Place::Other(mark),
        (None, None) => Place::Outside,
    }
}

/// The membership answer [`may_be_task`] takes for a process at `place` in a scan of
/// `markers`: in one of their cgroups, yes; in another task's, no; in none, no when every
/// one of `markers` has a cgroup (so none of their processes can be outside them), and
/// otherwise unknown, which keeps plan 1's rule.
fn member(place: &Place<'_>, markers: &[&TaskMark]) -> Option<bool> {
    match place {
        Place::Scanned(_) => Some(true),
        Place::Other(_) => Some(false),
        Place::Outside => {
            (!markers.is_empty() && markers.iter().all(|m| m.cgroup.is_some())).then_some(false)
        }
        Place::Unknown => None,
    }
}

/// Adds `u` to `list`, once per process (pid and start time). A later judgement that it may
/// be the task's wins over an earlier one that it may not: a kill between two scans can
/// reparent it to init, and only the later scan sees that (PR #58 review M2).
fn merge_unreadable(list: &mut Vec<Unreadable>, u: Unreadable) {
    match list
        .iter_mut()
        .find(|k| k.pid == u.pid && k.start == u.start)
    {
        Some(k) => k.may_be_task |= u.may_be_task,
        None => list.push(u),
    }
}

/// What [`may_be_task`] reads of a process: its parent, whether it has exited, when it
/// started, and whether it shows a guard's fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Proc {
    ppid: i32,
    zombie: bool,
    start: u64,
    guard: bool,
    pgrp: i32,
}

fn os_proc(pid: i32) -> Option<Proc> {
    os::info(pid).map(|i| Proc {
        ppid: i.ppid,
        zombie: i.zombie,
        start: i.start,
        guard: i.guard,
        pgrp: i.pgrp,
    })
}

/// The longest parent chain followed before it counts as undecided.
const ANCESTRY_BOUND: usize = 4096;

/// `me`'s ancestors, its parent first and init last; `None` when a link cannot be read, the
/// chain loops or passes [`ANCESTRY_BOUND`].
fn fusor_chain(me: i32, procs: &dyn Fn(i32) -> Option<Proc>) -> Option<Vec<i32>> {
    let mut chain = Vec::new();
    let mut at = me;
    for _ in 0..ANCESTRY_BOUND {
        let parent = procs(at)?.ppid;
        if parent <= 0 {
            return Some(chain);
        }
        if parent == me || chain.contains(&parent) {
            return None;
        }
        chain.push(parent);
        if parent == 1 {
            return Some(chain);
        }
        at = parent;
    }
    None
}

/// Whether an unreadable process `pid` may be a task's (Rulings 73 and 87, amended
/// 2026-11-15 after PR #57's Ubuntu CI and PR #58's review): a non-dumpable process hides its
/// files and marks, so only its place in the process tree, from `/proc/<pid>/stat`, can be
/// read. It may be the task's when:
///
/// 1. it descends from this Fusor (`me`);
/// 2. it looks like an orphan a task could have left: its parent is init, or an ancestor of
///    this Fusor where a subreaper such as `systemd --user` adopts orphans. Fusor's own
///    parent never counts: the shell, script or test binary that started this Fusor starts
///    its siblings too. When that parent is init (a container's entry script, or
///    `nohup fusor -p &` once its shell has exited), only a child of init in Fusor's own
///    process group is a sibling; one in another group counts;
/// 3. it cannot be decided: a stat that cannot be read, a loop, the bound, a parent younger
///    than its child (a reused pid), or Fusor's own chain unread (`chain` is `None`). An
///    undecided walk is tried once more (an ancestor may have exited meanwhile), then counts.
///
/// A zombie holds nothing and never counts, and neither does another Fusor's guard, known by
/// its fingerprint ([`Info::guard`]): forked without an exec from a non-dumpable Fusor and
/// double-forked, it is unreadable and lands under init. Anything else (another Fusor of the
/// same user, a process of an unrelated tree) is unrelated.
///
/// `member` is the cgroup membership answer for the scanned marks (Ruling S26): when it is
/// given, it decides, and the tree is not read. Without one (no cgroups, or a scanned mark
/// without one), the rule above applies, with its accepted gaps.
///
/// Accepted gaps, closed where cgroup membership is available (`/proc/<pid>/cgroup` stays
/// readable for a non-dumpable process):
/// - a deliberately non-dumpable task process that daemonises is missed when it is adopted
///   by Fusor's own parent when that is a subreaper other than init, or by init in Fusor's
///   own process group, or when
///   another daemon starts it for the task (`systemd-run`, a container runtime), or when it
///   takes the guard's name and leads its own session and group;
/// - a non-dumpable child of a live orphaned intermediate (a task's double fork whose middle
///   process is still running under an unrelated parent) is judged unrelated until that
///   intermediate dies; the scans then see it under init, and [`merge_unreadable`] keeps
///   that later judgement;
fn may_be_task(
    pid: i32,
    me: i32,
    chain: Option<&[i32]>,
    procs: &dyn Fn(i32) -> Option<Proc>,
    member: Option<bool>,
) -> bool {
    if let Some(member) = member {
        return member;
    }
    let Some(chain) = chain else { return true };
    for _ in 0..2 {
        let Some(p) = procs(pid) else { return true };
        if p.zombie || p.guard {
            return false;
        }
        match classify(&p, me, chain, procs) {
            Ancestry::Ours => return true,
            Ancestry::Unrelated => return false,
            Ancestry::Unknown => {}
        }
    }
    true
}

/// What a parent says about a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ancestry {
    /// It may be the task's: a descendant of this Fusor, or a possible orphan of a task.
    Ours,
    /// It is not.
    Unrelated,
    /// A parent could not be read, was younger than its child, the chain loops, or it passes
    /// the bound.
    Unknown,
}

/// Classifies process `p` by rules 1 and 2 of [`may_be_task`].
fn classify(p: &Proc, me: i32, chain: &[i32], procs: &dyn Fn(i32) -> Option<Proc>) -> Ancestry {
    if p.ppid == me {
        return Ancestry::Ours;
    }
    if p.ppid <= 0 {
        // A parent outside the pid namespace, which reparenting never reaches (a
        // `docker exec`'d process).
        return Ancestry::Unrelated;
    }
    if chain.first() == Some(&p.ppid) {
        if p.ppid != 1 {
            // A sibling of this Fusor.
            return Ancestry::Unrelated;
        }
        // Fusor's parent is init, where every orphan lands too: only a child of init in
        // Fusor's own process group (an entry script's sibling) is unrelated, since a task's
        // processes run in groups of their own.
        return match procs(me) {
            Some(m) if m.pgrp == p.pgrp => Ancestry::Unrelated,
            Some(_) => Ancestry::Ours,
            None => Ancestry::Unknown,
        };
    }
    if p.ppid == 1 || chain.contains(&p.ppid) {
        return Ancestry::Ours;
    }
    let mut seen = HashSet::new();
    let (mut at, mut child_start) = (p.ppid, p.start);
    for _ in 0..ANCESTRY_BOUND {
        if at == me {
            return Ancestry::Ours;
        }
        if at <= 1 || chain.contains(&at) {
            // Its line reaches init, or joins Fusor's own above Fusor, without passing it.
            return Ancestry::Unrelated;
        }
        if !seen.insert(at) {
            return Ancestry::Unknown;
        }
        match procs(at) {
            Some(q) if q.start <= child_start => (at, child_start) = (q.ppid, q.start),
            // Gone or unreadable, or a pid reused by a process younger than the child.
            _ => return Ancestry::Unknown,
        }
    }
    Ancestry::Unknown
}

/// Sends `SIGKILL` to every process of the current user that carries a mark equal to `mark`,
/// or starting with it when `mark` ends in `/`, wherever it runs, and re-scans until none is
/// left (or [`KILL_WAIT`] passes). A process carries the environment mark it was started
/// with, and the mark of each of `markers` it holds a descriptor on. An empty mark matches
/// nothing.
///
/// Before each kill the process's start time and mark are read again, so a pid reused since
/// the scan is not signalled; on Linux the check and the signal go through a pidfd, which
/// closes the gap between them. Only signals that were sent count as killed. A process of the
/// current user whose marks cannot be read is never signalled, since it cannot be shown to be
/// the task's: it is reported in [`Kills::unreadable`]. It blocks between passes; call it
/// from a blocking context.
///
/// With cgroups (Ruling S26), every member of the cgroup of one of `markers` (those whose
/// mark matches) is killed, readable or not and of any uid, with the whole cgroup at once
/// ([`TaskCgroup::kill`]); a process in another task's cgroup is never killed here, whatever
/// marker it holds.
pub fn kill_marked(mark: &str, markers: &[&TaskMark]) -> Kills {
    let mut kills = Kills::default();
    if mark.is_empty() {
        return kills;
    }
    // Only markers whose own mark matches can make a process a target.
    let markers: Vec<&TaskMark> = markers
        .iter()
        .copied()
        .filter(|m| matches(&m.mark, mark))
        .collect();
    let mut scan = os::Scanner::new();
    let end = Instant::now() + KILL_WAIT;
    loop {
        let (found, members, unread) = targets(&mut scan, mark, &markers);
        for u in unread {
            merge_unreadable(&mut kills.unreadable, u);
        }
        // A kill that failed is not tried again.
        let tried = |f: &Found| !kills.failed.iter().any(|(k, _)| k.pid == f.pid);
        let found: Vec<Found> = found.into_iter().filter(|f| tried(f)).collect();
        let members: Vec<(Found, &TaskMark)> =
            members.into_iter().filter(|(f, _)| tried(f)).collect();
        if found.is_empty() && members.is_empty() {
            break;
        }
        kill_members(&mut kills, members);
        for f in found {
            let pid = f.pid.as_raw_nonzero().get();
            let outcome = os::kill_if(pid, || {
                still_target(&mut scan, pid, f.start, mark, &markers)
            });
            record(&mut kills, f, outcome);
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(KILL_PASS);
    }
    kills
}

/// How one kill went.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KillOutcome {
    Signalled,
    /// The check failed just before the kill, or the process was gone: not signalled.
    Skipped,
    /// The signal could not be sent.
    Failed(String),
}

/// Files `f` under the list its kill's `outcome` belongs to, once per pid.
fn record(kills: &mut Kills, f: Found, outcome: KillOutcome) {
    let seen = |list: &[Found], f: &Found| list.iter().any(|k| k.pid == f.pid);
    match outcome {
        KillOutcome::Signalled => {
            kills.skipped.retain(|k| k.pid != f.pid);
            if !seen(&kills.killed, &f) {
                kills.killed.push(f);
            }
        }
        KillOutcome::Skipped => {
            if !seen(&kills.killed, &f) && !seen(&kills.skipped, &f) {
                kills.skipped.push(f);
            }
        }
        KillOutcome::Failed(why) => kills.failed.push((f, why)),
    }
}

/// Whether `pid` is still the process a scan found, started at `start`, and still carries
/// `mark`: read again just before the kill, so a pid reused since the scan is spared.
fn still_target(
    scan: &mut os::Scanner,
    pid: i32,
    start: u64,
    mark: &str,
    markers: &[&TaskMark],
) -> bool {
    os::info(pid).is_some_and(|i| i.start == start && !i.zombie)
        && carries(scan, pid, mark, markers).is_some()
}

/// [`kill_marked`]`(mark, markers)`, then [`processes_in`]`(dir, markers)`: what is left in
/// `dir` is returned in `spared` and never signalled.
pub fn kill_marked_in(dir: &Path, mark: &str, markers: &[&TaskMark]) -> Reaped {
    let kills = kill_marked(mark, markers);
    let left = processes_in(dir, markers);
    let mut unreadable = kills.unreadable;
    for u in left.unreadable {
        merge_unreadable(&mut unreadable, u);
    }
    Reaped {
        killed: kills.killed,
        failed: kills.failed,
        skipped: kills.skipped,
        spared: left.found,
        unreadable,
    }
}

/// Whether a process's mark `value` is matched by `mark`.
fn matches(value: &str, mark: &str) -> bool {
    if mark.ends_with('/') {
        value.starts_with(mark)
    } else {
        value == mark
    }
}

/// The live processes of the current user carrying `mark`, except Fusor and its guards, and
/// those whose marks cannot be read; then the members of the cgroups of `markers`, readable
/// or not and of any uid, each with its marker. `markers` are those whose mark matches. A process in another
/// task's cgroup is in neither.
#[allow(clippy::type_complexity)]
fn targets<'a>(
    scan: &mut os::Scanner,
    mark: &str,
    markers: &[&'a TaskMark],
) -> (Vec<Found>, Vec<(Found, &'a TaskMark)>, Vec<Unreadable>) {
    let skip = skipped();
    let uid = rustix::process::geteuid().as_raw();
    let (mut out, mut members, mut unread) = (Vec::new(), Vec::new(), Vec::new());
    let chain = scan_chain();
    for pid in os::all_pids() {
        if skip.contains(&pid) {
            continue;
        }
        let Some(info) = os::info(pid).filter(|i| !i.zombie) else {
            continue;
        };
        // Membership comes before the uid: a member of a scanned mark's cgroup is the task's
        // whatever its uid (a root-run task's daemon that dropped privileges, a setuid
        // program's), and its cgroup is Fusor's to kill. Everything else stays this user's.
        let place = place(pid, markers);
        if let Place::Scanned(m) = place {
            let (cmd, _) = scan.cmd_and_mark(pid);
            members.extend(Pid::from_raw(pid).map(|p| {
                (
                    Found {
                        pid: p,
                        cmd,
                        marked: Some(m.mark.clone()),
                        start: info.start,
                    },
                    m,
                )
            }));
            continue;
        }
        if info.uid != uid {
            continue;
        }
        let fusor_fork = runs_fusor(pid, &info);
        let Some(files) = os::open_files(pid) else {
            unread.extend(unreadable(pid, &info, uid, &chain, member(&place, markers)));
            continue;
        };
        if matches!(place, Place::Other(_)) {
            continue;
        }
        if fusor_fork && unmarked_fork(scan.cmd_and_mark(pid).1.as_deref(), &files, markers) {
            continue;
        }
        if let Some((cmd, marked)) = carries(scan, pid, mark, markers) {
            out.extend(Pid::from_raw(pid).map(|p| Found {
                pid: p,
                cmd,
                marked: Some(marked),
                start: info.start,
            }));
        }
    }
    (out, members, unread)
}

/// Kills `members`, each found in its marker's cgroup: the whole cgroup at once, once per
/// cgroup ([`TaskCgroup::kill`]), which also reaches what they fork meanwhile. Where that
/// fails, each is sent `SIGKILL` alone, after a check that it is still the process found and
/// still in the cgroup.
fn kill_members(kills: &mut Kills, members: Vec<(Found, &TaskMark)>) {
    let mut done: Vec<(*const TaskMark, Result<(), String>)> = Vec::new();
    for (f, m) in members {
        let Some(cg) = m.cgroup.as_ref() else {
            continue;
        };
        let at = done.iter().position(|(p, _)| std::ptr::eq(*p, m));
        let group = match at {
            Some(i) => done[i].1.clone(),
            None => {
                let r = cg.kill().map_err(|e| e.to_string());
                done.push((m, r.clone()));
                r
            }
        };
        let outcome = match group {
            Ok(()) => KillOutcome::Signalled,
            Err(_) => {
                let pid = f.pid.as_raw_nonzero().get();
                os::kill_if(pid, || still_member(pid, f.start, cg))
            }
        };
        record(kills, f, outcome);
    }
}

/// Whether `pid` is still the process started at `start` and still in `cg`.
fn still_member(pid: i32, start: u64, cg: &TaskCgroup) -> bool {
    os::info(pid).is_some_and(|i| i.start == start && !i.zombie)
        && cgroup::of_pid(pid).is_some_and(|t| cgroup::member_of(&t, cg.cgroup_path()))
}

/// Kills every process in `cgroups`, cgroups a crashed run journalled whose markers could not
/// be adopted (reconcile, Ruling S26), and re-lists them until none is left (or
/// [`KILL_WAIT`] passes). Each killed process carries its cgroup's mark. This process is
/// never among them ([`TaskCgroup::adopt`] refuses a cgroup that holds it). Returned with
/// the cgroups whose members could not be listed, and why.
pub fn kill_cgroups(cgroups: &[&TaskCgroup]) -> (Kills, Vec<String>) {
    let mut kills = Kills::default();
    let mut errors: Vec<String> = Vec::new();
    let me = getpid().as_raw_nonzero().get();
    let mut scan = os::Scanner::new();
    let end = Instant::now() + KILL_WAIT;
    loop {
        let mut any = false;
        for cg in cgroups {
            let pids: Vec<i32> = match cg.members() {
                Ok(p) => p,
                Err(e) => {
                    let why = format!("listing the members of {}: {e}", cg.dir().display());
                    if !errors.contains(&why) {
                        errors.push(why);
                    }
                    continue;
                }
            };
            let found: Vec<Found> = pids
                .into_iter()
                .filter(|&p| p != me)
                .filter_map(|p| {
                    let info = os::info(p).filter(|i| !i.zombie)?;
                    Some(Found {
                        pid: Pid::from_raw(p)?,
                        cmd: scan.cmd_and_mark(p).0,
                        marked: cg.mark().map(str::to_owned),
                        start: info.start,
                    })
                })
                .filter(|f| !kills.failed.iter().any(|(k, _)| k.pid == f.pid))
                .collect();
            if found.is_empty() {
                continue;
            }
            any = true;
            let group = cg.kill().map_err(|e| e.to_string());
            for f in found {
                let outcome = match &group {
                    Ok(()) => KillOutcome::Signalled,
                    Err(why) => KillOutcome::Failed(why.clone()),
                };
                record(&mut kills, f, outcome);
            }
        }
        if !any || Instant::now() >= end {
            break;
        }
        std::thread::sleep(KILL_PASS);
    }
    (kills, errors)
}

/// `pid`'s command line and the mark it carries that `mark` matches: its environment mark,
/// or the mark of one of `markers` it holds a descriptor on.
fn carries(
    scan: &mut os::Scanner,
    pid: i32,
    mark: &str,
    markers: &[&TaskMark],
) -> Option<(String, String)> {
    let (cmd, env_mark) = scan.cmd_and_mark(pid);
    if let Some(m) = env_mark.filter(|m| matches(m, mark)) {
        return Some((cmd, m));
    }
    if markers.is_empty() {
        return None;
    }
    let files = os::open_files(pid)?;
    markers
        .iter()
        .find(|m| files.iter().any(|(_, _, id)| *id == m.id))
        .map(|m| (cmd, m.mark.clone()))
}

/// Whether `pid` is a child of this process still running Fusor's own executable, a fork
/// that has not executed yet, or a grandchild through such a fork (a guard before it is
/// registered). Read before its descriptors (Task 12 review B1).
fn runs_fusor(pid: i32, info: &Info) -> bool {
    static OWN_EXE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    let me = getpid().as_raw_nonzero().get();
    let own = OWN_EXE.get_or_init(|| os::exe(me));
    let fusor = |p: i32| own.is_some() && os::exe(p) == *own;
    if info.ppid == me {
        return fusor(pid);
    }
    // A grandchild through a fork that has not executed either: a guard before it is
    // registered, whose parent is the intermediate child.
    fusor(pid) && fusor(info.ppid) && os::info(info.ppid).is_some_and(|p| p.ppid == me && !p.zombie)
}

// The limit of the own-fork rule (`runs_fusor` with `unmarked_fork`): it judges a process by
// its parent, its executable and its two marks, so a direct child of Fusor that drops both
// marks (scrubs `FUSOR_TASK` and closes the marker descriptor) and then executes the Fusor
// binary itself is skipped as an unexecuted fork: never killed and never reported. That is
// outside what Ruling 73 guarantees, which covers processes that keep a mark; a process that
// drops both marks is unmarked by design, and the sandbox (plan 2) is what confines one that
// sets out to evade the reaper. Where the mark has a cgroup (Ruling S26), the skip never
// applies to a process in it: that process is the task's, whatever it holds.

/// Whether a scan of `markers` skips a process at `place` as an unexecuted fork of Fusor
/// (`fusor_fork`, from [`runs_fusor`]), per Ruling S26. Never one in a scanned mark's cgroup:
/// that process is the task's, whatever it holds. Always one in another task's cgroup: Fusor's
/// fork for that task's command joins its cgroup before its exec, still holding every
/// descriptor Fusor has open, a scanned mark's marker among them, and it is neither reported
/// for the scanned marks nor makes their scan unclean. Elsewhere, one that carries no mark of
/// its own ([`unmarked_fork`]).
fn skips_fork(
    fusor_fork: bool,
    place: &Place<'_>,
    env_mark: Option<&str>,
    files: &[(i32, Option<std::path::PathBuf>, FileId)],
    markers: &[&TaskMark],
) -> bool {
    fusor_fork
        && match place {
            Place::Scanned(_) => false,
            Place::Other(_) => true,
            Place::Outside | Place::Unknown => unmarked_fork(env_mark, files, markers),
        }
}

/// Whether a fork [`runs_fusor`] found carries no mark of its own: no environment mark, and no
/// marker (of `markers`, or any, when none are given) on [`MARK_FD`]. Such a fork holds every
/// descriptor Fusor had open, any task's marker among them, until its exec closes them, so it
/// is not a task process. A task command installs its marker on `MARK_FD` before its exec, so
/// a task's own fork is never skipped.
fn unmarked_fork(
    env_mark: Option<&str>,
    files: &[(i32, Option<std::path::PathBuf>, FileId)],
    markers: &[&TaskMark],
) -> bool {
    env_mark.is_none()
        && !files.iter().any(|(fd, _, id)| {
            *fd == MARK_FD && (markers.is_empty() || markers.iter().any(|m| m.id == *id))
        })
}

/// The working directory of process `pid` (tests).
#[cfg(test)]
pub(crate) fn cwd_of(pid: i32) -> Option<std::path::PathBuf> {
    os::cwd(pid)
}

/// `pid`'s parent and whether it shows the guard fingerprint (tests).
#[cfg(test)]
pub(crate) fn parent_and_guard_of(pid: Pid) -> Option<(i32, bool)> {
    os::info(pid.as_raw_nonzero().get()).map(|i| (i.ppid, i.guard))
}

/// Fusor's own pid and its live guards.
fn skipped() -> HashSet<i32> {
    let mut skip = live_guards();
    skip.insert(getpid().as_raw_nonzero().get());
    skip
}

/// The value of `MARK_VAR` among `NAME=value` entries: the first, as `getenv` finds it.
fn mark_in<'a>(mut entries: impl Iterator<Item = &'a [u8]>) -> Option<String> {
    let prefix = format!("{MARK_VAR}=");
    entries
        .find_map(|e| e.strip_prefix(prefix.as_bytes()))
        .map(|v| String::from_utf8_lossy(v).into_owned())
}

/// `PF_EXITING` in the flags of `/proc/<pid>/stat` (field 9): set as `do_exit` begins.
#[cfg(any(target_os = "linux", test))]
const PF_EXITING: u64 = 0x4;

/// The [`Info`] of a Linux `/proc/<pid>/stat` line for a process owned by `uid`. A process
/// flagged `PF_EXITING` counts as gone like a zombie: once past `exit_mm` it has no memory
/// map, so Linux makes its `/proc/<pid>/fd` root's and it cannot be read, though it is not
/// a zombie yet (PR #45's Ubuntu CI failure). A live process never has the flag, so one that
/// cannot be read still counts as unreadable (Rulings 73 and 87).
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &str, uid: u32) -> Option<Info> {
    // `pid (comm) state ppid pgrp session ...`: comm is any name the process chose, spaces
    // and parentheses included, so it ends at the last `)`.
    let (head, rest) = stat.split_at(stat.rfind(')')?);
    let (pid, comm) = head.split_once(" (")?;
    let pid: i32 = pid.trim().parse().ok()?;
    let fields: Vec<&str> = rest[1..].split_whitespace().collect();
    let state = *fields.first()?;
    let flags: u64 = fields.get(6)?.parse().ok()?;
    let pgrp: i32 = fields.get(2)?.parse().ok()?;
    let session: i32 = fields.get(3)?.parse().ok()?;
    Some(Info {
        start: fields.get(19)?.parse().ok()?,
        uid,
        zombie: state == "Z" || state == "X" || flags & PF_EXITING != 0,
        ppid: fields.get(1)?.parse().ok()?,
        guard: comm.as_bytes() == crate::guard::GUARD_NAME.to_bytes()
            && session == pid
            && pgrp == pid,
        pgrp,
    })
}

/// What a scan needs to know of a process before reading anything else.
struct Info {
    /// When it started, in a unit fixed per platform.
    start: u64,
    uid: u32,
    /// Whether it has exited or is exiting: a zombie, or (Linux) flagged `PF_EXITING`.
    zombie: bool,
    /// Its parent's pid.
    ppid: i32,
    /// Whether it shows a guard's fingerprint (Linux): comm `task-guard`, and the leader of
    /// its own session and group, as [`crate::guard`] makes it.
    guard: bool,
    /// Its process group (Linux).
    pgrp: i32,
}

#[cfg(target_os = "macos")]
mod os {
    //! `proc_listallpids`, `proc_pidinfo`, `proc_pidfdinfo` and `sysctl(KERN_PROCARGS2)`.

    use std::ffi::CStr;
    use std::mem::{size_of, zeroed};
    use std::path::PathBuf;

    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{FileId, Info, KillOutcome, mark_in};

    /// `PROC_PIDFDVNODEPATHINFO` from `<sys/proc_info.h>`, which `libc` lacks.
    const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
    /// `SZOMB` from `<sys/proc.h>`.
    const SZOMB: u32 = 5;

    /// `struct proc_fileinfo` from `<sys/proc_info.h>`.
    #[repr(C)]
    struct ProcFileinfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: libc::off_t,
        fi_type: i32,
        fi_guardflags: u32,
    }

    /// `struct vnode_fdinfowithpath` from `<sys/proc_info.h>`.
    #[repr(C)]
    struct VnodeFdinfoWithPath {
        pfi: ProcFileinfo,
        pvip: libc::vnode_info_path,
    }

    pub(super) fn all_pids() -> Vec<i32> {
        // SAFETY: a null buffer asks for the count.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        // Room for processes started since.
        let mut pids = vec![0i32; n as usize + 256];
        let bytes = (pids.len() * size_of::<i32>()) as libc::c_int;
        // SAFETY: the buffer holds `bytes` bytes.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if n <= 0 {
            return Vec::new();
        }
        pids.truncate(n as usize);
        pids.retain(|&p| p > 0);
        pids
    }

    fn bsdinfo(pid: i32) -> Option<libc::proc_bsdinfo> {
        // SAFETY: proc_pidinfo writes at most the size given.
        let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        (n == size).then_some(info)
    }

    /// Start time in microseconds since the epoch, owner, state and parent.
    pub(super) fn info(pid: i32) -> Option<Info> {
        let i = bsdinfo(pid)?;
        Some(Info {
            start: i.pbi_start_tvsec * 1_000_000 + i.pbi_start_tvusec,
            uid: i.pbi_uid,
            zombie: i.pbi_status == SZOMB,
            ppid: i.pbi_ppid as i32,
            // macOS never judges a process by its place in the tree.
            guard: false,
            pgrp: 0,
        })
    }

    /// The path of the executable `pid` runs (`proc_pidpath`).
    pub(super) fn exe(pid: i32) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer holds the size given.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(buf)
    }

    fn path_of(raw: &[[libc::c_char; 32]; 32]) -> Option<PathBuf> {
        // SAFETY: the array is MAXPATHLEN bytes, NUL-terminated by the kernel.
        let flat: &[libc::c_char; 1024] = unsafe { &*(raw as *const _ as *const _) };
        let bytes: &[u8] = unsafe { &*(flat as *const [libc::c_char] as *const [u8]) };
        let s = CStr::from_bytes_until_nul(bytes).ok()?.to_str().ok()?;
        (!s.is_empty()).then(|| PathBuf::from(s))
    }

    /// The working directory of `pid`.
    pub(super) fn cwd(pid: i32) -> Option<PathBuf> {
        // SAFETY: proc_pidinfo writes at most the size given.
        let mut vp: libc::proc_vnodepathinfo = unsafe { zeroed() };
        let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&raw mut vp).cast(),
                size,
            )
        };
        if n != size {
            return None;
        }
        path_of(&vp.pvi_cdir.vip_path)
    }

    /// The files `pid` holds open: each vnode descriptor's path and identity, or `None` when
    /// the kernel refuses to list them.
    pub(super) fn open_files(pid: i32) -> Option<Vec<(i32, Option<PathBuf>, FileId)>> {
        // SAFETY: errno is this thread's; a null buffer asks for the size.
        let need = unsafe {
            *libc::__error() = 0;
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
        };
        if need <= 0 {
            let refused = std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            return (!refused).then(Vec::new);
        }
        let per = size_of::<libc::proc_fdinfo>();
        let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(need as usize / per + 32);
        let cap = (fds.capacity() * per) as libc::c_int;
        // SAFETY: the buffer holds `cap` bytes.
        let got = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), cap)
        };
        if got <= 0 {
            return Some(Vec::new());
        }
        // SAFETY: the kernel filled `got` bytes of whole entries.
        unsafe { fds.set_len(got as usize / per) };
        let files = fds
            .iter()
            .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
            .filter_map(|f| {
                // SAFETY: proc_pidfdinfo writes at most the size given.
                let mut info: VnodeFdinfoWithPath = unsafe { zeroed() };
                let size = size_of::<VnodeFdinfoWithPath>() as libc::c_int;
                let n = unsafe {
                    libc::proc_pidfdinfo(
                        pid,
                        f.proc_fd,
                        PROC_PIDFDVNODEPATHINFO,
                        (&raw mut info).cast(),
                        size,
                    )
                };
                (n == size).then(|| {
                    let st = &info.pvip.vip_vi.vi_stat;
                    let id = FileId {
                        dev: u64::from(st.vst_dev),
                        ino: st.vst_ino,
                    };
                    (f.proc_fd, path_of(&info.pvip.vip_path), id)
                })
            })
            .collect();
        Some(files)
    }

    /// A start time as wall-clock time.
    pub(super) fn start_wall(start: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_micros(start)
    }

    /// Sends `SIGKILL` to `pid` if `check` still holds just before. macOS has no pidfd, so a
    /// pid reused between the check and the signal is not excluded; the check narrows that to
    /// microseconds.
    pub(super) fn kill_if(pid: i32, check: impl FnOnce() -> bool) -> KillOutcome {
        if !check() {
            return KillOutcome::Skipped;
        }
        // SAFETY: a signal to a process we just checked.
        if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
            return KillOutcome::Signalled;
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::ESRCH) => KillOutcome::Skipped,
            _ => KillOutcome::Failed(e.to_string()),
        }
    }

    /// One scan's reads, with the buffer for process arguments reused across processes.
    pub(super) struct Scanner {
        args: Vec<u8>,
    }

    impl Scanner {
        pub(super) fn new() -> Self {
            Self { args: Vec::new() }
        }

        /// `pid`'s `KERN_PROCARGS2` block: argc, the executable path, argv and the
        /// environment it was started with.
        fn procargs(&mut self, pid: i32) -> Option<&[u8]> {
            if self.args.is_empty() {
                let mut max: libc::c_int = 0;
                let mut len = size_of::<libc::c_int>();
                let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
                // SAFETY: sysctl into a local of the size given.
                let r = unsafe {
                    libc::sysctl(
                        mib.as_mut_ptr(),
                        2,
                        (&raw mut max).cast(),
                        &mut len,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                let max = if r == 0 && max > 0 {
                    max as usize
                } else {
                    1 << 20
                };
                self.args = vec![0; max];
            }
            let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
            let mut len = self.args.len();
            // SAFETY: sysctl writes at most `len` bytes into the buffer.
            let r = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    3,
                    self.args.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (r == 0 && len >= size_of::<libc::c_int>()).then(|| &self.args[..len])
        }

        /// `pid`'s argv and environment mark.
        fn args_and_mark(&mut self, pid: i32) -> Option<(Vec<String>, Option<String>)> {
            let block = self.procargs(pid)?;
            let argc = i32::from_ne_bytes(block[..4].try_into().ok()?).max(0) as usize;
            let rest = &block[4..];
            // The executable path, then NUL padding, then argv and the environment.
            let exe_end = rest.iter().position(|&b| b == 0)?;
            let start = rest[exe_end..].iter().position(|&b| b != 0)? + exe_end;
            let mut strings = rest[start..].split(|&b| b == 0);
            let argv: Vec<String> = strings
                .by_ref()
                .take(argc)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            let mark = mark_in(strings.take_while(|s| !s.is_empty()));
            Some((argv, mark))
        }

        /// `pid`'s command line (or name) and its environment mark.
        pub(super) fn cmd_and_mark(&mut self, pid: i32) -> (String, Option<String>) {
            let (argv, mark) = self.args_and_mark(pid).unwrap_or_default();
            if !argv.is_empty() {
                return (argv.join(" "), mark);
            }
            let comm = bsdinfo(pid)
                .map(|info| {
                    // SAFETY: pbi_comm is NUL-terminated by the kernel.
                    let c = unsafe { CStr::from_ptr(info.pbi_comm.as_ptr()) };
                    c.to_string_lossy().into_owned()
                })
                .unwrap_or_default();
            (comm, mark)
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    //! `/proc`, and pidfds for the kill.

    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{FileId, Info, KillOutcome, mark_in};

    pub(super) fn all_pids() -> Vec<i32> {
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|&p: &i32| p > 0)
            .collect()
    }

    /// Start time in clock ticks since boot (field 22 of `stat`), owner and state.
    pub(super) fn info(pid: i32) -> Option<Info> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        super::parse_stat(&stat, uid)
    }

    /// The identity (device and inode) of the executable `pid` runs.
    pub(super) fn exe(pid: i32) -> Option<Vec<u8>> {
        let m = std::fs::metadata(format!("/proc/{pid}/exe")).ok()?;
        Some(format!("{}:{}", m.dev(), m.ino()).into_bytes())
    }

    /// The working directory of `pid`.
    pub(super) fn cwd(pid: i32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    /// The files `pid` holds open: each descriptor's link text and the identity of what it
    /// names, read by `stat` through the descriptor's link.
    /// `None` when the descriptors cannot be listed: a non-dumpable process, or one that has
    /// exited (callers tell the two apart by its start time).
    pub(super) fn open_files(pid: i32) -> Option<Vec<(i32, Option<PathBuf>, FileId)>> {
        let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let files = fds
            .filter_map(Result::ok)
            .filter_map(|e| {
                let fd = e.file_name().to_str()?.parse().ok()?;
                let m = std::fs::metadata(e.path()).ok()?;
                Some((fd, std::fs::read_link(e.path()).ok(), FileId::of(&m)))
            })
            .collect();
        Some(files)
    }

    /// A start time in clock ticks since boot as wall-clock time, from the boot time in
    /// `/proc/stat`.
    pub(super) fn start_wall(start: u64) -> SystemTime {
        let btime: u64 = std::fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
            })
            .unwrap_or(0);
        // SAFETY: sysconf only reads a configuration value.
        let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
            .ok()
            .filter(|&h| h > 0)
            .unwrap_or(100);
        UNIX_EPOCH + Duration::from_secs(btime) + Duration::from_millis(start * 1000 / hz)
    }

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    /// Sends `SIGKILL` to `pid` if `check` still holds. With a pidfd open first, the check and
    /// the signal reach the same process even if the pid is reused in between. Without
    /// `pidfd_open` (kernels before 5.3) the signal goes by pid straight after the check.
    pub(super) fn kill_if(pid: i32, check: impl FnOnce() -> bool) -> KillOutcome {
        let failed = |e: std::io::Error| match e.raw_os_error() {
            Some(libc::ESRCH) => KillOutcome::Skipped,
            _ => KillOutcome::Failed(e.to_string()),
        };
        let by_pid = || {
            // SAFETY: a signal to a process we just checked.
            if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
                KillOutcome::Signalled
            } else {
                failed(std::io::Error::last_os_error())
            }
        };
        // SAFETY: pidfd_open takes a pid and flags and returns a descriptor we own.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
        if pidfd < 0 {
            if errno() == libc::ESRCH {
                return KillOutcome::Skipped;
            }
            return if check() {
                by_pid()
            } else {
                KillOutcome::Skipped
            };
        }
        let pidfd = pidfd as libc::c_int;
        let outcome = if !check() {
            KillOutcome::Skipped
        } else {
            // SAFETY: a signal through the pidfd we hold, with no siginfo.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0 as libc::c_uint,
                )
            };
            if r == 0 {
                KillOutcome::Signalled
            } else if errno() == libc::ENOSYS {
                by_pid()
            } else {
                failed(std::io::Error::last_os_error())
            }
        };
        // SAFETY: closing the pidfd we opened.
        unsafe { libc::close(pidfd) };
        outcome
    }

    pub(super) struct Scanner;

    impl Scanner {
        pub(super) fn new() -> Self {
            Self
        }

        /// `pid`'s command line (or name) and its environment mark.
        pub(super) fn cmd_and_mark(&mut self, pid: i32) -> (String, Option<String>) {
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let mut cmd = cmdline
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ");
            if cmd.is_empty() {
                cmd = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                    .unwrap_or_default()
                    .trim_end()
                    .to_string();
            }
            let mark = std::fs::read(format!("/proc/{pid}/environ"))
                .ok()
                .and_then(|env| mark_in(env.split(|&b| b == 0)));
            (cmd, mark)
        }
    }
}

#[cfg(test)]
mod tests {
    /// `comm` is any 16 bytes the process chose, spaces and parentheses included: the fields
    /// after it are found from the last `)`, so a name cannot forge its state or parent.
    #[test]
    fn stat_parses_past_a_hostile_comm() {
        let tail = "S 17 4242 4242 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 98765 0 0";
        for comm in ["a) Z 1 1 1 0", ") R 1 (", "))))", "x y z", "((", "1) X 0"] {
            let line = format!("4242 ({comm}) {tail}");
            let i = super::parse_stat(&line, 1000).unwrap_or_else(|| panic!("{comm:?}"));
            assert_eq!((i.ppid, i.start, i.zombie), (17, 98765, false), "{comm:?}");
        }
        // A line cut short, or a parent that is not a number, says nothing.
        assert!(super::parse_stat("4242 (sh) S 17", 1000).is_none());
        assert!(super::parse_stat("4242 (sh) S x 4242", 1000).is_none());
        assert!(super::parse_stat("4242 sh S 17 4242", 1000).is_none());
    }

    /// A process table: `(pid, ppid, zombie)`, every process started at the same time and
    /// none a guard; a pid not listed cannot be read.
    fn table(rows: &[(i32, i32, bool)]) -> impl Fn(i32) -> Option<super::Proc> + '_ {
        move |p| {
            rows.iter()
                .find(|(c, _, _)| *c == p)
                .map(|&(_, ppid, zombie)| super::Proc {
                    ppid,
                    zombie,
                    start: 0,
                    guard: false,
                    pgrp: 0,
                })
        }
    }

    const ME: i32 = 100;

    /// init (1) -> 10 (a login shell, under `systemd --user` at 5) -> 50 (a script or test
    /// binary) -> 100 (this Fusor). Other trees hang off 1 and 5.
    const TREE: [(i32, i32, bool); 4] = [
        (5, 1, false),
        (10, 5, false),
        (50, 10, false),
        (ME, 50, false),
    ];

    fn judge(procs: &dyn Fn(i32) -> Option<super::Proc>, pid: i32) -> bool {
        let chain = super::fusor_chain(ME, procs);
        super::may_be_task(pid, ME, chain.as_deref(), procs, None)
    }

    fn counts(rows: &[(i32, i32, bool)], pid: i32) -> bool {
        let mut all = TREE.to_vec();
        all.extend_from_slice(rows);
        judge(&table(&all), pid)
    }

    #[test]
    fn a_descendant_of_this_fusor_counts() {
        assert!(counts(&[(200, ME, false), (300, 200, false)], 300));
        assert!(counts(&[(200, ME, false)], 200));
    }

    #[test]
    fn a_sibling_fusor_under_the_same_parent_does_not_count() {
        // Another `fusor -p` started by the same script or test binary (PR #57's CI).
        assert!(!counts(&[(101, 50, false)], 101));
        assert!(!counts(&[(101, 50, false), (102, 101, false)], 102));
    }

    #[test]
    fn a_possible_orphan_of_a_task_counts() {
        // Reparented to init, or to a subreaper among Fusor's ancestors.
        assert!(counts(&[(400, 1, false)], 400));
        assert!(counts(&[(401, 5, false)], 401));
        assert!(counts(&[(402, 10, false)], 402));
    }

    #[test]
    fn a_parent_outside_the_pid_namespace_does_not_count() {
        // Reparenting stays inside the namespace, so ppid 0 (a `docker exec`'d process) is
        // never a task's orphan (PR #58 review m2).
        assert!(!counts(&[(403, 0, false)], 403));
    }

    #[test]
    fn the_pid_1_clause_counts_an_orphan_on_its_own() {
        // A Fusor whose parent is outside the pid namespace (`docker exec fusor`) has no
        // ancestor chain: only the pid-1 clause counts an orphan under init (review m5).
        let rows = [
            (ME, 0, false),
            (400, 1, false),
            (600, 1, false),
            (601, 600, false),
        ];
        let procs = table(&rows);
        assert_eq!(super::fusor_chain(ME, &procs), Some(vec![]));
        assert!(judge(&procs, 400));
        assert!(!judge(&procs, 601));
    }

    #[test]
    fn fusors_own_parent_wins_over_the_pid_1_clause() {
        // Fusor started by init (a container's entry point): its siblings under init are
        // unrelated, the gap the ruling accepts (review m3).
        let rows = [(ME, 1, false), (101, 1, false), (200, ME, false)];
        let procs = table(&rows);
        assert!(!judge(&procs, 101));
        assert!(judge(&procs, 200));
    }

    #[test]
    fn under_init_as_fusors_parent_only_fusors_own_group_is_unrelated() {
        // Fusor started by init (a container's entry script, `nohup fusor -p &` once its
        // shell exits): a child of init in Fusor's process group is an entry-script sibling;
        // one in another group may be a task's orphan, since task processes run in their own
        // groups (PR #58 re-check).
        let row = |pid, ppid, pgrp| {
            (
                pid,
                super::Proc {
                    ppid,
                    zombie: false,
                    start: 0,
                    guard: false,
                    pgrp,
                },
            )
        };
        let rows = [
            row(ME, 1, 77),
            row(101, 1, 77),
            row(102, 1, 88),
            row(200, ME, 200),
        ];
        let procs = lookup(&rows);
        assert!(!judge(&procs, 101), "a sibling in Fusor's group");
        assert!(judge(&procs, 102), "an orphan in another group");
        assert!(judge(&procs, 200), "a descendant");
        // Fusor's own group cannot be read: undecided, so it counts.
        let rows = [row(101, 1, 77)];
        let chain = [1];
        assert!(super::may_be_task(
            101,
            ME,
            Some(&chain),
            &lookup(&rows),
            None
        ));
    }

    #[test]
    fn a_process_of_an_unrelated_tree_does_not_count() {
        // 600 under 1, 700 under the user manager at 5: neither is a possible orphan (their
        // parents are not where an orphan lands), and neither descends from Fusor.
        assert!(!counts(&[(600, 1, false), (601, 600, false)], 601));
        assert!(!counts(&[(700, 5, false), (701, 700, false)], 701));
    }

    #[test]
    fn a_zombie_does_not_count() {
        assert!(!counts(&[(200, ME, true)], 200));
        assert!(!counts(&[(400, 1, true)], 400));
    }

    /// Review Focus 12: with cgroups, membership of the scanned marks' cgroups decides
    /// (Ruling S26), whatever the process's place in the tree.
    #[test]
    fn may_be_task_is_cgroup_membership_when_available() {
        let mut all = TREE.to_vec();
        // An orphan under init, a descendant of this Fusor, and a sibling of it.
        all.extend_from_slice(&[(200, 1, false), (300, ME, false), (400, 50, false)]);
        let procs = table(&all);
        let chain = super::fusor_chain(ME, &procs);
        let with = |pid, member| super::may_be_task(pid, ME, chain.as_deref(), &procs, member);
        // Plan 1's rule counts the orphan under init; outside the cgroups it is not the
        // task's, and neither is a descendant of this Fusor.
        assert!(with(200, None));
        assert!(!with(200, Some(false)));
        assert!(!with(300, Some(false)));
        // In a scanned mark's cgroup it is the task's wherever it hangs: as a sibling of
        // this Fusor, or with no readable place at all.
        assert!(!with(400, None));
        assert!(with(400, Some(true)));
        assert!(with(200, Some(true)));
        assert!(with(999, Some(true)));
        // Even with this Fusor's own chain unread, which otherwise counts everything.
        assert!(!super::may_be_task(200, ME, None, &procs, Some(false)));
    }

    /// Without cgroups (`None`), plan 1's rule decides, as the tests above pin through
    /// `judge`.
    #[test]
    fn may_be_task_falls_back_without_cgroups() {
        assert!(counts(&[(200, 1, false)], 200));
        assert!(counts(&[(200, ME, false)], 200));
        assert!(!counts(&[(400, 50, false)], 400));
        assert!(!counts(&[(400, 1, true)], 400));
        assert!(super::may_be_task(200, ME, None, &table(&[]), None));
    }

    /// Rows with each process's start time and whether its stat shows the guard fingerprint.
    fn full(rows: &[(i32, i32, u64, bool)]) -> Vec<(i32, super::Proc)> {
        let mut all: Vec<(i32, super::Proc)> = TREE
            .iter()
            .map(|&(p, pp, z)| {
                (
                    p,
                    super::Proc {
                        ppid: pp,
                        zombie: z,
                        start: 0,
                        guard: false,
                        pgrp: 0,
                    },
                )
            })
            .collect();
        all.extend(rows.iter().map(|&(p, ppid, start, guard)| {
            (
                p,
                super::Proc {
                    ppid,
                    zombie: false,
                    start,
                    guard,
                    pgrp: 0,
                },
            )
        }));
        all
    }

    fn lookup(rows: &[(i32, super::Proc)]) -> impl Fn(i32) -> Option<super::Proc> + '_ {
        move |p| rows.iter().find(|(c, _)| *c == p).map(|(_, x)| *x)
    }

    #[test]
    fn another_fusors_guard_does_not_count() {
        // A guard is forked from a non-dumpable Fusor and double-forked, so it is unreadable
        // and lands under init: only its fingerprint (comm `task-guard`, session and group
        // leader) tells it from a task's orphan (PR #58 review M1).
        let rows = full(&[(400, 1, 0, true), (401, 1, 0, false)]);
        assert!(!judge(&lookup(&rows), 400));
        assert!(
            judge(&lookup(&rows), 401),
            "a non-guard orphan still counts"
        );
    }

    #[test]
    fn stat_shows_the_guard_fingerprint_only_for_a_session_and_group_leader() {
        let line = |pid: i32, comm: &str, pgrp: i32, sid: i32| {
            format!(
                "{pid} ({comm}) S 1 {pgrp} {sid} 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 98765 0 0"
            )
        };
        let guard = |l: String| super::parse_stat(&l, 1000).unwrap().guard;
        assert!(guard(line(4242, "task-guard", 4242, 4242)));
        assert!(
            !guard(line(4242, "task-guard", 4242, 77)),
            "not a session leader"
        );
        assert!(
            !guard(line(4242, "task-guard", 77, 4242)),
            "not a group leader"
        );
        assert!(!guard(line(4242, "task-guardx", 4242, 4242)));
        assert!(!guard(line(4242, "sh", 4242, 4242)));
        // A comm that holds the name and a parenthesis is not the name.
        assert!(!guard(line(4242, "task-guard) S", 4242, 4242)));
    }

    #[test]
    fn a_parent_younger_than_its_child_is_a_reused_pid() {
        // 900's parent pid 901 was reused by a process started after 900 (the real parent
        // exited): its line says nothing, so 900 counts (review m4).
        let rows = full(&[
            (900, 901, 100, false),
            (901, 600, 200, false),
            (600, 1, 0, false),
        ]);
        assert!(judge(&lookup(&rows), 900));
        // An older parent of the same shape is followed: an unrelated tree.
        let rows = full(&[
            (900, 901, 300, false),
            (901, 600, 200, false),
            (600, 1, 0, false),
        ]);
        assert!(!judge(&lookup(&rows), 900));
    }

    #[test]
    fn an_ancestor_that_vanishes_mid_walk_is_read_again() {
        // 902's stat is unreadable on the first look only (it was exiting, or reparenting
        // moved its child): the second look follows it to Fusor's own parent (review m4).
        use std::cell::Cell;
        let first = Cell::new(true);
        let rows = full(&[(903, 902, 0, false), (902, 50, 0, false)]);
        let procs = |p: i32| {
            if p == 902 && first.replace(false) {
                return None;
            }
            lookup(&rows)(p)
        };
        assert!(!judge(&procs, 903));
    }

    #[test]
    fn a_later_judgement_that_counts_wins_a_merge() {
        // Pass 1 judges U under an unrelated parent; killing that parent reparents U to init,
        // and pass 2 counts it: the merged record counts (PR #58 review M2).
        let unrelated = counts(&[(600, 1, false), (601, 600, false)], 601);
        let orphaned = counts(&[(601, 1, false)], 601);
        assert!(!unrelated && orphaned);
        let pid = rustix::process::Pid::from_raw(601).unwrap();
        let at = std::time::SystemTime::UNIX_EPOCH;
        let u = |may_be_task| super::Unreadable {
            pid,
            start: at,
            may_be_task,
        };
        let mut list = Vec::new();
        super::merge_unreadable(&mut list, u(unrelated));
        super::merge_unreadable(&mut list, u(orphaned));
        assert_eq!(list, vec![u(true)]);
        super::merge_unreadable(&mut list, u(false));
        assert_eq!(list, vec![u(true)], "a later negative never clears it");
        // Another process given the same pid later is its own record.
        let later = super::Unreadable {
            pid,
            start: at + std::time::Duration::from_secs(1),
            may_be_task: false,
        };
        super::merge_unreadable(&mut list, later.clone());
        assert_eq!(list, vec![u(true), later]);
    }

    #[test]
    fn what_cannot_be_decided_counts() {
        // The process's own stat cannot be read, a parent's cannot, a loop, the bound.
        assert!(counts(&[], 800));
        assert!(counts(&[(801, 802, false)], 801));
        assert!(counts(&[(803, 804, false), (804, 803, false)], 803));
        let long: Vec<(i32, i32, bool)> = (1000..1000 + super::ANCESTRY_BOUND as i32 + 10)
            .map(|p| (p, p + 1, false))
            .collect();
        assert!(counts(&long, 1000));
    }

    #[test]
    fn an_unreadable_fusor_chain_counts_everything() {
        let rows = [(ME, 50, false), (101, 50, false)];
        let procs = table(&rows);
        assert_eq!(
            super::fusor_chain(ME, &procs),
            None,
            "50's parent cannot be read"
        );
        assert!(super::may_be_task(101, ME, None, &procs, None));
        // A loop in Fusor's own chain is undecidable too.
        let rows = [(ME, 50, false), (50, 60, false), (60, 50, false)];
        assert_eq!(super::fusor_chain(ME, &table(&rows)), None);
    }

    /// Where [`nondumpable_helper`] writes its pid; set only in the helper's own process.
    #[cfg(target_os = "linux")]
    const HELPER_PIDFILE: &str = "FUSOR_REAP_TEST_NONDUMPABLE_PIDFILE";

    /// Run as its own process by the test below: makes itself non-dumpable, as Fusor does,
    /// writes its pid and waits to be killed. Without the variable it does nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn nondumpable_helper() {
        let Some(file) = std::env::var_os(HELPER_PIDFILE) else {
            return;
        };
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .unwrap();
        let file = std::path::PathBuf::from(file);
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, std::process::id().to_string()).unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(120));
    }

    /// Over the real `/proc`: with a shell standing in for Fusor, a non-dumpable process that
    /// shell started counts, and a non-dumpable sibling of it (started by the same parent,
    /// as PR #57's parallel tests start their `fusor` processes) does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_dumpable_process_is_judged_by_its_place_in_the_tree() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let args = ["--exact", "reap::tests::nondumpable_helper", "--nocapture"];
        // The stand-in Fusor: a shell whose own child is a non-dumpable helper.
        let mut fusor = Command::new("sh")
            .arg("-c")
            .arg("\"$0\" \"$@\" & wait")
            .arg(&exe)
            .args(args)
            .env(HELPER_PIDFILE, dir.path().join("descendant"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        // Its sibling: a non-dumpable helper this test starts directly.
        let mut sibling = Command::new(&exe)
            .args(args)
            .env(HELPER_PIDFILE, dir.path().join("sibling"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid_in = |name: &str| -> i32 {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                if let Ok(t) = std::fs::read_to_string(dir.path().join(name)) {
                    return t.trim().parse().unwrap();
                }
                assert!(Instant::now() < end, "the {name} helper never started");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let (descendant, sib) = (pid_in("descendant"), pid_in("sibling"));
        let me = fusor.id() as i32;
        let chain = super::fusor_chain(me, &super::os_proc);
        let judged = (
            super::may_be_task(descendant, me, chain.as_deref(), &super::os_proc, None),
            super::may_be_task(sib, me, chain.as_deref(), &super::os_proc, None),
            // The premise: neither's files can be read, except by root.
            super::os::open_files(descendant).is_none(),
            super::os::open_files(sib).is_none(),
        );
        let _ = rustix::process::kill_process_group(
            rustix::process::Pid::from_raw(me).unwrap(),
            rustix::process::Signal::KILL,
        );
        let _ = sibling.kill();
        let _ = fusor.wait();
        let _ = sibling.wait();
        assert!(chain.is_some(), "the stand-in's own chain is readable");
        assert!(judged.0, "the stand-in's non-dumpable child counts");
        assert!(!judged.1, "its non-dumpable sibling does not");
        if !rustix::process::geteuid().is_root() {
            assert!(judged.2 && judged.3, "both are unreadable: {judged:?}");
        }
    }

    /// A process past `exit_mm` but not yet a zombie has no memory map, so Linux makes its
    /// `/proc/<pid>/fd` root's and it cannot be read; it is exiting, flagged `PF_EXITING`,
    /// and counts as gone like a zombie (PR #45's Ubuntu CI failure). A live process that
    /// cannot be read is not exiting and still counts as unreadable.
    #[test]
    fn an_exiting_process_counts_as_gone_and_a_live_one_does_not() {
        // pid (comm) state ppid pgrp session tty tpgid flags ... starttime (field 22).
        let stat = |state: &str, flags: u32| {
            format!(
                "4242 (sh (x)) {state} 17 4242 4242 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 1 0 98765 0 0"
            )
        };
        let live = super::parse_stat(&stat("S", 0x0040_0000), 1000).unwrap();
        assert!(!live.zombie);
        assert_eq!((live.start, live.uid, live.ppid), (98765, 1000, 17));
        assert!(super::parse_stat(&stat("Z", 0), 1000).unwrap().zombie);
        // PF_EXITING (0x4) while still running or in disk sleep.
        assert!(
            super::parse_stat(&stat("R", 0x0040_0004), 1000)
                .unwrap()
                .zombie
        );
        assert!(super::parse_stat(&stat("D", 0x4), 1000).unwrap().zombie);
    }

    use super::*;

    #[test]
    fn a_mark_matches_exactly_or_by_session_prefix() {
        assert!(matches("s/t1", "s/t1"));
        assert!(!matches("s/t10", "s/t1"));
        assert!(!matches("s/t1", "s/t10"));
        assert!(matches("s/g3", "s/"));
        assert!(matches("s/t1", "s/"));
        assert!(!matches("s2/t1", "s/"));
        assert!(!matches("s", "s/"));
    }

    #[test]
    fn an_empty_mark_kills_nothing() {
        assert_eq!(kill_marked("", &[]), Kills::default());
    }

    #[test]
    fn the_first_mark_in_an_environment_counts_as_getenv_reads_it() {
        let env: [&[u8]; 3] = [b"A=1", b"FUSOR_TASK=s/t1", b"FUSOR_TASK=s/t2"];
        assert_eq!(mark_in(env.into_iter()).as_deref(), Some("s/t1"));
        let none: [&[u8]; 1] = [b"FUSOR_TASKS=s/t1"];
        assert_eq!(mark_in(none.into_iter()), None);
    }

    #[test]
    fn a_kill_checks_the_process_again_first() {
        // A process that no longer passes the check is not signalled.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let skipped = os::kill_if(pid, || false);
        let alive = child.try_wait().unwrap().is_none();
        let signalled = os::kill_if(pid, || true);
        let status = child.wait().unwrap();
        assert_eq!(skipped, KillOutcome::Skipped);
        assert_eq!(signalled, KillOutcome::Signalled);
        assert!(alive, "signalled although the check failed");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
    }

    #[test]
    fn a_reused_pid_is_not_killed() {
        // The scan saw a process with another start time under this pid: no kill.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let start = os::info(pid).unwrap().start;
        let outcome = os::kill_if(pid, || {
            os::info(pid).is_some_and(|i| i.start == start.wrapping_add(1))
        });
        assert_eq!(outcome, KillOutcome::Skipped);
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(alive, "a process with another start time was killed");
    }

    /// A marker without a cgroup, as where the probe failed, in a fresh tasks root, and the
    /// root's temp dir.
    fn marker_without_cgroup(mark: &str) -> (tempfile::TempDir, TaskMark) {
        let t = tempfile::tempdir().unwrap();
        let root = TasksRoot::open(t.path()).unwrap();
        let m = TaskMark::create_in(&root, root.path(), mark, Err("no cgroup here")).unwrap();
        (t, m)
    }

    /// Ruling S26: Fusor's fork for task B's command joins B's cgroup before its exec, while it
    /// still holds task A's marker (on `MARK_FD` too, which plan 1's rule reads as A's). A
    /// scan of A skips it, so it is neither reported for A nor makes A's scan unclean. A
    /// process in A's own cgroup is never skipped, and outside every cgroup plan 1's rule
    /// stands (task 32 review, finding 1).
    #[test]
    fn a_fork_in_another_tasks_cgroup_is_skipped_whatever_marker_it_holds() {
        let (_t, a) = marker_without_cgroup("s/t1");
        let holds_a = [(MARK_FD, None, a.id)];
        let markers = [&a];
        let in_b = Place::Other(Some("s/t2".to_owned()));
        assert!(skips_fork(true, &in_b, None, &holds_a, &markers));
        assert!(skips_fork(
            true,
            &Place::Other(None),
            None,
            &holds_a,
            &markers
        ));
        // Only a fork that has not executed: a program B runs is judged as before.
        assert!(!skips_fork(false, &in_b, None, &holds_a, &markers));
        // In A's own cgroup, never skipped, even holding no mark at all.
        assert!(!skips_fork(true, &Place::Scanned(&a), None, &[], &markers));
        // Outside every cgroup, A's marker on `MARK_FD` makes it A's; without it, skipped.
        assert!(!skips_fork(true, &Place::Outside, None, &holds_a, &markers));
        assert!(skips_fork(true, &Place::Outside, None, &[], &markers));
        assert!(!skips_fork(
            true,
            &Place::Unknown,
            Some("s/t1"),
            &[],
            &markers
        ));
    }

    /// A process in no task cgroup is not known to be outside a scanned mark that has no
    /// cgroup, so the scan keeps plan 1's rule for it (`None`); only when every scanned mark
    /// has a cgroup is it known not to be theirs (task 32 review, finding 2).
    #[test]
    fn outside_every_cgroup_keeps_plan_1s_rule_for_a_mark_without_one() {
        let (_t, a) = marker_without_cgroup("s/t1");
        assert!(a.cgroup().is_none());
        assert_eq!(member(&Place::Outside, &[&a]), None);
        assert_eq!(member(&Place::Outside, &[]), None);
        assert_eq!(member(&Place::Unknown, &[&a]), None);
        assert_eq!(member(&Place::Other(None), &[&a]), Some(false));
        assert_eq!(member(&Place::Scanned(&a), &[&a]), Some(true));
    }

    /// A member of a scanned mark's cgroup is the task's whatever its uid (PR #73 bot, round
    /// 2): a task may leave a process under another uid, such as a setuid program's daemon,
    /// whose files Fusor cannot read. A scan reports it as unreadable and the task's, never
    /// leaves it out; a process of another uid that is not known to be a member still is.
    #[test]
    fn a_member_of_another_uid_is_reported_and_a_non_member_is_not() {
        let me = getpid().as_raw_nonzero().get();
        let info = os::info(me).unwrap();
        let other = info.uid.wrapping_add(1);
        let u = unreadable(me, &info, other, &Chain::Unused, Some(true))
            .expect("a member of another uid is reported");
        assert!(u.may_be_task);
        assert_eq!(
            unreadable(me, &info, other, &Chain::Unused, Some(false)),
            None
        );
        assert_eq!(unreadable(me, &info, other, &Chain::Unused, None), None);
        // Of this uid, as before.
        assert!(unreadable(me, &info, info.uid, &Chain::Unused, None).is_some());
    }

    /// A marker in a fresh tasks root, and the root's temp dir.
    fn marker(mark: &str) -> (tempfile::TempDir, TaskMark) {
        let t = tempfile::tempdir().unwrap();
        let root = TasksRoot::open(t.path()).unwrap();
        let m = TaskMark::create(&root, root.path(), mark).unwrap();
        (t, m)
    }

    /// Forks a child that puts the marker on `MARK_FD` when `install` is set and then waits
    /// to be killed; it never executes. Released with SIGKILL, since a pipe's write end would
    /// be inherited by other tests' forks.
    fn fork_holding(m: &TaskMark, install: bool) -> i32 {
        // SAFETY: the child runs only async-signal-safe calls and never returns.
        unsafe {
            let pid = libc::fork();
            if pid == 0 {
                if install {
                    libc::dup2(m.raw_fd(), MARK_FD);
                }
                loop {
                    libc::pause();
                }
            }
            assert!(pid > 0);
            pid
        }
    }

    fn release(pid: i32) {
        let mut status = 0;
        // SAFETY: SIGKILL and waitpid on our own child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, &mut status, 0);
        }
    }

    #[test]
    fn an_own_fork_holding_a_marker_before_its_exec_is_not_a_task_process() {
        let (t, m) = marker("s/t1");
        let pid = fork_holding(&m, false);
        let found = processes_in(t.path(), &[&m]);
        let mut scan = os::Scanner::new();
        let (targets, _, _) = targets(&mut scan, "s/t1", &[&m]);
        release(pid);
        assert!(
            !found
                .found
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{found:?}"
        );
        assert!(
            !targets.iter().any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{targets:?}"
        );
    }

    #[test]
    fn a_grandchild_through_an_own_fork_is_not_a_task_process() {
        let (t, m) = marker("s/t3");
        let mut p = [0; 2];
        // SAFETY: the forked processes run only async-signal-safe calls and never return.
        let (mid, g) = unsafe {
            assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
            let mid = libc::fork();
            if mid == 0 {
                let g = libc::fork();
                if g == 0 {
                    loop {
                        libc::pause();
                    }
                }
                let b = g.to_ne_bytes();
                libc::write(p[1], b.as_ptr().cast(), b.len());
                loop {
                    libc::pause();
                }
            }
            libc::close(p[1]);
            let mut b = [0u8; 4];
            assert_eq!(libc::read(p[0], b.as_mut_ptr().cast(), 4), 4);
            libc::close(p[0]);
            (mid, i32::from_ne_bytes(b))
        };
        let found = processes_in(t.path(), &[&m]);
        // SAFETY: SIGKILL to the two processes forked above; `mid` is ours to reap.
        unsafe {
            libc::kill(g, libc::SIGKILL);
            libc::kill(mid, libc::SIGKILL);
            let mut status = 0;
            libc::waitpid(mid, &mut status, 0);
        }
        let pids: Vec<i32> = found
            .found
            .iter()
            .map(|f| f.pid.as_raw_nonzero().get())
            .collect();
        assert!(!pids.contains(&g) && !pids.contains(&mid), "{found:?}");
    }

    #[test]
    fn an_own_fork_with_the_marker_on_mark_fd_is_a_task_process() {
        let (t, m) = marker("s/t2");
        let pid = fork_holding(&m, true);
        // The child installs the marker after the fork; wait until it has.
        let end = Instant::now() + Duration::from_secs(10);
        let found = loop {
            let f = processes_in(t.path(), &[&m]);
            if f.found.iter().any(|f| f.pid.as_raw_nonzero().get() == pid) || Instant::now() > end {
                break f;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        release(pid);
        let me = found
            .found
            .iter()
            .find(|f| f.pid.as_raw_nonzero().get() == pid)
            .expect("the marked fork was skipped");
        assert_eq!(me.marked.as_deref(), Some("s/t2"));
    }

    /// Per-pid test seams for `processes_in`: a hook run after a process's descriptors are
    /// read, and an environment mark to report for it (a macOS with SIP off, or Linux, shows
    /// a platform binary's environment).
    type Hook = Box<dyn FnOnce() + Send>;
    static AFTER_FILES: Mutex<Vec<(i32, std::path::PathBuf, Hook)>> = Mutex::new(Vec::new());
    static ENV_MARKS: Mutex<Vec<(i32, String)>> = Mutex::new(Vec::new());

    /// Runs the hook set for `pid` in a scan of `dir` (other tests' scans leave it).
    pub(super) fn after_files(pid: i32, dir: &Path) {
        let hook = {
            let mut v = AFTER_FILES.lock().unwrap_or_else(|e| e.into_inner());
            v.iter()
                .position(|(p, d, _)| *p == pid && d == dir)
                .map(|i| v.swap_remove(i).2)
        };
        if let Some(h) = hook {
            h();
        }
    }

    /// The mark set for `pid`, once it has executed: before its exec a fork shows Fusor's
    /// own environment, which has none.
    pub(super) fn env_mark_for(pid: i32) -> Option<String> {
        let own = os::exe(getpid().as_raw_nonzero().get());
        if os::exe(pid).is_none_or(|e| Some(e) == own) {
            return None;
        }
        ENV_MARKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(p, _)| *p == pid)
            .map(|(_, m)| m.clone())
    }

    /// Pids whose descriptors cannot be read again (a non-dumpable exec on Linux, EPERM on
    /// macOS).
    static REREAD_FAILS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

    pub(super) fn reread_fails(pid: i32) -> bool {
        REREAD_FAILS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&pid)
    }

    #[test]
    fn a_fork_that_executes_during_the_scan_is_judged_by_what_it_holds_after() {
        let (pid, found) = exec_mid_scan(false);
        assert!(
            !found
                .found
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{found:?}"
        );
    }

    #[test]
    fn a_fork_whose_descriptors_cannot_be_read_again_is_unreadable() {
        let (pid, found) = exec_mid_scan(true);
        assert!(
            found
                .unreadable
                .iter()
                .any(|u| u.pid.as_raw_nonzero().get() == pid),
            "{found:?}"
        );
    }

    /// Scans a task directory while a Fusor fork holding its marker executes between the
    /// scan's read of its descriptors and the read of its mark; with `fail_reread`, its
    /// descriptors cannot be read again after the exec. Returns the fork's pid and the scan.
    fn exec_mid_scan(fail_reread: bool) -> (i32, InDir) {
        // Another run's command: forked while Fusor holds this task's marker open, it
        // executes `sleep` with its own mark between the scan's read of its descriptors and
        // the read of its mark (PR #43's CI flake).
        let (t, m) = marker("s/t9");
        let mut p = [0; 2];
        let sleep = c"/bin/sleep";
        let args = [c"sleep".as_ptr(), c"5".as_ptr(), std::ptr::null()];
        let env = [c"FUSOR_TASK=other/g1".as_ptr(), std::ptr::null()];
        // SAFETY: the child runs only async-signal-safe calls, then executes or exits.
        let pid = unsafe {
            assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
            let pid = libc::fork();
            if pid == 0 {
                let mut b = [0u8; 1];
                libc::read(p[0], b.as_mut_ptr().cast(), 1);
                libc::execve(sleep.as_ptr(), args.as_ptr(), env.as_ptr());
                libc::_exit(127);
            }
            assert!(pid > 0);
            libc::close(p[0]);
            pid
        };
        let w = p[1];
        let own = os::exe(getpid().as_raw_nonzero().get());
        AFTER_FILES.lock().unwrap().push((
            pid,
            std::fs::canonicalize(t.path()).unwrap(),
            Box::new(move || {
                // SAFETY: a one-byte write to the pipe made above.
                unsafe { libc::write(w, [1u8].as_ptr().cast(), 1) };
                let end = Instant::now() + Duration::from_secs(10);
                // Until the child runs `sleep`: its path reads as none mid-exec.
                while os::exe(pid).is_none_or(|e| Some(e) == own) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }),
        ));
        ENV_MARKS.lock().unwrap().push((pid, "other/g1".into()));
        if fail_reread {
            REREAD_FAILS.lock().unwrap().push(pid);
        }
        let found = processes_in(t.path(), &[&m]);
        // SAFETY: closing our pipe end; SIGKILL and waitpid on our own child.
        unsafe {
            libc::close(w);
            libc::kill(pid, libc::SIGKILL);
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
        (pid, found)
    }

    #[test]
    fn a_task_mark_is_read_only_and_names_its_identity() {
        let (t, m) = marker("s/t1");
        // SAFETY: F_GETFL on a descriptor the marker owns.
        let flags = unsafe { libc::fcntl(m.raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
        let named = FileId::of(
            &std::fs::metadata(t.path().canonicalize().unwrap().join(MARK_FILE)).unwrap(),
        );
        assert_eq!(m.id(), (named.dev, named.ino));
    }

    thread_local! {
        static FORCED: std::cell::Cell<Option<FileId>> = const { std::cell::Cell::new(None) };
    }

    /// The identity this thread's test makes every file show to `TaskMark::open`.
    pub(super) fn forced_id() -> Option<FileId> {
        FORCED.with(|f| f.get())
    }

    #[test]
    fn a_stand_in_with_a_reused_inode_is_not_adopted() {
        // PR #54's Ubuntu failure: Linux reuses a freed inode number at once, so a file made
        // at the marker's path after the marker is gone can show its `(dev, ino)`. The
        // marker's birth time (or ctime), journalled with it, tells them apart.
        let (t, run, m) = sub_marker("s/t1");
        let root = TasksRoot::open(t.path()).unwrap();
        let (id, born) = (m.id(), m.born());
        drop(m);
        let path = run.join(MARK_FILE);
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, "s/t1").unwrap();
        FORCED.with(|f| {
            f.set(Some(FileId {
                dev: id.0,
                ino: id.1,
            }))
        });
        let adopted = TaskMark::open(&root, &run, "s/t1", id, Some(born)).unwrap();
        let without = TaskMark::open(&root, &run, "s/t1", id, None).unwrap();
        FORCED.with(|f| f.set(None));
        assert!(
            adopted.is_none(),
            "a stand-in with the marker's inode was adopted"
        );
        // An identity journalled with no time (a journal from before) adopts nothing.
        assert!(without.is_none());
    }

    #[test]
    fn a_left_marker_reopens_with_its_birth_time() {
        let (t, run, m) = sub_marker("s/t1");
        let root = TasksRoot::open(t.path()).unwrap();
        let (id, born) = (m.id(), m.born());
        let back = TaskMark::open(&root, &run, "s/t1", id, Some(born))
            .unwrap()
            .expect("the marker itself reopens");
        assert_eq!(back.born(), born);
        // Another time is another file.
        let other = (born.0, born.1.wrapping_add(1));
        assert!(
            TaskMark::open(&root, &run, "s/t1", id, Some(other))
                .unwrap()
                .is_none()
        );
        drop(m);
    }

    /// A hook run between the `lstat` and the open.
    type Between = Option<Box<dyn Fn(&Path)>>;

    thread_local! {
        static BETWEEN: std::cell::RefCell<Between> =
            const { std::cell::RefCell::new(None) };
    }

    /// Runs this thread's hook between `TaskMark::open`'s `lstat` and its open.
    pub(super) fn between_lstat_and_open(run_dir: &Path) {
        BETWEEN.with(|b| {
            if let Some(f) = b.borrow().as_ref() {
                f(run_dir)
            }
        });
    }

    /// A marker in `<root>/t1`, as a task's is in its directory under the tasks root.
    fn sub_marker(mark: &str) -> (tempfile::TempDir, std::path::PathBuf, TaskMark) {
        let t = tempfile::tempdir().unwrap();
        let root = TasksRoot::open(t.path()).unwrap();
        let run = fusor_git::task_fs::create_private_dir(&root, root.path(), "t1").unwrap();
        let m = TaskMark::create(&root, &run, mark).unwrap();
        (t, run, m)
    }

    #[test]
    fn a_fifo_as_the_run_directory_never_blocks_the_reopen() {
        // Re-review N1: a FIFO where the run directory (`<s>/t1`, `.gates/<n>`) should be is
        // never waited on.
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let run = dir.join("t1");
        let c = std::ffi::CString::new(run.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c` is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let root = TasksRoot::open(&dir).unwrap();
            let r = TaskMark::open(&root, &run, "s/t1", (1, 1), Some((0, 0))).map(|m| m.is_none());
            let _ = tx.send(r);
        });
        let r = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the reopen blocked on a FIFO run directory");
        assert!(r.unwrap_or(true), "a FIFO run directory gave a marker");
    }

    #[test]
    fn a_fifo_swapped_in_never_blocks_the_reopen() {
        // Review m5: a FIFO put at the marker's path between the `lstat` and the open is
        // opened without blocking and refused, its identity not the marker's.
        let (t, run, m) = sub_marker("s/t1");
        let (id, born) = (m.id(), m.born());
        let dir = t.path().canonicalize().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let d2 = dir.clone();
        std::thread::spawn(move || {
            BETWEEN.with(|b| {
                *b.borrow_mut() = Some(Box::new(|run_dir: &Path| {
                    let p = run_dir.join(MARK_FILE);
                    std::fs::remove_file(&p).unwrap();
                    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
                    // SAFETY: `c` is NUL-terminated.
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }))
            });
            let root = TasksRoot::open(&d2).unwrap();
            let r = TaskMark::open(&root, &run, "s/t1", id, Some(born)).map(|m| m.is_none());
            let _ = tx.send(r);
        });
        let r = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the reopen blocked on a FIFO");
        assert!(r.unwrap(), "a FIFO was adopted");
        drop(m);
    }

    #[test]
    fn a_left_marker_reopens_only_by_its_journalled_identity() {
        // Reconcile after a restart holds no markers: it reopens one only while the file at
        // the path is the very one journalled, with one link, never by the path alone
        // (Ruling 73, Task 19).
        let (t, run, m) = sub_marker("s/t1");
        let root = TasksRoot::open(t.path()).unwrap();
        let (id, born) = (m.id(), m.born());
        let back = TaskMark::open(&root, &run, "s/t1", id, Some(born))
            .unwrap()
            .expect("the same file reopens");
        assert_eq!(back.id(), id);
        assert_eq!(back.mark(), "s/t1");
        // SAFETY: F_GETFL on a descriptor the marker owns.
        let flags = unsafe { libc::fcntl(back.raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
        // Another identity is not adopted.
        assert!(
            TaskMark::open(&root, &run, "s/t1", (id.0, id.1 + 1), Some(born))
                .unwrap()
                .is_none()
        );
        // A second link to it is not adopted either.
        let path = run.join(MARK_FILE);
        std::fs::hard_link(&path, run.join("other")).unwrap();
        assert!(
            TaskMark::open(&root, &run, "s/t1", id, Some(born))
                .unwrap()
                .is_none()
        );
        std::fs::remove_file(run.join("other")).unwrap();
        // A file put in its place, whatever it holds, is not adopted.
        drop(back);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "s/t1").unwrap();
        let fresh = FileId::of(&std::fs::symlink_metadata(&path).unwrap());
        assert_ne!((fresh.dev, fresh.ino), id);
        assert!(
            TaskMark::open(&root, &run, "s/t1", id, Some(born))
                .unwrap()
                .is_none()
        );
        // Nor a link to a file with a journalled identity.
        std::fs::remove_file(&path).unwrap();
        let keep = run.join("keep");
        std::fs::write(&keep, "s/t1").unwrap();
        std::os::unix::fs::symlink(&keep, &path).unwrap();
        let kid = FileId::of(&std::fs::metadata(&keep).unwrap());
        assert!(
            TaskMark::open(
                &root,
                &run,
                "s/t1",
                (kid.dev, kid.ino),
                Some(super::born(&std::fs::metadata(&keep).unwrap()))
            )
            .unwrap()
            .is_none()
        );
        // A marker that is gone is no marker.
        std::fs::remove_file(&path).unwrap();
        assert!(
            TaskMark::open(&root, &run, "s/t1", id, Some(born))
                .unwrap()
                .is_none()
        );
        drop(m);
    }

    #[test]
    fn still_target_rechecks_the_recorded_start_time() {
        use std::os::unix::process::CommandExt;

        let (_t, m) = marker("s/t1");
        let fd = m.raw_fd();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("60");
        // SAFETY: install_mark is async-signal-safe.
        unsafe { cmd.pre_exec(move || install_mark(fd)) };
        let mut child = cmd.spawn().unwrap();
        let pid = child.id() as i32;
        let start = os::info(pid).unwrap().start;
        let mut scan = os::Scanner::new();
        let real = still_target(&mut scan, pid, start, "s/t1", &[&m]);
        let later = still_target(&mut scan, pid, start + 1, "s/t1", &[&m]);
        let other = still_target(&mut scan, pid, start, "s/t2", &[]);
        let _ = child.kill();
        let _ = child.wait();
        assert!(real, "the recorded process is no longer a target");
        assert!(!later, "a process with another start time is a target");
        assert!(!other, "a process without the mark is a target");
    }

    #[test]
    fn only_sent_signals_count_as_killed() {
        let f = |p: i32| Found {
            pid: Pid::from_raw(p).unwrap(),
            cmd: "x".into(),
            marked: Some("s/t1".into()),
            start: 1,
        };
        let mut k = Kills::default();
        record(&mut k, f(10), KillOutcome::Signalled);
        record(&mut k, f(11), KillOutcome::Skipped);
        record(
            &mut k,
            f(12),
            KillOutcome::Failed("Operation not permitted".into()),
        );
        // A process skipped once and killed on a later pass counts as killed only.
        record(&mut k, f(13), KillOutcome::Skipped);
        record(&mut k, f(13), KillOutcome::Signalled);
        let pids = |l: &[Found]| {
            l.iter()
                .map(|f| f.pid.as_raw_nonzero().get())
                .collect::<Vec<_>>()
        };
        assert_eq!(pids(&k.killed), [10, 13]);
        assert_eq!(pids(&k.skipped), [11]);
        assert_eq!(k.failed.len(), 1);
        assert_eq!(k.failed[0].0.pid.as_raw_nonzero().get(), 12);
        assert_eq!(k.failed[0].1, "Operation not permitted");
    }
}
