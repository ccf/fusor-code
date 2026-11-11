//! Linux backend: bubblewrap for namespaces and the filesystem view, and a
//! seccomp filter for the command.
//!
//! `run` (harness side) starts the proxy on a Unix socket and launches
//! `bwrap` with every namespace unshared, the network included, so the
//! sandbox has only its own loopback. The socket is bind-mounted in.
//!
//! `__inner` (sandbox side) listens on 127.0.0.1:3128 inside the sandbox and
//! relays each connection to the proxy socket. It then starts the command
//! with `PR_SET_NO_NEW_PRIVS` and the seccomp filter below. The relay itself
//! is not filtered, because it must open Unix sockets; the command cannot.
//! The relay marks itself non-dumpable first: otherwise the command, which
//! runs as the same uid, could write the relay's memory through
//! `/proc/<pid>/mem` and run code outside the filter.

use crate::{Spec, child_env, proxy};
use std::io;
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;

const IN_DIR: &str = "/run/fusor";
const IN_SOCK: &str = "/run/fusor/proxy.sock";
const IN_SELF: &str = "/run/fusor/fusor-sbx";
const IN_PORT: u16 = 3128;

/// Read-only system paths. `-try` binds skip a path the host lacks.
const SYSTEM_READS: &[&str] = &[
    "/usr",
    "/etc/alternatives",
    "/etc/ld.so.cache",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/localtime",
];

/// `--disable-userns` arrived in bubblewrap 0.8.0.
const DISABLE_USERNS_SINCE: (u32, u32) = (0, 8);

fn bwrap_version(bwrap: &Path) -> Option<(u32, u32)> {
    let out = Command::new(bwrap)
        .arg("--version")
        .env_clear()
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut nums = text.split_whitespace().last()?.split('.');
    Some((nums.next()?.parse().ok()?, nums.next()?.parse().ok()?))
}

/// A fresh private directory: mode 0700, a name nobody chose before us.
/// `mkdtemp` fails rather than reuse an existing path.
fn private_rundir() -> PathBuf {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let template = CString::new(base.join("fusor-sbx-XXXXXX").as_os_str().as_bytes()).unwrap();
    let raw = template.into_raw();
    // SAFETY: raw is a NUL-terminated buffer we own; mkdtemp edits it in place.
    let made = unsafe { libc::mkdtemp(raw) };
    let path = unsafe { CString::from_raw(raw) };
    if made.is_null() {
        panic!("mkdtemp: {}", io::Error::last_os_error());
    }
    PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes()))
}

fn bwrap_path() -> PathBuf {
    std::env::var_os("FUSOR_BWRAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/bin/bwrap".into())
}

pub fn run(spec: Spec) -> ExitCode {
    let rundir = private_rundir();
    let sock = rundir.join("proxy.sock");
    let listener = UnixListener::bind(&sock).expect("bind proxy socket");
    proxy::serve_unix(
        listener,
        proxy::Allowlist::new(&spec.allow),
        proxy::Limits::default(),
    );
    let _ = std::fs::create_dir_all(spec.task.join(".tmp"));
    let me = std::env::current_exe().expect("current exe");

    let bwrap = bwrap_path();
    let mut cmd = Command::new(&bwrap);
    // bwrap becomes PID 1 of the sandbox's PID namespace, and its environment
    // is readable there through /proc/1/environ, so it must not inherit the
    // harness environment (provider keys included).
    cmd.env_clear();
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        // No bwrap init process inside the sandbox: it would run outside the
        // seccomp filter with memory the command could write. The relay is
        // PID 1 instead, and it is non-dumpable.
        "--as-pid-1",
    ]);
    // Stop the sandbox from making nested user namespaces, where the seccomp
    // filter's namespace rules would be the only barrier.
    // It writes /proc/sys/user/max_user_namespaces, so it needs a fresh /proc.
    let bind_proc = std::env::var("FUSOR_SBX_PROC").as_deref() == Ok("bind");
    match bwrap_version(&bwrap) {
        Some(v) if v >= DISABLE_USERNS_SINCE && !bind_proc => {
            cmd.args(["--unshare-user", "--disable-userns"]);
        }
        Some(v) if v >= DISABLE_USERNS_SINCE => {
            eprintln!(
                "fusor-sbx: /proc is bound read-only, so no --disable-userns; relying on seccomp"
            )
        }
        v => eprintln!("fusor-sbx: bwrap {v:?} lacks --disable-userns; relying on seccomp"),
    }
    for p in SYSTEM_READS {
        cmd.args(["--ro-bind-try", p, p]);
    }
    // Merged-/usr layout, as on Ubuntu 24.04 and Debian 12.
    for (link, target) in [
        ("/bin", "usr/bin"),
        ("/sbin", "usr/sbin"),
        ("/lib", "usr/lib"),
    ] {
        cmd.args(["--symlink", target, link]);
    }
    if Path::new("/lib64").exists() {
        cmd.args(["--symlink", "usr/lib64", "/lib64"]);
    }
    // Spike switch: a container whose /proc has masked paths refuses a fresh
    // procfs mount; FUSOR_SBX_PROC=bind reuses the outer /proc read-only.
    if bind_proc {
        cmd.args(["--ro-bind", "/proc", "/proc"]);
    } else {
        cmd.args(["--proc", "/proc"]);
    }
    cmd.args(["--dev", "/dev", "--tmpfs", "/tmp"]);
    for p in spec.reads.iter().chain(&spec.caches) {
        cmd.arg("--ro-bind").arg(p).arg(p);
    }
    // Credential files inside the read set: empty file over a file, empty
    // tmpfs over a directory.
    for p in crate::credential_paths(spec.reads.iter().chain(&spec.caches)) {
        if p.is_dir() {
            cmd.arg("--tmpfs").arg(&p);
        } else {
            cmd.arg("--ro-bind").arg("/dev/null").arg(&p);
        }
    }
    cmd.arg("--bind").arg(&spec.task).arg(&spec.task);
    cmd.args(["--dir", IN_DIR]);
    cmd.arg("--ro-bind").arg(&me).arg(IN_SELF);
    cmd.arg("--bind").arg(&sock).arg(IN_SOCK);
    cmd.arg("--chdir").arg(&spec.task);
    for (k, v) in child_env(&spec, &format!("http://127.0.0.1:{IN_PORT}")) {
        cmd.args(["--setenv", &k, &v]);
    }
    cmd.args(["--", IN_SELF, "__inner"]);
    // Spike switch for the negative control: run the command without the
    // seccomp filter, to show which probe checks the filter is responsible for.
    if std::env::var_os("FUSOR_SBX_NO_SECCOMP").is_some() {
        cmd.arg("--no-seccomp");
    }
    // Spike switch for the /proc/<relay>/mem check: leave the relay dumpable.
    if std::env::var_os("FUSOR_SBX_RELAY_DUMPABLE").is_some() {
        cmd.arg("--dumpable");
    }
    cmd.arg("--").args(&spec.cmd);

    let status = cmd.status();
    let _ = std::fs::remove_dir_all(&rundir);
    match status {
        Ok(s) => ExitCode::from(s.code().unwrap_or(128) as u8),
        Err(e) => {
            eprintln!("fusor-sbx: bwrap: {e}");
            ExitCode::from(126)
        }
    }
}

/// Inside the sandbox: relay 127.0.0.1:3128 to the proxy socket, then run the
/// command under the seccomp filter.
pub fn inner(args: &[String]) -> ExitCode {
    let cmd: Vec<&String> = args.iter().skip_while(|a| *a != "--").skip(1).collect();
    let Some((prog, rest)) = cmd.split_first() else {
        return ExitCode::from(2);
    };
    let flags: Vec<&String> = args.iter().take_while(|a| *a != "--").collect();
    if !flags.iter().any(|a| *a == "--dumpable") {
        // SAFETY: plain prctl call. Children get a fresh dumpable flag at exec.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            eprintln!("fusor-sbx: PR_SET_DUMPABLE: {}", io::Error::last_os_error());
            return ExitCode::from(126);
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", IN_PORT)).expect("bind relay");
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            thread::spawn(move || {
                let Ok(up) = UnixStream::connect(IN_SOCK) else {
                    return;
                };
                let (Ok(mut c2), Ok(mut u2)) = (conn.try_clone(), up.try_clone()) else {
                    return;
                };
                let t = thread::spawn(move || {
                    let _ = io::copy(&mut c2, &mut u2);
                    let _ = u2.shutdown(std::net::Shutdown::Write);
                });
                let (mut conn, mut up) = (conn, up);
                let _ = io::copy(&mut up, &mut conn);
                let _ = conn.shutdown(std::net::Shutdown::Write);
                let _ = t.join();
            });
        }
    });
    let filter = seccomp::program();
    let mut child = Command::new(prog);
    child.args(rest);
    if !flags.iter().any(|a| *a == "--no-seccomp") {
        // SAFETY: only async-signal-safe calls (prctl) run between fork and exec.
        unsafe {
            child.pre_exec(move || seccomp::install(&filter));
        }
    }
    match child.status() {
        Ok(s) => ExitCode::from(s.code().unwrap_or(128) as u8),
        Err(e) => {
            eprintln!("fusor-sbx: {prog}: {e}");
            ExitCode::from(127)
        }
    }
}

/// A hand-assembled classic-BPF seccomp filter.
///
/// - `socket(AF_UNIX | AF_VSOCK, ...)` fails with EPERM; inet sockets stay
///   open, but the network namespace holds only loopback and the relay.
/// - New namespaces fail with EPERM (`unshare`, `setns`, `clone` with a
///   namespace flag); `clone3` fails with ENOSYS so libc falls back to
///   `clone`, whose flags the filter can see.
/// - `ptrace`, `process_vm_readv`/`writev`, `pidfd_getfd` and `kcmp` fail
///   with EPERM, so the command cannot reach into the unfiltered relay.
/// - Mounts, the keyring, `bpf`, `perf_event_open`, `userfaultfd` and
///   `io_uring` fail with EPERM. `io_uring` could open sockets without
///   passing through the `socket` check.
/// - Any other audit architecture is killed, so the 32-bit table cannot be
///   used to step around the numbers above. On x86_64 the x32 ABI shares
///   `AUDIT_ARCH_X86_64` and marks its numbers with bit 30, so numbers at or
///   above 0x4000_0000 are killed too. That branch is untested: the spike ran
///   only on arm64.
mod seccomp {
    use libc::{sock_filter, sock_fprog};
    use std::io;

    const LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
    const JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
    const JSET_K: u16 = 0x45; // BPF_JMP | BPF_JSET | BPF_K
    #[cfg_attr(not(any(test, target_arch = "x86_64")), allow(dead_code))]
    const JGE_K: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
    const RET_K: u16 = 0x06; // BPF_RET | BPF_K

    const RET_ALLOW: u32 = 0x7fff_0000;
    const RET_KILL: u32 = 0x8000_0000; // SECCOMP_RET_KILL_PROCESS
    const RET_ERRNO: u32 = 0x0005_0000;

    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;

    const OFF_NR: u32 = 0;
    const OFF_ARCH: u32 = 4;
    const OFF_ARG0: u32 = 16; // low 32 bits on little-endian

    const NS_FLAGS: u32 = (libc::CLONE_NEWNS
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWCGROUP) as u32;

    const DENY_EPERM: &[libc::c_long] = &[
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_getfd,
        libc::SYS_kcmp,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
    ];

    #[derive(Clone, Copy)]
    enum To {
        Next,
        Eperm,
        Enosys,
        Sock,
        Clone,
        #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
        Kill,
    }

    struct Asm(Vec<(u16, To, To, u32)>);

    impl Asm {
        fn op(&mut self, code: u16, k: u32) {
            self.0.push((code, To::Next, To::Next, k));
        }
        fn jump(&mut self, code: u16, k: u32, jt: To, jf: To) {
            self.0.push((code, jt, jf, k));
        }
    }

    pub fn program() -> Vec<sock_filter> {
        let mut a = Asm(Vec::new());
        a.op(LD_W_ABS, OFF_ARCH);
        a.jump(JEQ_K, ARCH, To::Next, To::Next); // patched below: jt=+1
        let arch_check = a.0.len() - 1;
        a.op(RET_K, RET_KILL);
        a.op(LD_W_ABS, OFF_NR);
        #[cfg(target_arch = "x86_64")]
        {
            // x32: same audit arch, numbers with __X32_SYSCALL_BIT set.
            a.jump(JGE_K, 0x4000_0000, To::Kill, To::Next);
        }
        for nr in DENY_EPERM {
            a.jump(JEQ_K, *nr as u32, To::Eperm, To::Next);
        }
        a.jump(JEQ_K, libc::SYS_clone3 as u32, To::Enosys, To::Next);
        a.jump(JEQ_K, libc::SYS_socket as u32, To::Sock, To::Next);
        a.jump(JEQ_K, libc::SYS_clone as u32, To::Clone, To::Next);
        a.op(RET_K, RET_ALLOW);
        let sock = a.0.len();
        a.op(LD_W_ABS, OFF_ARG0);
        a.jump(JEQ_K, libc::AF_UNIX as u32, To::Eperm, To::Next);
        a.jump(JEQ_K, libc::AF_VSOCK as u32, To::Eperm, To::Next);
        a.op(RET_K, RET_ALLOW);
        let clone = a.0.len();
        a.op(LD_W_ABS, OFF_ARG0);
        a.jump(JSET_K, NS_FLAGS, To::Eperm, To::Next);
        a.op(RET_K, RET_ALLOW);
        let eperm = a.0.len();
        a.op(RET_K, RET_ERRNO | libc::EPERM as u32);
        let enosys = a.0.len();
        a.op(RET_K, RET_ERRNO | libc::ENOSYS as u32);
        let kill = a.0.len();
        a.op(RET_K, RET_KILL);

        let target = |to: To| match to {
            To::Next => None,
            To::Eperm => Some(eperm),
            To::Enosys => Some(enosys),
            To::Sock => Some(sock),
            To::Clone => Some(clone),
            To::Kill => Some(kill),
        };
        a.0.iter()
            .enumerate()
            .map(|(i, &(code, jt, jf, k))| {
                let rel = |to| target(to).map_or(0, |t: usize| (t - i - 1) as u8);
                let mut jt = rel(jt);
                if i == arch_check {
                    jt = 1;
                }
                sock_filter {
                    code,
                    jt,
                    jf: rel(jf),
                    k,
                }
            })
            .collect()
    }

    pub fn install(filter: &[sock_filter]) -> io::Result<()> {
        let prog = sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr() as *mut _,
        };
        // SAFETY: plain prctl calls with a valid filter pointer.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &prog as *const sock_fprog,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Run the filter the way the kernel does, for the opcodes it uses.
        fn eval(prog: &[sock_filter], arch: u32, nr: u32, arg0: u32) -> u32 {
            let (mut acc, mut pc) = (0u32, 0usize);
            loop {
                let f = prog[pc];
                pc += 1;
                match f.code {
                    LD_W_ABS => {
                        acc = match f.k {
                            OFF_NR => nr,
                            OFF_ARCH => arch,
                            OFF_ARG0 => arg0,
                            k => panic!("load at {k}"),
                        }
                    }
                    JEQ_K | JSET_K | JGE_K => {
                        let hit = match f.code {
                            JEQ_K => acc == f.k,
                            JSET_K => acc & f.k != 0,
                            _ => acc >= f.k,
                        };
                        pc += if hit { f.jt } else { f.jf } as usize;
                    }
                    RET_K => return f.k,
                    c => panic!("opcode {c:#x}"),
                }
            }
        }

        const EPERM: u32 = RET_ERRNO | libc::EPERM as u32;

        #[test]
        fn cross_process_memory_and_fd_calls_are_denied() {
            let p = program();
            for nr in [
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
                libc::SYS_pidfd_getfd,
                libc::SYS_kcmp,
                libc::SYS_ptrace,
            ] {
                assert_eq!(eval(&p, ARCH, nr as u32, 0), EPERM, "syscall {nr}");
            }
        }

        #[test]
        fn sockets_and_clone_flags() {
            let p = program();
            let socket = libc::SYS_socket as u32;
            assert_eq!(eval(&p, ARCH, socket, libc::AF_UNIX as u32), EPERM);
            assert_eq!(eval(&p, ARCH, socket, libc::AF_VSOCK as u32), EPERM);
            assert_eq!(eval(&p, ARCH, socket, libc::AF_INET as u32), RET_ALLOW);
            let clone = libc::SYS_clone as u32;
            assert_eq!(eval(&p, ARCH, clone, libc::CLONE_NEWUSER as u32), EPERM);
            assert_eq!(eval(&p, ARCH, clone, libc::CLONE_THREAD as u32), RET_ALLOW);
            assert_eq!(eval(&p, ARCH, libc::SYS_read as u32, 0), RET_ALLOW);
            assert_eq!(eval(&p, 0x4000_0003, libc::SYS_read as u32, 0), RET_KILL);
        }

        #[cfg(target_arch = "x86_64")]
        #[test]
        fn x32_syscall_numbers_are_refused() {
            let p = program();
            // x32 shares AUDIT_ARCH_X86_64 and sets bit 30 in the number.
            let x32_process_vm_writev = 0x4000_0000 | 541;
            assert_ne!(eval(&p, ARCH, x32_process_vm_writev, 0), RET_ALLOW);
            assert_ne!(
                eval(&p, ARCH, 0x4000_0000 | libc::SYS_read as u32, 0),
                RET_ALLOW
            );
        }
    }
}
