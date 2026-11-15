//! Linux cgroup membership for task processes (Rulings S26 and S27, Task 32).
//!
//! The parsing and membership tests are pure and run everywhere. The Linux tests that need a
//! real cgroup call `cgroup::probe()` first: where it fails they print `SKIP: <reason>` and
//! pass, unless `FUSOR_CGROUP_REQUIRED=1`, where they fail. CI runs them in a step that hands
//! the runner user a cgroup (`.github/workflows/ci.yml`).

mod common;

use std::path::{Path, PathBuf};

use fusor_tools::cgroup::{member_of, parse_self};

#[test]
fn parses_a_v2_self_line() {
    let scope = "/user.slice/user-1000.slice/user@1000.service/app.slice/fusor.scope";
    assert_eq!(
        parse_self(&format!("0::{scope}\n")),
        Some(PathBuf::from(scope))
    );
    // Without the trailing newline, and at a cgroup namespace's root.
    assert_eq!(
        parse_self(&format!("0::{scope}")),
        Some(PathBuf::from(scope))
    );
    assert_eq!(parse_self("0::/\n"), Some(PathBuf::from("/")));
}

#[test]
fn v1_or_hybrid_lines_are_not_v2() {
    // cgroup v1: one line per hierarchy, none of them the unified one.
    let v1 = "12:pids:/user.slice/user-1000.slice\n11:memory:/user.slice\n\
              1:name=systemd:/user.slice/user-1000.slice/session-2.scope\n";
    assert_eq!(parse_self(v1), None);
    // Hybrid: v1 controllers beside the unified hierarchy. The `0::` line is there, but the
    // controllers are not in it, so it is not a v2 system.
    let hybrid = "12:pids:/user.slice\n1:name=systemd:/user.slice/session-2.scope\n\
                  0::/user.slice/session-2.scope\n";
    assert_eq!(parse_self(hybrid), None);
    // Not a path, or not the unified hierarchy's line.
    assert_eq!(parse_self("0::relative/path\n"), None);
    assert_eq!(parse_self("0:cpu:/a\n"), None);
    assert_eq!(parse_self("1::/a\n"), None);
    assert_eq!(parse_self(""), None);
    assert_eq!(parse_self("\n"), None);
    // Two unified lines cannot both be this process's.
    assert_eq!(parse_self("0::/a\n0::/b\n"), None);
}

#[test]
fn membership_is_by_exact_path_prefix() {
    let group = Path::new("/a/fusor-x-t1");
    assert!(member_of("0::/a/fusor-x-t1\n", group));
    // A child cgroup a task process made inside its own is still the task's.
    assert!(member_of("0::/a/fusor-x-t1/inner\n", group));
    // A name that only starts with the group's is another group.
    assert!(!member_of("0::/a/fusor-x-t10\n", group));
    assert!(!member_of("0::/a/fusor-x-t1-b\n", group));
    // The parent, a sibling, and the root are not in it.
    assert!(!member_of("0::/a\n", group));
    assert!(!member_of("0::/a/fusor-x-t2\n", group));
    assert!(!member_of("0::/\n", group));
    // Text that is not one v2 line says nothing.
    assert!(!member_of("", group));
    assert!(!member_of("1:name=systemd:/a/fusor-x-t1\n", group));
    assert!(!member_of(
        "12:pids:/a/fusor-x-t1\n0::/a/fusor-x-t1\n",
        group
    ));
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use fusor_git::TasksRoot;
    use fusor_git::task_fs::create_private_dir;
    use fusor_tools::cgroup::{self, CgroupRoot, TaskCgroup, member_of};
    use fusor_tools::reap::{self, MARK_FD, TaskMark};
    use fusor_tools::{Exec, ExecOutcome, ExecSpec, LocalExec, ProcessGroups};
    use serde_json::json;

    use super::common::fixture;

    /// Set for a helper run of this binary: `<modes>:<pid file>`.
    const HELPER: &str = "FUSOR_CGROUP_TEST_HELPER";

    /// Run as its own process by the tests below: in the modes asked for, leaves its session
    /// and group (`setsid`) and makes itself non-dumpable, as Fusor does; then writes its pid
    /// and waits to be killed. Without the variable it does nothing.
    #[test]
    fn helper() {
        let Some(v) = std::env::var_os(HELPER) else {
            return;
        };
        let v = v.into_string().unwrap();
        let (modes, file) = v.split_once(':').unwrap();
        if modes.contains("setsid") {
            // SAFETY: setsid takes no arguments.
            assert_ne!(unsafe { libc::setsid() }, -1);
        }
        if modes.contains("nondumpable") {
            rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
                .unwrap();
        }
        let file = PathBuf::from(file);
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, std::process::id().to_string()).unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        std::thread::sleep(Duration::from_secs(120));
    }

    /// The probe's root, or `None` (with `SKIP: <reason>`) where no cgroup can be made; under
    /// `FUSOR_CGROUP_REQUIRED=1` that fails the test instead.
    fn root_or_skip() -> Option<CgroupRoot> {
        match cgroup::probe() {
            Ok(r) => Some(r),
            Err(reason) => {
                assert!(
                    std::env::var("FUSOR_CGROUP_REQUIRED").as_deref() != Ok("1"),
                    "FUSOR_CGROUP_REQUIRED=1 and no cgroup can be made: {reason}"
                );
                eprintln!("SKIP: {reason}");
                None
            }
        }
    }

    /// A session name no other test (or run) uses, so its cgroups' names are its own.
    fn session(what: &str) -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            "cgt{}{what}{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// A tasks root in a temp dir and a run directory `name` in it.
    fn run_dir(name: &str) -> (tempfile::TempDir, TasksRoot, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = TasksRoot::open(&std::fs::canonicalize(t.path()).unwrap()).unwrap();
        let run = create_private_dir(&root, root.path(), name).unwrap();
        (t, root, run)
    }

    /// Waits until `f` holds, or panics with `what` after 30 seconds.
    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The pid a helper wrote to `file`.
    fn pid_in(file: &Path) -> i32 {
        until("the helper's pid", || file.exists());
        std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Whether `pid` is gone: no longer listed, or a zombie.
    fn gone(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(s) => s.rsplit_once(')').is_some_and(|(_, rest)| {
                matches!(rest.trim_start().chars().next(), Some('Z' | 'X'))
            }),
        }
    }

    /// `/proc/<pid>/cgroup`.
    fn cgroup_of(pid: i32) -> String {
        std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default()
    }

    fn is_root() -> bool {
        rustix::process::geteuid().is_root()
    }

    /// Kills a helper a test left, whatever happened.
    struct Reap(i32);
    impl Drop for Reap {
        fn drop(&mut self) {
            // SAFETY: a signal to a helper this test started.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }

    /// Runs, through `LocalExec` with `mark`, a shell that starts this binary's helper in
    /// `modes` in the background and exits once the helper has written its pid: the helper
    /// is left behind as an orphan. Returns its pid.
    async fn leave_a_helper(mark: &Arc<TaskMark>, run: &Path, modes: &str) -> i32 {
        let pidfile = run.join("helper.pid");
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        env.insert(HELPER.into(), format!("{modes}:{}", pidfile.display()));
        let spec = ExecSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "\"$0\" --exact linux::helper --nocapture >/dev/null 2>&1 &\n\
                 while [ ! -e \"$1\" ]; do sleep 0.01; done"
                    .into(),
                std::env::current_exe().unwrap().display().to_string(),
                pidfile.display().to_string(),
            ],
            cwd: run.to_path_buf(),
            env,
            timeout: Duration::from_secs(60),
            stdout: run.join("out.log"),
            stderr: run.join("out.log"),
            mark: Some(mark.clone()),
            log_cap: None,
            scanner: None,
        };
        let outcome = LocalExec.run(spec, &ProcessGroups::new()).await;
        assert_eq!(outcome, ExecOutcome::Exited(0));
        pid_in(&pidfile)
    }

    /// Review Focus 12: a non-dumpable task process that leaves its session and group, and is
    /// orphaned, cannot be read and is out of reach of the group kill; it is still in its
    /// task's cgroup, so `kill_marked` kills it.
    #[tokio::test]
    async fn cgroup_kills_a_nondumpable_daemon_that_left_the_group() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run) = run_dir("t1");
        let mark = format!("{}/t1", session("daemon"));
        let mark = Arc::new(TaskMark::create_in(&root, &run, &mark, Ok(&cg_root)).unwrap());
        let cg = mark.cgroup().expect("the mark has a cgroup");
        let dir = cg.dir().to_path_buf();
        let pid = leave_a_helper(&mark, &run, "setsid,nondumpable").await;
        let _reap = Reap(pid);
        // The premises: it is in the task's cgroup, it leads its own group, and (except to
        // root) its files cannot be read.
        assert!(
            member_of(&cgroup_of(pid), cg.cgroup_path()),
            "{}",
            cgroup_of(pid)
        );
        // SAFETY: getpgid reads a process's group.
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        if !is_root() {
            assert!(std::fs::read_dir(format!("/proc/{pid}/fd")).is_err());
        }
        let kills = reap::kill_marked(mark.mark(), &[&mark]);
        assert!(
            kills
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{kills:?}"
        );
        assert!(
            kills
                .unreadable
                .iter()
                .all(|u| u.pid.as_raw_nonzero().get() != pid),
            "a member of the task's cgroup is the task's, not unreadable: {kills:?}"
        );
        until("the daemon to die", || gone(pid));
        // Once its last process is gone the cgroup can be removed.
        cg.remove().unwrap();
        assert!(!dir.exists());
    }

    /// Review Focus 12: a direct child of Fusor that runs Fusor's own binary, with no
    /// `FUSOR_TASK` and nothing on `MARK_FD`, looks like an unexecuted fork of Fusor, which
    /// the scans skip. In its task's cgroup it is the task's: reported by the scan, killed by
    /// `kill_marked`.
    #[test]
    fn cgroup_finds_an_unmarked_fusor_child_of_the_task() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run) = run_dir("t1");
        let mark = format!("{}/t1", session("unmarked"));
        let mark = TaskMark::create_in(&root, &run, &mark, Ok(&cg_root)).unwrap();
        let procs = mark.cgroup().expect("the mark has a cgroup").procs_fd();
        let pidfile = run.join("helper.pid");
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "linux::helper", "--nocapture"])
            .env_clear()
            .env(HELPER, format!("plain:{}", pidfile.display()))
            .current_dir(&run)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: write is async-signal-safe; `procs` stays open in this process.
        unsafe {
            cmd.pre_exec(move || {
                if libc::write(procs, b"0".as_ptr().cast(), 1) != 1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        let pid = child.id() as i32;
        let _reap = Reap(pid);
        assert_eq!(pid_in(&pidfile), pid);
        // The premises: no environment mark, nothing on MARK_FD, Fusor's own binary.
        let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
        assert!(
            !environ
                .split(|&b| b == 0)
                .any(|e| e.starts_with(reap::MARK_VAR.as_bytes()))
        );
        assert!(!Path::new(&format!("/proc/{pid}/fd/{MARK_FD}")).exists());
        assert_eq!(
            std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
            std::fs::read_link("/proc/self/exe").unwrap()
        );
        let found = reap::processes_in(&run, &[&mark]);
        let me = found
            .found
            .iter()
            .find(|f| f.pid.as_raw_nonzero().get() == pid)
            .unwrap_or_else(|| panic!("the task's child was skipped: {found:?}"));
        assert_eq!(me.marked.as_deref(), Some(mark.mark()));
        let kills = reap::kill_marked(mark.mark(), &[&mark]);
        assert!(
            kills
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{kills:?}"
        );
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    /// Review Focus 12: Fusor's fork for task B's command joins B's cgroup before its exec,
    /// while it still holds every descriptor Fusor has open, task A's marker among them (here
    /// on `MARK_FD`, which plan 1's rule reads as A's). It is B's: never reported for A, and
    /// never killed by A's `kill_marked`; B's kills it.
    #[test]
    fn another_tasks_fork_holding_this_marker_is_not_this_tasks() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run_a) = run_dir("t1");
        let run_b = create_private_dir(&root, root.path(), "t2").unwrap();
        let s = session("other");
        let a = TaskMark::create_in(&root, &run_a, &format!("{s}/t1"), Ok(&cg_root)).unwrap();
        let b = TaskMark::create_in(&root, &run_b, &format!("{s}/t2"), Ok(&cg_root)).unwrap();
        let b_procs = b.cgroup().expect("B has a cgroup").procs_fd();
        // A's marker, opened here as Fusor holds it: the fork inherits it.
        let a_marker = std::fs::File::open(run_a.join(reap::MARK_FILE)).unwrap();
        let a_fd = a_marker.as_raw_fd();
        // SAFETY: the child runs only async-signal-safe calls and never returns.
        let pid = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                if libc::write(b_procs, b"0".as_ptr().cast(), 1) != 1 {
                    libc::_exit(1);
                }
                libc::dup2(a_fd, MARK_FD);
                loop {
                    libc::pause();
                }
            }
            assert!(pid > 0);
            pid
        };
        let _reap = Reap(pid);
        let b_group = b.cgroup().unwrap().cgroup_path().to_path_buf();
        until("the fork to join B's cgroup and hold A's marker", || {
            member_of(&cgroup_of(pid), &b_group)
                && std::fs::metadata(format!("/proc/{pid}/fd/{MARK_FD}")).is_ok_and(|m| {
                    std::fs::metadata(run_a.join(reap::MARK_FILE))
                        .unwrap()
                        .ino()
                        == m.ino()
                })
        });
        let found = reap::processes_in(&run_a, &[&a]);
        let killed_a = reap::kill_marked(a.mark(), &[&a]);
        let alive_after_a = !gone(pid);
        let killed_b = reap::kill_marked(b.mark(), &[&b]);
        // SAFETY: reaping our own child.
        unsafe {
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
        assert!(
            found
                .found
                .iter()
                .all(|f| f.pid.as_raw_nonzero().get() != pid),
            "B's fork was reported for A: {found:?}"
        );
        assert!(
            found
                .unreadable
                .iter()
                .all(|u| u.pid.as_raw_nonzero().get() != pid || !u.may_be_task),
            "{found:?}"
        );
        assert!(
            killed_a
                .killed
                .iter()
                .all(|f| f.pid.as_raw_nonzero().get() != pid),
            "A's kill killed B's fork: {killed_a:?}"
        );
        assert!(alive_after_a, "A's kill killed B's fork");
        assert!(
            killed_b
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid),
            "{killed_b:?}"
        );
    }

    /// The uid a test's other-uid process runs as (`nobody`).
    const OTHER_UID: u32 = 65534;

    /// Forks a process that joins `procs`'s cgroup, moves into `cwd`, and drops to
    /// [`OTHER_UID`], as a root-run task's daemon that drops privileges does; then waits to be
    /// killed. Returns its pid once it runs under that uid. Root only.
    fn other_uid_member(procs: i32, cwd: &Path) -> i32 {
        let cwd = std::ffi::CString::new(cwd.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: the child runs only async-signal-safe calls and never returns.
        let pid = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                if libc::write(procs, b"0".as_ptr().cast(), 1) != 1
                    || libc::chdir(cwd.as_ptr()) != 0
                    || libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setgid(OTHER_UID) != 0
                    || libc::setuid(OTHER_UID) != 0
                {
                    libc::_exit(1);
                }
                loop {
                    libc::pause();
                }
            }
            assert!(pid > 0);
            pid
        };
        until("the process to run under the other uid", || {
            std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == OTHER_UID)
        });
        pid
    }

    /// Reaps `pid`, a child of this process, once it is killed.
    fn wait_child(pid: i32) {
        // SAFETY: reaping our own child.
        unsafe {
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
    }

    /// PR #73 bot, round 2: a member of a task's cgroup under another uid than Fusor's (a
    /// root-run task's daemon that dropped privileges) is the task's, as the kernel says: the
    /// scan reports it, `kill_marked` kills its cgroup, and so does reconcile's
    /// `kill_cgroups`. Needs root, to start a process under another uid; it skips without.
    #[test]
    fn a_member_under_another_uid_is_the_tasks() {
        if !is_root() {
            eprintln!("SKIP: starting a process under another uid needs root");
            return;
        }
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run_a) = run_dir("t1");
        let run_b = create_private_dir(&root, root.path(), "t2").unwrap();
        let s = session("uid");
        let a = TaskMark::create_in(&root, &run_a, &format!("{s}/t1"), Ok(&cg_root)).unwrap();
        let b = TaskMark::create_in(&root, &run_b, &format!("{s}/t2"), Ok(&cg_root)).unwrap();
        let pa = other_uid_member(a.cgroup().expect("A has a cgroup").procs_fd(), &run_a);
        let pb = other_uid_member(b.cgroup().expect("B has a cgroup").procs_fd(), &run_b);
        let (_ra, _rb) = (Reap(pa), Reap(pb));
        assert!(member_of(&cgroup_of(pa), a.cgroup().unwrap().cgroup_path()));
        assert!(member_of(&cgroup_of(pb), b.cgroup().unwrap().cgroup_path()));

        let found = reap::processes_in(&run_a, &[&a]);
        let kills = reap::kill_marked(a.mark(), &[&a]);
        let alive_after_a = !gone(pa);
        let (alone, errors) = reap::kill_cgroups(&[b.cgroup().unwrap()]);
        let alive_after_b = !gone(pb);
        // SAFETY: signals to the two processes this test started.
        unsafe {
            libc::kill(pa, libc::SIGKILL);
            libc::kill(pb, libc::SIGKILL);
        }
        wait_child(pa);
        wait_child(pb);

        assert!(
            found.found.iter().any(
                |f| f.pid.as_raw_nonzero().get() == pa && f.marked.as_deref() == Some(a.mark())
            ),
            "the scan left out the task's process under another uid: {found:?}"
        );
        assert!(
            kills
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pa),
            "{kills:?}"
        );
        assert!(!alive_after_a, "kill_marked left it alive: {kills:?}");
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            alone
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pb),
            "{alone:?}"
        );
        assert!(!alive_after_b, "kill_cgroups left it alive: {alone:?}");
    }

    use std::os::unix::fs::MetadataExt;

    /// After a crash, reconcile has only the journal: the marker's identity and the cgroup's
    /// path. It adopts the cgroup by that path, kills its members (with the reopened marker,
    /// or by the cgroup alone when the marker cannot be reopened) and removes it.
    #[tokio::test]
    async fn reconcile_kills_a_journalled_cgroups_members() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let s = session("reconcile");
        let (_t, root, run) = run_dir("t1");
        let run2 = create_private_dir(&root, root.path(), "t2").unwrap();
        let (m1, m2) = (format!("{s}/t1"), format!("{s}/t2"));
        let mark1 = Arc::new(TaskMark::create_in(&root, &run, &m1, Ok(&cg_root)).unwrap());
        let mark2 = Arc::new(TaskMark::create_in(&root, &run2, &m2, Ok(&cg_root)).unwrap());
        // What `MarkCreated` journals.
        let journalled = |m: &TaskMark| {
            (
                m.id(),
                m.born(),
                m.cgroup().unwrap().dir().to_str().unwrap().to_owned(),
            )
        };
        let (j1, j2) = (journalled(&mark1), journalled(&mark2));
        let p1 = leave_a_helper(&mark1, &run, "setsid,nondumpable").await;
        let p2 = leave_a_helper(&mark2, &run2, "setsid,nondumpable").await;
        let (_r1, _r2) = (Reap(p1), Reap(p2));
        // The crash: the markers and cgroups are let go; the cgroups, not empty, stay.
        drop((mark1, mark2));
        assert!(Path::new(&j1.2).is_dir() && Path::new(&j2.2).is_dir());
        // The second marker is gone too: only its cgroup is left to find its process by.
        std::fs::remove_file(run2.join(reap::MARK_FILE)).unwrap();

        // A cgroup is adopted only under the name its mark gives it, and never one that holds
        // this process.
        assert!(TaskCgroup::adopt(Path::new(&j1.2), &m2).unwrap().is_none());
        let own =
            cgroup::parse_self(&std::fs::read_to_string("/proc/self/cgroup").unwrap()).unwrap();
        let own_dir = Path::new("/sys/fs/cgroup").join(own.strip_prefix("/").unwrap());
        assert!(TaskCgroup::adopt(&own_dir, &m1).unwrap().is_none());

        let cg1 = TaskCgroup::adopt(Path::new(&j1.2), &m1)
            .unwrap()
            .expect("adopted");
        let cg2 = TaskCgroup::adopt(Path::new(&j2.2), &m2)
            .unwrap()
            .expect("adopted");
        let reopened = TaskMark::open(&root, &run, &m1, j1.0, Some(j1.1))
            .unwrap()
            .expect("the first marker reopens")
            .with_cgroup(cg1);
        assert!(
            TaskMark::open(&root, &run2, &m2, j2.0, Some(j2.1))
                .unwrap()
                .is_none()
        );
        let kills = reap::kill_marked(&format!("{s}/"), &[&reopened]);
        let (alone, errors) = reap::kill_cgroups(&[&cg2]);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            kills
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == p1),
            "{kills:?}"
        );
        assert!(
            alone
                .killed
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == p2
                    && f.marked.as_deref() == Some(m2.as_str())),
            "{alone:?}"
        );
        until("the leftovers to die", || gone(p1) && gone(p2));
        reopened.cgroup().unwrap().remove().unwrap();
        cg2.remove().unwrap();
        assert!(!Path::new(&j1.2).exists() && !Path::new(&j2.2).exists());
    }

    /// Without a cgroup the probe's reason is kept on the mark, and plan 1's rule decides:
    /// the same non-dumpable daemon, holding only the marker, is not killed, since what it
    /// is cannot be read (it is reported instead). As root, which can read it, the marker
    /// still kills it.
    #[tokio::test]
    async fn probe_failure_is_recorded_and_falls_back() {
        // A directory that is not a cgroup v2 mount.
        let not_cgroupfs = tempfile::tempdir().unwrap();
        let reason = cgroup::probe_at(not_cgroupfs.path(), "0::/\n").unwrap_err();
        assert!(
            reason.contains(&not_cgroupfs.path().display().to_string()),
            "{reason}"
        );
        // Not a v2 system at all.
        assert!(cgroup::probe_at(Path::new("/sys/fs/cgroup"), "1:name=systemd:/\n").is_err());

        let (_t, root, run) = run_dir("t1");
        let mark = format!("{}/t1", session("fallback"));
        let mark = Arc::new(TaskMark::create_in(&root, &run, &mark, Err(&reason)).unwrap());
        assert!(mark.cgroup().is_none());
        assert_eq!(mark.cgroup_unavailable(), Some(reason.as_str()));
        let pid = leave_a_helper(&mark, &run, "setsid,nondumpable").await;
        let _reap = Reap(pid);
        let kills = reap::kill_marked(mark.mark(), &[&mark]);
        if is_root() {
            assert!(
                kills
                    .killed
                    .iter()
                    .any(|f| f.pid.as_raw_nonzero().get() == pid),
                "{kills:?}"
            );
        } else {
            assert!(
                kills
                    .killed
                    .iter()
                    .all(|f| f.pid.as_raw_nonzero().get() != pid),
                "{kills:?}"
            );
            // Plan 1's rule: a non-dumpable orphan of a mark without a cgroup may be the
            // task's, even where the probe passes (task 32 review, finding 2).
            assert!(
                kills
                    .unreadable
                    .iter()
                    .any(|u| u.pid.as_raw_nonzero().get() == pid && u.may_be_task),
                "{kills:?}"
            );
            assert!(!gone(pid));
        }
    }

    /// Every command of a mark joins its cgroup before it runs: a Bash call's and a
    /// `LocalExec` run's.
    #[tokio::test]
    async fn commands_join_the_marks_cgroup() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let mut f = fixture();
        let root = TasksRoot::open(&f.base).unwrap();
        let run = create_private_dir(&root, root.path(), "t1").unwrap();
        let mark = format!("{}/t1", session("join"));
        let mark = Arc::new(TaskMark::create_in(&root, &run, &mark, Ok(&cg_root)).unwrap());
        let want = format!("0::{}", mark.cgroup().unwrap().cgroup_path().display());
        f.ctx = f.ctx.with_task_mark(mark.clone());
        let out = f
            .call("Bash", json!({"command": "cat /proc/self/cgroup"}))
            .await;
        assert!(!out.is_error, "{out:?}");
        assert_eq!(out.content.trim(), want);

        let log = run.join("cgroup.log");
        let spec = ExecSpec {
            argv: vec!["/bin/cat".into(), "/proc/self/cgroup".into()],
            cwd: run.clone(),
            env: std::env::vars().collect(),
            timeout: Duration::from_secs(30),
            stdout: log.clone(),
            stderr: log.clone(),
            mark: Some(mark.clone()),
            log_cap: None,
            scanner: None,
        };
        assert_eq!(
            LocalExec.run(spec, &ProcessGroups::new()).await,
            ExecOutcome::Exited(0)
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), want);
    }

    /// Task 32 PR bot round 1, finding 1: where `cgroup.kill` is missing, `kill_each` kills
    /// every member by signal, and reports success only once the cgroup is empty. Forced
    /// here: the runner's kernel has `cgroup.kill`, so `kill` never takes this path.
    #[tokio::test]
    async fn the_signal_fallback_empties_the_cgroup() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run) = run_dir("t1");
        let mark = format!("{}/t1", session("each"));
        let mark = Arc::new(TaskMark::create_in(&root, &run, &mark, Ok(&cg_root)).unwrap());
        let cg = mark.cgroup().expect("the mark has a cgroup");
        let pid = leave_a_helper(&mark, &run, "setsid").await;
        let _reap = Reap(pid);
        assert_eq!(cg.members().unwrap(), [pid]);
        cg.kill_each().unwrap();
        until("the helper to die", || gone(pid));
        assert_eq!(cg.members().unwrap(), Vec::<i32>::new());
    }

    /// Finding 2: a task's command may make a cgroup inside its task cgroup. Once its
    /// processes are gone, dropping the task cgroup removes both.
    #[test]
    fn dropping_a_task_cgroup_removes_an_empty_child() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let cg = cg_root.create(&cgroup::name_for(&session("drop"))).unwrap();
        let dir = cg.dir().to_path_buf();
        std::fs::create_dir(dir.join("child")).unwrap();
        std::fs::create_dir(dir.join("child").join("grandchild")).unwrap();
        drop(cg);
        assert!(!dir.exists(), "{} was left behind", dir.display());
    }

    /// Finding 2: the cleanup after a mark's last reap removes its cgroup and an empty child
    /// a command made, and says when it cannot: here, while the child holds a process.
    #[tokio::test]
    async fn a_marks_cgroup_cleanup_removes_children_and_reports_failure() {
        let Some(cg_root) = root_or_skip() else {
            return;
        };
        let (_t, root, run) = run_dir("t1");
        let mark = format!("{}/t1", session("clean"));
        let mark = Arc::new(TaskMark::create_in(&root, &run, &mark, Ok(&cg_root)).unwrap());
        let cg = mark.cgroup().expect("the mark has a cgroup");
        let dir = cg.dir().to_path_buf();
        let child = dir.join("child");
        std::fs::create_dir(&child).unwrap();
        // A process in the child: the cleanup cannot remove it, and says so.
        let pid = leave_a_helper(&mark, &run, "setsid").await;
        let _reap = Reap(pid);
        std::fs::write(child.join("cgroup.procs"), pid.to_string()).unwrap();
        let err = mark
            .remove_cgroup()
            .expect_err("a populated cgroup cannot be removed");
        assert!(err.contains(&dir.display().to_string()), "{err}");
        assert!(child.exists());
        // Once it is gone, both go.
        reap::kill_marked(mark.mark(), &[&mark]);
        until("the helper to die", || gone(pid));
        mark.remove_cgroup().unwrap();
        assert!(!dir.exists(), "{} was left behind", dir.display());
        // A mark without a cgroup has nothing to remove.
        let other = format!("{}/t2", session("clean"));
        let run2 = create_private_dir(&root, root.path(), "t2").unwrap();
        let none = TaskMark::create_in(&root, &run2, &other, Err("no cgroup here")).unwrap();
        none.remove_cgroup().unwrap();
    }
}
