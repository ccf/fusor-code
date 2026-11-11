//! macOS backend: a Seatbelt profile generated per run, applied with
//! `/usr/bin/sandbox-exec -p`.
//!
//! The profile is written for Fusor from Apple's Seatbelt operations and from
//! what the probe commands needed. Codex's public Seatbelt policies were read
//! as a reference; no rule text was copied from them.

use crate::{Spec, child_env, proxy};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, ExitCode};

/// System paths every command needs to start: binaries, libraries, the dyld
/// cache, locale and timezone data, and the CA bundle.
const SYSTEM_READS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library/Apple",
    "/Library/Developer/CommandLineTools",
    "/Library/Preferences",
    "/private/etc",
    "/private/var/db/timezone",
    "/private/var/db/dyld",
    "/opt/homebrew",
    "/dev",
];

fn quote(p: &Path) -> String {
    // SBPL strings use C-style escapes.
    format!(
        "\"{}\"",
        p.display()
            .to_string()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    )
}

pub fn profile(spec: &Spec, proxy_port: u16) -> String {
    let mut reads: Vec<String> = SYSTEM_READS.iter().map(|p| quote(Path::new(p))).collect();
    reads.extend(spec.reads.iter().chain(&spec.caches).map(|p| quote(p)));
    reads.push(quote(&spec.task));
    let reads = reads
        .iter()
        .map(|p| format!("  (subpath {p})"))
        .collect::<Vec<_>>()
        .join("\n");
    let task = quote(&spec.task);
    // Later rules win in SBPL, so these denials override the reads above.
    let creds: String = crate::credential_paths(spec.reads.iter().chain(&spec.caches))
        .iter()
        .map(|p| {
            let kind = if p.is_dir() { "subpath" } else { "literal" };
            format!("(deny file-read* ({kind} {}))\n", quote(p))
        })
        .collect();
    format!(
        r#"(version 1)
(deny default)

; processes: the command and its children, which inherit this profile
(allow process-exec process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow sysctl-read)

; directory traversal needs stat on every ancestor; contents stay closed
(allow file-read-metadata)

; dyld opens the root directory itself (a listing of / only)
(allow file-read* (literal "/"))
(allow file-read*
{reads})

; credential files inside the read set
{creds}
(allow file-write*
  (subpath {task})
  (literal "/dev/null")
  (literal "/dev/tty")
  (literal "/dev/dtracehelper"))
(allow file-ioctl (literal "/dev/tty") (literal "/dev/dtracehelper"))
(allow pseudo-tty)

; user and group lookups, and certificate trust for TLS clients
(allow mach-lookup
  (global-name "com.apple.system.opendirectoryd.libinfo")
  (global-name "com.apple.SecurityServer")
  (global-name "com.apple.trustd.agent")
  (global-name "com.apple.system.notification_center"))
(allow ipc-posix-shm-read-data (ipc-posix-name "apple.shm.notification_center"))

; network: only the harness proxy on localhost
(allow network-outbound (remote ip "localhost:{proxy_port}"))
"#
    )
}

pub fn run(spec: Spec) -> ExitCode {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind proxy");
    let port = listener.local_addr().expect("proxy addr").port();
    proxy::serve_tcp(
        listener,
        proxy::Allowlist::new(&spec.allow),
        proxy::Limits::default(),
    );
    let _ = std::fs::create_dir_all(spec.task.join(".tmp"));

    let mut profile = profile(&spec, port);
    // Spike switch for experiments: append rules from a file.
    if let Some(extra) = std::env::var_os("FUSOR_SBX_PROFILE_APPEND") {
        profile.push_str(&std::fs::read_to_string(extra).expect("read profile addition"));
    }
    if std::env::var_os("FUSOR_SBX_PRINT_PROFILE").is_some() {
        eprintln!("{profile}");
    }
    let status = Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(&profile)
        .args(&spec.cmd)
        .env_clear()
        .envs(child_env(&spec, &format!("http://127.0.0.1:{port}")))
        .current_dir(&spec.task)
        .status();
    match status {
        Ok(s) => ExitCode::from(s.code().unwrap_or(128) as u8),
        Err(e) => {
            eprintln!("fusor-sbx: sandbox-exec: {e}");
            ExitCode::from(126)
        }
    }
}
