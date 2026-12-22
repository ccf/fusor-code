//! The guard: a forked watcher that kills a task's process group when Fusor dies (Ruling 39).
//!
//! The guard is forked without an exec, from a process that runs many threads, so between
//! the fork and its `_exit` it calls only async-signal-safe functions, through `libc`. It
//! never returns into the caller's frames: it leaves only through `_exit`, so no destructor
//! of the parent's runs in it. That matters because `LiveLock` and `LandingLock` call
//! `flock(LOCK_UN)` in `Drop`, which acts on the open file description the guard shares with
//! Fusor, so a guard that unwound would release Fusor's locks.
//!
//! The guard is the grandchild of the caller (the child forks it and exits at once), so init
//! reaps it and Fusor never accumulates zombies. That needs a PID 1 that reaps orphans: in a
//! container, run with `docker run --init` (or an equivalent init). Under a PID 1 that does
//! not reap, such as `sleep infinity`, exited guards and killed escapees stay zombies, a group
//! whose members are zombies still counts as alive, and every group kill waits out its full
//! grace period and then the 2 seconds in which it repeats its SIGKILL.

use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use rustix::process::Pid;

/// How often, in milliseconds, the guard checks whether its group is empty.
const TICK_MS: i32 = 100;

/// The name the guard gives itself on Linux (`/proc/<pid>/comm`, within its 15 bytes), after
/// its `setsid()`; [`crate::reap`] knows another Fusor's guard by it.
#[cfg(any(target_os = "linux", test))]
pub(crate) const GUARD_NAME: &std::ffi::CStr = c"task-guard";

/// The guard's exit status when something in it panicked.
const PANICKED: i32 = 101;

/// How long [`spawn_guard`] waits for the guard to report in before it gives up.
const START_WAIT: Duration = Duration::from_secs(5);

/// Forks a guard over process group `pgid` that sends it `SIGKILL` when `fusor_pid` exits, and
/// returns the guard's pid once the guard has closed every inherited descriptor.
///
/// The guard first closes every descriptor from 3 up and opens `/dev/null` on 0 to 2
/// (Ruling 88), then calls `setsid()`, moves to `/`, names itself `task-guard` on Linux, and
/// ignores `SIGHUP`, `SIGINT`, `SIGTERM` and `SIGPIPE`,
/// so killing Fusor's group or closing its terminal leaves it running. It watches `fusor_pid`
/// (`kqueue` `EVFILT_PROC`/`NOTE_EXIT` on macOS, `pidfd_open` and `poll` on Linux) and exits
/// once the group is empty. [`crate::reap::processes_in`] skips every guard started here. A
/// guard that has not reported in within 5 seconds counts as not started: the error lets the
/// caller fail closed.
pub fn spawn_guard(fusor_pid: Pid, pgid: Pid) -> io::Result<Pid> {
    fork_guard_with(
        fusor_pid,
        pgid,
        None,
        START_WAIT,
        crate::reap::remember_guard,
        |_, _| {},
    )
}

/// [`spawn_guard`] without recording the guard, with `hook` run first in the guard (tests),
/// waiting at most `wait` for the guard to report in.
#[cfg(test)]
pub(crate) fn fork_guard(
    fusor_pid: Pid,
    pgid: Pid,
    hook: Option<fn()>,
    wait: Duration,
) -> io::Result<Pid> {
    fork_guard_with(fusor_pid, pgid, hook, wait, |_| {}, |_, _| {})
}

/// Forks the guard. The intermediate child sends the guard's pid as soon as its `fork`
/// returns, and `forked` is called with it at once, before the guard has closed the
/// descriptors it inherited: a scan in that window must already know it as a guard, or it
/// would take the guard, holding a task's marker, for a task process (Task 12 review B1).
/// The intermediate is acknowledged, and exits, only after the guard's own report, sent once
/// the guard has renamed itself and leads its session: until then the guard is the
/// intermediate's child, never under init without its fingerprint, so another Fusor's scan
/// judges it unrelated (PR #58 re-check). `before_ack` runs just before the acknowledgement,
/// with the guard's pid and the intermediate's (tests).
fn fork_guard_with(
    fusor_pid: Pid,
    pgid: Pid,
    hook: Option<fn()>,
    wait: Duration,
    forked: impl FnOnce(Pid),
    before_ack: impl FnOnce(Pid, i32),
) -> io::Result<Pid> {
    let fusor = fusor_pid.as_raw_nonzero().get();
    let pgid = pgid.as_raw_nonzero().get();
    let mut fds = FdList::new();
    let (mut reader, writer) = io::pipe()?;
    let w = writer.as_raw_fd();
    // The parent's acknowledgement: the intermediate child exits only once the guard is
    // registered and has reported in, so until then the guard's parent is a fork of Fusor's
    // (Task 12 review B1, PR #58 re-check).
    let (ack_reader, ack_writer) = io::pipe()?;
    let ack = ack_reader.as_raw_fd();

    // Every signal is blocked across the fork, so none reaches the guard before it has set
    // its own dispositions; the guard unblocks them once they are ignored.
    // SAFETY: plain libc calls on locals; the forked children run only async-signal-safe
    // code and leave through `_exit`.
    let mid = unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_BLOCK, &all, &mut old);
        let mid = libc::fork();
        if mid == 0 {
            let g = libc::fork();
            if g == 0 {
                guard_main(fusor, pgid, w, &mut fds, hook);
            }
            if g != -1 {
                let pid = g.to_ne_bytes();
                libc::write(w, pid.as_ptr().cast(), pid.len());
                // Only the guard holds the report pipe now: if it dies before reporting in,
                // Fusor's read ends at once rather than at its timeout.
                libc::close(w);
                let mut b = 0u8;
                libc::read(ack, (&raw mut b).cast(), 1);
            }
            libc::_exit(if g == -1 { 1 } else { 0 });
        }
        let err = io::Error::last_os_error();
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        if mid == -1 {
            return Err(err);
        }
        mid
    };
    drop(writer);
    drop(ack_reader);
    let end = Instant::now() + wait;
    let mut buf = [0u8; 4];
    let read = |reader: &mut io::PipeReader, buf: &mut [u8; 4]| {
        read_within(reader, buf, end.saturating_duration_since(Instant::now()))
            .map_err(|e| io::Error::other(format!("the guard did not start: {e}")))
    };
    // The intermediate child's report: the guard's pid, right after its fork. It waits for
    // the acknowledgement before it exits.
    let first = read(&mut reader, &mut buf);
    let guard = first.and_then(|()| {
        Pid::from_raw(i32::from_ne_bytes(buf))
            .ok_or_else(|| io::Error::other("the guard sent pid 0"))
    });
    // The guard's own report: it writes its pid only after closing every other descriptor,
    // so on return it holds no lock of Fusor's, and after its `setsid` and rename. Read
    // before the acknowledgement, and the acknowledgement is sent whatever happened, so the
    // intermediate never waits forever.
    let reported = guard.and_then(|g| {
        forked(g);
        read(&mut reader, &mut buf)?;
        if i32::from_ne_bytes(buf) != g.as_raw_nonzero().get() {
            return Err(io::Error::other("the guard reported another pid"));
        }
        Ok(g)
    });
    if let Ok(g) = &reported {
        before_ack(*g, mid);
    }
    {
        use std::io::Write;
        let mut ack_writer = ack_writer;
        let _ = ack_writer.write_all(&[1]);
    }
    wait_for(mid);
    reported
}

/// Fills `buf` from `reader` within `wait`, or fails: a guard that never reports in counts
/// as not started, and the caller fails closed.
fn read_within(reader: &mut io::PipeReader, buf: &mut [u8], wait: Duration) -> io::Result<()> {
    let end = Instant::now() + wait;
    let mut got = 0;
    while got < buf.len() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no report in time"));
        }
        let mut p = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = libc::c_int::try_from(left.as_millis().max(1)).unwrap_or(libc::c_int::MAX);
        // SAFETY: poll on one descriptor we own.
        if unsafe { libc::poll(&mut p, 1, ms) } <= 0 {
            continue;
        }
        match reader.read(&mut buf[got..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Reaps child `pid`.
fn wait_for(pid: libc::pid_t) {
    let mut status = 0;
    // SAFETY: waitpid on our own child.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 && errno() == libc::EINTR {}
}

/// A bound for the fallback scan and, on macOS, space for the child's
/// descriptor list. Prepare both before the fork.
struct FdList {
    max_fd: Option<libc::c_int>,
    #[cfg(target_os = "macos")]
    buf: Vec<libc::proc_fdinfo>,
}

impl FdList {
    fn new() -> Self {
        Self {
            max_fd: Some(max_fd()),
            #[cfg(target_os = "macos")]
            buf: {
                // SAFETY: a null buffer asks for the size of the list.
                let bytes = unsafe {
                    libc::proc_pidinfo(
                        libc::getpid(),
                        libc::PROC_PIDLISTFDS,
                        0,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                let n =
                    usize::try_from(bytes).unwrap_or(0) / std::mem::size_of::<libc::proc_fdinfo>();
                // Room for descriptors other threads open before the fork.
                Vec::with_capacity(n + 256)
            },
        }
    }
}

/// The descriptor limit: `RLIMIT_NOFILE`, read before the fork.
fn max_fd() -> libc::c_int {
    // SAFETY: getrlimit into a local.
    let mut lim: libc::rlimit = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return 1 << 16;
    }
    libc::c_int::try_from(lim.rlim_cur).unwrap_or(libc::c_int::MAX)
}

/// The guard's whole life. Never returns, and never unwinds into the caller's frames.
fn guard_main(fusor: i32, pgid: i32, w: libc::c_int, fds: &mut FdList, hook: Option<fn()>) -> ! {
    // Nothing is observed after a panic: the guard exits at once.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(hook) = hook {
            hook();
        }
        // SAFETY: async-signal-safe calls only.
        unsafe { guard_body(fusor, pgid, w, fds) }
    }));
    // SAFETY: _exit runs no destructors and no atexit handlers.
    unsafe { libc::_exit(PANICKED) }
}

/// # Safety
/// Only in the forked guard.
unsafe fn guard_body(fusor: i32, pgid: i32, w: libc::c_int, fds: &mut FdList) -> ! {
    unsafe {
        close_from_3_except(w, fds);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if null >= 0 {
            for fd in 0..=2 {
                if fd != null {
                    libc::dup2(null, fd);
                }
            }
            if null > 2 {
                libc::close(null);
            }
        }
        libc::setsid();
        // Fusor's cwd would keep its directory busy for as long as the guard runs.
        libc::chdir(c"/".as_ptr());
        // A name without "fusor", so `killall fusor` and `pkill fusor` spare the guard. macOS
        // cannot rename a process without an exec, so there the guard keeps Fusor's name.
        #[cfg(target_os = "linux")]
        libc::prctl(libc::PR_SET_NAME, GUARD_NAME.as_ptr());
        for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGPIPE] {
            libc::signal(sig, libc::SIG_IGN);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());

        let me = libc::getpid().to_ne_bytes();
        libc::write(w, me.as_ptr().cast(), me.len());
        libc::close(w);

        // Returns only once Fusor has exited; an empty group ends the guard inside.
        watch_fusor(fusor, pgid);
        // Again until the group is gone, for up to 2 seconds: on macOS a process that is being
        // forked as its group is signalled misses the signal. The clock is read after each
        // sleep: if the guard was stopped meanwhile, the group's id may be another's.
        let end = Instant::now() + Duration::from_secs(2);
        let pause = libc::timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        while libc::kill(-pgid, libc::SIGKILL) == 0 || errno() != libc::ESRCH {
            libc::nanosleep(&pause, std::ptr::null_mut());
            if Instant::now() >= end {
                break;
            }
        }
        libc::_exit(0)
    }
}

/// `errno`, read without allocating.
fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Whether no process is left in group `pgid`.
fn group_empty(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks.
    unsafe { libc::kill(-pgid, 0) == -1 && errno() == libc::ESRCH }
}

/// Keep only standard input, output and error across exec. Rust's spawn error
/// pipe must remain writable until exec succeeds, so set close-on-exec in the
/// child instead of closing the pipe along with the inherited descriptors.
pub fn close_fds_on_exec(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    let mut fds = FdList::new();
    // Lowering RLIMIT_NOFILE doesn't close existing descriptors above it.
    // Cover those too, or refuse the fallback if we can't establish a bound.
    fds.max_fd = fds.max_fd.and_then(|mut limit| {
        for entry in std::fs::read_dir("/dev/fd").ok()? {
            let fd: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            limit = limit.max(fd.checked_add(1)?);
        }
        Some(limit)
    });
    // SAFETY: all storage and the loop bound are prepared before fork. The hook
    // uses only the guard's descriptor syscalls and async-signal-safe fcntl.
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            if close_range(3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC) {
                return Ok(());
            }
            fds.sweep(|fd| {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
                Ok(())
            })
        });
    }
}

/// Close every descriptor from 3 up except the guard's report pipe.
///
/// # Safety
/// Only in the forked guard.
unsafe fn close_from_3_except(keep: libc::c_int, fds: &mut FdList) {
    #[cfg(target_os = "linux")]
    unsafe {
        if (keep <= 3 || close_range(3, (keep - 1) as libc::c_uint, 0))
            && close_range(keep + 1, libc::c_uint::MAX, 0)
        {
            return;
        }
    }
    let _ = fds.sweep(|fd| {
        if fd != keep {
            unsafe { libc::close(fd) };
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
unsafe fn close_range(first: libc::c_int, last: libc::c_uint, flags: libc::c_uint) -> bool {
    unsafe { libc::syscall(libc::SYS_close_range, first as libc::c_uint, last, flags) == 0 }
}

impl FdList {
    /// Visit descriptors above stderr in the child without allocating. On macOS
    /// a complete list spares a million syscalls when the limit is that high.
    /// Fall back to the bounded scan if the list may be truncated
    /// or the Linux kernel lacks the requested close_range operation.
    fn sweep(&mut self, visit: impl Fn(libc::c_int) -> io::Result<()>) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        // SAFETY: the preallocated buffer holds cap entries. Read only complete
        // entries within the byte count returned by proc_pidinfo.
        unsafe {
            let per = std::mem::size_of::<libc::proc_fdinfo>();
            let cap = self.buf.capacity();
            let bytes = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDLISTFDS,
                0,
                self.buf.as_mut_ptr().cast(),
                (cap * per) as libc::c_int,
            );
            if bytes > 0 && (bytes as usize) < cap * per {
                for i in 0..bytes as usize / per {
                    let fd = (*self.buf.as_ptr().add(i)).proc_fd;
                    if fd > 2 {
                        visit(fd)?;
                    }
                }
                return Ok(());
            }
        }
        let limit = self
            .max_fd
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EIO))?;
        (3..limit).try_for_each(visit)
    }
}

/// Returns once process `fusor` has exited; exits the guard instead once group `pgid` is
/// empty.
///
/// # Safety
/// Only in the forked guard.
#[cfg(target_os = "macos")]
unsafe fn watch_fusor(fusor: i32, pgid: i32) {
    unsafe {
        let kq = libc::kqueue();
        if kq >= 0 {
            let mut ev: libc::kevent = std::mem::zeroed();
            ev.ident = fusor as libc::uintptr_t;
            ev.filter = libc::EVFILT_PROC;
            ev.flags = libc::EV_ADD;
            ev.fflags = libc::NOTE_EXIT;
            if libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) == -1 {
                // ESRCH: Fusor is already gone or exiting.
                if errno() == libc::ESRCH {
                    return;
                }
            } else {
                let tick = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: TICK_MS as libc::c_long * 1_000_000,
                };
                loop {
                    let mut out: libc::kevent = std::mem::zeroed();
                    let n = libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &tick);
                    if n > 0 {
                        return;
                    }
                    if group_empty(pgid) {
                        libc::_exit(0);
                    }
                }
            }
        }
        poll_fusor(fusor, pgid)
    }
}

/// As the macOS form, with `pidfd_open` and `poll`.
///
/// # Safety
/// Only in the forked guard.
#[cfg(target_os = "linux")]
unsafe fn watch_fusor(fusor: i32, pgid: i32) {
    unsafe {
        let pfd = libc::syscall(libc::SYS_pidfd_open, fusor, 0 as libc::c_uint) as libc::c_int;
        if pfd < 0 {
            if errno() == libc::ESRCH {
                return;
            }
            return poll_fusor(fusor, pgid);
        }
        loop {
            let mut p = libc::pollfd {
                fd: pfd,
                events: libc::POLLIN,
                revents: 0,
            };
            if libc::poll(&mut p, 1, TICK_MS) > 0 {
                return;
            }
            if group_empty(pgid) {
                libc::_exit(0);
            }
        }
    }
}

/// The fallback when the kernel offers no exit notification: `kill(fusor, 0)` each tick.
///
/// # Safety
/// Only in the forked guard.
unsafe fn poll_fusor(fusor: i32, pgid: i32) {
    unsafe {
        let tick = libc::timespec {
            tv_sec: 0,
            tv_nsec: TICK_MS as libc::c_long * 1_000_000,
        };
        loop {
            if libc::kill(fusor, 0) == -1 && errno() == libc::ESRCH {
                return;
            }
            if group_empty(pgid) {
                libc::_exit(0);
            }
            libc::nanosleep(&tick, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::fd::IntoRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicI32, Ordering};

    use super::*;

    #[test]
    fn closing_inherited_descriptors_preserves_exec_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new(dir.path().join("missing"));
        close_fds_on_exec(&mut command);
        assert_eq!(command.spawn().unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// The write end the panicking hook reports its pid on.
    static HOOK_FD: AtomicI32 = AtomicI32::new(-1);

    fn panicking_hook() {
        let fd = HOOK_FD.load(Ordering::SeqCst);
        // SAFETY: getpid and a write to a descriptor this process inherited.
        unsafe {
            let me = libc::getpid().to_ne_bytes();
            libc::write(fd, me.as_ptr().cast(), me.len());
        }
        panic!("a panic inside the guard");
    }

    /// The parent's lock, released in `Drop` as `LiveLock` and `LandingLock` do.
    struct Unlocks(File);

    impl Drop for Unlocks {
        fn drop(&mut self) {
            // SAFETY: flock on a descriptor we own.
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
    }

    #[test]
    fn a_panic_in_the_guard_does_not_release_the_parents_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let held = Unlocks(File::create(&path).unwrap());
        // SAFETY: as above.
        assert_eq!(unsafe { libc::flock(held.0.as_raw_fd(), libc::LOCK_EX) }, 0);
        let (mut reader, writer) = io::pipe().unwrap();
        HOOK_FD.store(writer.into_raw_fd(), Ordering::SeqCst);
        let mut task = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pgid = Pid::from_raw(task.id() as i32).unwrap();

        // On its own thread, which owns the lock as the code starting a guard may: a guard
        // that unwound would drop the lock in the child and never return here.
        let fork = std::thread::spawn(move || {
            let started = fork_guard(
                rustix::process::getpid(),
                pgid,
                Some(panicking_hook),
                START_WAIT,
            );
            (started, held)
        });
        let mut me = [0u8; 4];
        reader.read_exact(&mut me).unwrap();
        let child = i32::from_ne_bytes(me);
        // SAFETY: closing our copy of the hook's write end, taken above.
        unsafe { libc::close(HOOK_FD.load(Ordering::SeqCst)) };

        // The guard must exit by itself, and the lock must stay held throughout.
        let lock_free = || {
            let again = File::open(&path).unwrap();
            // SAFETY: flock on a descriptor we own.
            unsafe { libc::flock(again.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut released, mut exited) = (false, false);
        while !released && !exited && std::time::Instant::now() < end {
            released = lock_free();
            // SAFETY: signal 0 only checks; init reaps the orphaned guard.
            exited = unsafe { libc::kill(child, 0) } == -1 && errno() == libc::ESRCH;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        released |= lock_free();
        if !exited {
            // SAFETY: the stray guard is ours.
            unsafe { libc::kill(child, libc::SIGKILL) };
        }
        let (started, held) = fork.join().unwrap();
        let _ = task.kill();
        let _ = task.wait();

        assert!(
            !released,
            "the guard's unwinding released the parent's lock"
        );
        assert!(exited, "the guard did not exit after its panic");
        assert!(started.is_err(), "the guard started despite the panic");
        drop(held);
    }

    /// A `sleep 60` group of ours.
    fn sleeper() -> std::process::Child {
        Command::new("sleep")
            .arg("60")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn the_guard_reports_in_while_still_the_intermediates_child() {
        // Fusor acknowledges the intermediate only after the guard's own report, sent once
        // it has renamed itself and leads its session: until then the guard stays a child of
        // the intermediate, so another Fusor's scan never sees it under init without its
        // fingerprint (PR #58 re-check).
        let mut task = sleeper();
        let pgid = Pid::from_raw(task.id() as i32).unwrap();
        let seen = std::cell::Cell::new(None);
        let guard = fork_guard_with(
            rustix::process::getpid(),
            pgid,
            None,
            START_WAIT,
            |_| {},
            |g, mid| seen.set(Some((crate::reap::parent_and_guard_of(g), mid))),
        );
        let _ = task.kill();
        let _ = task.wait();
        let guard = guard.unwrap();
        let (now, mid) = seen.get().expect("the hook ran before the acknowledgement");
        let (ppid, fingerprint) = now.expect("the guard's stat was readable");
        assert_eq!(ppid, mid, "the guard is still the intermediate's child");
        #[cfg(target_os = "linux")]
        assert!(fingerprint, "renamed and leading its session: {guard:?}");
        #[cfg(not(target_os = "linux"))]
        let _ = (fingerprint, guard);
    }

    #[test]
    fn the_guard_leaves_fusors_cwd_and_names_itself() {
        let mut task = sleeper();
        let pgid = Pid::from_raw(task.id() as i32).unwrap();
        let guard = spawn_guard(rustix::process::getpid(), pgid).unwrap();
        let cwd = crate::reap::cwd_of(guard.as_raw_nonzero().get());
        #[cfg(target_os = "linux")]
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", guard.as_raw_nonzero()));
        let _ = task.kill();
        let _ = task.wait();
        assert_eq!(cwd.as_deref(), Some(std::path::Path::new("/")));
        #[cfg(target_os = "linux")]
        assert_eq!(comm.unwrap(), "task-guard\n");
    }

    fn slow_hook() {
        let pause = libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        // SAFETY: nanosleep on a local.
        unsafe { libc::nanosleep(&pause, std::ptr::null_mut()) };
    }

    #[test]
    fn a_guard_that_does_not_report_in_time_fails_closed() {
        let mut task = sleeper();
        let pgid = Pid::from_raw(task.id() as i32).unwrap();
        let started = fork_guard(
            rustix::process::getpid(),
            pgid,
            Some(slow_hook),
            std::time::Duration::from_millis(100),
        );
        // The late guard goes on to watch the group; ending the group ends it.
        let _ = task.kill();
        let _ = task.wait();
        // The wait gave up ("no report in time") rather than seeing the guard report in or
        // exit, so it did not wait out the hook. The message, not a wall-clock bound, shows
        // it, so a slow runner cannot fail this.
        let e = started.unwrap_err();
        assert!(e.to_string().contains("did not start"), "{e}");
        assert!(e.to_string().contains("no report in time"), "{e}");
    }
}
