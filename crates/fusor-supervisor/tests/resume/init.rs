//! First private request of a session started with just ScoutInit.

use super::*;
use fusor_git::HarnessRepo;
use fusor_secrets::Scanner;

async fn interrupted(kind: &str, integration: bool, progress: bool) -> (H, String) {
    let mut h = match kind {
        "git" => H::new(Opts::production()).await,
        _ => H::folder(Opts::production(), kind == "unborn").await,
    };
    let step = h.add_step("write done.txt").await;
    if progress {
        append(
            &h,
            J::SnapshotProgress {
                entries: 1,
                bytes_read: 6,
            },
        );
    }
    let snapshot = format!("refs/fusor/snapshot/{}/1", h.lead_id());
    let stop = if integration {
        h.sup.integration_ref()
    } else {
        &snapshot
    };
    h.sup.stop_after_ref_for_tests(stop);
    let out = h.start(&step, &done_brief()).await;
    assert!(out.is_error && !h.sup.accepting_tasks(), "{}", out.content);
    assert!(
        h.journal()
            .iter()
            .all(|e| !matches!(e, J::SessionInit { .. } | J::TaskClaimed { .. }))
    );

    // Inspect the session's actual private history in the folder cases.
    if h.repo.repo.is_private() {
        let user = h
            .repo
            .repo
            .for_copy(&h.repo.paths(None), &h.lead_id(), &Scanner::empty())
            .unwrap();
        h.repo.harness = Arc::new(HarnessRepo::open_or_create(&h.repo.fusor, &user).unwrap());
    }
    let base = h.repo.harness.resolve(&snapshot).unwrap().unwrap();
    assert_eq!(
        h.repo.harness.resolve(h.sup.integration_ref()).unwrap(),
        integration.then_some(base)
    );
    (h, step)
}

async fn finish(h: H, step: &str) {
    let root = h.repo.user.clone();
    let index = fs::read(root.join(".git/index")).ok();
    let head = fs::read(root.join(".git/HEAD")).ok();
    // Another session can point at the very same commit in shared history.
    let repo = h.repo.harness.clone();
    let mut foreign = Vec::new();
    if !h.repo.repo.is_private() {
        let other = h.repo.lead(true, false);
        let base = repo
            .resolve(&format!("refs/fusor/snapshot/{}/1", h.lead_id()))
            .unwrap()
            .unwrap();
        for name in [
            format!("refs/fusor/snapshot/{}/1", other.id()),
            format!("refs/fusor/integration/{}", other.id()),
        ] {
            repo.pin(&name, &base).unwrap();
            foreign.push((name, base.clone()));
        }
    }
    fs::write(root.join("README.md"), "changed while stopped\n").unwrap();
    let h = reopen(h).await;
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::SessionInit { .. }))
    );
    h.router.sidekick("t1", writes_done("ready"));
    let out = h.start(step, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
    assert_eq!(
        fs::read_to_string(h.task_dir(1).join("work/README.md")).unwrap(),
        "changed while stopped\n"
    );
    accept(&h).await;
    h.inbox.at_safe_point().await;
    assert_eq!(fs::read_to_string(root.join("done.txt")).unwrap(), "done\n");
    assert_eq!(fs::read(root.join(".git/index")).ok(), index);
    assert_eq!(fs::read(root.join(".git/HEAD")).ok(), head);
    for (name, base) in foreign {
        assert_eq!(repo.resolve(&name).unwrap(), Some(base));
    }
    assert_eq!(
        h.journal()
            .iter()
            .filter(|e| matches!(e, J::SessionInit { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn first_edit_after_interrupted_session_init() {
    for kind in ["git", "plain", "unborn"] {
        for progress in [false, true] {
            let (h, step) = interrupted(kind, true, progress).await;
            finish(h, &step).await;
        }
    }
}

#[tokio::test]
async fn first_edit_after_only_the_snapshot_was_pinned() {
    for kind in ["plain", "unborn", "git"] {
        let (h, step) = interrupted(kind, false, true).await;
        finish(h, &step).await;
    }
}

// What a kill inside a ref update leaves in a folder's private history.
pub(super) fn plant_lock(h: &H, name: &str) {
    let lock = h.repo.harness.path().join(format!("{name}.lock"));
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(lock, "").unwrap();
}

#[tokio::test]
async fn stale_ref_locks_do_not_block_the_first_snapshot() {
    for refs_left in [true, false] {
        let (h, step) = interrupted("plain", true, false).await;
        let tip = h.sup.integration_ref().to_owned();
        let snapshot = format!("refs/fusor/snapshot/{}/1", h.lead_id());
        for name in [&tip, &snapshot] {
            if !refs_left {
                h.repo.harness.unpin(name).unwrap();
            }
            plant_lock(&h, name);
        }
        finish(h, &step).await;
    }
}

#[tokio::test]
async fn an_advanced_or_aliased_integration_is_never_reset() {
    for case in ["advanced", "alias", "missing snapshot", "unrelated pair"] {
        let (h, step) = interrupted("git", true, false).await;
        let repo = h.repo.harness.clone();
        let tip = h.sup.integration_ref().to_owned();
        let snapshot = format!("refs/fusor/snapshot/{}/1", h.lead_id());
        let base = repo.resolve(&tip).unwrap().unwrap();
        let other = h.repo.lead(true, false);
        let foreign = format!("refs/fusor/integration/{}", other.id());
        repo.pin(&foreign, &base).unwrap();
        match case {
            "alias" => {
                crate::common::git(&h.repo.home, repo.path(), &["symbolic-ref", &tip, &foreign]);
            }
            "missing snapshot" => repo.unpin(&snapshot).unwrap(),
            _ => {
                let tree = repo.resolve(&format!("{base}^{{tree}}")).unwrap().unwrap();
                let next = repo
                    .commit_tree(&tree, std::slice::from_ref(&base), "reviewed\n")
                    .unwrap();
                repo.update_ref(&tip, &next, Some(&base)).unwrap();
                if case == "unrelated pair" {
                    repo.update_ref(&snapshot, &next, Some(&base)).unwrap();
                }
            }
        }
        let before = repo.for_each_ref("refs/fusor/").unwrap();
        let h = reopen(h).await;
        let out = h.start(&step, &done_brief()).await;
        assert!(out.is_error, "{case}: {}", out.content);
        assert_eq!(repo.for_each_ref("refs/fusor/").unwrap(), before, "{case}");
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, J::SessionInit { .. }))
        );
    }
}

#[tokio::test]
async fn stale_reopen_cannot_reset_a_copy_that_the_journal_uses() {
    let h = H::new(Opts::production()).await;
    let step = h.add_step("write done.txt").await;
    let before = h.journal().len();
    h.router.sidekick("t1", writes_done("ready"));
    let out = h.start(&step, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
    let h = resume_with(h, false, |records| records.truncate(before)).await;
    let refs = h.repo.harness.for_each_ref("refs/fusor/").unwrap();
    fs::write(h.repo.user.join("README.md"), "new work\n").unwrap();
    let out = h.start(&step, &done_brief()).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(h.repo.harness.for_each_ref("refs/fusor/").unwrap(), refs);
    assert_eq!(
        h.journal()
            .iter()
            .filter(|e| matches!(e, J::SessionInit { .. }))
            .count(),
        1
    );
}
