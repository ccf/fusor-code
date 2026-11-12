//! Finding and killing the processes a task left behind (Rulings 39, 73, 83 and 88).
//!
//! A process belongs to a task when it carries the task's mark, `FUSOR_TASK=<session>/<task>`
//! (or `<session>/g<n>` for a gate run), in the environment it was started with. Only marked
//! processes are ever killed. A process found in a task directory without the mark (a user's
//! shell or editor, or a process that scrubbed its environment) is reported and left alone.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, getpid, kill_process};

use crate::lock;

/// The variable that marks a process as a task's.
pub const MARK_VAR: &str = "FUSOR_TASK";

/// How long [`kill_marked`] keeps killing and re-scanning before it gives up on a process that
/// will not die (one in uninterruptible sleep). What it leaves is still found by the next scan.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// A pause between kill passes, so a killed process has time to die before the re-scan.
const KILL_PASS: Duration = Duration::from_millis(10);

/// A process found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub pid: Pid,
    /// Its command line, or its name when the command line cannot be read.
    pub cmd: String,
    /// Its `FUSOR_TASK` value, from the environment it was started with.
    pub marked: Option<String>,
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
    if let Some(start) = os::start_time(pid) {
        lock(&GUARDS).push((pid, start));
    }
}

/// The guards still running, dropping those that have exited.
fn live_guards() -> HashSet<i32> {
    let mut guards = lock(&GUARDS);
    guards.retain(|&(pid, start)| os::start_time(pid) == Some(start));
    guards.iter().map(|&(pid, _)| pid).collect()
}

/// Every process whose working directory or an open file is inside `dir`, with its mark.
/// Fusor's own pid and every guard it started are skipped (Ruling 88), as are zombies.
/// It reads every process's details, so it blocks; call it from a blocking context.
pub fn processes_in(dir: &Path) -> Vec<Found> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let skip = skipped();
    let mut scan = os::Scanner::new();
    let mut out = Vec::new();
    for p in os::all_pids() {
        if skip.contains(&p) || !scan.is_live(p) || !scan.touches(p, &dir) {
            continue;
        }
        out.extend(scan.found(p));
    }
    out
}

/// Sends `SIGKILL` to every process of the current user whose mark equals `mark`, or starts
/// with it when `mark` ends in `/`, wherever it runs, and re-scans until none is left (or
/// [`KILL_WAIT`] passes). Returns the processes it killed. An empty mark matches nothing.
/// It blocks between passes; call it from a blocking context.
///
/// On macOS the environment of Apple's platform binaries (`/bin/sh`, `/bin/sleep`, ...) cannot
/// be read, so such a process shows no mark: it is never killed here, and [`processes_in`]
/// reports it as unmarked.
pub fn kill_marked(mark: &str) -> Vec<Found> {
    let mut killed: Vec<Found> = Vec::new();
    if mark.is_empty() {
        return killed;
    }
    let end = Instant::now() + KILL_WAIT;
    loop {
        let found = marked(mark);
        if found.is_empty() {
            break;
        }
        for f in found {
            let _ = kill_process(f.pid, Signal::KILL);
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

/// [`kill_marked`]`(mark)`, then [`processes_in`]`(dir)`: what is left in `dir` is returned in
/// `spared` and never signalled.
pub fn kill_marked_in(dir: &Path, mark: &str) -> Reaped {
    let killed = kill_marked(mark);
    let spared = processes_in(dir);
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
fn marked(mark: &str) -> Vec<Found> {
    let skip = skipped();
    let uid = rustix::process::geteuid().as_raw();
    let mut scan = os::Scanner::new();
    let mut out = Vec::new();
    for p in os::all_pids() {
        if skip.contains(&p) || !scan.is_live(p) || scan.uid(p) != Some(uid) {
            continue;
        }
        if scan.mark(p).is_some_and(|m| matches(&m, mark)) {
            out.extend(scan.found(p));
        }
    }
    out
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

#[cfg(target_os = "macos")]
mod os {
    //! `proc_listallpids`, `proc_pidinfo` and `sysctl(KERN_PROCARGS2)`.

    use std::ffi::CStr;
    use std::mem::{size_of, zeroed};
    use std::path::Path;

    use rustix::process::Pid;

    use super::{Found, mark_in};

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

    /// When process `pid` started, in microseconds since the epoch.
    pub(super) fn start_time(pid: i32) -> Option<u64> {
        let info = bsdinfo(pid)?;
        Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }

    fn path_of(raw: &[[libc::c_char; 32]; 32]) -> Option<String> {
        // SAFETY: the array is MAXPATHLEN bytes, NUL-terminated by the kernel.
        let flat: &[libc::c_char; 1024] = unsafe { &*(raw as *const _ as *const _) };
        let bytes: &[u8] = unsafe { &*(flat as *const [libc::c_char] as *const [u8]) };
        let s = CStr::from_bytes_until_nul(bytes).ok()?.to_str().ok()?;
        (!s.is_empty()).then(|| s.to_string())
    }

    /// One scan's reads, with the buffer for process arguments reused across processes.
    pub(super) struct Scanner {
        args: Vec<u8>,
    }

    impl Scanner {
        pub(super) fn new() -> Self {
            Self { args: Vec::new() }
        }

        /// Whether `pid` exists and is not a zombie.
        pub(super) fn is_live(&mut self, pid: i32) -> bool {
            bsdinfo(pid).is_some_and(|i| i.pbi_status != SZOMB)
        }

        pub(super) fn uid(&mut self, pid: i32) -> Option<u32> {
            bsdinfo(pid).map(|i| i.pbi_uid)
        }

        /// Whether `pid`'s working directory or an open file is inside `dir`.
        pub(super) fn touches(&mut self, pid: i32, dir: &Path) -> bool {
            let inside = |p: Option<String>| p.is_some_and(|p| Path::new(&p).starts_with(dir));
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
            if n == size && inside(path_of(&vp.pvi_cdir.vip_path)) {
                return true;
            }
            // SAFETY: a null buffer asks for the size.
            let need = unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
            };
            if need <= 0 {
                return false;
            }
            let per = size_of::<libc::proc_fdinfo>();
            let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(need as usize / per + 32);
            let cap = (fds.capacity() * per) as libc::c_int;
            // SAFETY: the buffer holds `cap` bytes.
            let got = unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), cap)
            };
            if got <= 0 {
                return false;
            }
            // SAFETY: the kernel filled `got` bytes of whole entries.
            unsafe { fds.set_len(got as usize / per) };
            fds.iter()
                .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
                .any(|f| {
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
                    n == size && inside(path_of(&info.pvip.vip_path))
                })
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

        /// `pid`'s argv and environment strings.
        fn args_and_env(&mut self, pid: i32) -> Option<(Vec<String>, Option<String>)> {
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

        pub(super) fn mark(&mut self, pid: i32) -> Option<String> {
            self.args_and_env(pid)?.1
        }

        pub(super) fn found(&mut self, pid: i32) -> Option<Found> {
            let (argv, marked) = self.args_and_env(pid).unwrap_or_default();
            let cmd = if argv.is_empty() {
                let info = bsdinfo(pid)?;
                // SAFETY: pbi_comm is NUL-terminated by the kernel.
                let comm = unsafe { CStr::from_ptr(info.pbi_comm.as_ptr()) };
                comm.to_string_lossy().into_owned()
            } else {
                argv.join(" ")
            };
            Some(Found {
                pid: Pid::from_raw(pid)?,
                cmd,
                marked,
            })
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    //! `/proc`.

    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use rustix::process::Pid;

    use super::{Found, mark_in};

    pub(super) fn all_pids() -> Vec<i32> {
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|&p: &i32| p > 0)
            .collect()
    }

    /// The fields of `/proc/<pid>/stat` after the command name: the state is first.
    fn stat_fields(pid: i32) -> Option<Vec<String>> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = &stat[stat.rfind(')')? + 1..];
        Some(after.split_whitespace().map(str::to_string).collect())
    }

    /// When process `pid` started, in clock ticks since boot (field 22 of its `stat`).
    pub(super) fn start_time(pid: i32) -> Option<u64> {
        stat_fields(pid)?.get(19)?.parse().ok()
    }

    pub(super) struct Scanner;

    impl Scanner {
        pub(super) fn new() -> Self {
            Self
        }

        /// Whether `pid` exists and is not a zombie.
        pub(super) fn is_live(&mut self, pid: i32) -> bool {
            stat_fields(pid).is_some_and(|f| f.first().is_some_and(|s| s != "Z" && s != "X"))
        }

        pub(super) fn uid(&mut self, pid: i32) -> Option<u32> {
            std::fs::metadata(format!("/proc/{pid}"))
                .ok()
                .map(|m| m.uid())
        }

        /// Whether `pid`'s working directory or an open file is inside `dir`.
        pub(super) fn touches(&mut self, pid: i32, dir: &Path) -> bool {
            let inside = |p: std::io::Result<PathBuf>| p.is_ok_and(|p| p.starts_with(dir));
            if inside(std::fs::read_link(format!("/proc/{pid}/cwd"))) {
                return true;
            }
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
                return false;
            };
            fds.filter_map(Result::ok)
                .any(|e| inside(std::fs::read_link(e.path())))
        }

        pub(super) fn mark(&mut self, pid: i32) -> Option<String> {
            let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
            mark_in(env.split(|&b| b == 0))
        }

        pub(super) fn found(&mut self, pid: i32) -> Option<Found> {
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
            Some(Found {
                pid: Pid::from_raw(pid)?,
                cmd,
                marked: self.mark(pid),
            })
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
        assert!(kill_marked("").is_empty());
    }

    #[test]
    fn the_first_mark_in_an_environment_counts_as_getenv_reads_it() {
        let env: [&[u8]; 3] = [b"A=1", b"FUSOR_TASK=s/t1", b"FUSOR_TASK=s/t2"];
        assert_eq!(mark_in(env.into_iter()).as_deref(), Some("s/t1"));
        let none: [&[u8]; 1] = [b"FUSOR_TASKS=s/t1"];
        assert_eq!(mark_in(none.into_iter()), None);
    }
}
