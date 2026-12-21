//! Reconcile end to end (Task 19): a session that ended mid-flight, as a crash leaves it, is
//! settled by `reconcile::run`: its marked processes killed, its unmarked ones reported, its
//! landing and revert intents settled, its gate runs cleaned up, its orphans parked and its
//! merge-queue entries finished, with fake providers, a fixture repo and real processes.

mod common;

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use common::sup::*;
use common::{brief, git};
use fusor_git::task_fs::create_private_dir;
use fusor_git::{BorrowerFactory, CheckoutFactory, TasksRoot};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{GitSha, TaskBrief, TaskId, TaskState};
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::Limits;
use fusor_supervisor::landing::{
    LandingOutcome, LandingState, Resolution, Resolver, RevertOutcome, WriteFault,
};
use fusor_supervisor::queue::QueueDeps;
use fusor_supervisor::reconcile::{self, ReconcileReport};
use fusor_tools::LocalExec;
use fusor_tools::reap::{self, TaskMark};
use serde_json::json;

#[test]
fn lead_plan_records_do_not_require_a_supervisor() {
    use fusor_protocol::journal::{PlanAnswer, PlanCause};
    let cause = PlanCause::PlanLimit;
    let record = |entry| fusor_store::JournalRecord {
        seq: 1,
        ts: fusor_protocol::Timestamp::now(),
        schema: fusor_store::SCHEMA_VERSION,
        entry,
    };
    let stopped = |tasks| record(JournalEntry::PlanAccessStopped { cause, tasks });
    let mode = "default".into();
    let answer = PlanAnswer::NotNow;
    let mut log = vec![
        record(JournalEntry::ModeChanged { mode }),
        stopped(vec![]),
        record(JournalEntry::PlanAccessAnswer { cause, answer }),
    ];
    assert!(!reconcile::has_supervisor_records(&log));
    log.push(stopped(vec![TaskId(1)]));
    assert!(reconcile::has_supervisor_records(&log));
}

// ---- helpers ----

/// A file's identity as `TaskMark::id` gives it: macOS reports a vnode's device as 32 bits.
fn file_id(p: &Path) -> (u64, u64) {
    let m = std::fs::symlink_metadata(p).unwrap();
    #[cfg(target_os = "macos")]
    let dev = u64::from(m.dev() as u32);
    #[cfg(not(target_os = "macos"))]
    let dev = m.dev();
    (dev, m.ino())
}

/// Every `MarkCreated`, in order, as `(index in the journal, mark, identity)`.
fn marks(j: &[JournalEntry]) -> Vec<(usize, String, (u64, u64))> {
    j.iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            JournalEntry::MarkCreated { mark, dev, ino, .. } => {
                Some((i, mark.clone(), (*dev, *ino)))
            }
            _ => None,
        })
        .collect()
}

/// Waits up to 90 s for `f`.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(90);
    while !f() {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A session as a crash leaves it: its journal, refs, task directories and processes stay,
/// nothing is cleaned up, and its lock is free.
struct Crashed {
    repo: Repo,
    session: String,
    integration_ref: String,
    tasks: PathBuf,
}

impl Crashed {
    fn id(&self) -> SessionId {
        self.session.parse().unwrap()
    }

    fn journal(&self) -> Vec<JournalEntry> {
        self.repo.journal(&self.session)
    }

    fn tip(&self) -> GitSha {
        self.repo
            .harness
            .resolve(&self.integration_ref)
            .unwrap()
            .unwrap()
    }

    fn task_dir(&self, t: u32) -> PathBuf {
        self.tasks.join(&self.session).join(format!("t{t}"))
    }

    fn user_file(&self, p: &str) -> Option<String> {
        fs::read_to_string(self.repo.user.join(p)).ok()
    }

    fn deps(&self) -> QueueDeps {
        let tasks = TasksRoot::open(&self.tasks).unwrap();
        QueueDeps {
            store: self.repo.store.clone(),
            harness: self.repo.harness.clone(),
            exec: Arc::new(LocalExec),
            checkouts: Arc::new(BorrowerFactory::new(self.repo.harness.clone(), &tasks))
                as Arc<dyn CheckoutFactory>,
            limits: Limits::default(),
            tasks,
            user: self.repo.repo.clone(),
            parent_env: [
                ("PATH".to_owned(), std::env::var("PATH").unwrap()),
                (
                    "HOME".to_owned(),
                    self.repo.home.to_string_lossy().into_owned(),
                ),
            ]
            .into(),
            keep_remote: false,
            scanner: std::sync::Arc::new(fusor_secrets::Scanner::empty()),
            gate_reap_for_tests: None,
        }
    }

    /// `reconcile::run` over the repo, finishing queue entries when `finish`.
    async fn reconcile(&self, finish: bool) -> ReconcileReport {
        let deps = self.deps();
        let r = tokio::time::timeout(
            Duration::from_secs(120),
            reconcile::run(
                &self.repo.store,
                &self.repo.paths(None),
                &self.repo.repo,
                finish.then_some(&deps),
            ),
        )
        .await
        .expect("reconcile did not finish within 120 s");
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        r
    }

    /// The user's revert of `landing`, as `fusor land revert` runs it.
    async fn revert(&self, landing: u32) -> RevertOutcome {
        let lock = self.repo.store.lock_session(&self.id()).unwrap().unwrap();
        fusor_supervisor::landing::revert(
            self.repo.store.clone(),
            &lock,
            self.repo.harness.clone(),
            self.repo.repo.clone(),
            LandingId(landing),
        )
        .await
        .unwrap()
    }

    fn landings(&self) -> Vec<fusor_supervisor::landing::LandingInfo> {
        let lock = self.repo.store.lock_session(&self.id()).unwrap().unwrap();
        fusor_supervisor::landing::Landings::open(
            self.repo.store.clone(),
            &lock,
            self.repo.harness.clone(),
            self.repo.repo.clone(),
            &self.id(),
        )
        .unwrap()
        .list()
    }
}

/// Drops the live supervisor and everything holding it, as a crash would, and waits until
/// the session's lock is free.
async fn crash(h: H) -> Crashed {
    assert!(matches!(
        h.journal().first(),
        Some(JournalEntry::ScoutInit {
            identity: Some(_),
            branch: Some(_),
            ..
        })
    ));
    let session = h.lead_id();
    let integration_ref = h.sup.integration_ref().to_owned();
    let tasks = h.sup.tasks_root().to_path_buf();
    let H {
        repo,
        sup,
        inbox,
        lead,
        router,
        ..
    } = h;
    drop(inbox);
    drop(router);
    drop(lead);
    drop(sup);
    let id: SessionId = session.parse().unwrap();
    until("the session's lock to be free", || {
        repo.store.lock_session(&id).unwrap().is_some()
    })
    .await;
    Crashed {
        repo,
        session,
        integration_ref,
        tasks,
    }
}

/// A process the test started, killed when dropped.
struct Proc(Child);

impl Proc {
    fn pid(&self) -> i32 {
        self.0.id() as i32
    }

    fn alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    async fn dies(&mut self) -> bool {
        common::was_killed(&mut self.0).await
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `sleep 300` holding `marker` open on its standard input: marked by descriptor.
fn holding(marker: &Path, cwd: &Path) -> Proc {
    let f = fs::File::open(marker).unwrap();
    Proc(
        Command::new("sleep")
            .arg("300")
            .current_dir(cwd)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .stdin(Stdio::from(f))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// A sidekick script writing each `(path, content)`, reading it first when `read` says so,
/// then reporting Done.
fn writes(
    files: &[(&str, &str)],
    read: bool,
) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    let mut s = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        if read {
            s.push(call(&format!("r{i}"), "Read", json!({"file_path": p})));
        }
        s.push(call(
            &format!("w{i}"),
            "Write",
            json!({"file_path": p, "content": c}),
        ));
    }
    s.push(call("rep", "Report", report("done")));
    s
}

/// Starts `task` writing `files` and waits for its result in Review.
async fn to_review(h: &H, task: &str, files: &[(&str, &str)], read: bool, b: &TaskBrief) {
    h.router.sidekick(task, writes(files, read));
    let s = h.add_step(&format!("step of {task}")).await;
    let out = h.start(&s, b).await;
    assert!(!out.is_error, "{}", out.content);
    let n: u32 = task[1..].parse().unwrap();
    h.until_state_within(n, TaskState::Review, 90).await;
    until(&format!("{task}'s result"), || {
        h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { task: t, .. } if *t == TaskId(n)))
    })
    .await;
}

async fn accept(h: &H, task: &str) {
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": task}))
        .await;
    assert!(!out.is_error, "{}", out.content);
}

/// [`to_review`], accepted and merged.
async fn merge(h: &H, task: &str, files: &[(&str, &str)], read: bool) {
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    let b = brief(&names, &[&format!("test -f {}", names[0])], false);
    to_review(h, task, files, read, &b).await;
    accept(h, task).await;
    let n: u32 = task[1..].parse().unwrap();
    h.until_state_within(n, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
}

/// The lead's safe point: landings run here.
async fn safe_point(h: &H) {
    h.inbox.at_safe_point().await;
}

fn count(j: &[JournalEntry], f: impl Fn(&JournalEntry) -> bool) -> usize {
    j.iter().filter(|e| f(e)).count()
}

fn supersedes(j: &[JournalEntry]) -> usize {
    count(j, |e| {
        matches!(
            e,
            JournalEntry::Plan {
                entry: PlanEntry::Supersede { .. }
            }
        )
    })
}

fn reverted(j: &[JournalEntry], id: u32) -> Vec<Vec<PathBuf>> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::LandingReverted {
                landing,
                unrestored,
                ..
            } if *landing == LandingId(id) => Some(unrestored.clone()),
            _ => None,
        })
        .collect()
}

fn ugit(c: &Crashed, args: &[&str]) -> String {
    git(&c.repo.home, &c.repo.user, args)
}

fn stages(user: &Path) -> Vec<String> {
    fs::read_dir(user)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".fusor-") && n.ends_with(".stage"))
        .collect()
}

/// Runs a revert of `id` in a task of its own that "dies" at a hook: it ends in a panic.
async fn revert_dies(h: &H, id: u32) {
    let sup = h.sup.clone();
    let r = tokio::spawn(async move {
        sup.landings()
            .resolve(LandingId(id), Resolution::Revert, Resolver::User)
            .await
    })
    .await;
    // It dies in the task (a hook on the async path) or in its blocking write (the
    // landing reports the panic): either way no `LandingReverted` follows its intent.
    assert!(
        matches!(r, Err(_) | Ok(Err(_))),
        "the revert did not die: {r:?}"
    );
}

const XY: &[(&str, &str)] = &[("x.txt", "x\n"), ("y.txt", "y\n")];

/// A session whose t1 changed x.txt and y.txt (both in the first commit) and landed.
async fn landed_xy() -> H {
    let h = H::try_new(Repo::with(XY), Opts::production())
        .await
        .unwrap();
    merge(&h, "t1", &[("x.txt", "X\n"), ("y.txt", "Y\n")], true).await;
    safe_point(&h).await;
    assert_eq!(
        h.sup.landings().list()[0].state,
        LandingState::Landed,
        "{:?}",
        h.journal()
    );
    h
}

// ---- marker identities ----

#[tokio::test(flavor = "multi_thread")]
async fn marker_identities_are_journalled_when_made() {
    // Reconcile after a restart matches only identities journalled when the markers were
    // made (Ruling 73): the task's, and each gate run's, after its `GateRun` and before any
    // command could hold it.
    let h = H::new(Opts::production()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("x").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    h.until_state_within(1, TaskState::Review, 90).await;
    let j = h.journal();
    let m = marks(&j);
    let session = h.lead_id();
    let task = file_id(&h.task_dir(1).join("mark"));
    assert!(
        m.iter()
            .any(|(_, mk, id)| *mk == format!("{session}/t1") && *id == task),
        "{m:?}"
    );
    let runs: Vec<(usize, u32)> = j
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            JournalEntry::GateRun { n, .. } => Some((i, *n)),
            _ => None,
        })
        .collect();
    assert!(!runs.is_empty());
    for (at, n) in runs {
        let mk = format!("{session}/g{n}");
        let (i, _, _) = m
            .iter()
            .find(|(_, x, _)| *x == mk)
            .unwrap_or_else(|| panic!("no MarkCreated for {mk}: {m:?}"));
        assert!(*i > at, "{mk} journalled before its GateRun");
    }
}

// ---- the merge queue ----

/// A session left with t1 (`files`, accepted by `test -f <first>`) in the merge queue, as a
/// crash leaves it: the live queue is held so it never runs.
async fn crashed_in_queue(files: &[(&str, &str)]) -> Crashed {
    let h = H::new(Opts::production()).await;
    h.sup.hold_queue_for_tests(true);
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    let b = brief(&names, &[&format!("test -f {}", names[0])], false);
    to_review(&h, "t1", files, false, &b).await;
    accept(&h, "t1").await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    crash(h).await
}

fn merges(j: &[JournalEntry]) -> (usize, usize) {
    (
        count(j, |e| matches!(e, JournalEntry::MergeIntent { .. })),
        count(j, |e| matches!(e, JournalEntry::Merged { .. })),
    )
}

/// The `Reconciled` landings in the journal, as `(landing, task, flags)`.
fn reconciled_landings(j: &[JournalEntry]) -> Vec<(LandingId, TaskId, usize)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::LandingHeld {
                landing,
                reason: HoldReason::Reconciled { flags, .. },
                ..
            } => {
                let task = j.iter().find_map(|q| match q {
                    JournalEntry::LandingQueued {
                        landing: l,
                        kind: LandingKind::Merge { task, .. },
                    } if l == landing => Some(*task),
                    _ => None,
                })?;
                Some((*landing, task, flags.len()))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_never_applies_a_merge_twice() {
    // Review Focus 5: a crash after `update-ref` but before `Merged` is journalled.
    let h = H::new(Opts::production()).await;
    let (hr, iref, store, lead) = (
        h.repo.harness.clone(),
        h.sup.integration_ref().to_owned(),
        h.repo.store.clone(),
        h.lead_id(),
    );
    let died = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = died.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let (hr, iref, store, lead, d) = (
            hr.clone(),
            iref.clone(),
            store.clone(),
            lead.clone(),
            d.clone(),
        );
        Box::pin(async move {
            // The advance happens; the process dies before anything is journalled after it.
            let j: Vec<JournalEntry> = store
                .read_journal(&lead.parse().unwrap())
                .unwrap()
                .into_iter()
                .map(|r| r.entry)
                .collect();
            let (before, commit) = j
                .iter()
                .rev()
                .find_map(|e| match e {
                    JournalEntry::MergeIntent {
                        tip_before, commit, ..
                    } => Some((tip_before.clone(), commit.clone())),
                    _ => None,
                })
                .unwrap();
            hr.update_ref(&iref, &commit, Some(&before)).unwrap();
            d.store(true, std::sync::atomic::Ordering::SeqCst);
            panic!("test: the process dies after its update-ref");
        })
    }));
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    accept(&h, "t1").await;
    until("the merge to die", || {
        died.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    let c = crash(h).await;
    let tip = c.tip();
    assert_eq!(merges(&c.journal()), (1, 0));
    let r = c.reconcile(true).await;
    let j = c.journal();
    assert_eq!(merges(&j), (1, 1), "merged twice");
    assert_eq!(c.tip(), tip, "a second commit");
    assert_eq!(r.sessions[0].merged, vec![(TaskId(1), LandingId(1))]);
    assert_eq!(reconciled_landings(&j).len(), 1);
    // Again: nothing more.
    c.reconcile(true).await;
    let j = c.journal();
    assert_eq!(merges(&j), (1, 1));
    assert_eq!(reconciled_landings(&j).len(), 1);
    assert_eq!(c.tip(), tip);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_git_error_reading_ancestry_never_reruns_an_advanced_merge() {
    // Final coverage review m3: a crash after `update-ref` but before `Merged`, then a git
    // error asking whether the tip holds the merge. Reading it as "not advanced" would run
    // the merge again on a tip that holds it. The entry is left, with the error, and the
    // next reconcile finishes it once.
    let h = H::new(Opts::production()).await;
    let (hr, iref, store, lead) = (
        h.repo.harness.clone(),
        h.sup.integration_ref().to_owned(),
        h.repo.store.clone(),
        h.lead_id(),
    );
    let died = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = died.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let (hr, iref, store, lead, d) = (
            hr.clone(),
            iref.clone(),
            store.clone(),
            lead.clone(),
            d.clone(),
        );
        Box::pin(async move {
            let j: Vec<JournalEntry> = store
                .read_journal(&lead.parse().unwrap())
                .unwrap()
                .into_iter()
                .map(|r| r.entry)
                .collect();
            let (before, commit) = j
                .iter()
                .rev()
                .find_map(|e| match e {
                    JournalEntry::MergeIntent {
                        tip_before, commit, ..
                    } => Some((tip_before.clone(), commit.clone())),
                    _ => None,
                })
                .unwrap();
            hr.update_ref(&iref, &commit, Some(&before)).unwrap();
            d.store(true, std::sync::atomic::Ordering::SeqCst);
            panic!("test: the process dies after its update-ref");
        })
    }));
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    accept(&h, "t1").await;
    until("the merge to die", || {
        died.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    let c = crash(h).await;
    let tip = c.tip();
    let before = c.journal().len();
    c.repo.harness.fail_is_ancestor_for_tests(true);
    let r = c.reconcile(true).await;
    c.repo.harness.fail_is_ancestor_for_tests(false);
    let j = c.journal();
    let s = &r.sessions[0];
    assert!(s.merged.is_empty(), "{s:?}");
    assert!(
        s.errors.iter().any(|e| e.contains("is_ancestor fails")),
        "{s:?}\n{:?}",
        &j[before..]
    );
    assert_eq!(merges(&j), (1, 0), "{:?}", &j[before..]);
    assert!(
        !j[before..].iter().any(|e| matches!(
            e,
            JournalEntry::Parked { .. } | JournalEntry::GateRun { .. }
        )),
        "{:?}",
        &j[before..]
    );
    assert_eq!(c.tip(), tip);
    // Once git answers, it is finished once.
    let r = c.reconcile(true).await;
    assert_eq!(r.sessions[0].merged, vec![(TaskId(1), LandingId(1))]);
    let j = c.journal();
    assert_eq!(merges(&j), (1, 1), "merged twice");
    assert_eq!(c.tip(), tip, "a second commit");
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_finishes_merge_queue_entries() {
    // Without `finish_queue` (`fusor land apply` and `revert`): reported, state kept.
    let c = crashed_in_queue(&[("done.txt", "done\n")]).await;
    let tip = c.tip();
    let r = c.reconcile(false).await;
    assert_eq!(r.sessions[0].queued, vec![TaskId(1)]);
    assert!(r.sessions[0].merged.is_empty());
    assert_eq!(merges(&c.journal()), (0, 0));
    assert_eq!(c.tip(), tip);
    assert!(reconciled_landings(&c.journal()).is_empty());
    // With it (`fusor -p`): merged once, and recorded as a landing Held `Reconciled` with
    // the merge's flags.
    let r = c.reconcile(true).await;
    let s = &r.sessions[0];
    assert_eq!(s.merged, vec![(TaskId(1), LandingId(1))]);
    assert!(s.queued.is_empty());
    let j = c.journal();
    assert_eq!(merges(&j), (1, 1));
    let rl = reconciled_landings(&j);
    assert_eq!(rl.len(), 1);
    assert_eq!((rl[0].0, rl[0].1), (LandingId(1), TaskId(1)));
    let l = c.landings();
    assert!(matches!(
        &l[0].state,
        LandingState::Held(HoldReason::Reconciled { .. })
    ));
    // Nothing reaches the tree until the user lands it.
    assert_eq!(c.user_file("done.txt"), None);
}

// ---- processes ----

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_parks_orphans_kills_leftovers_and_keeps_dirs() {
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    // A process carrying t1's descriptor mark, outside its directory.
    let mut p = holding(&h.task_dir(1).join("mark"), Path::new("/"));
    let c = crash(h).await;
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(p.dies().await, "the marked leftover survived");
    assert!(
        s.killed
            .iter()
            .any(|l| l.pid == p.pid() && l.marked && l.task == Some(TaskId(1))),
        "{s:?}"
    );
    assert_eq!(s.orphaned, vec![TaskId(1)]);
    let j = c.journal();
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::TaskMoved { task: TaskId(1), from: TaskState::Review, to: TaskState::Parked, event, .. }
            if event == "Orphaned"
    )));
    assert!(j.iter().any(
        |e| matches!(e, JournalEntry::Parked { task: TaskId(1), reason } if reason == "orphaned")
    ));
    let pid = p.pid();
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::ProcessLeftover { pid: q, marked: true, .. } if *q == pid
    )));
    // Its directory and pin are kept, for plan 5's resume.
    assert!(c.task_dir(1).join("work").is_dir());
    let pin = format!("refs/fusor/base/{}/t1", c.session);
    assert!(c.repo.harness.resolve(&pin).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_git_does_not_skip_process_and_gate_cleanup() {
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let mut p = holding(&h.task_dir(1).join("mark"), Path::new("/"));
    let c = crash(h).await;
    let gate = c.tasks.join(&c.session).join(".gates/42");
    fs::create_dir_all(&gate).unwrap();
    fs::rename(c.repo.user.join(".git"), c.repo.root.join("old.git")).unwrap();
    ugit(&c, &["init", "-q", "-b", "main"]);
    ugit(&c, &["add", "README.md"]);
    ugit(&c, &["commit", "-qm", "new history"]);
    let user = fusor_git::UserRepo::discover_with(
        &c.repo.user,
        fusor_git::UserEnv::isolated(&c.repo.home),
    )
    .unwrap();
    let r = reconcile::run(&c.repo.store, &c.repo.paths(None), &user, None).await;
    assert!(r.session_error(&c.session).is_some(), "{r:?}");
    assert!(!gate.exists());
    assert!(p.dies().await, "the marked leftover survived");
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_spares_unmarked_processes_in_kept_task_dirs() {
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    // A user's process in t1's checkout, carrying no mark.
    let work = h.task_dir(1).join("work");
    let mut p = Proc(
        Command::new("sleep")
            .arg("300")
            .current_dir(&work)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let c = crash(h).await;
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(p.alive(), "an unmarked process was killed");
    assert!(
        s.spared
            .iter()
            .any(|l| l.pid == p.pid() && !l.marked && l.task == Some(TaskId(1))),
        "{s:?}"
    );
    assert!(s.killed.iter().all(|l| l.pid != p.pid()));
    assert!(c.journal().iter().any(
        |e| matches!(e, JournalEntry::Parked { task: TaskId(1), reason } if reason == "orphaned")
    ));
    let pid = p.pid();
    assert!(c.journal().iter().any(|e| matches!(
        e,
        JournalEntry::ProcessLeftover { task: Some(TaskId(1)), pid: q, marked: false, .. } if *q == pid
    )));
    assert_eq!(s.orphaned, vec![TaskId(1)]);
}

/// Ruling S26, on Linux where the probe passes: a task's cgroup is journalled with its
/// marker; after a crash, reconcile kills a member of it that carries neither mark (one plan
/// 1's rule would leave running, outside the task directory), and removes the cgroup. Where
/// no cgroup can be made it prints `SKIP: <reason>`, unless `FUSOR_CGROUP_REQUIRED=1`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_kills_a_journalled_cgroups_members() {
    if let Err(reason) = fusor_tools::cgroup::session() {
        assert!(
            std::env::var("FUSOR_CGROUP_REQUIRED").as_deref() != Ok("1"),
            "FUSOR_CGROUP_REQUIRED=1 and no cgroup can be made: {reason}"
        );
        eprintln!("SKIP: {reason}");
        return;
    }
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let mark = format!("{}/t1", h.lead_id());
    let dir = h
        .journal()
        .iter()
        .find_map(|e| match e {
            JournalEntry::MarkCreated {
                mark: m, cgroup, ..
            } if *m == mark => Some(cgroup.clone()),
            _ => None,
        })
        .expect("t1's MarkCreated")
        .expect("t1's cgroup is journalled");
    // A process in t1's cgroup with no mark of either kind, running outside its directory.
    let mut p = Proc(
        Command::new("sleep")
            .arg("300")
            .current_dir("/")
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    fs::write(Path::new(&dir).join("cgroup.procs"), p.pid().to_string()).unwrap();
    let c = crash(h).await;
    assert!(Path::new(&dir).is_dir(), "a cgroup with a member stays");
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(p.dies().await, "the cgroup's member survived");
    assert!(
        s.killed
            .iter()
            .any(|l| l.pid == p.pid() && l.marked && l.task == Some(TaskId(1))),
        "{s:?}"
    );
    assert!(
        !Path::new(&dir).exists(),
        "the cgroup was not removed: {s:?}"
    );
}

/// Ruling S10: a leftover's command line is journalled redacted. With no run scanner the
/// format rules still apply, so a token in its arguments reaches the journal as a marker.
#[tokio::test(flavor = "multi_thread")]
async fn a_leftover_command_line_is_journalled_redacted() {
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    // A made-up GitHub-token-shaped string, split so this file never holds it whole. The
    // shell stays (the `:` after `sleep` keeps it from exec'ing), its argv holding the token.
    let token = ["ghp_", "FAKE00000000000000000000000000000000"].concat();
    let work = h.task_dir(1).join("work");
    let p = Proc(
        Command::new("sh")
            .args(["-c", "sleep 60; :", &token])
            .current_dir(&work)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let c = crash(h).await;
    let r = c.reconcile(false).await;
    let pid = p.pid();
    assert!(
        r.sessions[0].spared.iter().any(|l| l.pid == pid),
        "{:?}",
        r.sessions[0]
    );
    let cmds: Vec<String> = c
        .journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::ProcessLeftover { pid: q, cmd, .. } if q == pid => Some(cmd),
            _ => None,
        })
        .collect();
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert!(!cmds[0].contains(&token), "{}", cmds[0]);
    assert!(cmds[0].contains("[redacted: github_token]"), "{}", cmds[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_never_adopts_a_marker_by_its_path() {
    // Carried item 5: a file put at the marker's path is not the marker journalled, so a
    // process holding it is not taken for the task's.
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let c = crash(h).await;
    let mark = c.task_dir(1).join("mark");
    let text = fs::read_to_string(&mark).unwrap();
    fs::remove_file(&mark).unwrap();
    fs::write(&mark, &text).unwrap();
    let mut p = holding(&mark, Path::new("/"));
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(p.alive(), "a process holding a stand-in marker was killed");
    assert!(s.killed.is_empty(), "{s:?}");
    assert!(
        s.spared.iter().any(|l| l.pid == p.pid() && !l.marked),
        "{s:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_journals_what_a_journal_failure_stop_left() {
    // Ruling S28: the stop after a journal failure reaps live tasks but journals nothing
    // (Ruling 63); a marked process that escaped it (one that came up after its reap) is
    // killed and journalled by the next reconcile (Ruling 38).
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let mark = h.task_dir(1).join("mark");
    let mut reaped = holding(&mark, Path::new("/"));
    h.sup.stop_for_tests("writing the journal failed: test");
    // The stop's reap has run, and killed what carried the live task's mark.
    assert!(reaped.dies().await, "the stop's reap left a marked process");
    let mut escapee = holding(&mark, Path::new("/"));
    let (killed, pid) = (reaped.pid(), escapee.pid());
    let c = crash(h).await;
    assert!(escapee.alive(), "the escapee died before reconcile");
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(escapee.dies().await, "reconcile left the escapee");
    assert!(
        s.killed
            .iter()
            .any(|l| l.pid == pid && l.marked && l.task == Some(TaskId(1))),
        "{s:?}"
    );
    let j = c.journal();
    assert!(
        j.iter().any(|e| matches!(
            e,
            JournalEntry::ProcessLeftover { task: Some(TaskId(1)), pid: q, marked: true, .. }
                if *q == pid
        )),
        "{j:?}"
    );
    // What the stop itself killed is never journalled.
    assert!(
        !j.iter()
            .any(|e| matches!(e, JournalEntry::ProcessLeftover { pid: q, .. } if *q == killed)),
        "{j:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_cleans_leftover_gate_runs() {
    // Review Focus 13: a crash mid gate run, with a `setsid`'d `cd /; sleep` marked
    // `<s>/g3`, its run directory, its staging directory and its pin.
    let c = crashed_in_queue(&[("done.txt", "done\n")]).await;
    let runs = |j: &[JournalEntry]| -> Vec<u32> {
        j.iter()
            .filter_map(|e| match e {
                JournalEntry::GateRun { n, .. } => Some(*n),
                _ => None,
            })
            .collect()
    };
    assert_eq!(runs(&c.journal()), vec![1, 2]);
    let tip = c.tip();
    let root = TasksRoot::open(&c.tasks).unwrap();
    let session_dir = c.tasks.join(&c.session);
    let gates = session_dir.join(".gates");
    let pin = format!("refs/fusor/gate/{}/3", c.session);
    let filtered = format!("refs/fusor/filtered/{}/g3", c.session);
    let task_filtered = format!("refs/fusor/filtered/{}/t7", c.session);
    let mut p = {
        let lock = c.repo.store.lock_session(&c.id()).unwrap().unwrap();
        let store: &SessionStore = &c.repo.store;
        store
            .journal_append(
                &lock,
                &JournalEntry::GateRun {
                    n: 3,
                    task: Some(TaskId(1)),
                    commit: tip.clone(),
                },
            )
            .unwrap();
        if !gates.is_dir() {
            create_private_dir(&root, &session_dir, ".gates").unwrap();
        }
        let run = create_private_dir(&root, &gates, "3").unwrap();
        fs::create_dir_all(gates.join("logs").join("3")).unwrap();
        let mark = TaskMark::create(&root, &run, &format!("{}/g3", c.session)).unwrap();
        let (dev, ino) = mark.id();
        store
            .journal_append(
                &lock,
                &JournalEntry::MarkCreated {
                    mark: mark.mark().to_owned(),
                    dev,
                    ino,
                    born: Some(mark.born()),
                    cgroup: None,
                },
            )
            .unwrap();
        c.repo.harness.pin(&pin, &tip).unwrap();
        // Its filtered checkout's pin (Ruling S13), and a task's, which is not a gate run's.
        c.repo.harness.pin(&filtered, &tip).unwrap();
        c.repo.harness.pin(&task_filtered, &tip).unwrap();
        let f = fs::File::open(run.join("mark")).unwrap();
        let p = Proc(
            Command::new("perl")
                .args([
                    "-MPOSIX",
                    "-e",
                    "POSIX::setsid(); chdir '/'; exec @ARGV",
                    "sleep",
                    "300",
                ])
                .current_dir(&run)
                .stdin(Stdio::from(f))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        // Once it runs `sleep`, holding the marker from `/`, the "crash" drops the marker.
        let pid = p.pid();
        until("the escapee to run", || {
            reap::processes_in(&run, &[&mark])
                .found
                .iter()
                .any(|f| f.pid.as_raw_nonzero().get() == pid && f.cmd.contains("sleep"))
        })
        .await;
        drop(mark);
        p
    };
    ugit(&c, &["checkout", "-q", "-b", "other"]);
    let r = c.reconcile(true).await;
    let s = &r.sessions[0];
    assert!(p.dies().await, "the gate run's escapee survived");
    assert!(s.killed.iter().any(|l| l.pid == p.pid()), "{s:?}");
    assert!(!gates.join("3").exists());
    assert!(!gates.join("logs").join("3").exists());
    assert!(c.repo.harness.resolve(&pin).unwrap().is_none());
    assert!(c.repo.harness.resolve(&filtered).unwrap().is_none());
    assert!(s.refs.contains(&filtered), "{s:?}");
    assert!(c.repo.harness.resolve(&task_filtered).unwrap().is_some());
    assert_eq!(s.gate_runs, vec![3]);
    // The queue entry then finished, its gate runs numbered on from the journal: no EEXIST.
    assert_eq!(s.merged, vec![(TaskId(1), LandingId(1))]);
    let after = runs(&c.journal());
    assert_eq!(&after[..3], &[1, 2, 3]);
    assert_eq!(after[3], 4, "{after:?}");
    // The cleanup of the gate runs came before the entry's first gate run.
    let j = c.journal();
    let killed_at = j
        .iter()
        .position(|e| matches!(e, JournalEntry::ProcessLeftover { pid: q, .. } if *q == p.pid()))
        .unwrap();
    let g4 = j
        .iter()
        .position(|e| matches!(e, JournalEntry::GateRun { n: 4, .. }))
        .unwrap();
    assert!(killed_at < g4);
}

// ---- landings ----

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_removes_landing_temp_files() {
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")], false).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("b.txt".into())));
    safe_point(&h).await;
    assert_eq!(h.sup.landings().list()[0].state, LandingState::Interrupted);
    let c = crash(h).await;
    assert_eq!(stages(&c.repo.user).len(), 1, "the crash left no stage");
    let r = c.reconcile(false).await;
    assert_eq!(stages(&c.repo.user), Vec::<String>::new());
    assert_eq!(r.sessions[0].landings.len(), 1);
    assert_eq!(r.sessions[0].landings[0].state, LandingState::Landed);
    assert_eq!(c.user_file("a.txt").as_deref(), Some("a\n"));
    assert_eq!(c.user_file("b.txt").as_deref(), Some("b\n"));
    let j = c.journal();
    assert_eq!(
        count(&j, |e| matches!(
            e,
            JournalEntry::Landed {
                landing: LandingId(1),
                ..
            }
        )),
        1
    );
    let l = c.landings();
    assert_eq!(l[0].state, LandingState::Landed);
    // Both files count as landed, the one written before the crash too, so a revert
    // restores both.
    assert_eq!(l[0].landed, vec![PathBuf::from("a.txt"), "b.txt".into()]);
    // Settled for good: a second reconcile skips the session.
    let r = c.reconcile(false).await;
    assert!(r.sessions.iter().all(|s| s.landings.is_empty()), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_settles_a_partial_landing_with_a_user_edit() {
    let h = H::new(Opts::production()).await;
    merge(
        &h,
        "t1",
        &[("f1.txt", "1\n"), ("f2.txt", "2\n"), ("f3.txt", "3\n")],
        false,
    )
    .await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("f2.txt".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    assert_eq!(c.user_file("f1.txt").as_deref(), Some("1\n"));
    assert_eq!(c.user_file("f2.txt"), None);
    // The user writes file 3 meanwhile.
    fs::write(c.repo.user.join("f3.txt"), "mine\n").unwrap();
    let r = c.reconcile(false).await;
    let s = &r.sessions[0].landings[0];
    assert_eq!(
        s.state,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec!["f3.txt".into()],
            landed_paths: vec!["f1.txt".into()],
        })
    );
    assert_eq!(c.user_file("f2.txt"), None, "a write after the moved check");
    assert_eq!(c.user_file("f3.txt").as_deref(), Some("mine\n"));
    // The revert restores file 1 only.
    let out = c.revert(1).await;
    assert!(
        matches!(out, RevertOutcome::Reverted { ref restored, .. } if *restored == vec![PathBuf::from("f1.txt")]),
        "{out:?}"
    );
    assert_eq!(c.user_file("f1.txt"), None);
    assert_eq!(c.user_file("f3.txt").as_deref(), Some("mine\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn landing_crash_then_branch_switch_is_held() {
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("f1.txt", "1\n"), ("f2.txt", "2\n")], false).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("f2.txt".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    assert_eq!(stages(&c.repo.user).len(), 1);
    // A branch with the same contents.
    ugit(&c, &["checkout", "-q", "-b", "other"]);
    let intents =
        |j: &[JournalEntry]| count(j, |e| matches!(e, JournalEntry::LandingIntent { .. }));
    let before = intents(&c.journal());
    let r = c.reconcile(false).await;
    assert!(stages(&c.repo.user).is_empty());
    // The branch check comes before any roll-forward: no new intent either.
    assert_eq!(intents(&c.journal()), before);
    assert_eq!(
        r.sessions[0].landings[0].state,
        LandingState::Held(HoldReason::BranchChanged {
            landed_paths: vec!["f1.txt".into()],
        })
    );
    assert_eq!(c.user_file("f1.txt").as_deref(), Some("1\n"));
    assert_eq!(c.user_file("f2.txt"), None, "written on another branch");
    assert!(c.reconcile(false).await.sessions.is_empty());
    // Back on the session's branch, the user reverts: file 1 is restored.
    ugit(&c, &["checkout", "-q", "main"]);
    let out = c.revert(1).await;
    assert!(matches!(out, RevertOutcome::Reverted { .. }), "{out:?}");
    assert_eq!(c.user_file("f1.txt"), None);
    assert_eq!(c.user_file("f2.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_switch_never_restores_a_stage_slot_into_the_new_checkout() {
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("README.md", "updated\n")], true).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("README.md".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    let stage = c.repo.user.join(&stages(&c.repo.user)[0]);
    let slot = stage.join(fusor_git::land::slot_name(Path::new("README.md")));
    // A swap caught a concurrent edit in the stage and died before putting it back.
    fs::write(&slot, "racing edit\n").unwrap();
    ugit(&c, &["checkout", "-q", "-b", "other"]);
    fs::write(c.repo.user.join("README.md"), "updated\n").unwrap();
    let r = c.reconcile(false).await;
    assert_eq!(c.user_file("README.md").as_deref(), Some("updated\n"));
    assert_eq!(fs::read_to_string(slot).unwrap(), "racing edit\n");
    let settled = &r.sessions[0].landings[0];
    assert!(matches!(
        settled.state,
        LandingState::Held(HoldReason::BranchChanged { .. })
    ));
    assert_eq!(settled.stage_kept.as_ref().unwrap().path, stage);
}

// ---- reverts ----

#[tokio::test(flavor = "multi_thread")]
async fn revert_crash_after_the_ref_moves_finishes_once() {
    let h = landed_xy().await;
    h.sup
        .landings()
        .set_after_revert_advance_for_tests(Some(Box::new(|| {
            panic!("test: the process dies after the revert's advance")
        })));
    revert_dies(&h, 1).await;
    let c = crash(h).await;
    let tip = c.tip();
    let j = c.journal();
    assert_eq!(supersedes(&j), 0);
    assert!(reverted(&j, 1).is_empty());
    let r = c.reconcile(false).await;
    let j = c.journal();
    assert_eq!(c.tip(), tip, "the ref moved again");
    assert_eq!(supersedes(&j), 1);
    assert_eq!(reverted(&j, 1), vec![Vec::<PathBuf>::new()]);
    assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
    assert_eq!(c.user_file("y.txt").as_deref(), Some("y\n"));
    assert_eq!(r.sessions[0].landings[0].state, LandingState::Reverted);
    let pin = format!("refs/fusor/revert/{}/L1", c.session);
    assert!(c.repo.harness.resolve(&pin).unwrap().is_none());
    // Settled: nothing more on another pass.
    c.reconcile(false).await;
    let j = c.journal();
    assert_eq!(supersedes(&j), 1);
    assert_eq!(reverted(&j, 1).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_crash_then_branch_switch_is_held() {
    let h = landed_xy().await;
    h.sup
        .landings()
        .set_after_revert_advance_for_tests(Some(Box::new(|| {
            panic!("test: the process dies after the revert's advance")
        })));
    revert_dies(&h, 1).await;
    let c = crash(h).await;
    let tip = c.tip();
    ugit(&c, &["checkout", "-q", "-b", "other"]);
    let intents =
        |j: &[JournalEntry]| count(j, |e| matches!(e, JournalEntry::LandingIntent { .. }));
    let before = intents(&c.journal());
    let r = c.reconcile(false).await;
    // The branch check comes before any restore: no new intent (review m1).
    assert_eq!(intents(&c.journal()), before);
    let s = &r.sessions[0].landings[0];
    assert_eq!(s.state, LandingState::Reverted);
    assert_eq!(s.moved, vec![PathBuf::from("x.txt"), "y.txt".into()]);
    let j = c.journal();
    assert_eq!(
        reverted(&j, 1),
        vec![vec![PathBuf::from("x.txt"), "y.txt".into()]]
    );
    assert_eq!(c.user_file("x.txt").as_deref(), Some("X\n"));
    assert_eq!(c.user_file("y.txt").as_deref(), Some("Y\n"));
    assert_eq!(supersedes(&j), 1);
    // Back on the branch, a revert restores both, with no second commit or Supersede.
    ugit(&c, &["checkout", "-q", "main"]);
    let out = c.revert(1).await;
    assert!(matches!(out, RevertOutcome::Reverted { .. }), "{out:?}");
    assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
    assert_eq!(c.user_file("y.txt").as_deref(), Some("y\n"));
    assert_eq!(c.tip(), tip);
    assert_eq!(supersedes(&c.journal()), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_crash_mid_restore_rolls_forward() {
    for edit in [false, true] {
        let h = landed_xy().await;
        h.sup
            .landings()
            .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("y.txt".into())));
        revert_dies(&h, 1).await;
        let c = crash(h).await;
        assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
        assert_eq!(c.user_file("y.txt").as_deref(), Some("Y\n"));
        if edit {
            fs::write(c.repo.user.join("y.txt"), "mine\n").unwrap();
        }
        let r = c.reconcile(false).await;
        let s = &r.sessions[0].landings[0];
        let j = c.journal();
        assert_eq!(supersedes(&j), 1);
        if edit {
            // Reported Tree moved, its bytes kept.
            assert_eq!(s.moved, vec![PathBuf::from("y.txt")]);
            assert_eq!(reverted(&j, 1), vec![vec![PathBuf::from("y.txt")]]);
            assert_eq!(c.user_file("y.txt").as_deref(), Some("mine\n"));
        } else {
            assert!(s.moved.is_empty(), "{s:?}");
            assert_eq!(reverted(&j, 1), vec![Vec::<PathBuf>::new()]);
            assert_eq!(c.user_file("y.txt").as_deref(), Some("y\n"));
        }
        assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
        assert_eq!(stages(&c.repo.user), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_crash_before_landing_reverted_records_it_once() {
    let h = landed_xy().await;
    h.sup
        .landings()
        .set_before_reverted_for_tests(Some(Box::new(|| {
            panic!("test: the process dies before LandingReverted")
        })));
    revert_dies(&h, 1).await;
    let c = crash(h).await;
    let tip = c.tip();
    let j = c.journal();
    assert_eq!(supersedes(&j), 1);
    assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
    c.reconcile(false).await;
    let j = c.journal();
    assert_eq!(reverted(&j, 1), vec![Vec::<PathBuf>::new()]);
    assert_eq!(supersedes(&j), 1, "a second Supersede");
    assert_eq!(c.tip(), tip, "a second commit");
    let pin = format!("refs/fusor/revert/{}/L1", c.session);
    assert!(c.repo.harness.resolve(&pin).unwrap().is_none());
    assert_eq!(c.landings()[0].state, LandingState::Reverted);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_revert_is_never_rolled_forward() {
    // Carried item 2: `RevertAbandoned` is a revert intent's terminal record.
    let h = landed_xy().await;
    let (hr, iref, session) = (
        h.repo.harness.clone(),
        h.sup.integration_ref().to_owned(),
        h.lead_id(),
    );
    // The ref moves under the revert on each try, so it never advances and is abandoned.
    h.sup
        .landings()
        .set_before_revert_advance_for_tests(Some(Box::new(move || {
            let t = hr.resolve(&iref).unwrap().unwrap();
            let name = format!("refs/fusor/test/{session}/moved");
            let stream = format!(
                "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {t}\n\
                 M 100644 inline \"z.txt\"\ndata 2\nz\n\n"
            );
            hr.fast_import(stream.as_bytes()).unwrap();
            let c = hr.resolve(&name).unwrap().unwrap();
            hr.update_ref(&iref, &c, Some(&t)).unwrap();
        })));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await;
    assert!(out.is_err(), "{out:?}");
    let c = crash(h).await;
    let abandoned =
        |j: &[JournalEntry]| count(j, |e| matches!(e, JournalEntry::RevertAbandoned { .. }));
    assert_eq!(abandoned(&c.journal()), 1);
    let intents =
        |j: &[JournalEntry]| count(j, |e| matches!(e, JournalEntry::LandingIntent { .. }));
    let before = intents(&c.journal());
    let r = c.reconcile(false).await;
    assert!(r.sessions[0].landings.is_empty(), "{:?}", r.sessions[0]);
    let j = c.journal();
    assert_eq!(abandoned(&j), 1);
    assert_eq!(intents(&j), before);
    assert!(reverted(&j, 1).is_empty());
    assert_eq!(supersedes(&j), 0);
    assert_eq!(c.user_file("x.txt").as_deref(), Some("X\n"));
    assert_eq!(c.landings()[0].state, LandingState::Landed);
    let _ = LandingOutcome::Held {
        landing: LandingId(1),
        reason: HoldReason::Requested,
        stage_kept: None,
    };
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_crash_before_the_ref_moves_is_abandoned() {
    // The revert's intent is journalled, then the process dies before its advance: its
    // commit never reached the integration branch, so nothing else was done. Reconcile
    // abandons it, the landing is as it was, and the pin goes (Ruling 31).
    let h = landed_xy().await;
    h.sup
        .landings()
        .set_before_revert_advance_for_tests(Some(Box::new(|| {
            panic!("test: the process dies before the revert's advance")
        })));
    revert_dies(&h, 1).await;
    let c = crash(h).await;
    let tip = c.tip();
    let pin = format!("refs/fusor/revert/{}/L1", c.session);
    assert!(c.repo.harness.resolve(&pin).unwrap().is_some());
    let r = c.reconcile(false).await;
    let s = &r.sessions[0].landings[0];
    assert_eq!(s.state, LandingState::Landed);
    let j = c.journal();
    assert_eq!(
        count(&j, |e| matches!(e, JournalEntry::RevertAbandoned { .. })),
        1
    );
    assert!(reverted(&j, 1).is_empty());
    assert_eq!(supersedes(&j), 0);
    assert_eq!(c.tip(), tip);
    assert!(c.repo.harness.resolve(&pin).unwrap().is_none());
    assert_eq!(c.user_file("x.txt").as_deref(), Some("X\n"));
    assert_eq!(c.landings()[0].state, LandingState::Landed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconcile_cut_short_still_records_every_merge_once() {
    // Review M1: reconcile is dropped once t1 has `Merged` and t2's gates run; the next one
    // finishes t2. Each merge ends with one Held `Reconciled` landing.
    let h = H::new(Opts::production()).await;
    h.sup.hold_queue_for_tests(true);
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    to_review(
        &h,
        "t2",
        &[("two.txt", "2\n")],
        false,
        &brief(&["two.txt"], &["sleep 2; test -f two.txt"], false),
    )
    .await;
    accept(&h, "t1").await;
    accept(&h, "t2").await;
    let c = crash(h).await;
    let deps = c.deps();
    let paths = c.repo.paths(None);
    let mut first = Box::pin(reconcile::run(
        &c.repo.store,
        &paths,
        &c.repo.repo,
        Some(&deps),
    ));
    let cut = async {
        loop {
            let j = c.journal();
            let merged = j.iter().position(|e| {
                matches!(
                    e,
                    JournalEntry::Merged {
                        task: TaskId(1),
                        ..
                    }
                )
            });
            if let Some(at) = merged
                && j[at..].iter().any(|e| {
                    matches!(
                        e,
                        JournalEntry::GateRun {
                            task: Some(TaskId(2)),
                            ..
                        }
                    )
                })
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        r = &mut first => panic!("reconcile finished before it could be cut short: {r:?}"),
        _ = cut => {}
    }
    drop(first);
    // t1's merge was recorded as it finished, before t2's gates started.
    let rl: Vec<TaskId> = reconciled_landings(&c.journal())
        .iter()
        .map(|r| r.1)
        .collect();
    assert_eq!(rl, vec![TaskId(1)]);
    let r = c.reconcile(true).await;
    assert!(r.live.is_empty(), "{r:?}");
    let j = c.journal();
    let mut rl: Vec<TaskId> = reconciled_landings(&j).iter().map(|r| r.1).collect();
    rl.sort();
    assert_eq!(rl, vec![TaskId(1), TaskId(2)], "{j:#?}");
    assert_eq!(merges(&j).1, 2);
    // Once each, however often reconcile runs.
    c.reconcile(true).await;
    assert_eq!(reconciled_landings(&c.journal()).len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_holds_merges_and_queued_landings_no_record_covers() {
    // Review M1 (2) and m8: an ended session's Merged task with no landing, and a Merge
    // landing left Queued, are each held `Reconciled` once.
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("a.txt", "a\n")], false).await;
    // t1's landing L1 is queued and never ran (no safe point before the crash).
    let c = crash(h).await;
    // `fusor land list` reads it as needing reconcile, and reconcile clears that (PR #59).
    let needs = |c: &Crashed| {
        fusor_supervisor::landing::journal_landings(&c.journal())
            .unwrap()
            .needs_reconcile
    };
    assert!(needs(&c));
    let r = c.reconcile(false).await;
    assert!(!needs(&c));
    let j = c.journal();
    let rl = reconciled_landings(&j);
    assert_eq!(rl.len(), 1, "{rl:?}");
    assert_eq!((rl[0].0, rl[0].1), (LandingId(1), TaskId(1)));
    assert!(r.sessions[0].errors.is_empty());
    assert_eq!(c.user_file("a.txt"), None);
    c.reconcile(false).await;
    assert_eq!(reconciled_landings(&c.journal()).len(), 1);
    // A `-p` session that crashed before its Final: t1 is Merged and no landing covers it.
    let h = H::new(Opts {
        attended: false,
        land: fusor_protocol::journal::LandMode::InPlace,
        ..Opts::production()
    })
    .await;
    merge(&h, "t1", &[("a.txt", "a\n")], false).await;
    let c = crash(h).await;
    assert!(
        !c.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingQueued { .. }))
    );
    assert!(needs(&c));
    c.reconcile(false).await;
    assert!(!needs(&c));
    let rl = reconciled_landings(&c.journal());
    assert_eq!(rl.len(), 1, "{rl:?}");
    assert_eq!(rl[0].1, TaskId(1));
    c.reconcile(false).await;
    assert_eq!(reconciled_landings(&c.journal()).len(), 1);
    assert_eq!(c.user_file("a.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_final_left_queued_needs_no_reconcile_and_still_applies() {
    // PR #59: a `-p` crash between the Final's `LandingQueued` and its run leaves it Queued.
    // Repair leaves a Final alone, so the listing must not ask for reconcile, which would
    // make `fusor land apply` refuse it forever.
    let h = H::new(Opts {
        attended: false,
        land: fusor_protocol::journal::LandMode::InPlace,
        ..Opts::production()
    })
    .await;
    merge(&h, "t1", &[("a.txt", "a\n")], false).await;
    let id = h.sup.land_final().unwrap();
    let c = crash(h).await;
    let needs = |c: &Crashed| {
        fusor_supervisor::landing::journal_landings(&c.journal())
            .unwrap()
            .needs_reconcile
    };
    assert!(!needs(&c));
    c.reconcile(false).await;
    assert!(!needs(&c));
    assert_eq!(c.landings()[0].state, LandingState::Queued);
    // The user's apply, as `fusor land apply` runs it, lands it.
    let lock = c.repo.store.lock_session(&c.id()).unwrap().unwrap();
    let l = fusor_supervisor::landing::Landings::open(
        c.repo.store.clone(),
        &lock,
        c.repo.harness.clone(),
        c.repo.repo.clone(),
        &c.id(),
    )
    .unwrap();
    let out = l
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(out, LandingOutcome::Landed { .. }), "{out:?}");
    drop(l);
    drop(lock);
    assert_eq!(c.user_file("a.txt").as_deref(), Some("a\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_drops_a_revert_pin_its_record_left() {
    // Review m7: a crash between `LandingReverted` and the unpin leaves the pin.
    let h = landed_xy().await;
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(out, LandingOutcome::Reverted(_)), "{out:?}");
    let pin = format!("refs/fusor/revert/{}/L1", h.lead_id());
    let t = h
        .repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap();
    h.repo.harness.pin(&pin, &t).unwrap();
    let c = crash(h).await;
    c.reconcile(false).await;
    assert!(c.repo.harness.resolve(&pin).unwrap().is_none());
    assert_eq!(c.landings()[0].state, LandingState::Reverted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_marker_that_cannot_be_reopened_is_reported() {
    // Review m6: an error reopening a marker is reported, not swallowed.
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let c = crash(h).await;
    let dir = c.task_dir(1);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
    let deps = c.deps();
    let r = reconcile::run(
        &c.repo.store,
        &c.repo.paths(None),
        &c.repo.repo,
        Some(&deps),
    )
    .await;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let s = r.session(&c.session).expect("the session");
    assert!(
        s.errors.iter().any(|e| e.contains("reopening the marker")),
        "{s:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settled_session_is_left_untouched_and_unscanned() {
    // Review M2: once a session is settled, later reconciles write nothing to it, leave its
    // journal's mtime alone (gc ages sessions by it), and scan no process for it.
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let c = crash(h).await;
    let first = c.reconcile(true).await;
    assert!(first.scans > 0);
    let path = c
        .repo
        .fusor
        .join("sessions")
        .join(&c.session)
        .join("journal.jsonl");
    let bytes = fs::read(&path).unwrap();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    // Even changing directory identity must not raise a warning for a settled journal.
    fs::rename(c.repo.user.join(".git"), c.repo.root.join("old.git")).unwrap();
    ugit(&c, &["init", "-q", "-b", "other"]);
    for _ in 0..3 {
        let r = c.reconcile(true).await;
        assert_eq!(r.scans, 0, "a settled session was scanned: {r:?}");
        assert!(r.sessions.is_empty(), "{r:?}");
    }
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_needs_nothing_gets_one_record_at_most() {
    // Review M2: a session that ended cleanly is recorded settled once, then never again.
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("a.txt", "a\n")], false).await;
    safe_point(&h).await;
    let c = crash(h).await;
    let len = |c: &Crashed| c.journal().len();
    let before = len(&c);
    let r = c.reconcile(false).await;
    assert!(r.scans <= 2, "{r:?}");
    let after = len(&c);
    assert!(after <= before + 1, "{:?}", &c.journal()[before..]);
    c.reconcile(false).await;
    c.reconcile(false).await;
    assert_eq!(len(&c), after);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kept_stage_holds_the_roll_forward_with_no_new_intent() {
    // Review mutation M20: a stage `settle` keeps (it holds something the landing did not
    // write) is reported and never removed, and the roll-forward is held before any new
    // intent, rather than journalled and then refused by `apply`'s `mkdirat`.
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")], false).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("b.txt".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    let st = stages(&c.repo.user);
    assert_eq!(st.len(), 1);
    let stage = c.repo.user.join(&st[0]);
    fs::write(stage.join("planted"), "x").unwrap();
    let intents =
        |j: &[JournalEntry]| count(j, |e| matches!(e, JournalEntry::LandingIntent { .. }));
    let before = intents(&c.journal());
    let r = c.reconcile(false).await;
    let s = &r.sessions[0].landings[0];
    assert!(
        matches!(&s.state, LandingState::Held(HoldReason::WriteFailed { .. })),
        "{s:?}"
    );
    assert!(s.stage_kept.is_some(), "{s:?}");
    assert_eq!(
        intents(&c.journal()),
        before,
        "an intent that could not run"
    );
    assert!(stage.join("planted").exists());
    assert_eq!(c.user_file("b.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_breach_merge_gets_no_repaired_landing() {
    // Re-review N3: a merge whose task was moved out from under it (Task 17's breach) never
    // moves its task to Merged, so reconcile's repair gives it no landing.
    use std::sync::atomic::{AtomicBool, Ordering};
    let h = H::new(Opts::production()).await;
    let (started, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(tokio::sync::Notify::new()),
    );
    let (s2, r2) = (started.clone(), release.clone());
    h.sup.set_before_advance(Box::new(move |_| {
        let (s, r) = (s2.clone(), r2.clone());
        Box::pin(async move {
            s.store(true, Ordering::SeqCst);
            r.notified().await
        })
    }));
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    h.sup.cancel_unchecked_for_tests(TaskId(1));
    release.notify_one();
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let c = crash(h).await;
    assert!(c.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Merged {
            task: TaskId(1),
            ..
        }
    )));
    c.reconcile(false).await;
    assert!(reconciled_landings(&c.journal()).is_empty());
    assert!(c.landings().is_empty());
}

/// A `-p` session over `repo`, with `allow` added, whose t1 (writing `done.txt`, accepted by
/// `accept`) has merged; `end` then ends its run, and it crashes.
async fn p_merged_then(
    repo: Repo,
    allow: &[&str],
    accept_cmd: &str,
    end: impl AsyncFnOnce(&H),
) -> Crashed {
    let mut o = Opts {
        attended: false,
        land: fusor_protocol::journal::LandMode::InPlace,
        ..Opts::production()
    };
    o.allow.extend(allow.iter().map(|a| a.to_string()));
    let h = H::try_new(repo, o).await.unwrap();
    let b = brief(&["done.txt"], &[accept_cmd], false);
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &b).await;
    accept(&h, "t1").await;
    h.until_state_within(1, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    h.inbox.at_safe_point().await;
    end(&h).await;
    crash(h).await
}

async fn end_turn(h: &H) -> Option<Vec<fusor_agent::LeadEvent>> {
    tokio::time::timeout(
        Duration::from_secs(120),
        h.inbox.wait(
            fusor_agent::Pause::EndTurn,
            &tokio_util::sync::CancellationToken::new(),
        ),
    )
    .await
    .expect("the wait did not answer")
}

/// The one repaired landing's reason, in the report and in the landing's listing.
async fn repaired_why(c: &Crashed) -> Option<fusor_protocol::journal::NotLanded> {
    let r = c.reconcile(false).await;
    let s = r.session(&c.session).expect("the session");
    assert_eq!(s.repaired.len(), 1, "{s:?}");
    let (task, id, why) = s.repaired[0];
    assert_eq!(task, TaskId(1));
    let l = c.landings();
    let listed = l.iter().find(|i| i.id == id).unwrap();
    match &listed.state {
        LandingState::Held(HoldReason::Reconciled { not_landed, .. }) => {
            assert_eq!(*not_landed, why)
        }
        other => panic!("{other:?}"),
    }
    why
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repaired_landing_says_the_final_gates_failed() {
    use fusor_protocol::journal::NotLanded;
    let c = p_merged_then(
        Repo::with(&[("keep.txt", "k\n")]),
        &["Bash(cat keep.txt)"],
        "cat keep.txt",
        async |h: &H| {
            fs::remove_file(h.repo.user.join("keep.txt")).unwrap();
            assert!(end_turn(h).await.is_some());
            assert!(end_turn(h).await.is_none());
        },
    )
    .await;
    assert_eq!(repaired_why(&c).await, Some(NotLanded::FinalGatesFailed));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repaired_landing_says_the_final_was_refused() {
    use fusor_protocol::journal::NotLanded;
    let c = p_merged_then(Repo::new(), &[], "test -f done.txt", async |h: &H| {
        let iref = h.sup.integration_ref().to_owned();
        let t = h.repo.harness.resolve(&iref).unwrap().unwrap();
        let name = format!("refs/fusor/test/{}/stray", h.lead_id());
        let stream = format!(
            "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {t}\n\
             M 100644 inline \"stray.txt\"\ndata 2\ns\n\n"
        );
        h.repo.harness.fast_import(stream.as_bytes()).unwrap();
        let c = h.repo.harness.resolve(&name).unwrap().unwrap();
        h.repo.harness.update_ref(&iref, &c, Some(&t)).unwrap();
        assert!(end_turn(h).await.is_none());
    })
    .await;
    assert_eq!(repaired_why(&c).await, Some(NotLanded::FinalRefused));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repaired_landing_says_the_run_was_interrupted() {
    use fusor_protocol::journal::NotLanded;
    let c = p_merged_then(Repo::new(), &[], "test -f done.txt", async |h: &H| {
        h.cancel.cancel();
        let _ = h.sup.end_run(fusor_supervisor::RunEnd::Interrupted).await;
    })
    .await;
    assert_eq!(repaired_why(&c).await, Some(NotLanded::Interrupted));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_marker_journalled_without_its_birth_time_is_never_adopted() {
    // PR #54: a journal from before the birth time was journalled holds only `(dev, ino)`,
    // which a file made later can share; its marker is not adopted, and a process holding it
    // is reported, not killed.
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    assert!(
        h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::MarkCreated { born: Some(_), .. }))
    );
    let mut p = holding(&h.task_dir(1).join("mark"), Path::new("/"));
    let c = crash(h).await;
    let path = c
        .repo
        .fusor
        .join("sessions")
        .join(&c.session)
        .join("journal.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let old: String = text
        .lines()
        .map(|l| {
            let mut v: serde_json::Value = serde_json::from_str(l).unwrap();
            if v["entry"]["type"] == "mark_created" {
                v["entry"].as_object_mut().unwrap().remove("born");
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        })
        .collect();
    fs::write(&path, old).unwrap();
    assert!(
        c.journal()
            .iter()
            .all(|e| !matches!(e, JournalEntry::MarkCreated { born: Some(_), .. }))
    );
    let r = c.reconcile(false).await;
    let s = &r.sessions[0];
    assert!(
        p.alive(),
        "a marker with no birth time journalled was adopted"
    );
    assert!(s.killed.is_empty(), "{s:?}");
    assert!(s.spared.iter().any(|l| l.pid == p.pid()), "{s:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn gate_cleanup_never_follows_a_link() {
    // PR #54 G1: a crashed session's `.gates` or `.gates/logs` that is a link is reported,
    // and nothing it points at is removed.
    for which in [".gates", ".gates/logs"] {
        let h = H::new(Opts::production()).await;
        to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
        let c = crash(h).await;
        let outside = c
            .repo
            .root
            .join(format!("outside-{}", which.replace('/', "-")));
        fs::create_dir_all(outside.join("1")).unwrap();
        fs::create_dir_all(outside.join("logs").join("1")).unwrap();
        let gates = c.tasks.join(&c.session).join(".gates");
        let link = c.tasks.join(&c.session).join(which);
        if link.exists() {
            fs::remove_dir_all(&link).unwrap();
        }
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let _ = &gates;
        let deps = c.deps();
        let r = reconcile::run(
            &c.repo.store,
            &c.repo.paths(None),
            &c.repo.repo,
            Some(&deps),
        )
        .await;
        let s = r.session(&c.session).expect("the session");
        assert!(
            outside.join("1").is_dir(),
            "{which}: removed through a link"
        );
        assert!(outside.join("logs").join("1").is_dir(), "{which}");
        assert!(
            s.errors.iter().any(|e| e.contains("link")),
            "{which}: {s:?}"
        );
        assert!(s.gate_runs.is_empty(), "{which}: {s:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_gate_cleanup_never_follows_links() {
    // Ruling S29: a crashed session's leftover gate runs are removed by walking from the
    // tasks root. A link at each level the removal descends through is unlinked, never
    // followed. (A link above the runs, which refuses their removal and is reported, is
    // `gate_cleanup_never_follows_a_link`'s case.)
    let h = H::new(Opts::production()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], false, &done_brief()).await;
    let c = crash(h).await;
    let outside = c.repo.root.join("outside-runs");
    fs::create_dir_all(outside.join("sub")).unwrap();
    fs::write(outside.join("keep"), "keep").unwrap();
    fs::write(outside.join("sub/keep"), "keep").unwrap();
    let gates = c.tasks.join(&c.session).join(".gates");
    // `.gates/3`, a leftover run holding links at two depths; `.gates/4`, itself a link;
    // `.gates/logs/3`, a staging directory holding one.
    fs::create_dir_all(gates.join("3/work/d")).unwrap();
    fs::create_dir_all(gates.join("logs/3")).unwrap();
    for l in ["3/l", "3/work/d/l", "logs/3/l"] {
        std::os::unix::fs::symlink(&outside, gates.join(l)).unwrap();
    }
    std::os::unix::fs::symlink(outside.join("keep"), gates.join("3/work/fl")).unwrap();
    std::os::unix::fs::symlink(&outside, gates.join("4")).unwrap();
    let deps = c.deps();
    let r = reconcile::run(
        &c.repo.store,
        &c.repo.paths(None),
        &c.repo.repo,
        Some(&deps),
    )
    .await;
    let s = r.session(&c.session).expect("the session");
    assert_eq!(fs::read_to_string(outside.join("keep")).unwrap(), "keep");
    assert_eq!(
        fs::read_to_string(outside.join("sub/keep")).unwrap(),
        "keep"
    );
    for gone in ["3", "4", "logs/3"] {
        assert!(
            fs::symlink_metadata(gates.join(gone)).is_err(),
            "{gone} left: {s:?}"
        );
    }
    assert_eq!(s.gate_runs, [3, 4], "{s:?}");
    assert!(s.errors.is_empty(), "{s:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_crash_mid_roll_forward_keeps_what_the_first_landed() {
    // PR #54 G2: the landing writes `a.txt` and dies before `b.txt`; reconcile journals the
    // roll-forward's intent for `b.txt` alone and dies too; the user edits `b.txt`. The next
    // reconcile holds the landing with `a.txt` still landed, and a revert restores it.
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")], false).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("b.txt".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    assert_eq!(c.user_file("a.txt").as_deref(), Some("a\n"));
    // The roll-forward's intent, as reconcile journals it before it dies.
    let first = c
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::LandingIntent {
                landing: LandingId(1),
                kind,
                files,
                stage,
                branch,
                ..
            } => Some((kind, files, stage, branch)),
            _ => None,
        })
        .unwrap();
    {
        let lock = c.repo.store.lock_session(&c.id()).unwrap().unwrap();
        let rest: Vec<_> = first
            .1
            .iter()
            .filter(|f| f.path == Path::new("b.txt"))
            .cloned()
            .collect();
        c.repo
            .store
            .journal_append(
                &lock,
                &JournalEntry::LandingIntent {
                    landing: LandingId(1),
                    kind: first.0.clone(),
                    files: rest,
                    stage: first.2.clone(),
                    stage_nonce: "0".repeat(32),
                    branch: first.3.clone(),
                },
            )
            .unwrap();
    }
    for s in stages(&c.repo.user) {
        let _ = fs::remove_dir_all(c.repo.user.join(s));
    }
    fs::write(c.repo.user.join("b.txt"), "mine\n").unwrap();
    let r = c.reconcile(false).await;
    match &r.sessions[0].landings[0].state {
        LandingState::Held(HoldReason::TreeMoved {
            paths,
            landed_paths,
        }) => {
            assert_eq!(paths, &vec![PathBuf::from("b.txt")]);
            assert_eq!(landed_paths, &vec![PathBuf::from("a.txt")]);
        }
        other => panic!("{other:?}"),
    }
    let out = c.revert(1).await;
    assert!(
        matches!(out, RevertOutcome::Reverted { ref restored, .. } if *restored == vec![PathBuf::from("a.txt")]),
        "{out:?}"
    );
    assert_eq!(c.user_file("a.txt"), None);
    assert_eq!(c.user_file("b.txt").as_deref(), Some("mine\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lead_cancel_saying_interrupted_is_no_run_interrupt() {
    // PR #54 N2b: only the supervisor's own stop record marks the run interrupted, never a
    // lead's `Delegate cancel` whose reason happens to read "interrupted".
    let c = p_merged_then(Repo::new(), &[], "test -f done.txt", async |h: &H| {
        h.router.sidekick(
            "t2",
            vec![
                call("b1", "Bash", serde_json::json!({"command": "sleep 300"})),
                call("r1", "Report", report("never")),
            ],
        );
        let s = h.add_step("step of t2").await;
        assert!(
            !h.start(&s, &brief(&["x.txt"], &["test -f done.txt"], false))
                .await
                .is_error
        );
        let out = h
            .tool(
                "Delegate",
                serde_json::json!({"action": "cancel", "task": "t2", "reason": "interrupted"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
    })
    .await;
    assert!(c.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Cancelled { reason, .. } if reason == "interrupted"
    )));
    assert_eq!(repaired_why(&c).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_in_the_fix_round_says_the_final_gates_failed() {
    // PR #54 N2a: the run ended in the lead's fix round, after one failure, before the gates
    // ran again: the reason is the one for failed final gates, which reads as "failed, and
    // the run ended before they passed".
    use fusor_protocol::journal::NotLanded;
    let c = p_merged_then(
        Repo::with(&[("keep.txt", "k\n")]),
        &["Bash(cat keep.txt)"],
        "cat keep.txt",
        async |h: &H| {
            fs::remove_file(h.repo.user.join("keep.txt")).unwrap();
            assert!(end_turn(h).await.is_some());
        },
    )
    .await;
    let fg = c
        .journal()
        .iter()
        .filter(|e| matches!(e, JournalEntry::FinalGates { .. }))
        .count();
    assert_eq!(fg, 1);
    assert_eq!(repaired_why(&c).await, Some(NotLanded::FinalGatesFailed));
    assert_eq!(
        fusor_supervisor::landing::not_landed_text(NotLanded::FinalGatesFailed),
        "the final gates failed, and the run ended before they passed"
    );
}

/// The user applies landing `id` of the crashed session, as `fusor land apply` does.
async fn apply_landing(c: &Crashed, id: u32) -> Result<LandingOutcome, String> {
    let lock = c.repo.store.lock_session(&c.id()).unwrap().unwrap();
    let l = fusor_supervisor::landing::Landings::open(
        c.repo.store.clone(),
        &lock,
        c.repo.harness.clone(),
        c.repo.repo.clone(),
        &c.id(),
    )
    .unwrap();
    l.resolve(LandingId(id), Resolution::Apply, Resolver::User)
        .await
        .map_err(|e| e.to_string())
}

/// Each reconciled landing's task, in landing order.
fn landing_tasks(j: &[JournalEntry]) -> Vec<(LandingId, TaskId)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::LandingQueued {
                landing,
                kind: LandingKind::Merge { task, .. },
            } => Some((*landing, *task)),
            _ => None,
        })
        .collect()
}

fn p_opts() -> Opts {
    Opts {
        attended: false,
        land: fusor_protocol::journal::LandMode::InPlace,
        ..Opts::production()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconciled_landings_follow_merge_order() {
    // PR #54 G-a: t1 merged (adding a.txt) before the crash and no landing covers it; t2,
    // changing a.txt, waits in the merge queue. Reconcile numbers t1's landing first, so the
    // user can apply L1 and then L2.
    let h = H::new(p_opts()).await;
    merge(&h, "t1", &[("a.txt", "one\n")], false).await;
    h.sup.hold_queue_for_tests(true);
    to_review(
        &h,
        "t2",
        &[("a.txt", "two\n")],
        true,
        &brief(&["a.txt"], &["test -f a.txt"], false),
    )
    .await;
    accept(&h, "t2").await;
    let c = crash(h).await;
    c.reconcile(true).await;
    let order = landing_tasks(&c.journal());
    assert_eq!(
        order,
        vec![(LandingId(1), TaskId(1)), (LandingId(2), TaskId(2))],
        "{order:?}"
    );
    let first = apply_landing(&c, 1).await.unwrap();
    assert!(matches!(first, LandingOutcome::Landed { .. }), "{first:?}");
    let second = apply_landing(&c, 2).await.unwrap();
    assert!(
        matches!(second, LandingOutcome::Landed { .. }),
        "{second:?}"
    );
    assert_eq!(c.user_file("a.txt").as_deref(), Some("two\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn repaired_landings_follow_merge_order_not_task_order() {
    // PR #54 G-a: t2 merged before t1; the repair numbers t2's landing first.
    let h = H::new(p_opts()).await;
    to_review(
        &h,
        "t1",
        &[("b.txt", "b\n")],
        false,
        &brief(&["b.txt"], &["test -f b.txt"], false),
    )
    .await;
    to_review(
        &h,
        "t2",
        &[("c.txt", "c\n")],
        false,
        &brief(&["c.txt"], &["test -f c.txt"], false),
    )
    .await;
    accept(&h, "t2").await;
    h.until_state_within(2, TaskState::Merged, 90).await;
    until("t2's merge to end", || h.sup.merging_for_tests().is_none()).await;
    accept(&h, "t1").await;
    h.until_state_within(1, TaskState::Merged, 90).await;
    until("t1's merge to end", || h.sup.merging_for_tests().is_none()).await;
    let c = crash(h).await;
    c.reconcile(false).await;
    assert_eq!(
        landing_tasks(&c.journal()),
        vec![(LandingId(1), TaskId(2)), (LandingId(2), TaskId(1))]
    );
    for id in [1, 2] {
        let out = apply_landing(&c, id).await.unwrap();
        assert!(
            matches!(out, LandingOutcome::Landed { .. }),
            "L{id}: {out:?}"
        );
    }
}

/// Makes the next merge advance the integration ref and then die before its `Merged` is
/// journalled, as a crash right after the `update-ref` leaves it. Returns the flag the hook
/// sets once it has.
fn die_after_advance(h: &H) -> Arc<std::sync::atomic::AtomicBool> {
    let (hr, iref, store, lead) = (
        h.repo.harness.clone(),
        h.sup.integration_ref().to_owned(),
        h.repo.store.clone(),
        h.lead_id(),
    );
    let died = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = died.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let (hr, iref, store, lead, d) = (
            hr.clone(),
            iref.clone(),
            store.clone(),
            lead.clone(),
            d.clone(),
        );
        Box::pin(async move {
            let j: Vec<JournalEntry> = store
                .read_journal(&lead.parse().unwrap())
                .unwrap()
                .into_iter()
                .map(|r| r.entry)
                .collect();
            let (before, commit) = j
                .iter()
                .rev()
                .find_map(|e| match e {
                    JournalEntry::MergeIntent {
                        tip_before, commit, ..
                    } => Some((tip_before.clone(), commit.clone())),
                    _ => None,
                })
                .unwrap();
            hr.update_ref(&iref, &commit, Some(&before)).unwrap();
            d.store(true, std::sync::atomic::Ordering::SeqCst);
            panic!("test: the process dies after its update-ref");
        })
    }));
    died
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_forward_merge_lands_before_a_later_queued_one() {
    // Re-review of 4f49fd1: t2 advanced the ref and died before `Merged`; t1 was queued
    // after it, built on its change. Reconcile settles t2 first, so its landing is L1, and
    // the landings apply in number order.
    let h = H::new(p_opts()).await;
    let died = die_after_advance(&h);
    // t1 is claimed first, so it has the lower id; it is accepted only after t2 advanced.
    to_review(
        &h,
        "t1",
        &[("x.txt", "x\n")],
        false,
        &brief(&["x.txt"], &["test -f x.txt"], false),
    )
    .await;
    to_review(
        &h,
        "t2",
        &[("a.txt", "two\n")],
        false,
        &brief(&["a.txt"], &["test -f a.txt"], false),
    )
    .await;
    accept(&h, "t2").await;
    until("t2's advance", || {
        died.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    // t1 is queued behind t2, and rebases onto the tip, which holds t2.
    accept(&h, "t1").await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    let c = crash(h).await;
    c.reconcile(true).await;
    let order = landing_tasks(&c.journal());
    assert_eq!(
        order,
        vec![(LandingId(1), TaskId(2)), (LandingId(2), TaskId(1))],
        "{order:?}"
    );
    for id in [1, 2] {
        let out = apply_landing(&c, id).await.unwrap();
        assert!(
            matches!(out, LandingOutcome::Landed { .. }),
            "L{id}: {out:?}"
        );
    }
    assert_eq!(c.user_file("a.txt").as_deref(), Some("two\n"));
    assert_eq!(c.user_file("x.txt").as_deref(), Some("x\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn three_kinds_of_merge_land_in_branch_order() {
    // Re-review of 4f49fd1: tA merged with no landing, tB advanced with no `Merged`, tC
    // queued and not started, each changing a.txt on top of the one before. Reconcile
    // numbers them A, B, C, and they apply in that order.
    let h = H::new(p_opts()).await;
    merge(&h, "t1", &[("a.txt", "1\n")], false).await;
    let died = die_after_advance(&h);
    to_review(
        &h,
        "t2",
        &[("a.txt", "2\n")],
        true,
        &brief(&["a.txt"], &["test -f a.txt"], false),
    )
    .await;
    accept(&h, "t2").await;
    until("t2's advance", || {
        died.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    to_review(
        &h,
        "t3",
        &[("a.txt", "3\n")],
        true,
        &brief(&["a.txt"], &["test -f a.txt"], false),
    )
    .await;
    accept(&h, "t3").await;
    let c = crash(h).await;
    c.reconcile(true).await;
    assert_eq!(
        landing_tasks(&c.journal()),
        vec![
            (LandingId(1), TaskId(1)),
            (LandingId(2), TaskId(2)),
            (LandingId(3), TaskId(3))
        ]
    );
    for id in [1, 2, 3] {
        let out = apply_landing(&c, id).await.unwrap();
        assert!(
            matches!(out, LandingOutcome::Landed { .. }),
            "L{id}: {out:?}"
        );
    }
    assert_eq!(c.user_file("a.txt").as_deref(), Some("3\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn repaired_landings_follow_the_branch_not_the_merged_records() {
    // Re-review of 4f49fd1: the order `Merged` records were journalled is not always branch
    // order (an older reconcile could journal them out of it). Repaired landings are numbered
    // by each commit's place on the integration branch.
    let h = H::new(p_opts()).await;
    merge(&h, "t1", &[("a.txt", "1\n")], false).await;
    to_review(
        &h,
        "t2",
        &[("a.txt", "2\n")],
        true,
        &brief(&["a.txt"], &["test -f a.txt"], false),
    )
    .await;
    accept(&h, "t2").await;
    h.until_state_within(2, TaskState::Merged, 90).await;
    until("t2's merge to end", || h.sup.merging_for_tests().is_none()).await;
    let c = crash(h).await;
    // Move t1's `Merged` entry after t2's, keeping every record's sequence number (each
    // entry in between moves up one place).
    let path = c
        .repo
        .fusor
        .join("sessions")
        .join(&c.session)
        .join("journal.jsonl");
    let mut lines: Vec<serde_json::Value> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let at: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, v)| v["entry"]["type"] == "merged")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at.len(), 2);
    let first = lines[at[0]]["entry"].clone();
    for i in at[0]..at[1] {
        lines[i]["entry"] = lines[i + 1]["entry"].clone();
    }
    lines[at[1]]["entry"] = first;
    let text: String = lines
        .iter()
        .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
        .collect();
    fs::write(&path, text).unwrap();
    c.reconcile(false).await;
    assert_eq!(
        landing_tasks(&c.journal()),
        vec![(LandingId(1), TaskId(1)), (LandingId(2), TaskId(2))]
    );
    for id in [1, 2] {
        let out = apply_landing(&c, id).await.unwrap();
        assert!(
            matches!(out, LandingOutcome::Landed { .. }),
            "L{id}: {out:?}"
        );
    }
    assert_eq!(c.user_file("a.txt").as_deref(), Some("2\n"));
}

/// A repo whose history is `n` commits deep, made with one `git fast-import`.
fn deep_repo(n: usize) -> Repo {
    let repo = Repo::new();
    let mut stream = String::new();
    for i in 0..n {
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter T <t@example.com> {i} +0000\ndata 2\nc\n\
             M 100644 inline \"h.txt\"\ndata {}\n{i}\n\n",
            i.to_string().len() + 1
        ));
    }
    let head = git(&repo.home, &repo.user, &["rev-parse", "HEAD"]);
    stream = format!("reset refs/heads/main\nfrom {}\n\n{stream}", head.trim());
    let mut child = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repo.user)
        .env("HOME", &repo.home)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    git(&repo.home, &repo.user, &["reset", "-q", "--hard", "main"]);
    repo
}

/// How long `branch_depths` takes over a started session's integration branch, best of 3.
async fn depths_cost(repo: Repo) -> Duration {
    let h = H::try_new(repo, Opts::default()).await.unwrap();
    let base = h
        .journal()
        .iter()
        .find_map(|e| match e {
            JournalEntry::SessionInit { base, .. } => Some(base.clone()),
            _ => None,
        })
        .unwrap();
    let tip = h
        .repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap();
    (0..3)
        .map(|_| {
            let t = std::time::Instant::now();
            let d = fusor_supervisor::queue::branch_depths(&h.repo.harness, &tip, &base);
            // Nothing at or below the session's base is walked.
            assert!(!d.contains_key(&base));
            t.elapsed()
        })
        .min()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_depths_cost_does_not_grow_with_the_user_history() {
    // PR #54 review: the walk stops at the session's first integration commit and runs one
    // `git rev-list`, so a 2,000-commit user history costs about what a 1-commit one does.
    let shallow = depths_cost(Repo::new()).await;
    let deep = depths_cost(deep_repo(2_000)).await;
    eprintln!("branch_depths: shallow {shallow:?}, deep {deep:?}");
    assert!(
        deep < shallow * 5 + Duration::from_millis(200),
        "deep {deep:?} against shallow {shallow:?}"
    );
}
