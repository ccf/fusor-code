//! Task processes: the guard, the reaper and local execution (Rulings 39, 73, 83 and 88).
//!
//! Every test here forks, so they take one lock and run one at a time: a fork in another
//! test holds a copy of every descriptor until it closes or execs, which would make the lock
//! test below see a lock that is not the guard's.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fusor_tools::guard::spawn_guard;
use fusor_tools::reap::{kill_marked, kill_marked_in, processes_in};
use fusor_tools::task_env::sidekick_env;
use fusor_tools::{Exec, ExecOutcome, ExecSpec, LocalExec, ProcessGroups};
use rustix::process::{Pid, Signal, getpid, kill_process, kill_process_group, test_kill_process};

/// The variable that turns a run of this binary into a stand-in Fusor; see
/// [`stand_in_parent`].
const STAND_IN: &str = "FUSOR_TEST_STAND_IN_PGID";

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A mark no other test or run uses.
fn unique_session() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "guard-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn pid(raw: i32) -> Pid {
    Pid::from_raw(raw).unwrap()
}

fn raw(p: Pid) -> i32 {
    p.as_raw_nonzero().get()
}

/// Whether process `p` has gone, polling for up to `within`: an orphan is reaped by init
/// asynchronously.
fn gone(p: i32, within: Duration) -> bool {
    let end = Instant::now() + within;
    loop {
        match test_kill_process(pid(p)) {
            Err(e) if e == rustix::io::Errno::SRCH => return true,
            _ if Instant::now() >= end => return false,
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Waits up to `within` for our child to exit, reaping it.
fn exits_within(child: &mut Child, within: Duration) -> bool {
    let end = Instant::now() + within;
    loop {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills and reaps a child, whatever state it is in.
fn kill_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// `sleep 60` as the leader of a new process group, unmarked, in `cwd`.
fn sleeper_group(cwd: &Path) -> Child {
    Command::new("sleep")
        .arg("60")
        .current_dir(cwd)
        .env_remove("FUSOR_TASK")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn tempdir() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let p = fs::canonicalize(t.path()).unwrap();
    (t, p)
}

/// Not a test of its own: when [`STAND_IN`] is set, this run of the binary plays Fusor. It
/// starts a guard over the group named there, prints the guard's pid, and waits until its
/// stdin closes or it is killed.
#[test]
fn stand_in_parent() {
    let Ok(pgid) = std::env::var(STAND_IN) else {
        return;
    };
    let guard = spawn_guard(getpid(), pid(pgid.parse().unwrap())).unwrap();
    println!("GUARD {}", raw(guard));
    let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0u8; 1]);
}

/// A stand-in Fusor in its own process group, guarding group `pgid`, and its guard's pid.
fn stand_in(pgid: i32) -> (Child, i32) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "stand_in_parent",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(STAND_IN, pgid.to_string())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    for line in out.lines() {
        let line = line.unwrap();
        // libtest prints the test's name on the same line.
        if let Some((_, g)) = line.split_once("GUARD ") {
            return (child, g.trim().parse().unwrap());
        }
    }
    kill_reap(&mut child);
    panic!("the stand-in printed no guard pid");
}

#[test]
fn guard_kills_group_when_parent_dies() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut task = sleeper_group(&dir);
    let (mut parent, guard) = stand_in(task.id() as i32);
    kill_process(pid(parent.id() as i32), Signal::KILL).unwrap();
    parent.wait().unwrap();
    let killed = exits_within(&mut task, Duration::from_secs(2));
    if !killed {
        kill_reap(&mut task);
    }
    assert!(killed, "the guard did not kill the task group");
    assert!(
        gone(guard, Duration::from_secs(2)),
        "the guard outlived its work"
    );
}

#[test]
fn guard_survives_sigkill_of_parents_process_group() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut task = sleeper_group(&dir);
    let (mut parent, guard) = stand_in(task.id() as i32);
    // The guard was forked inside the stand-in's group; `setsid` took it out.
    kill_process_group(pid(parent.id() as i32), Signal::KILL).unwrap();
    parent.wait().unwrap();
    let killed = exits_within(&mut task, Duration::from_secs(2));
    if !killed {
        kill_reap(&mut task);
    }
    assert!(killed, "the guard died with its parent's group");
    assert!(gone(guard, Duration::from_secs(2)));
}

#[test]
fn guard_survives_sighup() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut task = sleeper_group(&dir);
    let (mut parent, guard) = stand_in(task.id() as i32);
    for sig in [Signal::HUP, Signal::INT, Signal::TERM, Signal::PIPE] {
        kill_process(pid(guard), sig).unwrap();
    }
    assert!(!gone(guard, Duration::ZERO), "a signal killed the guard");
    // Proof the guard is still working: the parent dies and the group is killed.
    kill_process(pid(parent.id() as i32), Signal::KILL).unwrap();
    parent.wait().unwrap();
    let killed = exits_within(&mut task, Duration::from_secs(2));
    if !killed {
        kill_reap(&mut task);
    }
    assert!(killed, "the guard stopped working after the signals");
}

#[test]
fn guard_exits_when_group_is_empty() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut task = sleeper_group(&dir);
    let guard = spawn_guard(getpid(), pid(task.id() as i32)).unwrap();
    assert!(!gone(raw(guard), Duration::ZERO));
    kill_reap(&mut task);
    assert!(
        gone(raw(guard), Duration::from_secs(2)),
        "the guard outlived an empty group"
    );
}

#[test]
fn guarded_groups_start_a_guard_per_group() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut task = sleeper_group(&dir);
    let groups = ProcessGroups::guarded();
    groups.register(pid(task.id() as i32)).unwrap();
    let guards = groups.guards();
    assert_eq!(guards.len(), 1, "{guards:?}");
    kill_reap(&mut task);
    groups.unregister(pid(task.id() as i32));
    assert!(gone(raw(guards[0]), Duration::from_secs(2)));

    // The lead's groups stay unguarded.
    let mut lead = sleeper_group(&dir);
    let plain = ProcessGroups::new();
    plain.register(pid(lead.id() as i32)).unwrap();
    assert!(plain.guards().is_empty());
    plain.unregister(pid(lead.id() as i32));
    kill_reap(&mut lead);
}

#[test]
fn guard_holds_no_inherited_lock() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let path = dir.join("lock");
    let held = File::create(&path).unwrap();
    // SAFETY: flock on a descriptor we own.
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
    let mut task = sleeper_group(&dir);
    let groups = ProcessGroups::guarded();
    groups.register(pid(task.id() as i32)).unwrap();
    // Closing, not unlocking: if the guard held a copy of the descriptor, the lock would stay.
    drop(held);
    let again = File::open(&path).unwrap();
    // SAFETY: as above.
    let r = unsafe { libc::flock(again.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    kill_reap(&mut task);
    groups.unregister(pid(task.id() as i32));
    assert_eq!(
        r,
        0,
        "the guard kept the lock: {}",
        std::io::Error::last_os_error()
    );
}

#[test]
fn processes_in_finds_cwd_and_open_file() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut by_cwd = sleeper_group(&dir);
    fs::write(dir.join("held"), "x").unwrap();
    let mut by_file = Command::new("sleep")
        .arg("60")
        .current_dir("/")
        .env_remove("FUSOR_TASK")
        .stdin(File::open(dir.join("held")).unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let found = processes_in(&dir);
    kill_reap(&mut by_cwd);
    kill_reap(&mut by_file);
    for c in [&by_cwd, &by_file] {
        let f = found
            .iter()
            .find(|f| raw(f.pid) == c.id() as i32)
            .unwrap_or_else(|| panic!("{} not found in {found:?}", c.id()));
        assert_eq!(f.marked, None);
        assert!(f.cmd.contains("sleep"), "{f:?}");
    }
    assert_eq!(found.len(), 2, "{found:?}");
}

/// `sh -c <script>` in `cwd` with `env` only; returns the pid the script echoes.
fn sh_pid(script: &str, cwd: &Path, env: &BTreeMap<String, String>) -> i32 {
    let out = Command::new("/bin/sh")
        .args(["-c", script])
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

/// The process environment as a map.
fn process_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// The variable that turns a run of this binary into an escapee; see [`escapee`].
const ESCAPEE_READY: &str = "FUSOR_TEST_ESCAPEE_READY";
/// Where the escapee moves before it reports ready.
const ESCAPEE_CHDIR: &str = "FUSOR_TEST_ESCAPEE_CHDIR";

/// Not a test of its own: when [`ESCAPEE_READY`] is set, this run of the binary leaves its
/// session with `setsid`, moves to [`ESCAPEE_CHDIR`] if set, creates the ready file and
/// sleeps.
///
/// The escapee is this binary rather than `sleep` because macOS hides the environment of its
/// own platform binaries (`/bin/sleep`, `/bin/sh`, `/usr/bin/perl`) from `KERN_PROCARGS2`, so
/// their marks cannot be read; see `macos_platform_binary_marks_are_unreadable_and_spared`.
#[test]
fn escapee() {
    let Ok(ready) = std::env::var(ESCAPEE_READY) else {
        return;
    };
    rustix::process::setsid().unwrap();
    if let Ok(d) = std::env::var(ESCAPEE_CHDIR) {
        std::env::set_current_dir(d).unwrap();
    }
    fs::write(ready, "").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// Starts this binary as an escapee from a shell in `cwd` running with `env`, in the
/// background, and returns its pid once it is ready.
fn spawn_escapee(cwd: &Path, env: &BTreeMap<String, String>, chdir: Option<&Path>) -> i32 {
    let ready = cwd.join(format!("ready-{}", unique_session()));
    let mut env = env.clone();
    env.insert(ESCAPEE_READY.into(), ready.display().to_string());
    if let Some(d) = chdir {
        env.insert(ESCAPEE_CHDIR.into(), d.display().to_string());
    }
    let exe = std::env::current_exe().unwrap();
    let script = format!(
        "'{}' --exact escapee --nocapture --test-threads=1 >/dev/null 2>&1 </dev/null & echo $!",
        exe.display()
    );
    let p = sh_pid(&script, cwd, &env);
    let end = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if Instant::now() >= end {
            let _ = kill_process(pid(p), Signal::KILL);
            panic!("the escapee never became ready");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_file(&ready).unwrap();
    p
}

#[test]
fn setsid_escapee_is_found_and_killed_before_capture() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mark = format!("{}/t1", unique_session());
    let env = sidekick_env(&process_env(), &dir, &mark, false);
    let p = spawn_escapee(&dir, &env, None);

    let found = processes_in(&dir);
    let f = found.iter().find(|f| raw(f.pid) == p).cloned();
    let reaped = kill_marked_in(&dir, &mark);
    let _ = kill_process(pid(p), Signal::KILL);
    let f = f.unwrap_or_else(|| panic!("{p} not found in {found:?}"));
    assert_eq!(f.marked.as_deref(), Some(mark.as_str()));
    assert!(reaped.killed.iter().any(|f| raw(f.pid) == p), "{reaped:?}");
    assert!(reaped.spared.is_empty(), "{reaped:?}");
    assert!(processes_in(&dir).is_empty());
    assert!(gone(p, Duration::from_secs(2)));
}

/// On macOS the environment of an Apple platform binary cannot be read, so its mark is not
/// seen: it is reported as unmarked and never killed, and a capture is refused while it runs
/// (Ruling 39). Linux reads every mark.
#[cfg(target_os = "macos")]
#[test]
fn macos_platform_binary_marks_are_unreadable_and_spared() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mark = format!("{}/t1", unique_session());
    let mut marked_sleep = Command::new("/bin/sleep")
        .arg("60")
        .current_dir(&dir)
        .env("FUSOR_TASK", &mark)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let reaped = kill_marked_in(&dir, &mark);
    let alive = marked_sleep.try_wait().unwrap().is_none();
    kill_reap(&mut marked_sleep);
    assert!(reaped.killed.is_empty(), "{reaped:?}");
    let f = reaped
        .spared
        .iter()
        .find(|f| raw(f.pid) == marked_sleep.id() as i32)
        .unwrap_or_else(|| panic!("not reported: {reaped:?}"));
    assert_eq!(f.marked, None);
    assert!(alive);
}

#[test]
fn unmarked_process_in_task_dir_is_reported_not_killed() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mut user = sleeper_group(&dir);
    let reaped = kill_marked_in(&dir, &format!("{}/t1", unique_session()));
    let alive = user.try_wait().unwrap().is_none();
    kill_reap(&mut user);
    assert!(reaped.killed.is_empty(), "{reaped:?}");
    let f = reaped
        .spared
        .iter()
        .find(|f| raw(f.pid) == user.id() as i32)
        .unwrap_or_else(|| panic!("not spared: {reaped:?}"));
    assert_eq!(f.marked, None);
    assert!(alive, "an unmarked process was killed");
}

#[test]
fn env_scrubbed_escapee_is_reported_not_killed() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let mark = format!("{}/t1", unique_session());
    let env = sidekick_env(&process_env(), &dir, &mark, false);
    let p = sh_pid(
        "env -i /bin/sleep 60 >/dev/null 2>&1 </dev/null & echo $!",
        &dir,
        &env,
    );
    // Until it execs `sleep`, the child is a marked shell or `env`; wait for the scrubbed form.
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let scrubbed = processes_in(&dir)
            .iter()
            .any(|f| raw(f.pid) == p && f.marked.is_none() && f.cmd.contains("sleep"));
        if scrubbed {
            break;
        }
        assert!(Instant::now() < end, "{p} never ran sleep");
        std::thread::sleep(Duration::from_millis(10));
    }

    let reaped = kill_marked_in(&dir, &mark);
    let alive = !gone(p, Duration::ZERO);
    let _ = kill_process(pid(p), Signal::KILL);
    assert!(reaped.killed.is_empty(), "{reaped:?}");
    assert!(reaped.spared.iter().any(|f| raw(f.pid) == p), "{reaped:?}");
    assert!(alive, "a scrubbed process was killed");
    assert!(gone(p, Duration::from_secs(2)));
}

#[test]
fn marked_escapee_outside_the_dir_is_killed() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let session = unique_session();
    let g1 = format!("{session}/g1");
    let g2 = format!("{session}/g2");
    let p1 = spawn_escapee(
        &dir,
        &sidekick_env(&process_env(), &dir, &g1, false),
        Some(Path::new("/")),
    );
    let p2 = spawn_escapee(&dir, &sidekick_env(&process_env(), &dir, &g2, false), None);
    assert!(
        !processes_in(&dir).iter().any(|f| raw(f.pid) == p1),
        "p1 did not leave"
    );

    let killed = kill_marked(&g1);
    let other_alive = !gone(p2, Duration::ZERO);
    // Reconcile's `<session>/` reaches every mark of the session.
    let rest = kill_marked(&format!("{session}/"));
    let _ = kill_process(pid(p1), Signal::KILL);
    let _ = kill_process(pid(p2), Signal::KILL);

    assert!(killed.iter().any(|f| raw(f.pid) == p1), "{killed:?}");
    assert!(
        killed
            .iter()
            .all(|f| f.marked.as_deref() == Some(g1.as_str())),
        "{killed:?}"
    );
    assert!(other_alive, "{g2} was killed by {g1}'s cleanup");
    assert!(rest.iter().any(|f| raw(f.pid) == p2), "{rest:?}");
    assert!(gone(p1, Duration::from_secs(2)));
    assert!(gone(p2, Duration::from_secs(2)));
}

#[test]
fn processes_in_skips_fusor_and_its_guards() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(&dir).unwrap();
    // Started outside `dir`; its guard is forked here, so inherits `dir` as its cwd.
    let mut task = sleeper_group(Path::new("/"));
    let guard = spawn_guard(getpid(), pid(task.id() as i32));
    let found = processes_in(&dir);
    std::env::set_current_dir(before).unwrap();
    kill_reap(&mut task);
    let guard = guard.unwrap();
    assert!(
        !found.iter().any(|f| f.pid == getpid() || f.pid == guard),
        "{found:?}"
    );
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_times_out_and_kills_group() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = Arc::new(ProcessGroups::guarded());
    let spec = ExecSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo $$; sleep 60 & sleep 60".into(),
        ],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_millis(500),
        stdout: dir.join("out.log"),
        stderr: dir.join("err.log"),
    };
    let start = Instant::now();
    let outcome = LocalExec.run(spec, &groups).await;
    assert_eq!(outcome, ExecOutcome::TimedOut);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    let pgid: i32 = fs::read_to_string(dir.join("out.log"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    while rustix::process::test_kill_process_group(pid(pgid)).is_ok() {
        assert!(Instant::now() < end, "group {pgid} survived");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(groups.is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_reports_exit_code_and_signal() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = ProcessGroups::new();
    let spec = |script: &str, n: u32| ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(30),
        stdout: dir.join(format!("{n}.log")),
        stderr: dir.join(format!("{n}.log")),
    };
    assert_eq!(
        LocalExec.run(spec("echo hi; exit 3", 1), &groups).await,
        ExecOutcome::Exited(3)
    );
    assert_eq!(fs::read_to_string(dir.join("1.log")).unwrap(), "hi\n");
    assert_eq!(
        LocalExec.run(spec("kill -9 $$", 2), &groups).await,
        ExecOutcome::Signalled(libc::SIGKILL)
    );
    let missing = ExecSpec {
        argv: vec![dir.join("no-such-program").display().to_string()],
        ..spec("", 3)
    };
    assert!(matches!(
        LocalExec.run(missing, &groups).await,
        ExecOutcome::SpawnFailed(_)
    ));
    // A log path that already exists is refused rather than written through.
    assert!(matches!(
        LocalExec.run(spec("true", 1), &groups).await,
        ExecOutcome::SpawnFailed(_)
    ));
    assert!(groups.is_empty());
}
