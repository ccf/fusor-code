//! Hand one already displayed authorisation URL to the system browser.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
const PROGRAM: &str = "/usr/bin/open";
#[cfg(target_os = "linux")]
const PROGRAM: &str = "/usr/bin/xdg-open";

#[cfg(target_os = "macos")]
const KEEP: &[&str] = &["HOME"];
#[cfg(target_os = "linux")]
const KEEP: &[&str] = &[
    "HOME",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

pub(crate) fn open(url: &str) -> bool {
    run(Path::new(PROGRAM), url)
}

fn run(program: &Path, url: &str) -> bool {
    let mut command = Command::new(program);
    command
        .arg(url)
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in KEEP {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    // SAFETY: setsid is async-signal-safe. Propagate failure through spawn.
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
    }
    // Start the worker first, so even a failure to start a thread cannot orphan a child.
    let deadline = Instant::now() + Duration::from_secs(2);
    let (send, result) = mpsc::channel();
    let _ = thread::Builder::new().spawn(move || launch(command, deadline, send));
    result
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or(false)
}

fn launch(mut command: Command, deadline: Instant, send: mpsc::Sender<bool>) {
    if Instant::now() >= deadline {
        return;
    }
    let Ok(mut child) = command.spawn() else {
        return;
    };
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = send.send(status.success());
                return;
            }
            Ok(None) => thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20)),
            ),
            Err(_) => break,
        }
    }
    // Kill only our direct child. A slow reap must not hold up the callback.
    let _ = child.kill();
    drop(send);
    let _ = child.wait();
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    pub(crate) fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    pub(crate) fn stand_in(path: &Path, url: &str) -> bool {
        assert_ne!(path, Path::new(super::PROGRAM));
        super::run(path, url)
    }

    pub(crate) fn reaped(path: &Path, start: Instant) {
        use rustix::process::{Pid, test_kill_process};
        assert!((Duration::from_secs(2)..Duration::from_secs(5)).contains(&start.elapsed()));
        let pid = fs::read_to_string(path).unwrap();
        let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
        while test_kill_process(pid).is_ok() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    }

    #[test]
    fn only_the_terminal_presenter_can_call_the_opener() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src.clone()];
        let mut calls = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let text = fs::read_to_string(&path).unwrap();
                let code: String = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.starts_with("//"))
                    .flat_map(str::split_whitespace)
                    .collect();
                // Test-only items can also appear between production functions.
                let code = code.split("#[cfg(test)]modtests{").next().unwrap();
                let code = code
                    .split("#[cfg(test)]pub(crate)modtests{")
                    .next()
                    .unwrap();
                let file = path.strip_prefix(&src).unwrap().to_str().unwrap();
                if file == "opener.rs" {
                    for (os, program) in
                        [("macos", "/usr/bin/open"), ("linux", "/usr/bin/xdg-open")]
                    {
                        assert_eq!(code.matches(program).count(), 1);
                        assert!(code.contains(&format!(
                            r#"#[cfg(target_os="{os}")]constPROGRAM:&str="{program}";"#
                        )));
                    }
                    assert!(
                        code.contains(
                            "pub(crate)fnopen(url:&str)->bool{run(Path::new(PROGRAM),url)}"
                        )
                    );
                    assert_eq!(code.matches("run(").count(), 2);
                    assert_eq!(code.matches("pub(").count(), 1);
                    assert_eq!(code.matches("Command::new(").count(), 1);
                    assert!(code.contains(
                        "Command::new(program);command.arg(url).current_dir(\"/\").env_clear()"
                    ));
                    assert_eq!(code.matches(".arg").count(), 1);
                    assert_eq!(code.matches(".spawn()").count(), 1);
                    for forbidden in [
                        "BROWSER",
                        "FUSOR_",
                        "feature=",
                        "debug_assertions",
                        "/bin/sh",
                        "env!(",
                        "env::var(",
                    ] {
                        assert!(!code.contains(forbidden), "{forbidden}");
                    }
                } else {
                    for name in ["/usr/bin/open", "xdg-open", r#""open""#] {
                        assert!(!code.contains(name), "{file} contains {name}");
                    }
                }
                for name in ["opener", "login::present"] {
                    for _ in code.matches(name) {
                        calls.push((file.to_owned(), name));
                    }
                }
                if file == "login.rs" {
                    assert!(
                        code.contains("present_with(warning,url,no_browser,crate::opener::open)")
                    );
                }
            }
        }
        calls.sort();
        assert_eq!(
            calls,
            [
                ("chatgpt/command.rs".into(), "login::present"),
                ("login.rs".into(), "opener"),
                ("main.rs".into(), "opener")
            ]
        );
    }
}
