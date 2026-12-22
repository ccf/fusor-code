//! Completion of a checkout is independent of creation of its task marker.

use super::*;
use fusor_git::{Borrower, CheckoutFactory, GitError, HarnessRepo, fusorignore};
use fusor_protocol::task::GitSha;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, Weak};

// Stop inside checkout, after work/ and the pins, before materializing
// README.md. Optionally fail once so the second call reuses a recorded mark.
struct CutCheckout {
    fail_first: AtomicBool,
    private: bool,
    handles: OnceLock<(Weak<Supervisor>, Arc<HarnessRepo>)>,
}

impl CheckoutFactory for CutCheckout {
    fn checkout(&self, at: &GitSha, dir: &Path, pin: &str) -> Result<Borrower, GitError> {
        if self.fail_first.swap(false, Ordering::SeqCst) {
            return Err(GitError::Refused("first checkout failed".into()));
        }
        let (sup, repo) = self.handles.get().unwrap();
        fs::create_dir(dir)?;
        repo.pin(pin, at)?;
        if self.private {
            repo.filtered_commit(at, &[], &fusorignore::filtered_pin(pin))?;
        }
        fs::create_dir(dir.join(".git"))?;
        sup.upgrade()
            .unwrap()
            .stop_for_tests("killed inside checkout");
        Err(GitError::Refused("interrupted".into()))
    }
}

async fn cut(private: bool, retry: bool) -> H {
    let factory = Arc::new(CutCheckout {
        fail_first: AtomicBool::new(retry),
        private,
        handles: OnceLock::new(),
    });
    let opts = Opts {
        checkouts: Some(factory.clone()),
        ..Opts::default()
    };
    let h = if private {
        H::folder(opts, false).await
    } else {
        H::new(opts).await
    };
    factory
        .handles
        .set((Arc::downgrade(&h.sup), h.repo.harness.clone()))
        .unwrap();
    let step = h.add_step("write done.txt").await;
    let out = h.start(&step, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    if retry {
        h.next_events().await.unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::LeadDecision));
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"answer","task":"t1","text":"try again"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
    }
    until(|| !h.sup.accepting_tasks()).await;
    let work = h.task_dir(1).join("work");
    assert!(work.join(".git").is_dir() && !work.join("README.md").exists());
    let records = h.journal();
    assert_eq!(
        records.iter().any(|e| matches!(e, J::MarkCreated { .. })),
        retry
    );
    assert!(matches!(
        records.last(),
        Some(J::TaskMoved { to: S::Setup, .. })
    ));
    assert!(h.router.sidekick_requests("t1").is_empty());
    h
}

async fn check_rebuilt(h: H) {
    let h = setup::resume_to_review(h).await;
    assert_eq!(
        fs::read_to_string(h.task_dir(1).join("work/README.md")).unwrap(),
        "hello\n"
    );
    let mark = format!("{}/t1", h.lead_id());
    assert_eq!(
        h.journal()
            .iter()
            .filter(|e| matches!(e, J::MarkCreated {mark: m, ..} if m == &mark))
            .count(),
        1
    );
    setup::finish_edit(&h).await;
}

#[tokio::test]
async fn killed_during_the_first_checkout() {
    for private in [false, true] {
        check_rebuilt(cut(private, false).await).await;
    }
}

#[tokio::test]
async fn killed_during_a_retried_checkout() {
    for private in [false, true] {
        check_rebuilt(cut(private, true).await).await;
    }
}

#[tokio::test]
async fn old_resume_could_record_setup_done_for_a_partial_retry() {
    let h = cut(false, true).await;
    // The old recovery inferred completion from the directory and mark.
    // It was killed again while waiting for the slot, before any sidekick.
    moved(&h, 1, S::Setup, S::Parked, "Orphaned");
    moved(&h, 1, S::Parked, S::Setup, "Restart");
    moved(&h, 1, S::Setup, S::Queued, "SetupDone");
    check_rebuilt(h).await;
}

#[tokio::test]
async fn a_parked_sidekicks_real_edits_survive_reopening() {
    let h = H::new(Opts::default()).await;
    let mut script = writes_done("ready");
    script[1] = pause();
    h.router.sidekick("t1", script);
    let step = h.add_step("write done.txt").await;
    assert!(!h.start(&step, &done_brief()).await.is_error);
    h.next_events().await.unwrap();
    let edit = h.task_dir(1).join("work/done.txt");
    assert_eq!(fs::read_to_string(&edit).unwrap(), "done\n");
    let file = fs::File::open(&edit).unwrap();
    assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
    h.router
        .sidekick("t1", vec![call("r", "Report", report("ready"))]);
    let h = reopen(h).await;
    let events = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
    assert_eq!(
        fs::metadata(edit).unwrap().ino(),
        file.metadata().unwrap().ino()
    );
    setup::finish_edit(&h).await;
}
