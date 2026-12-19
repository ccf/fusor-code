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
// Preserve desktop and locale hints, excluding program names, search paths and loader settings.
#[cfg(target_os = "linux")]
const KEEP: &[&str] = &[
    "HOME",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "DESKTOP_SESSION",
    "KDE_FULL_SESSION",
    "KDE_SESSION_VERSION",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
];

pub(crate) fn open(url: &str) -> bool {
    run(Path::new(PROGRAM), url)
}

fn run(program: &Path, url: &str) -> bool {
    if !url.starts_with("https://") {
        return false;
    }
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
    fusor_tools::guard::close_fds_on_exec(&mut command);
    // SAFETY: this hook only calls async-signal-safe setsid and converts its
    // error without allocating. Both hooks report failures through spawn.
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

    #[test]
    fn the_opener_inherits_only_the_standard_descriptors() {
        use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_getfd, fcntl_setfd};
        use rustix::process::{Resource, getrlimit, setrlimit};
        use std::{env, os::fd::AsRawFd, process::Command};

        // Keep the inheritable file out of processes started by parallel tests.
        const CHILD: &str = "FUSOR_TEST_OPENER_FDS";
        if env::var_os(CHILD).is_none() {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("stand-in");
        // Re-exec to drop the shell's script descriptor. The glob's directory
        // descriptor is already closed by the time we check each entry.
        script(
            &program,
            r#"
            exec /bin/sh -c '
                for fd in /dev/fd/*; do
                    if [ -e "$fd" ]; then echo "$fd"; fi
                done
            ' > "$0.fds"
        "#,
        );
        let extra = fs::File::create(dir.path().join("private")).unwrap();
        assert!(extra.as_raw_fd() > 2);
        let high = fcntl_dupfd_cloexec(&extra, 64).unwrap();
        fcntl_setfd(&extra, FdFlags::empty()).unwrap();
        fcntl_setfd(&high, FdFlags::empty()).unwrap();
        // An inherited descriptor can outlive a reduction of the open-file limit.
        let mut limit = getrlimit(Resource::Nofile);
        limit.current = Some(32);
        setrlimit(Resource::Nofile, limit).unwrap();
        assert!(stand_in(&program, "https://example.test/"));
        assert_eq!(fcntl_getfd(&extra).unwrap(), FdFlags::empty());
        assert_eq!(fcntl_getfd(&high).unwrap(), FdFlags::empty());
        let fds = fs::read_to_string(program.with_extension("fds")).unwrap();
        assert_eq!(fds, "/dev/fd/0\n/dev/fd/1\n/dev/fd/2\n");
    }

    #[test]
    fn only_https_urls_reach_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("stand-in");
        let marker = program.with_extension("started");
        script(&program, r#"echo started > "$0.started""#);
        for url in ["-a Calculator --args x", "http://example.test/"] {
            let accepted = stand_in(&program, url);
            assert!(!marker.exists(), "started the child for {url}");
            assert!(!accepted);
        }
        assert!(stand_in(&program, "https://example.test/"));
        assert!(marker.exists());
    }

    pub(crate) fn reaped(path: &Path, start: Instant) {
        use rustix::process::{Pid, test_kill_process};
        let limit = Duration::from_millis(3500);
        let elapsed = start.elapsed();
        assert!(
            (Duration::from_secs(2)..limit).contains(&elapsed),
            "{elapsed:?}"
        );
        let pid = fs::read_to_string(path).unwrap();
        let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
        while test_kill_process(pid).is_ok() && start.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    }

    #[test]
    fn only_the_terminal_presenter_can_call_the_opener() {
        // Split the names so these guard literals don't count as uses in test code.
        const PRESENTER: &str = concat!("present_", "login_page");
        const OPEN: &str = concat!("opener::", "open");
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
                let full: String = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.starts_with("//"))
                    .flat_map(str::split_whitespace)
                    .collect();
                // Test-only items can also appear between production functions.
                let code = full.split("#[cfg(test)]modtests{").next().unwrap();
                let code = code
                    .split("#[cfg(test)]pub(crate)modtests{")
                    .next()
                    .unwrap();
                let file = path.strip_prefix(&src).unwrap().to_str().unwrap();
                for name in [PRESENTER, OPEN] {
                    assert!(
                        !full[code.len()..].contains(name),
                        "test code in {file} names {name}"
                    );
                }
                if file == "opener.rs" {
                    for (os, program) in
                        [("macos", "/usr/bin/open"), ("linux", "/usr/bin/xdg-open")]
                    {
                        assert_eq!(code.matches(program).count(), 1);
                        assert!(code.contains(&format!(
                            r#"#[cfg(target_os="{os}")]constPROGRAM:&str="{program}";"#
                        )));
                    }
                    for (os, keep) in [
                        ("macos", r#""HOME""#),
                        (
                            "linux",
                            concat!(
                                r#""HOME","DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","#,
                                r#""DBUS_SESSION_BUS_ADDRESS","XDG_CURRENT_DESKTOP","XDG_SESSION_TYPE","#,
                                r#""DESKTOP_SESSION","KDE_FULL_SESSION","KDE_SESSION_VERSION","#,
                                r#""LANG","LC_ALL","LC_CTYPE","#,
                            ),
                        ),
                    ] {
                        assert!(
                            code.contains(&format!(
                                r#"#[cfg(target_os="{os}")]constKEEP:&[&str]=&[{keep}];"#
                            )),
                            "{os} KEEP"
                        );
                    }
                    assert!(
                        code.contains(
                            "pub(crate)fnopen(url:&str)->bool{run(Path::new(PROGRAM),url)}"
                        )
                    );
                    assert_eq!(code.matches("run(").count(), 2);
                    assert_eq!(code.matches("pub(").count(), 1);
                    assert_eq!(code.matches("Command::new(").count(), 1);
                    assert_eq!(code.matches("var_os(").count(), 1);
                    assert!(code.contains(concat!(
                        "fnrun(program:&Path,url:&str)->bool{",
                        r#"if!url.starts_with("https://"){returnfalse;}"#,
                        "letmutcommand=Command::new(program);",
                        r#"command.arg(url).current_dir("/").env_clear()"#,
                        r#".env("PATH","/usr/bin:/bin")"#,
                        ".stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());",
                        "forkeyinKEEP{ifletSome(value)=std::env::var_os(key){command.env(key,value);}}",
                        "fusor_tools::guard::close_fds_on_exec(&mutcommand);",
                        "unsafe{command.pre_exec(||rustix::process::setsid().map(|_|()).map_err(Into::into));}",
                    )));
                    assert_eq!(code.matches(".pre_exec(").count(), 1);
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
                for name in ["opener", PRESENTER] {
                    for _ in code.matches(name) {
                        calls.push((file.to_owned(), name));
                    }
                }
                if file == "login.rs" {
                    assert_eq!(code.matches("present_with(").count(), 2);
                    assert!(code.contains(&format!(
                        "present_with(warning,url,no_browser,crate::{OPEN})"
                    )));
                }
            }
        }
        calls.sort();
        assert_eq!(
            calls,
            [
                ("chatgpt/command.rs".into(), PRESENTER),
                ("login.rs".into(), "opener"),
                ("login.rs".into(), PRESENTER),
                ("login.rs".into(), PRESENTER),
                ("main.rs".into(), "opener")
            ]
        );
    }
}
