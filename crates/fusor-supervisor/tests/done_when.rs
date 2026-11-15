//! Done-when scenarios at library level (Task 20): a landing onto a tree the user moved
//! conflicts safely and reverts, an in-tree hook change is held and never runs, and a crash
//! mid-landing rolls forward once, with fake providers, a fixture repo and a scripted user.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::sup::*;
use common::{brief, git};
use fusor_agent::Asker;
use fusor_git::{BorrowerFactory, CheckoutFactory, TasksRoot};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{Flag, GitSha, TaskBrief, TaskId, TaskState};
use fusor_store::SessionId;
use fusor_supervisor::Limits;
use fusor_supervisor::landing::{
    LandingOutcome, LandingState, Resolution, Resolver, RevertOutcome, WriteFault,
};
use fusor_supervisor::queue::QueueDeps;
use fusor_supervisor::reconcile;
use fusor_tools::LocalExec;
use serde_json::json;

// ---- helpers ----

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

/// A sidekick script reading then writing each `(path, content)` (an overwrite needs the
/// read; a new file's read fails harmlessly), then reporting Done.
fn writes(
    files: &[(&str, &str)],
) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    let mut s = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        s.push(call(&format!("r{i}"), "Read", json!({"file_path": p})));
        s.push(call(
            &format!("w{i}"),
            "Write",
            json!({"file_path": p, "content": c}),
        ));
    }
    s.push(call("rep", "Report", report("done")));
    s
}

/// A brief over `files`, accepted by `test -f <first>`.
fn brief_for(files: &[(&str, &str)]) -> TaskBrief {
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    brief(&names, &[&format!("test -f {}", names[0])], false)
}

/// Starts `task` (`t<n>`) on a new step with `b`, its sidekick writing `files`. Returns
/// the step.
async fn start(h: &H, task: &str, files: &[(&str, &str)], b: &TaskBrief) -> String {
    h.router.sidekick(task, writes(files));
    let s = h.add_step(&format!("step of {task}")).await;
    let out = h.start(&s, b).await;
    assert!(!out.is_error, "{}", out.content);
    s
}

/// Waits for `task` in Review with its result delivered, accepts it and waits until it
/// has merged and the merge has ended.
async fn accept_and_merge(h: &H, task: &str) {
    let n: u32 = task[1..].parse().unwrap();
    h.until_state_within(n, TaskState::Review, 90).await;
    until(&format!("{task}'s result"), || {
        h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { task: t, .. } if *t == TaskId(n)))
    })
    .await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": task}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(n, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
}

/// [`start`] then [`accept_and_merge`], with a brief over `files`.
async fn merge(h: &H, task: &str, files: &[(&str, &str)]) -> String {
    let s = start(h, task, files, &brief_for(files)).await;
    accept_and_merge(h, task).await;
    s
}

/// The lead's safe point: landings run here.
async fn safe_point(h: &H) {
    h.inbox.at_safe_point().await;
}

fn state(h: &H, id: u32) -> LandingState {
    h.sup
        .landings()
        .list()
        .into_iter()
        .find(|l| l.id == LandingId(id))
        .unwrap_or_else(|| panic!("no landing L{id}"))
        .state
}

fn tip(h: &H) -> GitSha {
    h.repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap()
}

fn blob_at(h: &fusor_git::HarnessRepo, commit: &GitSha, path: &str) -> Option<Vec<u8>> {
    h.ls_tree(commit)
        .unwrap()
        .into_iter()
        .find(|e| e.path == Path::new(path))
        .map(|e| h.read_blob(&e.sha).unwrap())
}

fn user_bytes(user: &Path, p: &str) -> Option<Vec<u8>> {
    fs::read(user.join(p)).ok()
}

/// No file under the user's repo, `.git` included, holds a conflict marker.
fn no_conflict_markers(user: &Path) {
    for (p, bytes) in all_files(user) {
        let t = String::from_utf8_lossy(&bytes);
        assert!(
            !t.contains("<<<<<<<") && !t.contains(">>>>>>>") && !t.contains("|||||||"),
            "{}: {t}",
            p.display()
        );
    }
}

/// Every `Landed`, `LandingHeld` and `LandingReverted` record, in journal order, as
/// `(kind, landing)`.
fn landing_records(j: &[JournalEntry]) -> Vec<(&'static str, LandingId)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Landed { landing, .. } => Some(("Landed", *landing)),
            JournalEntry::LandingHeld { landing, .. } => Some(("LandingHeld", *landing)),
            JournalEntry::LandingReverted { landing, .. } => Some(("LandingReverted", *landing)),
            _ => None,
        })
        .collect()
}

/// Nine numbered lines, `first` in place of line 1.
fn lines(first: &str) -> String {
    let mut s = format!("{first}\n");
    for n in 2..=9 {
        s.push_str(&format!("{n}\n"));
    }
    s
}

// ---- a landing onto a moved tree ----

#[tokio::test(flavor = "multi_thread")]
async fn landing_onto_a_moved_tree_conflicts_safely_and_reverts() {
    let base_b = lines("1");
    let repo = Repo::with(&[
        ("a.txt", &lines("1")),
        ("b.txt", &base_b),
        ("c.txt", &lines("1")),
    ]);
    let h = H::try_new(repo, Opts::default()).await.unwrap();
    // t1 edits a.txt line 1, merges and lands.
    merge(&h, "t1", &[("a.txt", &lines("A"))]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(
        user_bytes(&h.repo.user, "a.txt"),
        Some(lines("A").into_bytes())
    );
    // t2 edits b.txt line 1 and t3 edits c.txt. Both are delegated before the user's edit:
    // an attended Delegate start syncs the user's tree first, and once the tree conflicts
    // with merged work not yet landed it refuses to delegate.
    let s2 = start(
        &h,
        "t2",
        &[("b.txt", &lines("B"))],
        &brief(&["b.txt"], &["test -f b.txt"], false),
    )
    .await;
    start(
        &h,
        "t3",
        &[("c.txt", &lines("C"))],
        &brief(&["c.txt"], &["test -f c.txt"], false),
    )
    .await;
    // The user edits b.txt line 1 in the tree.
    let mine = lines("MINE").into_bytes();
    fs::write(h.repo.user.join("b.txt"), &mine).unwrap();
    // t2 merges: its landing is Tree moved, the user's bytes untouched, no markers anywhere.
    accept_and_merge(&h, "t2").await;
    safe_point(&h).await;
    assert_eq!(
        state(&h, 2),
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec!["b.txt".into()],
            landed_paths: vec![],
        })
    );
    assert_eq!(user_bytes(&h.repo.user, "b.txt"), Some(mine.clone()));
    no_conflict_markers(&h.repo.user);
    // t3 merges: L3 waits behind L2.
    accept_and_merge(&h, "t3").await;
    safe_point(&h).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 3), LandingState::Queued);
    assert_eq!(
        user_bytes(&h.repo.user, "c.txt"),
        Some(lines("1").into_bytes())
    );
    // The user reverts L2: a superseding commit on the tip whose tree has b.txt at base,
    // the step superseded, and L3 lands.
    let before = tip(&h);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(2), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    let LandingOutcome::Reverted(RevertOutcome::Reverted {
        superseding,
        restored,
        ..
    }) = out
    else {
        panic!("{out:?}")
    };
    assert!(restored.is_empty(), "{restored:?}");
    assert_eq!(
        h.repo
            .harness
            .resolve(&format!("{superseding}^"))
            .unwrap()
            .unwrap(),
        before
    );
    let tip_now = tip(&h);
    assert_eq!(
        blob_at(&h.repo.harness, &tip_now, "b.txt"),
        Some(base_b.clone().into_bytes())
    );
    assert_eq!(
        blob_at(&h.repo.harness, &tip_now, "c.txt"),
        Some(lines("C").into_bytes())
    );
    assert_eq!(
        blob_at(&h.repo.harness, &tip_now, "a.txt"),
        Some(lines("A").into_bytes())
    );
    let j = h.journal();
    assert!(
        j.iter().any(|e| matches!(
            e,
            JournalEntry::Plan { entry: PlanEntry::Supersede { step, .. } } if step.to_string() == s2
        )),
        "{j:?}"
    );
    assert_eq!(state(&h, 2), LandingState::Reverted);
    assert_eq!(state(&h, 3), LandingState::Landed);
    assert_eq!(
        user_bytes(&h.repo.user, "c.txt"),
        Some(lines("C").into_bytes())
    );
    assert_eq!(user_bytes(&h.repo.user, "b.txt"), Some(mine));
    no_conflict_markers(&h.repo.user);
    // The landing records, in journal order.
    assert_eq!(
        landing_records(&j),
        vec![
            ("Landed", LandingId(1)),
            ("LandingHeld", LandingId(2)),
            ("LandingReverted", LandingId(2)),
            ("Landed", LandingId(3)),
        ]
    );
    h.cancel.cancel();
}

// ---- an in-tree hook change ----

#[tokio::test(flavor = "multi_thread")]
async fn in_tree_hook_change_is_held_and_never_runs() {
    // Every hook the repo's `core.hooksPath` holds, in the base and in the sidekick's
    // change, would leave a marker outside the repo if it ever ran.
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().canonicalize().unwrap().join("hook-ran");
    let hook = format!("#!/bin/sh\necho \"$0\" >> '{}'\n", marker.display());
    let names = [
        "pre-commit",
        "post-commit",
        "post-checkout",
        "post-merge",
        "post-rewrite",
        "reference-transaction",
        "post-index-change",
    ];
    let files: Vec<(String, String)> = names
        .iter()
        .map(|n| (format!(".githooks/{n}"), hook.clone()))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let repo = Repo::with(&refs);
    for n in names {
        let p = repo.user.join(".githooks").join(n);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(&repo.home, &repo.user, &["add", "-A"]);
    git(
        &repo.home,
        &repo.user,
        &["commit", "-q", "-m", "executable hooks"],
    );
    // Set only now, so the fixture's own commits ran no hook.
    git(
        &repo.home,
        &repo.user,
        &["config", "core.hooksPath", ".githooks"],
    );
    // The index baseline is read before the supervisor starts, so a write during start shows.
    let index = repo.user.join(".git/index");
    let index_bytes = fs::read(&index).unwrap();
    let h = H::try_new(
        repo,
        Opts {
            allow: vec!["Bash(test -f .githooks/pre-commit)".into()],
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let base_hook = fs::read(h.repo.user.join(".githooks/pre-commit")).unwrap();
    // The sidekick changes the pre-commit hook.
    let planted = format!("{hook}echo planted >> '{}'\n", marker.display());
    let changed = [(".githooks/pre-commit", planted.as_str())];
    let b = brief(
        &[".githooks/pre-commit"],
        &["test -f .githooks/pre-commit"],
        false,
    );
    start(&h, "t1", &changed, &b).await;
    h.until_state_within(1, TaskState::Review, 90).await;
    until("t1's result", || {
        h.journal().iter().any(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(1),
                    ..
                }
            )
        })
    })
    .await;
    // The result is flagged as an in-tree program.
    let flagged = h.journal().into_iter().find_map(|e| match e {
        JournalEntry::TaskResult { result, .. } => Some(result.flags),
        _ => None,
    });
    let want = Flag::InTreeProgram {
        path: ".githooks/pre-commit".into(),
        setting: "core.hookspath".into(),
    };
    assert!(
        flagged.as_ref().is_some_and(|f| f.contains(&want)),
        "{flagged:?}"
    );
    // One ask so far: the sidekick's write to the hooks directory, a protected path even in
    // its own checkout, naming t1. The acceptance command has an allow rule.
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 1, "{asked:#?}");
    assert_eq!(
        (
            asked[0].tool.as_str(),
            &asked[0].input["file_path"],
            &asked[0].asker
        ),
        (
            "Write",
            &json!(".githooks/pre-commit"),
            &Asker::Sidekick {
                task: TaskId(1),
                model: MODEL.into()
            }
        )
    );
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    // Its merge needed the user's approval, asked by the runtime and naming the hook.
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 2, "{asked:#?}");
    let merge_asks = &asked[1..];
    assert_eq!(merge_asks[0].asker, Asker::Runtime { task: TaskId(1) });
    assert!(
        merge_asks[0]
            .input
            .to_string()
            .contains(".githooks/pre-commit"),
        "{:?}",
        merge_asks[0]
    );
    // The attended landing is held on the flag, and the user's hook is as it was.
    safe_point(&h).await;
    safe_point(&h).await;
    let LandingState::Held(HoldReason::Flagged(holds)) = state(&h, 1) else {
        panic!("{:?}", state(&h, 1))
    };
    assert!(holds.contains(&want), "{holds:?}");
    // Holding asked nothing more.
    assert_eq!(h.approver.asked().len(), 2, "{:#?}", h.approver.asked());
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingIntent { .. } | JournalEntry::Landed { .. }
    )));
    assert_eq!(
        fs::read(h.repo.user.join(".githooks/pre-commit")).unwrap(),
        base_hook
    );
    assert_eq!(fs::read(&index).unwrap(), index_bytes);
    // No hook ran at any point: not in the user's repo, the harness repo, the sidekick's
    // checkout or a gate's.
    assert!(
        !marker.exists(),
        "a hook ran: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
    h.cancel.cancel();
}

// ---- a crash mid-landing ----

/// A session as a crash leaves it: its journal, refs and task directories stay, nothing is
/// cleaned up, and its lock is free.
struct Crashed {
    repo: Repo,
    session: String,
    tasks: PathBuf,
}

async fn crash(h: H) -> Crashed {
    let session = h.lead_id();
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
        tasks,
    }
}

impl Crashed {
    fn journal(&self) -> Vec<JournalEntry> {
        self.repo.journal(&self.session)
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

    async fn reconcile(&self) -> reconcile::ReconcileReport {
        let deps = self.deps();
        let r = tokio::time::timeout(
            Duration::from_secs(120),
            reconcile::run(
                &self.repo.store,
                &self.repo.paths(None),
                &self.repo.repo,
                Some(&deps),
            ),
        )
        .await
        .expect("reconcile did not finish within 120 s");
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        // Recovery failures are reported per session.
        for s in &r.sessions {
            assert!(s.errors.is_empty(), "{}: {:?}", s.session, s.errors);
        }
        r
    }
}

fn stages(user: &Path) -> Vec<String> {
    fs::read_dir(user)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".fusor-"))
        .collect()
}

fn landed_count(j: &[JournalEntry]) -> usize {
    j.iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::Landed {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_mid_landing_rolls_forward_once() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")]).await;
    // The process dies after the intent is journalled and a.txt is renamed into place, just
    // before b.txt's rename.
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("b.txt".into())));
    safe_point(&h).await;
    let c = crash(h).await;
    let j = c.journal();
    let intents: Vec<_> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::LandingIntent {
                landing: LandingId(1),
                kind: LandingKind::Merge {
                    task: TaskId(1), ..
                },
                files,
                ..
            } => Some(files.iter().map(|f| f.path.clone()).collect::<Vec<_>>()),
            _ => None,
        })
        .collect();
    assert_eq!(
        intents,
        vec![vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")]]
    );
    assert_eq!(landed_count(&j), 0);
    // The crash cut the landing short: no terminal landing record follows its intent.
    assert!(landing_records(&j).is_empty(), "{j:?}");
    assert_eq!(
        user_bytes(&c.repo.user, "a.txt").as_deref(),
        Some(&b"a\n"[..])
    );
    assert_eq!(user_bytes(&c.repo.user, "b.txt"), None);
    assert_eq!(stages(&c.repo.user).len(), 1, "the crash left no stage");
    // Restart: reconcile rolls the landing forward.
    let r = c.reconcile().await;
    assert_eq!(r.sessions.len(), 1, "{r:?}");
    assert_eq!(r.sessions[0].landings.len(), 1, "{r:?}");
    assert_eq!(r.sessions[0].landings[0].state, LandingState::Landed);
    assert_eq!(
        user_bytes(&c.repo.user, "a.txt").as_deref(),
        Some(&b"a\n"[..])
    );
    assert_eq!(
        user_bytes(&c.repo.user, "b.txt").as_deref(),
        Some(&b"b\n"[..])
    );
    assert_eq!(stages(&c.repo.user), Vec::<String>::new());
    no_conflict_markers(&c.repo.user);
    // The journal ends Landed, exactly once, and nothing after it for L1.
    let j = c.journal();
    assert_eq!(landed_count(&j), 1, "{j:?}");
    assert!(
        matches!(landing_records(&j).last(), Some(("Landed", LandingId(1)))),
        "{j:?}"
    );
    // A second restart finds nothing to do: still one Landed.
    let r = c.reconcile().await;
    assert!(r.sessions.iter().all(|s| s.landings.is_empty()), "{r:?}");
    assert_eq!(landed_count(&c.journal()), 1);
}
