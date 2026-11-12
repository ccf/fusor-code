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
use std::time::{Duration, Instant};

use fusor_git::TasksRoot;
use fusor_git::task_fs::{create_new, open_read};
use rustix::process::{Pid, getpid};

use crate::lock;

/// The variable that marks a process as a task's.
pub const MARK_VAR: &str = "FUSOR_TASK";

/// The descriptor a task process holds its marker on. Below 256, so it fits the common
/// smallest descriptor limit, and not 255, which bash keeps for itself; shells move their own
/// saved descriptors to 10 and up from the lowest free, so they do not reach it. Under a lower
/// limit, or when Fusor holds 250 itself, the marker goes on the lowest free from 10 up.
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

/// A task's or gate run's marker file, held open while its processes may run.
///
/// Hold it until the last reap of its mark has ended: while it is open its inode cannot be
/// reused, so no unrelated file can take on its identity.
pub struct TaskMark {
    mark: String,
    file: File,
    id: FileId,
}

impl TaskMark {
    /// Creates `<run_dir>/`[`MARK_FILE`] holding `mark`, through `root` with Ruling 71's
    /// create-only, no-link rules, and keeps it open. `run_dir` is the task directory for a
    /// sidekick and the gate run's directory for a gate (Ruling 66).
    ///
    /// Task processes get it read-only: after writing, it is reopened `O_RDONLY` through
    /// `root`, and the reopened file must be the one created.
    pub fn create(root: &TasksRoot, run_dir: &Path, mark: &str) -> io::Result<Self> {
        let mut made = create_new(root, run_dir, Path::new(MARK_FILE))?;
        made.write_all(mark.as_bytes())?;
        let id = FileId::of(&made.metadata()?);
        drop(made);
        let file = open_read(root, run_dir, Path::new(MARK_FILE))?;
        if FileId::of(&file.metadata()?) != id {
            return Err(io::Error::other(format!(
                "{}: the marker was replaced as it was made",
                run_dir.join(MARK_FILE).display()
            )));
        }
        Ok(Self {
            mark: mark.to_owned(),
            file,
            id,
        })
    }

    /// The marker's identity, `(device, inode)`, for the journal: reconcile after a restart
    /// matches only this (Ruling 73).
    pub fn id(&self) -> (u64, u64) {
        (self.id.dev, self.id.ino)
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
            .finish()
    }
}

impl PartialEq for TaskMark {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.mark == other.mark
    }
}

impl Eq for TaskMark {}

/// Whether a command's marker `fd` may go on [`MARK_FD`]: read in the parent before the
/// spawn. Not when Fusor itself holds another descriptor there, which the command may
/// inherit and must keep.
pub(crate) fn mark_slot(fd: RawFd) -> bool {
    // SAFETY: F_GETFD only reads the descriptor's flags.
    fd == MARK_FD || unsafe { libc::fcntl(MARK_FD, libc::F_GETFD) } == -1
}

/// Puts the marker `fd` on [`MARK_FD`] when `fixed` (from [`mark_slot`]) and the descriptor
/// limit allows it, and otherwise on the lowest free descriptor from 10 up, without
/// close-on-exec either way. Matching is by the file's identity, so the number does not
/// matter. For a `pre_exec` hook: it calls only `dup2` and `fcntl`, which are
/// async-signal-safe.
pub(crate) fn install_mark(fd: RawFd, fixed: bool) -> io::Result<()> {
    // SAFETY: descriptor calls on a descriptor the child inherited.
    unsafe {
        let target = if fixed && fd == MARK_FD {
            fd
        } else if fixed && libc::dup2(fd, MARK_FD) != -1 {
            MARK_FD
        } else if fixed && io::Error::last_os_error().raw_os_error() != Some(libc::EBADF) {
            return Err(io::Error::last_os_error());
        } else {
            // A limit of 250 or less, or 250 taken: the lowest free from 10 up.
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

/// What [`kill_marked_in`] killed, and what it found in the directory and left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaped {
    pub killed: Vec<Found>,
    /// Processes still in the directory: unmarked, marked for something else, or a marked one
    /// that would not die. None of them was signalled.
    pub spared: Vec<Found>,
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
/// descriptor mark read against `markers`. Fusor's own pid and every guard it started are
/// skipped (Ruling 88), as are zombies. It reads every process's details, so it blocks; call
/// it from a blocking context.
pub fn processes_in(dir: &Path, markers: &[&TaskMark]) -> Vec<Found> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let skip = skipped();
    let mut scan = os::Scanner::new();
    let mut out = Vec::new();
    for pid in os::all_pids() {
        if skip.contains(&pid) {
            continue;
        }
        let Some(info) = os::info(pid).filter(|i| !i.zombie) else {
            continue;
        };
        let files = os::open_files(pid);
        let touches = os::cwd(pid).is_some_and(|c| c.starts_with(&dir))
            || files
                .iter()
                .any(|(p, _)| p.as_ref().is_some_and(|p| p.starts_with(&dir)));
        if !touches {
            continue;
        }
        let (cmd, env_mark) = scan.cmd_and_mark(pid);
        let fd_mark = markers
            .iter()
            .find(|m| files.iter().any(|(_, id)| *id == m.id))
            .map(|m| m.mark.clone());
        out.extend(Pid::from_raw(pid).map(|p| Found {
            pid: p,
            cmd,
            marked: env_mark.or(fd_mark),
            start: info.start,
        }));
    }
    out
}

/// Sends `SIGKILL` to every process of the current user that carries a mark equal to `mark`,
/// or starting with it when `mark` ends in `/`, wherever it runs, and re-scans until none is
/// left (or [`KILL_WAIT`] passes). A process carries the environment mark it was started
/// with, and the mark of each of `markers` it holds a descriptor on. Returns the processes it
/// killed. An empty mark matches nothing.
///
/// Before each kill the process's start time and mark are read again, so a pid reused since
/// the scan is not signalled; on Linux the check and the signal go through a pidfd, which
/// closes the gap between them. It blocks between passes; call it from a blocking context.
pub fn kill_marked(mark: &str, markers: &[&TaskMark]) -> Vec<Found> {
    let mut killed: Vec<Found> = Vec::new();
    if mark.is_empty() {
        return killed;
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
        let found = targets(&mut scan, mark, &markers);
        if found.is_empty() {
            break;
        }
        for f in found {
            let pid = f.pid.as_raw_nonzero().get();
            os::kill_if(pid, || {
                still_target(&mut scan, pid, f.start, mark, &markers)
            });
            if !killed.iter().any(|k| k.pid == f.pid) {
                killed.push(f);
            }
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(KILL_PASS);
    }
    killed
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
    let killed = kill_marked(mark, markers);
    let spared = processes_in(dir, markers);
    Reaped { killed, spared }
}

/// Whether a process's mark `value` is matched by `mark`.
fn matches(value: &str, mark: &str) -> bool {
    if mark.ends_with('/') {
        value.starts_with(mark)
    } else {
        value == mark
    }
}

/// The live processes of the current user carrying `mark`, except Fusor and its guards.
/// `markers` are those whose mark matches.
fn targets(scan: &mut os::Scanner, mark: &str, markers: &[&TaskMark]) -> Vec<Found> {
    let skip = skipped();
    let uid = rustix::process::geteuid().as_raw();
    let mut out = Vec::new();
    for pid in os::all_pids() {
        if skip.contains(&pid) {
            continue;
        }
        let Some(info) = os::info(pid).filter(|i| !i.zombie && i.uid == uid) else {
            continue;
        };
        if let Some((cmd, marked)) = carries(scan, pid, mark, markers) {
            out.extend(Pid::from_raw(pid).map(|p| Found {
                pid: p,
                cmd,
                marked: Some(marked),
                start: info.start,
            }));
        }
    }
    out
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
    let files = os::open_files(pid);
    markers
        .iter()
        .find(|m| files.iter().any(|(_, id)| *id == m.id))
        .map(|m| (cmd, m.mark.clone()))
}

/// The working directory of process `pid` (tests).
#[cfg(test)]
pub(crate) fn cwd_of(pid: i32) -> Option<std::path::PathBuf> {
    os::cwd(pid)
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

/// What a scan needs to know of a process before reading anything else.
struct Info {
    /// When it started, in a unit fixed per platform.
    start: u64,
    uid: u32,
    zombie: bool,
}

#[cfg(target_os = "macos")]
mod os {
    //! `proc_listallpids`, `proc_pidinfo`, `proc_pidfdinfo` and `sysctl(KERN_PROCARGS2)`.

    use std::ffi::CStr;
    use std::mem::{size_of, zeroed};
    use std::path::PathBuf;

    use super::{FileId, Info, mark_in};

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

    /// Start time in microseconds since the epoch, owner and state.
    pub(super) fn info(pid: i32) -> Option<Info> {
        let i = bsdinfo(pid)?;
        Some(Info {
            start: i.pbi_start_tvsec * 1_000_000 + i.pbi_start_tvusec,
            uid: i.pbi_uid,
            zombie: i.pbi_status == SZOMB,
        })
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

    /// The files `pid` holds open: each vnode descriptor's path and identity.
    pub(super) fn open_files(pid: i32) -> Vec<(Option<PathBuf>, FileId)> {
        // SAFETY: a null buffer asks for the size.
        let need =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        let per = size_of::<libc::proc_fdinfo>();
        let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(need as usize / per + 32);
        let cap = (fds.capacity() * per) as libc::c_int;
        // SAFETY: the buffer holds `cap` bytes.
        let got = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), cap)
        };
        if got <= 0 {
            return Vec::new();
        }
        // SAFETY: the kernel filled `got` bytes of whole entries.
        unsafe { fds.set_len(got as usize / per) };
        fds.iter()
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
                    (path_of(&info.pvip.vip_path), id)
                })
            })
            .collect()
    }

    /// Sends `SIGKILL` to `pid` if `check` still holds just before. macOS has no pidfd, so a
    /// pid reused between the check and the signal is not excluded; the check narrows that to
    /// microseconds.
    pub(super) fn kill_if(pid: i32, check: impl FnOnce() -> bool) {
        if check() {
            // SAFETY: a signal to a process we just checked.
            unsafe { libc::kill(pid, libc::SIGKILL) };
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

    use super::{FileId, Info, mark_in};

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
        let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
        let state = *fields.first()?;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        Some(Info {
            start: fields.get(19)?.parse().ok()?,
            uid,
            zombie: state == "Z" || state == "X",
        })
    }

    /// The working directory of `pid`.
    pub(super) fn cwd(pid: i32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    /// The files `pid` holds open: each descriptor's link text and the identity of what it
    /// names, read by `stat` through the descriptor's link.
    pub(super) fn open_files(pid: i32) -> Vec<(Option<PathBuf>, FileId)> {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            return Vec::new();
        };
        fds.filter_map(Result::ok)
            .filter_map(|e| {
                let m = std::fs::metadata(e.path()).ok()?;
                Some((std::fs::read_link(e.path()).ok(), FileId::of(&m)))
            })
            .collect()
    }

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    /// Sends `SIGKILL` to `pid` if `check` still holds. With a pidfd open first, the check and
    /// the signal reach the same process even if the pid is reused in between. Without
    /// `pidfd_open` (kernels before 5.3) the signal goes by pid straight after the check.
    pub(super) fn kill_if(pid: i32, check: impl FnOnce() -> bool) {
        // SAFETY: pidfd_open takes a pid and flags and returns a descriptor we own.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
        if pidfd < 0 {
            if errno() != libc::ESRCH && check() {
                // SAFETY: a signal to a process we just checked.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            return;
        }
        let pidfd = pidfd as libc::c_int;
        if check() {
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
            if r == -1 && errno() == libc::ENOSYS {
                // SAFETY: as above, by pid.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        // SAFETY: closing the pidfd we opened.
        unsafe { libc::close(pidfd) };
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
        assert!(kill_marked("", &[]).is_empty());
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
        os::kill_if(pid, || false);
        let alive = child.try_wait().unwrap().is_none();
        os::kill_if(pid, || true);
        let status = child.wait().unwrap();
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
        os::kill_if(pid, || {
            os::info(pid).is_some_and(|i| i.start == start.wrapping_add(1))
        });
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(alive, "a process with another start time was killed");
    }

    /// A marker in a fresh tasks root, and the root's temp dir.
    fn marker(mark: &str) -> (tempfile::TempDir, TaskMark) {
        let t = tempfile::tempdir().unwrap();
        let root = TasksRoot::open(t.path()).unwrap();
        let m = TaskMark::create(&root, root.path(), mark).unwrap();
        (t, m)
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

    #[test]
    fn still_target_rechecks_the_recorded_start_time() {
        use std::os::unix::process::CommandExt;

        let (_t, m) = marker("s/t1");
        let fd = m.raw_fd();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("60");
        // SAFETY: install_mark is async-signal-safe.
        unsafe { cmd.pre_exec(move || install_mark(fd, mark_slot(fd))) };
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
}
