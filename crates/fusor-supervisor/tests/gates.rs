//! Gate runs against real git and real processes in throwaway repos and tasks roots. Every
//! process a test starts is killed by the run itself or by the test.

mod common;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Fx, cmd};
use fusor_git::BorrowerFactory;
use fusor_protocol::BlobRef;
use fusor_protocol::task::{CheckOutcome, Flag, GitSha};
use fusor_supervisor::gates::{
    Baseline, GateReport, GateRun, GateSet, GateVerdict, LogAt, LogBlobs, LogSink, gate_commit,
    run_gates,
};
use fusor_tools::LocalExec;

fn notes(fx: &Fx) -> PathBuf {
    let dir = fx.session_dir().join("t1").join("notes");
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn gate_run(fx: &Fx, n: u32, logs: LogSink) -> GateRun {
    GateRun {
        n,
        mark: format!("{}/g{n}", fx.session),
        parent_env: fx.parent_env(),
        keep_remote: false,
        root: fx.tasks.clone(),
        run_dir: fx.session_dir().join(".gates").join(n.to_string()),
        pin: format!("refs/fusor/gate/{}/{n}", fx.session),
        logs,
    }
}

fn acceptance(cmds: &[&str]) -> GateSet {
    GateSet {
        acceptance: cmds.iter().map(|c| cmd(c, 30)).collect(),
        standard: vec![],
    }
}

async fn run(
    fx: &Fx,
    set: &GateSet,
    at: &GitSha,
    baseline: &mut Baseline,
    run: &GateRun,
) -> GateReport {
    let factory = BorrowerFactory::new(fx.h.clone(), &fx.tasks);
    run_gates(set, at, baseline, &fx.h, &factory, &LocalExec, run).await
}

/// The text of each log written to a file.
fn log_texts(report: &GateReport) -> Vec<String> {
    report
        .logs
        .iter()
        .map(|l| match &l.at {
            LogAt::File(p) => fs::read_to_string(p).unwrap(),
            LogAt::Blob(b) => panic!("blob {b:?}"),
        })
        .collect()
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing; it only checks that the pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn acceptance_must_pass_on_head() {
    let fx = Fx::new();
    let notes = notes(&fx);
    let set = acceptance(&["test -f done.txt"]);
    let mut baseline = Baseline::new(fx.base.clone());

    let unfinished = fx.commit(&fx.base, &[("src/a.rs", Some("a\n"))]);
    let r = run(
        &fx,
        &set,
        &unfinished,
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes.clone())),
    )
    .await;
    assert_eq!(r.checks["test -f done.txt"], CheckOutcome::Fail);
    assert_eq!(r.verdict, GateVerdict::Fail);

    let done = fx.commit(&unfinished, &[("done.txt", Some("ok\n"))]);
    let r = run(
        &fx,
        &set,
        &done,
        &mut baseline,
        &gate_run(&fx, 2, LogSink::TaskNotes(notes)),
    )
    .await;
    assert_eq!(r.checks["test -f done.txt"], CheckOutcome::Pass);
    assert_eq!(r.verdict, GateVerdict::Pass);
    assert!(r.flags.is_empty());
    assert!(
        baseline.outcomes.is_empty(),
        "only a run at the baseline commit fills it"
    );
}

#[tokio::test]
async fn acceptance_passing_on_base_is_flagged_not_failed() {
    let fx = Fx::new();
    let notes = notes(&fx);
    let set = acceptance(&["test -f README.md"]);
    let mut baseline = Baseline::new(fx.base.clone());
    let base_run = run(
        &fx,
        &set,
        &fx.base.clone(),
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes.clone())),
    )
    .await;
    assert_eq!(base_run.verdict, GateVerdict::Pass);
    assert_eq!(baseline.outcomes["test -f README.md"], CheckOutcome::Pass);

    let head = fx.commit(&fx.base, &[("src/a.rs", Some("a\n"))]);
    let r = run(
        &fx,
        &set,
        &head,
        &mut baseline,
        &gate_run(&fx, 2, LogSink::TaskNotes(notes)),
    )
    .await;
    assert_eq!(r.verdict, GateVerdict::Pass);
    assert_eq!(
        r.flags,
        vec![Flag::AcceptancePassesOnBase {
            command: "test -f README.md".into()
        }]
    );
}

#[tokio::test]
async fn base_failure_of_standard_gate_does_not_count() {
    let fx = Fx::new();
    let notes = notes(&fx);
    let set = GateSet {
        acceptance: vec![cmd("test -f done.txt", 30)],
        standard: vec![cmd("exit 3", 30), cmd("test ! -f done.txt", 30)],
    };
    let mut baseline = Baseline::new(fx.base.clone());
    run(
        &fx,
        &set,
        &fx.base.clone(),
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes.clone())),
    )
    .await;
    assert_eq!(baseline.outcomes["exit 3"], CheckOutcome::Fail);
    assert_eq!(baseline.outcomes["test ! -f done.txt"], CheckOutcome::Pass);

    let head = fx.commit(&fx.base, &[("done.txt", Some("ok\n"))]);
    let only_base_failure = GateSet {
        standard: vec![cmd("exit 3", 30)],
        ..set.clone()
    };
    let r = run(
        &fx,
        &only_base_failure,
        &head,
        &mut baseline,
        &gate_run(&fx, 2, LogSink::TaskNotes(notes.clone())),
    )
    .await;
    assert_eq!(r.checks["exit 3"], CheckOutcome::Fail);
    assert_eq!(r.verdict, GateVerdict::Pass);

    // A standard gate that passed at the baseline and fails now does count.
    let r = run(
        &fx,
        &set,
        &head,
        &mut baseline,
        &gate_run(&fx, 3, LogSink::TaskNotes(notes)),
    )
    .await;
    assert_eq!(r.checks["test ! -f done.txt"], CheckOutcome::Fail);
    assert_eq!(r.verdict, GateVerdict::Fail);
}

#[tokio::test]
async fn existing_tests_run_in_base_version() {
    let fx = Fx::new();
    let base = fx.commit(
        &fx.base,
        &[
            ("tests/a.sh", Some("grep -q feature src/lib.rs\n")),
            ("tests/gone.sh", Some("exit 1\n")),
            ("src/lib.rs", Some("nothing\n")),
        ],
    );
    // The sidekick weakens the test, deletes another and adds one, without the feature.
    let head = fx.commit(
        &base,
        &[
            ("tests/a.sh", Some("exit 0\n")),
            ("tests/gone.sh", None),
            ("tests/new.sh", Some("exit 0\n")),
            ("src/lib.rs", Some("still nothing\n")),
        ],
    );
    let at = gate_commit(&fx.h, &base, &head, false).unwrap();
    assert_ne!(at, head);
    assert_eq!(
        fx.blob_at(&at, "tests/a.sh").unwrap(),
        "grep -q feature src/lib.rs\n"
    );
    assert_eq!(fx.blob_at(&at, "tests/gone.sh").unwrap(), "exit 1\n");
    assert_eq!(fx.blob_at(&at, "tests/new.sh").unwrap(), "exit 0\n");
    assert_eq!(fx.blob_at(&at, "src/lib.rs").unwrap(), "still nothing\n");
    assert_eq!(
        gate_commit(&fx.h, &base, &head, false).unwrap(),
        at,
        "deterministic"
    );
    assert_eq!(gate_commit(&fx.h, &base, &head, true).unwrap(), head);

    let mut baseline = Baseline::new(base.clone());
    let r = run(
        &fx,
        &acceptance(&["sh tests/a.sh"]),
        &at,
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx))),
    )
    .await;
    assert_eq!(r.checks["sh tests/a.sh"], CheckOutcome::Fail);
    assert_eq!(r.verdict, GateVerdict::Fail);
}

#[tokio::test]
async fn lint_config_runs_in_base_version() {
    let fx = Fx::new();
    let base = fx.commit(
        &fx.base,
        &[
            ("ruff.toml", Some("strict = true\n")),
            ("pyproject.toml", Some("version = 1\n")),
        ],
    );
    let head = fx.commit(
        &base,
        &[
            ("ruff.toml", Some("strict = false\n")),
            ("pyproject.toml", Some("version = 2\n")),
        ],
    );
    // Lint config is reset even when tests may change; pyproject.toml is not.
    let at = gate_commit(&fx.h, &base, &head, true).unwrap();
    assert_eq!(fx.blob_at(&at, "pyproject.toml").unwrap(), "version = 2\n");
    let mut baseline = Baseline::new(base.clone());
    let set = acceptance(&["grep -q 'strict = true' ruff.toml"]);
    let r = run(
        &fx,
        &set,
        &at,
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx))),
    )
    .await;
    assert_eq!(r.verdict, GateVerdict::Pass, "{:?}", log_texts(&r));
}

#[tokio::test]
async fn gate_does_not_see_sidekick_cache() {
    let fx = Fx::new();
    let notes = notes(&fx);
    let planted = fx.session_dir().join("t1/cache/npm");
    fs::create_dir_all(&planted).unwrap();
    fs::write(planted.join("marker"), "seeded").unwrap();

    let gr = gate_run(&fx, 1, LogSink::TaskNotes(notes));
    let set = acceptance(&[
        "echo \"$npm_config_cache\"; ls -A \"$XDG_CACHE_HOME\" | wc -l; test ! -e \"$npm_config_cache/marker\"",
    ]);
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let r = run(&fx, &set, &head, &mut baseline, &gr.clone()).await;
    let text = &log_texts(&r)[0];
    assert_eq!(r.verdict, GateVerdict::Pass, "{text}");
    let mut lines = text.lines();
    let cache = PathBuf::from(lines.next().unwrap());
    assert_eq!(cache, gr.run_dir.join("cache/npm"));
    assert_eq!(
        lines.next().unwrap().trim(),
        "0",
        "the gate's cache starts empty"
    );
    assert!(
        !gr.run_dir.exists(),
        "the run directory is removed after the run"
    );
}

#[tokio::test]
async fn planted_gate_dir_is_infra_and_user_repo_untouched() {
    let fx = Fx::new();
    let before = fx.user_state();
    let notes = notes(&fx);
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let set = acceptance(&["true"]);
    let mut baseline = Baseline::new(fx.base.clone());

    // A planted checkout whose git dir borrows the user's repo.
    let planted = fx.session_dir().join(".gates/1/work/.git");
    fs::create_dir_all(&planted).unwrap();
    fs::write(
        planted.join("commondir"),
        format!("{}\n", fx.user.join(".git").display()),
    )
    .unwrap();
    fs::write(planted.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let gr = gate_run(&fx, 1, LogSink::TaskNotes(notes.clone()));
    let r = run(&fx, &set, &head, &mut baseline, &gr).await;
    assert_eq!(r.checks["true"], CheckOutcome::Infra);
    assert_eq!(r.verdict, GateVerdict::Retry);
    assert!(r.logs.is_empty());
    assert_eq!(fx.user_state(), before);
    assert!(
        planted.join("commondir").exists(),
        "a directory the run did not make is left"
    );
    assert_eq!(fx.h.resolve(&gr.pin).unwrap(), None);

    // A planted log name in notes/: the write is refused and its target untouched.
    let target = fx.root.join("target");
    fs::write(&target, "original").unwrap();
    std::os::unix::fs::symlink(&target, notes.join("gate-2-1-1.log")).unwrap();
    let gr = gate_run(&fx, 2, LogSink::TaskNotes(notes));
    let r = run(&fx, &set, &head, &mut baseline, &gr).await;
    assert_eq!(r.checks["true"], CheckOutcome::Infra);
    assert_eq!(r.verdict, GateVerdict::Retry);
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    assert!(!gr.run_dir.exists());
    assert_eq!(fx.h.resolve(&gr.pin).unwrap(), None);
    assert_eq!(fx.user_state(), before);
}

#[tokio::test]
async fn gate_processes_carry_the_run_mark() {
    let fx = Fx::new();
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let r = run(
        &fx,
        &acceptance(&["echo \"$FUSOR_TASK\""]),
        &head,
        &mut baseline,
        &gate_run(&fx, 7, LogSink::TaskNotes(notes(&fx))),
    )
    .await;
    assert_eq!(log_texts(&r), vec![format!("{}/g7\n", fx.session)]);
}

#[tokio::test]
async fn gate_pins_live_in_their_own_namespace() {
    let fx = Fx::new();
    let task_pin = format!("refs/fusor/base/{}/t1", fx.session);
    fx.h.pin(&task_pin, &fx.base).unwrap();
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let gr = gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx)));
    let r = run(&fx, &acceptance(&["test -f a"]), &head, &mut baseline, &gr).await;
    assert_eq!(r.verdict, GateVerdict::Pass);
    assert_eq!(
        fx.h.resolve(&gr.pin).unwrap(),
        None,
        "the gate pin is dropped"
    );
    assert_eq!(fx.h.resolve(&task_pin).unwrap(), Some(fx.base.clone()));
}

#[tokio::test]
async fn gate_escapee_is_killed_after_the_run() {
    let fx = Fx::new();
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    // A daemon in a session of its own at `/`; the command waits until it has left its group.
    let script = "(cd / && exec perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' /bin/sleep 60) \
                  >/dev/null 2>&1 </dev/null & p=$!; echo $p; \
                  while [ \"$(ps -o pgid= -p $p | tr -d ' ')\" = \"$$\" ]; do sleep 0.01; done";
    let gr = gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx)));
    let r = run(&fx, &acceptance(&[script]), &head, &mut baseline, &gr).await;
    let text = &log_texts(&r)[0];
    let pid: i32 = text.trim().parse().unwrap_or_else(|_| panic!("{text}"));
    let found = r
        .leftovers
        .iter()
        .any(|f| f.pid.as_raw_nonzero().get() == pid);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let survived = alive(pid);
    if survived {
        // SAFETY: plain kill of the test's own escapee.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert_eq!(r.verdict, GateVerdict::Pass, "{text}");
    assert!(found, "{pid} not in {:?}", r.leftovers);
    assert!(!survived, "the escapee is still running");
    assert!(!gr.run_dir.exists());
    assert_eq!(fx.h.resolve(&gr.pin).unwrap(), None);
}

#[tokio::test]
async fn gate_logs_never_reuse_a_name() {
    let fx = Fx::new();
    let notes = notes(&fx);
    let marker = fx.root.join("tried");
    let command = format!(
        "test -f head.txt || exit 1; test -f '{m}' && exit 0; touch '{m}'; exit 1",
        m = marker.display()
    );
    let set = acceptance(&[&command]);
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("head.txt", Some("h\n"))]);

    let mut reports = Vec::new();
    for (n, at) in [(1, &fx.base), (2, &head), (3, &head)] {
        let r = run(
            &fx,
            &set,
            at,
            &mut baseline,
            &gate_run(&fx, n, LogSink::TaskNotes(notes.clone())),
        )
        .await;
        assert!(
            !r.checks.values().any(|o| *o == CheckOutcome::Infra),
            "{r:?}"
        );
        reports.push(r);
    }
    assert_eq!(reports[0].checks[&command], CheckOutcome::Fail);
    assert_eq!(reports[1].checks[&command], CheckOutcome::Flaky);
    assert_eq!(reports[2].checks[&command], CheckOutcome::Pass);
    assert_eq!(
        names_in(&notes),
        [
            "gate-1-1-1.log",
            "gate-1-1-2.log",
            "gate-2-1-1.log",
            "gate-2-1-2.log",
            "gate-3-1-1.log"
        ]
    );
    let tries: Vec<u8> = reports[1].logs.iter().map(|l| l.try_no).collect();
    assert_eq!(tries, [1, 2]);
}

#[derive(Default)]
struct Blobs(Mutex<Vec<(Vec<u8>, String)>>);

impl LogBlobs for Blobs {
    fn store(&self, bytes: &[u8], source: &str) -> io::Result<BlobRef> {
        let mut v = self.0.lock().unwrap();
        v.push((bytes.to_vec(), source.to_owned()));
        Ok(BlobRef {
            sha256: format!("{:064x}", v.len()),
            len: bytes.len() as u64,
        })
    }
}

#[tokio::test]
async fn final_gate_logs_go_to_lead_blobs() {
    let fx = Fx::new();
    let blobs = Arc::new(Blobs::default());
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let gr = gate_run(&fx, 1, LogSink::LeadBlobs(blobs.clone()));
    let r = run(&fx, &acceptance(&["echo hi"]), &head, &mut baseline, &gr).await;
    assert_eq!(r.verdict, GateVerdict::Pass);
    assert_eq!(r.logs.len(), 1);
    assert!(matches!(r.logs[0].at, LogAt::Blob(_)));
    assert_eq!(
        *blobs.0.lock().unwrap(),
        vec![(b"hi\n".to_vec(), "gate_log".to_owned())]
    );
    assert_eq!(
        names_in(&fx.session_dir()),
        [".gates"],
        "no task notes touched"
    );
    assert!(names_in(&fx.session_dir().join(".gates")).is_empty());
}

struct FailingBlobs;

impl LogBlobs for FailingBlobs {
    fn store(&self, _: &[u8], _: &str) -> io::Result<BlobRef> {
        Err(io::Error::other("store is gone"))
    }
}

#[tokio::test]
async fn a_failed_log_store_is_infra() {
    let fx = Fx::new();
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let gr = gate_run(&fx, 1, LogSink::LeadBlobs(Arc::new(FailingBlobs)));
    let r = run(&fx, &acceptance(&["true"]), &head, &mut baseline, &gr).await;
    assert_eq!(r.checks["true"], CheckOutcome::Infra);
    assert_eq!(r.verdict, GateVerdict::Retry);
}

#[tokio::test]
async fn fail_then_pass_is_flaky_and_retries() {
    let fx = Fx::new();
    let marker = fx.root.join("once");
    let command = format!(
        "test -f '{m}' && exit 0; touch '{m}'; exit 1",
        m = marker.display()
    );
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let r = run(
        &fx,
        &acceptance(&[&command]),
        &head,
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx))),
    )
    .await;
    assert_eq!(r.checks[&command], CheckOutcome::Flaky);
    assert_eq!(r.verdict, GateVerdict::Retry);
    assert_eq!(r.logs.len(), 2);
}

#[tokio::test]
async fn timeout_is_timeout() {
    let fx = Fx::new();
    let mut baseline = Baseline::new(fx.base.clone());
    let head = fx.commit(&fx.base, &[("a", Some("a\n"))]);
    let set = GateSet {
        acceptance: vec![cmd("sleep 30", 1)],
        standard: vec![],
    };
    let r = run(
        &fx,
        &set,
        &head,
        &mut baseline,
        &gate_run(&fx, 1, LogSink::TaskNotes(notes(&fx))),
    )
    .await;
    assert_eq!(r.checks["sleep 30"], CheckOutcome::Timeout);
    assert_eq!(r.verdict, GateVerdict::Retry);
    assert_eq!(r.logs.len(), 1, "a timeout is not re-run");
}
