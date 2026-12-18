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

use fusor_git::TasksRoot;
use fusor_git::task_fs::create_private_dir;
use fusor_tools::guard::spawn_guard;
use fusor_tools::reap::{MARK_FD, TaskMark, kill_marked, kill_marked_in, processes_in};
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

/// A helper, not a test: when [`STAND_IN`] is set, this run of the binary plays Fusor. It
/// starts a guard over the group named there, prints the guard's pid, and waits until its
/// stdin closes or it is killed.
#[test]
#[ignore = "a helper this binary runs as a stand-in Fusor"]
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
            "--ignored",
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
    let found = processes_in(&dir, &[]).found;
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

/// The process environment as a map.
fn process_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// A tasks root in a fresh temp dir, with run directory `name` made under it.
fn tasks_root(name: &str) -> (tempfile::TempDir, TasksRoot, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = TasksRoot::open(t.path()).unwrap();
    let run = create_private_dir(&root, root.path(), name).unwrap();
    (t, root, run)
}

/// Runs `spec` to the end on a current-thread runtime of its own.
fn exec(spec: ExecSpec) -> ExecOutcome {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(LocalExec.run(spec, &ProcessGroups::new()))
}

/// The variable that turns a run of this binary into an escapee; see [`escapee`].
const ESCAPEE_READY: &str = "FUSOR_TEST_ESCAPEE_READY";
/// Where the escapee moves before it reports ready.
const ESCAPEE_CHDIR: &str = "FUSOR_TEST_ESCAPEE_CHDIR";
/// Set to make the escapee close its descriptor mark, wherever Fusor put it.
const ESCAPEE_CLOSE_MARK: &str = "FUSOR_TEST_ESCAPEE_CLOSE_MARK";
/// Set to make the escapee non-dumpable (Linux).
const ESCAPEE_NODUMP: &str = "FUSOR_TEST_ESCAPEE_NODUMP";

/// A helper, not a test: when [`ESCAPEE_READY`] is set, this run of the binary leaves its
/// session with `setsid`, closes every inherited descriptor if [`ESCAPEE_CLOSE_MARK`] is set
/// (the mark is on [`MARK_FD`] only when that number was free at the fork), moves to
/// [`ESCAPEE_CHDIR`] if set, creates the ready file and sleeps.
///
/// The escapee is this binary rather than `sleep` because macOS hides the environment of its
/// own platform binaries (`/bin/sleep`, `/bin/sh`, `/usr/bin/perl`), so their environment
/// marks cannot be read; `platform_binary_escapee_is_killed_by_its_descriptor_mark` covers
/// those.
#[test]
#[ignore = "a helper this binary runs as an escapee"]
fn escapee() {
    let Ok(ready) = std::env::var(ESCAPEE_READY) else {
        return;
    };
    rustix::process::setsid().unwrap();
    #[cfg(target_os = "linux")]
    if std::env::var_os(ESCAPEE_NODUMP).is_some() {
        // SAFETY: prctl on this process's own dumpable flag.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) }, 0);
    }
    if std::env::var_os(ESCAPEE_CLOSE_MARK).is_some() {
        // The mark sits on MARK_FD only when that number was free in the forked child;
        // otherwise Fusor puts it on the lowest free descriptor from 10 up. Close them all.
        // SAFETY: closing descriptors this process inherited and does not otherwise use;
        // its standard streams are /dev/null and stay open.
        let top = unsafe { libc::getdtablesize() }.clamp(256, 65_536);
        for fd in 3..top {
            unsafe { libc::close(fd) };
        }
    }
    if let Ok(d) = std::env::var(ESCAPEE_CHDIR) {
        std::env::set_current_dir(d).unwrap();
    }
    fs::write(ready, "").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// How [`spawn_escapee`] starts the escapee.
#[derive(Default)]
struct Escape<'a> {
    /// Where it moves.
    chdir: Option<&'a Path>,
    /// Started under `env -i`, with no environment of its own.
    scrub: bool,
    /// Closes its descriptor mark.
    close_mark: bool,
    /// Makes itself non-dumpable (Linux).
    nodump: bool,
}

/// Starts this binary as an escapee through [`LocalExec`]: a shell in `run` with `env` and
/// `mark` starts it in the background and waits until it is ready. Returns its pid.
fn spawn_escapee(
    run: &Path,
    env: &BTreeMap<String, String>,
    mark: Option<&Arc<TaskMark>>,
    how: Escape<'_>,
) -> i32 {
    let u = unique_session();
    let ready = run.join(format!("ready-{u}"));
    let mut vars = format!("{ESCAPEE_READY}='{}'", ready.display());
    if let Some(d) = how.chdir {
        vars += &format!(" {ESCAPEE_CHDIR}='{}'", d.display());
    }
    if how.close_mark {
        vars += &format!(" {ESCAPEE_CLOSE_MARK}=1");
    }
    if how.nodump {
        vars += &format!(" {ESCAPEE_NODUMP}=1");
    }
    let launcher = if how.scrub { "env -i" } else { "env" };
    let exe = std::env::current_exe().unwrap();
    let script = format!(
        "{launcher} {vars} '{}' --exact escapee --ignored --nocapture --test-threads=1 \
         >/dev/null 2>&1 </dev/null & echo $!; \
         while [ ! -e '{}' ]; do sleep 0.01; done",
        exe.display(),
        ready.display()
    );
    let logs = run.parent().unwrap();
    let out = logs.join(format!("out-{u}"));
    let outcome = exec(ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script],
        cwd: run.to_path_buf(),
        env: env.clone(),
        timeout: Duration::from_secs(20),
        stdout: out.clone(),
        stderr: out.clone(),
        mark: mark.cloned(),
        log_cap: None,
        scanner: None,
    });
    let text = fs::read_to_string(&out).unwrap();
    assert_eq!(outcome, ExecOutcome::Exited(0), "{text}");
    fs::remove_file(&ready).unwrap();
    text.trim().parse().unwrap()
}

#[test]
fn setsid_escapee_is_found_and_killed_before_capture() {
    let _s = serial();
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    let m = Arc::new(TaskMark::create(&root, &run, &mark).unwrap());
    let env = sidekick_env(&process_env(), &run, &mark, false);
    let p = spawn_escapee(&run, &env, Some(&m), Escape::default());

    let found = processes_in(&run, &[&m]).found;
    let f = found.iter().find(|f| raw(f.pid) == p).cloned();
    let reaped = kill_marked_in(&run, &mark, &[&m]);
    let _ = kill_process(pid(p), Signal::KILL);
    let f = f.unwrap_or_else(|| panic!("{p} not found in {found:?}"));
    assert_eq!(f.marked.as_deref(), Some(mark.as_str()));
    assert!(reaped.killed.iter().any(|f| raw(f.pid) == p), "{reaped:?}");
    assert!(reaped.spared.is_empty(), "{reaped:?}");
    assert!(processes_in(&run, &[&m]).found.is_empty());
    assert!(gone(p, Duration::from_secs(2)));
}

/// Start `/bin/sleep` outside the task directory and group, keeping stdout and stderr.
/// The launcher must not exit until the child has left its group. The child sends its
/// pid after `setsid`, and exec closes the private pipe. An empty reply is a failure.
fn detached_sleep(seconds: u32) -> Vec<String> {
    let script = r#"
        pipe(my $reader, my $writer) or die $!;
        defined(my $pid = fork) or die $!;
        if (!$pid) {
            close $reader;
            POSIX::setsid() > 0 or die $!;
            chdir "/" or die $!;
            syswrite($writer, "$$") or die $!;
            exec "/bin/sleep", $ARGV[0] or die $!;
        }
        close $writer;
        local $/;
        <$reader> eq "$pid" or die "escapee did not report ready";
        print "$pid\n";
    "#;
    vec![
        "perl".into(),
        "-MPOSIX".into(),
        "-e".into(),
        script.into(),
        seconds.to_string(),
    ]
}

/// Apple's own binaries hide their environment on macOS, so only the descriptor mark shows
/// there; on Linux both marks do.
#[test]
fn platform_binary_escapee_is_killed_by_its_descriptor_mark() {
    let _s = serial();
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    let m = Arc::new(TaskMark::create(&root, &run, &mark).unwrap());
    let env = sidekick_env(&process_env(), &run, &mark, false);
    let out = run.parent().unwrap().join("out");
    let outcome = exec(ExecSpec {
        argv: detached_sleep(60),
        cwd: run.clone(),
        env,
        timeout: Duration::from_secs(20),
        stdout: out.clone(),
        stderr: out.clone(),
        mark: Some(m.clone()),
        log_cap: None,
        scanner: None,
    });
    let text = fs::read_to_string(&out).unwrap();
    assert_eq!(outcome, ExecOutcome::Exited(0), "{text}");
    let p: i32 = text.trim().parse().unwrap();

    let killed = kill_marked(&mark, &[&m]).killed;
    let _ = kill_process(pid(p), Signal::KILL);
    assert!(killed.iter().any(|f| raw(f.pid) == p), "{killed:?}");
    assert!(gone(p, Duration::from_secs(2)));
}

#[test]
fn unmarked_process_in_task_dir_is_reported_not_killed() {
    let _s = serial();
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    let m = TaskMark::create(&root, &run, &mark).unwrap();
    let mut user = sleeper_group(&run);
    let reaped = kill_marked_in(&run, &mark, &[&m]);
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
fn env_scrubbed_escapee_keeps_its_descriptor_mark_and_is_killed() {
    let _s = serial();
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    let m = Arc::new(TaskMark::create(&root, &run, &mark).unwrap());
    let env = sidekick_env(&process_env(), &run, &mark, false);
    let how = Escape {
        scrub: true,
        ..Escape::default()
    };
    let p = spawn_escapee(&run, &env, Some(&m), how);

    let found = processes_in(&run, &[&m]).found;
    let reaped = kill_marked_in(&run, &mark, &[&m]);
    let _ = kill_process(pid(p), Signal::KILL);
    let f = found
        .iter()
        .find(|f| raw(f.pid) == p)
        .unwrap_or_else(|| panic!("{p} not found in {found:?}"));
    assert_eq!(f.marked.as_deref(), Some(mark.as_str()), "{f:?}");
    assert!(reaped.killed.iter().any(|f| raw(f.pid) == p), "{reaped:?}");
    assert!(reaped.spared.is_empty(), "{reaped:?}");
    assert!(gone(p, Duration::from_secs(2)));
}

/// The reason given to a mark made without a cgroup, for the tests that pin plan 1's rule.
const NO_CGROUP: &str = "this test pins plan 1's rule";

#[test]
fn escapee_that_drops_both_marks_is_reported_not_killed() {
    let _s = serial();
    check_dropped_marks(None);
}

fn check_dropped_marks(held: Option<Held250>) {
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    // Without a cgroup, whatever this machine allows: this pins plan 1's rule, which stays
    // where no cgroup can be made (Ruling S26; with one, `tests/cgroup.rs`).
    let m = Arc::new(TaskMark::create_in(&root, &run, &mark, Err(NO_CGROUP)).unwrap());
    let env = sidekick_env(&process_env(), &run, &mark, false);
    let how = Escape {
        scrub: true,
        close_mark: true,
        ..Escape::default()
    };
    let p = spawn_escapee(&run, &env, Some(&m), how);
    drop(held);

    let reaped = kill_marked_in(&run, &mark, &[&m]);
    let alive = !gone(p, Duration::ZERO);
    let _ = kill_process(pid(p), Signal::KILL);
    assert!(reaped.killed.is_empty(), "{reaped:?}");
    let f = reaped
        .spared
        .iter()
        .find(|f| raw(f.pid) == p)
        .unwrap_or_else(|| panic!("not spared: {reaped:?}"));
    assert_eq!(f.marked, None);
    assert!(alive, "a process with neither mark was killed");
    assert!(gone(p, Duration::from_secs(2)));
}

/// Run a test that changes the descriptor table or its limit in its own process. The
/// `serial` lock alone cannot protect it: a `#[tokio::test]` builds its runtime before
/// taking the lock. While the spawn-pipe test fills the low slots, that runtime can get
/// 250 and keep it open while another test tries to take it.
fn in_fd_child(name: &str) -> bool {
    const CHILD: &str = "FUSOR_TEST_FD_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    // An --exact filter that matched no test would also exit successfully.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child test {name} failed\n{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

/// Descriptor 250 taken by a test, closed when the test ends, a panic included, so a
/// failure here does not make a later test find 250 in use.
struct Held250;

impl Held250 {
    fn take() -> Self {
        let held = File::open("/dev/null").unwrap();
        // SAFETY: dup2 onto a descriptor checked to be free; `Drop` closes it.
        assert_eq!(
            unsafe { libc::fcntl(MARK_FD, libc::F_GETFD) },
            -1,
            "250 in use"
        );
        assert_eq!(unsafe { libc::dup2(held.as_raw_fd(), MARK_FD) }, MARK_FD);
        Self
    }
}

impl Drop for Held250 {
    fn drop(&mut self) {
        // SAFETY: closing the descriptor `take` put on 250.
        unsafe { libc::close(MARK_FD) };
    }
}

#[test]
fn escapee_drops_a_mark_that_moved_off_descriptor_250() {
    let _s = serial();
    if !in_fd_child("escapee_drops_a_mark_that_moved_off_descriptor_250") {
        return;
    }
    // With 250 taken in this process, Fusor puts the mark on another descriptor. An
    // escapee that closes what it inherited has still dropped it, and is spared.
    check_dropped_marks(Some(Held250::take()));
}

#[test]
fn marked_escapee_outside_the_dir_is_killed() {
    let _s = serial();
    let t = tempfile::tempdir().unwrap();
    let root = TasksRoot::open(t.path()).unwrap();
    let g1_dir = create_private_dir(&root, root.path(), "g1").unwrap();
    let g2_dir = create_private_dir(&root, root.path(), "g2").unwrap();
    let session = unique_session();
    let g1 = format!("{session}/g1");
    let g2 = format!("{session}/g2");
    let m2 = Arc::new(TaskMark::create(&root, &g2_dir, &g2).unwrap());
    let away = Escape {
        chdir: Some(Path::new("/")),
        ..Escape::default()
    };
    // g1's escapee carries only the environment mark, g2's only the descriptor mark.
    let env1 = sidekick_env(&process_env(), &g1_dir, &g1, false);
    let p1 = spawn_escapee(&g1_dir, &env1, None, away);
    let scrubbed_away = Escape {
        chdir: Some(Path::new("/")),
        scrub: true,
        ..Escape::default()
    };
    let p2 = spawn_escapee(&g2_dir, &process_env(), Some(&m2), scrubbed_away);
    let in_g1 = processes_in(&g1_dir, &[&m2])
        .found
        .iter()
        .any(|f| raw(f.pid) == p1);

    let killed = kill_marked(&g1, &[&m2]).killed;
    let other_alive = !gone(p2, Duration::ZERO);
    // Reconcile's `<session>/` reaches every mark of the session.
    let rest = kill_marked(&format!("{session}/"), &[&m2]).killed;
    let _ = kill_process(pid(p1), Signal::KILL);
    let _ = kill_process(pid(p2), Signal::KILL);

    assert!(!in_g1, "p1 did not leave its directory");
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

/// Runs a marked escapee that has scrubbed its environment, so only the descriptor mark can
/// find it, and checks that `kill_marked` does.
fn descriptor_mark_alone_finds_the_escapee() {
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    let m = Arc::new(TaskMark::create(&root, &run, &mark).unwrap());
    let how = Escape {
        scrub: true,
        chdir: Some(Path::new("/")),
        ..Escape::default()
    };
    let p = spawn_escapee(&run, &process_env(), Some(&m), how);
    let killed = kill_marked(&mark, &[&m]).killed;
    let _ = kill_process(pid(p), Signal::KILL);
    assert!(killed.iter().any(|f| raw(f.pid) == p), "{killed:?}");
    assert!(gone(p, Duration::from_secs(2)));
}

#[test]
fn the_mark_moves_below_a_descriptor_limit_of_250() {
    let _s = serial();
    if !in_fd_child("the_mark_moves_below_a_descriptor_limit_of_250") {
        return;
    }
    // SAFETY: getrlimit and setrlimit on this process's own limit, restored below.
    let mut lim: libc::rlimit = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
    let low = libc::rlimit {
        rlim_cur: 200,
        rlim_max: lim.rlim_max,
    };
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
    let r = std::panic::catch_unwind(descriptor_mark_alone_finds_the_escapee);
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) }, 0);
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn the_mark_moves_when_fusor_holds_descriptor_250() {
    let _s = serial();
    if !in_fd_child("the_mark_moves_when_fusor_holds_descriptor_250") {
        return;
    }
    let held = Held250::take();
    // A marked command still sees Fusor's descriptor 250 (here `/dev/null`, inherited because
    // dup2 cleared close-on-exec), not the marker on top of it.
    let (_t, root, run) = tasks_root("t0");
    let m = Arc::new(TaskMark::create(&root, &run, "s/t0").unwrap());
    let out = run.parent().unwrap().join("fd250");
    let outcome = exec(ExecSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("cat /dev/fd/{MARK_FD}"),
        ],
        cwd: run.clone(),
        env: process_env(),
        timeout: Duration::from_secs(20),
        stdout: out.clone(),
        stderr: run.parent().unwrap().join("fd250.err"),
        mark: Some(m),
        log_cap: None,
        scanner: None,
    });
    let seen = fs::read_to_string(&out).unwrap();
    let r = std::panic::catch_unwind(descriptor_mark_alone_finds_the_escapee);
    // SAFETY: reading the flags of the descriptor this test holds.
    let still = unsafe { libc::fcntl(MARK_FD, libc::F_GETFD) } != -1;
    drop(held);
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
    assert!(still, "Fusor's own descriptor 250 was disturbed");
    assert_eq!(outcome, ExecOutcome::Exited(0));
    assert_eq!(
        seen, "",
        "the marker replaced descriptor 250 in the command"
    );
}

#[test]
fn a_spawn_error_is_reported_when_the_spawn_pipe_lands_on_250() {
    let _s = serial();
    if !in_fd_child("a_spawn_error_is_reported_when_the_spawn_pipe_lands_on_250") {
        return;
    }
    let (_t, root, run) = tasks_root("t1");
    let m = Arc::new(TaskMark::create(&root, &run, "s/t1").unwrap());
    // Fill every free descriptor below 250 but a window just under it, for a range of window
    // sizes, so that for one of them the spawn's own error pipe lands on 250.
    for window in 0..16 {
        let mut fillers = Vec::new();
        loop {
            // SAFETY: opening /dev/null; every descriptor is closed below.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
            assert!(fd >= 0);
            if fd >= MARK_FD - window {
                // SAFETY: closing the descriptor just opened.
                unsafe { libc::close(fd) };
                break;
            }
            fillers.push(fd);
        }
        let log = run.parent().unwrap().join(format!("spawn-{window}"));
        let outcome = exec(ExecSpec {
            argv: vec![run.join("no-such-program").display().to_string()],
            cwd: run.clone(),
            env: process_env(),
            timeout: Duration::from_secs(20),
            stdout: log.clone(),
            stderr: log,
            mark: Some(m.clone()),
            log_cap: None,
            scanner: None,
        });
        for fd in fillers {
            // SAFETY: closing the fillers opened above.
            unsafe { libc::close(fd) };
        }
        assert!(
            matches!(outcome, ExecOutcome::SpawnFailed(_)),
            "window {window}: {outcome:?}"
        );
    }
}

/// A non-dumpable process hides its descriptors, working directory and environment. It is
/// reported as unreadable by both scans and never killed, since it cannot be shown to be the
/// task's.
#[cfg(target_os = "linux")]
#[test]
fn a_non_dumpable_process_is_reported_unreadable_not_killed() {
    let _s = serial();
    let (_t, root, run) = tasks_root("t1");
    let mark = format!("{}/t1", unique_session());
    // Without a cgroup, as above: plan 1's rule.
    let m = Arc::new(TaskMark::create_in(&root, &run, &mark, Err(NO_CGROUP)).unwrap());
    let env = sidekick_env(&process_env(), &run, &mark, false);
    let before = std::time::SystemTime::now() - Duration::from_secs(2);
    let how = Escape {
        nodump: true,
        ..Escape::default()
    };
    let p = spawn_escapee(&run, &env, Some(&m), how);

    let scan = processes_in(&run, &[&m]);
    let kills = kill_marked(&mark, &[&m]);
    let alive = !gone(p, Duration::ZERO);
    let _ = kill_process(pid(p), Signal::KILL);

    let u = scan
        .unreadable
        .iter()
        .find(|u| raw(u.pid) == p)
        .unwrap_or_else(|| panic!("{p} not reported: {scan:?}"));
    assert!(u.start >= before, "{u:?}");
    // An escapee lands under init or a subreaper among this process's ancestors: it may be
    // the task's, so it counts (PR #58 review m5).
    assert!(u.may_be_task, "{u:?}");
    assert!(!scan.found.iter().any(|f| raw(f.pid) == p), "{scan:?}");
    assert!(
        kills
            .unreadable
            .iter()
            .any(|u| raw(u.pid) == p && u.may_be_task),
        "{kills:?}"
    );
    assert!(!kills.killed.iter().any(|f| raw(f.pid) == p), "{kills:?}");
    assert!(alive, "an unreadable process was killed");
    assert!(gone(p, Duration::from_secs(2)));
}

#[test]
fn processes_in_resolves_a_linked_dir() {
    let _s = serial();
    let (_t, base) = tempdir();
    fs::create_dir_all(base.join("real/task")).unwrap();
    std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
    let mut user = sleeper_group(&base.join("real/task"));
    let found = processes_in(&base.join("link/task"), &[]).found;
    kill_reap(&mut user);
    assert!(
        found.iter().any(|f| raw(f.pid) == user.id() as i32),
        "{found:?}"
    );
}

#[test]
fn processes_in_skips_fusor_and_its_guards() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(&dir).unwrap();
    // The test process's cwd is in `dir`; the guard starts from it.
    let mut task = sleeper_group(Path::new("/"));
    let guard = spawn_guard(getpid(), pid(task.id() as i32));
    let found = processes_in(&dir, &[]).found;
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
        mark: None,
        log_cap: None,
        scanner: None,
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
        mark: None,
        log_cap: None,
        scanner: None,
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

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_caps_the_log_and_keeps_draining() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = ProcessGroups::new();
    let cap: u64 = 1 << 20;
    let log = dir.join("out.log");
    let spec = ExecSpec {
        // stderr shares the pipe and the file; `head` is the pipeline's last command, so a
        // pipe closed at the cap would end the run with SIGPIPE's status, not 0.
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo err >&2; yes | head -c 50000000".into(),
        ],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(120),
        stdout: log.clone(),
        stderr: log.clone(),
        mark: None,
        log_cap: Some(cap),
        scanner: None,
    };
    assert_eq!(LocalExec.run(spec, &groups).await, ExecOutcome::Exited(0));
    let bytes = fs::read(&log).unwrap();
    let note = fusor_tools::log_cut_note(cap);
    assert_eq!(bytes.len() as u64, cap + note.len() as u64);
    assert!(bytes.ends_with(note.as_bytes()));
    let kept = &bytes[..cap as usize];
    assert!(kept.starts_with(b"err\ny\ny\n"), "{:?}", &kept[..16]);
    assert!(kept[4..].chunks(2).all(|c| c == b"y\n" || c == b"y"));
    assert!(groups.is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_cap_does_not_block_the_command() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = ProcessGroups::new();
    let cap: u64 = 64 << 10;
    let (out, err, done) = (dir.join("out.log"), dir.join("err.log"), dir.join("done"));
    // Ten times the cap on each stream, each to its own file. A pipe left unread past the
    // cap blocks the writer until the timeout; one closed at the cap kills it with SIGPIPE,
    // and `set -e` then stops the script before `done`.
    let script = format!(
        "set -e; head -c {n} /dev/zero; head -c {n} /dev/zero >&2; touch '{}'",
        done.display(),
        n = cap * 10
    );
    let spec = ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(60),
        stdout: out.clone(),
        stderr: err.clone(),
        mark: None,
        log_cap: Some(cap),
        scanner: None,
    };
    assert_eq!(LocalExec.run(spec, &groups).await, ExecOutcome::Exited(0));
    assert!(done.exists());
    let note = fusor_tools::log_cut_note(cap);
    for log in [&out, &err] {
        let bytes = fs::read(log).unwrap();
        assert_eq!(
            bytes.len() as u64,
            cap + note.len() as u64,
            "{}",
            log.display()
        );
        assert!(bytes[..cap as usize].iter().all(|&b| b == 0));
        assert!(bytes.ends_with(note.as_bytes()));
    }

    // Output that fits is kept whole, with no note.
    let small = dir.join("small.log");
    let spec = ExecSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo hi; echo there >&2".into(),
        ],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(30),
        stdout: small.clone(),
        stderr: small.clone(),
        mark: None,
        log_cap: Some(cap),
        scanner: None,
    };
    assert_eq!(LocalExec.run(spec, &groups).await, ExecOutcome::Exited(0));
    assert_eq!(fs::read_to_string(&small).unwrap(), "hi\nthere\n");

    // Output of exactly the cap was not cut: it is kept whole, with no note.
    let full = dir.join("full.log");
    let spec = ExecSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("head -c {cap} /dev/zero"),
        ],
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(30),
        stdout: full.clone(),
        stderr: full.clone(),
        mark: None,
        log_cap: Some(cap),
        scanner: None,
    };
    assert_eq!(LocalExec.run(spec, &groups).await, ExecOutcome::Exited(0));
    let bytes = fs::read(&full).unwrap();
    assert_eq!(
        bytes.len() as u64,
        cap,
        "{:?}",
        &bytes[bytes.len().saturating_sub(40)..]
    );
    assert!(bytes.iter().all(|&b| b == 0));
    assert!(groups.is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_cap_keeps_the_end_of_output_written_just_before_exit() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = Arc::new(ProcessGroups::new());
    // Each command writes below the cap and exits at once, so its last bytes may still be in
    // the pipe when its wait returns. The run waits for the copy to reach the pipe's end; a
    // run that stopped the copy there would lose them. Twenty run at once, so the copies
    // and the waits interleave: with the wait for the copies taken out, about two rounds in
    // three had a short log, and none did in a thousand runs with it (Task 5 review). Ten
    // rounds miss that change with odds near 3e-5.
    let n: u64 = 60_000;
    for round in 0..10 {
        let mut runs = tokio::task::JoinSet::new();
        for i in 0..20 {
            let log = dir.join(format!("out-{round}-{i}.log"));
            let spec = ExecSpec {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("head -c {n} /dev/zero"),
                ],
                cwd: dir.clone(),
                env: process_env(),
                timeout: Duration::from_secs(30),
                stdout: log.clone(),
                stderr: log.clone(),
                mark: None,
                log_cap: Some(1 << 20),
                scanner: None,
            };
            let groups = groups.clone();
            runs.spawn(async move { (log, LocalExec.run(spec, &groups).await) });
        }
        while let Some(r) = runs.join_next().await {
            let (log, outcome) = r.unwrap();
            assert_eq!(outcome, ExecOutcome::Exited(0), "{}", log.display());
            let bytes = fs::read(&log).unwrap();
            assert_eq!(bytes.len() as u64, n, "{}", log.display());
            assert!(bytes.iter().all(|&b| b == 0), "{}", log.display());
        }
    }
    assert!(groups.is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // one test at a time, on a current-thread runtime
async fn local_exec_cap_does_not_wait_on_an_escapee_holding_the_pipe() {
    let _s = serial();
    let (_t, dir) = tempdir();
    let groups = ProcessGroups::new();
    let log = dir.join("out.log");
    // A process in a session of its own keeps the pipe's write end after the command ends,
    // so the pipe never reaches its end while it lives.
    let spec = ExecSpec {
        argv: detached_sleep(300),
        cwd: dir.clone(),
        env: process_env(),
        timeout: Duration::from_secs(60),
        stdout: log.clone(),
        stderr: log.clone(),
        mark: None,
        log_cap: Some(1 << 20),
        scanner: None,
    };
    let start = Instant::now();
    let outcome = LocalExec.run(spec, &groups).await;
    let elapsed = start.elapsed();
    let text = fs::read_to_string(&log).unwrap();
    let escapee: Option<i32> = text.trim().parse().ok();
    if let Some(p) = escapee {
        let _ = kill_process(pid(p), Signal::KILL);
    }
    assert_eq!(outcome, ExecOutcome::Exited(0), "{text}");
    assert!(escapee.is_some(), "{text:?}");
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
    assert!(groups.is_empty());
}
