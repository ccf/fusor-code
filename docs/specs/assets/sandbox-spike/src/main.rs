//! `fusor-sbx`: Spike 18 prototype of Fusor's optional OS sandbox.
//!
//! ```text
//! fusor-sbx run --task DIR [--read DIR]... [--cache DIR]... [--allow HOST]... -- CMD [ARGS]...
//! ```
//!
//! - reads: the task directory, `--read` toolchain directories, `--cache`
//!   directories and a fixed set of system paths;
//! - writes: the task directory only;
//! - network: none, except an HTTP CONNECT proxy owned by this process that
//!   admits only `--allow` hosts on port 443.
//!
//! macOS runs the command under Seatbelt (`sandbox-exec`). Linux runs it under
//! bubblewrap, with a seccomp filter installed by `fusor-sbx __inner` inside
//! the sandbox just before the command starts.

mod proxy;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

use std::path::PathBuf;
use std::process::ExitCode;

pub struct Spec {
    pub task: PathBuf,
    pub reads: Vec<PathBuf>,
    pub caches: Vec<PathBuf>,
    pub allow: Vec<String>,
    pub cmd: Vec<String>,
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: fusor-sbx run --task DIR [--read DIR]... [--cache DIR]... [--allow HOST]... -- CMD [ARGS]..."
    );
    ExitCode::from(2)
}

fn canon(p: &str) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|e| {
        eprintln!("fusor-sbx: {p}: {e}");
        std::process::exit(2)
    })
}

fn parse_run(args: &[String]) -> Option<Spec> {
    let mut spec = Spec {
        task: PathBuf::new(),
        reads: vec![],
        caches: vec![],
        allow: vec![],
        cmd: vec![],
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--task" => spec.task = canon(it.next()?),
            "--read" => spec.reads.push(canon(it.next()?)),
            "--cache" => spec.caches.push(canon(it.next()?)),
            "--allow" => spec.allow.push(it.next()?.clone()),
            "--" => {
                spec.cmd = it.cloned().collect();
                break;
            }
            _ => return None,
        }
    }
    (!spec.task.as_os_str().is_empty() && !spec.cmd.is_empty()).then_some(spec)
}

/// Mark every descriptor above stderr close-on-exec, so nothing the harness
/// inherited (an open secret file, a socket) reaches the sandboxed command.
/// Descriptors the harness opens later are close-on-exec already. A fixed
/// range is not enough: a raised `ulimit -n` allows descriptors past 1023.
fn close_inherited_fds() {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        // SAFETY: close_range only changes descriptor flags.
        let r =
            unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC) };
        // Spike switch: FUSOR_SBX_NO_CLOSE_RANGE exercises the fallback below.
        if r == 0 && std::env::var_os("FUSOR_SBX_NO_CLOSE_RANGE").is_none() {
            return;
        }
    }
    // macOS, or a Linux kernel before 5.11: walk the open descriptors.
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let fds: Vec<libc::c_int> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .filter(|&fd| fd > 2)
            .collect(),
        Err(e) => {
            eprintln!("fusor-sbx: cannot list {dir}: {e}");
            std::process::exit(126)
        }
    };
    for fd in fds {
        // SAFETY: fcntl on a descriptor number; one that has closed just fails.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}

/// Credential files and directories that toolchain and cache roots can hold:
/// registry tokens for cargo, npm and PyPI, and the GitHub CLI's login.
const CREDENTIAL_NAMES: &[&str] = &[
    "credentials.toml",
    "credentials",
    ".cargo/credentials.toml",
    ".cargo/credentials",
    ".npmrc",
    ".pypirc",
    ".config/gh",
    "gh/hosts.yml",
];

/// The credential paths that exist under the given read roots. The backends
/// hide them: Seatbelt denies them, bubblewrap mounts over them.
pub fn credential_paths<'a>(roots: impl Iterator<Item = &'a PathBuf>) -> Vec<PathBuf> {
    roots
        .flat_map(|r| CREDENTIAL_NAMES.iter().map(move |n| r.join(n)))
        .filter(|p| p.exists())
        .collect()
}

fn main() -> ExitCode {
    close_inherited_fds();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => match parse_run(&args[1..]) {
            Some(spec) => run(spec),
            None => usage(),
        },
        #[cfg(target_os = "linux")]
        Some("__inner") => linux::inner(&args[1..]),
        _ => usage(),
    }
}

#[cfg(target_os = "macos")]
fn run(spec: Spec) -> ExitCode {
    macos::run(spec)
}

#[cfg(target_os = "linux")]
fn run(spec: Spec) -> ExitCode {
    linux::run(spec)
}

/// Environment for the sandboxed command: nothing inherited but `PATH`,
/// `TERM` and `LANG`, so provider keys and other secrets never cross over.
pub fn child_env(spec: &Spec, proxy_url: &str) -> Vec<(String, String)> {
    let mut env = vec![
        ("HOME".into(), spec.task.display().to_string()),
        (
            "TMPDIR".into(),
            spec.task.join(".tmp").display().to_string(),
        ),
    ];
    for k in ["PATH", "TERM", "LANG"] {
        if let Ok(v) = std::env::var(k) {
            env.push((k.into(), v));
        }
    }
    for k in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        env.push((k.into(), proxy_url.into()));
    }
    env
}
