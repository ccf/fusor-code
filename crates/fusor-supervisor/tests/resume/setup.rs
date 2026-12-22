//! A first checkout creates its directories, marker and pins before MarkCreated.

use super::*;
use fusor_git::{BorrowerFactory, CheckoutFactory, TasksRoot, fusorignore, task_fs};
use fusor_tools::reap::{MARK_FILE, TaskMark};

pub(super) enum Stop {
    Tmp,
    BasePin,
    Checkout,
}

// Leave exactly the prefix of setup that survived the crash. Reconcile and
// resume see the real journal, with no MarkCreated or SetupDone.
pub(super) async fn interrupted(h: &H, stop: Stop) -> (String, Option<J>) {
    h.add_step("write done.txt").await;
    claim(h, 1);
    if matches!(stop, Stop::Tmp) {
        // This task already survived a stop between claim and setup.
        moved(h, 1, S::Queued, S::Parked, "Orphaned");
        moved(h, 1, S::Parked, S::Queued, "Restart");
    }
    let root = TasksRoot::open(&h.repo.tasks).unwrap();
    let dir = h.task_dir(1);
    task_fs::create_private_dir(&root, dir.parent().unwrap(), "t1").unwrap();
    moved(h, 1, S::Queued, S::Setup, "SetupNeeded");
    task_fs::create_private_dir(&root, &dir, "tmp").unwrap();
    let pin = format!("refs/fusor/base/{}/t1", h.lead_id());
    if matches!(stop, Stop::Tmp) {
        return (pin, None);
    }
    for name in ["cache", "notes"] {
        task_fs::create_private_dir(&root, &dir, name).unwrap();
    }
    let mark = format!("{}/t1", h.lead_id());
    let m = TaskMark::create_in(&root, &dir, &mark, Err("test")).unwrap();
    let base = h
        .repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap();
    if matches!(stop, Stop::BasePin) {
        task_fs::create_private_dir(&root, &dir, "work").unwrap();
        h.repo.harness.pin(&pin, &base).unwrap();
    } else {
        BorrowerFactory::new(h.repo.harness.clone(), &root)
            .with_user(h.repo.repo.clone())
            .with_ignore(h.fusorignore.clone())
            .checkout(&base, &dir.join("work"), &pin)
            .unwrap();
    }
    assert_eq!(h.repo.harness.resolve(&pin).unwrap(), Some(base));
    let (dev, ino) = m.id();
    (
        pin,
        Some(J::MarkCreated {
            mark,
            dev,
            ino,
            born: Some(m.born()),
            cgroup: None,
        }),
    )
}

#[tokio::test]
async fn adding_a_fusorignore_rule_after_checkout_rebuilds_with_the_new_rules() {
    changed_rules(true).await;
}

#[tokio::test]
async fn removing_a_fusorignore_rule_after_checkout_rebuilds_with_the_new_rules() {
    changed_rules(false).await;
}

async fn changed_rules(add: bool) {
    // Start with a filtered pin in both directions. Removing the last
    // rule also exercises rebuilding an ordinary unfiltered checkout.
    let repo = if add {
        Repo::with(&[(".env", "fixture\n"), (".fusorignore", "")])
    } else {
        Repo::with(&[(".fusorignore", "README.md\n")])
    };
    let h = H::try_new(repo, Opts::default()).await.unwrap();
    let (pin, _) = interrupted(&h, Stop::Checkout).await;
    let readme = h.task_dir(1).join("work/README.md");
    assert_eq!(readme.exists(), add);
    assert!(
        h.repo
            .harness
            .resolve(&fusorignore::filtered_pin(&pin))
            .unwrap()
            .is_some()
    );
    let rules = if add { "README.md\n" } else { "" };
    fs::write(h.repo.user.join(".fusorignore"), rules).unwrap();
    let h = resume_to_review(h).await;
    assert_eq!(readme.exists(), !add);
    finish_edit(&h).await;
    assert_eq!(
        fs::read_to_string(h.repo.user.join(".fusorignore")).unwrap(),
        rules
    );
}

pub(super) async fn resume_to_review(h: H) -> H {
    h.router.sidekick("t1", writes_done("ready"));
    let h = reopen(h).await;
    let events = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
    h
}

pub(super) async fn finish_edit(h: &H) {
    let tip = || {
        h.repo
            .harness
            .resolve(h.sup.integration_ref())
            .unwrap()
            .unwrap()
    };
    let base = tip();
    accept(h).await;
    let changes = h.repo.harness.diff_tree(&base, &tip()).unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].path, std::path::Path::new("done.txt"));
    assert_eq!(changes[0].status, 'A');
    h.inbox.at_safe_point().await;
    assert_eq!(
        fs::read_to_string(h.repo.user.join("done.txt")).unwrap(),
        "done\n"
    );
    assert_eq!(
        fs::read_to_string(h.repo.user.join("README.md")).unwrap(),
        "hello\n"
    );
}

#[tokio::test]
async fn a_crash_between_the_base_pin_and_filtered_pin_rebuilds_the_checkout() {
    let h = H::folder(Opts::default(), false).await;
    let (pin, _) = interrupted(&h, Stop::BasePin).await;
    let filtered = fusorignore::filtered_pin(&pin);
    assert!(h.repo.harness.resolve(&filtered).unwrap().is_none());
    let h = resume_to_review(h).await;
    assert!(h.repo.harness.resolve(&filtered).unwrap().is_some());
    finish_edit(&h).await;
}

#[tokio::test]
async fn cleanup_can_be_interrupted_after_removing_work_the_marker_or_the_filtered_pin() {
    for removed in ["work", "marker", "filtered"] {
        let h = H::try_new(Repo::with(&[(".env", "fixture\n")]), Opts::default())
            .await
            .unwrap();
        let (pin, _) = interrupted(&h, Stop::Checkout).await;
        let filtered = fusorignore::filtered_pin(&pin);
        assert!(h.repo.harness.resolve(&filtered).unwrap().is_some());
        // The first restart began cleanup, then stopped before setup ran again.
        moved(&h, 1, S::Setup, S::Parked, "Orphaned");
        moved(&h, 1, S::Parked, S::Setup, "Restart");
        let dir = h.task_dir(1);
        fs::remove_dir_all(dir.join("work")).unwrap();
        if removed != "work" {
            fs::remove_file(dir.join(MARK_FILE)).unwrap();
        }
        if removed == "filtered" {
            for name in ["notes", "cache", "tmp"] {
                fs::remove_dir(dir.join(name)).unwrap();
            }
            h.repo.harness.unpin(&filtered).unwrap();
        }
        assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
        let h = resume_to_review(h).await;
        assert!(!dir.join("work/.env").exists());
        finish_edit(&h).await;
    }
}

#[tokio::test]
async fn a_crash_during_the_first_checkout_rebuilds_it_before_running() {
    for kind in ["partial", "git", "plain", "unborn"] {
        let h = match kind {
            "partial" => H::new(Opts::default()).await,
            "git" => H::try_new(Repo::with(&[(".env", "fixture\n")]), Opts::default())
                .await
                .unwrap(),
            _ => H::folder(Opts::default(), kind == "unborn").await,
        };
        let stop = if kind == "partial" {
            Stop::Tmp
        } else {
            Stop::Checkout
        };
        let (pin, _) = interrupted(&h, stop).await;
        if kind != "partial" {
            assert!(
                h.repo
                    .harness
                    .resolve(&fusorignore::filtered_pin(&pin))
                    .unwrap()
                    .is_some()
            );
        }
        let dir = h.task_dir(1);
        std::os::unix::fs::symlink(&h.repo.user, dir.join("tmp/link")).unwrap();
        let h = resume_to_review(h).await;
        assert!(!dir.join("tmp/link").is_symlink());
        let name = format!("{}/t1", h.lead_id());
        assert_eq!(
            h.journal()
                .iter()
                .filter(|e| matches!(e, J::MarkCreated {mark, ..} if mark == &name))
                .count(),
            1
        );
        finish_edit(&h).await;
    }
}

#[tokio::test]
async fn a_different_pin_or_a_missing_recorded_marker_keeps_the_checkout() {
    for issue in [
        "stale",
        "base",
        "filtered",
        "nothing removed",
        "added file",
        "marker",
    ] {
        let files = [(".env", "fixture\n"), ("dir/new.txt", "new\n")];
        let h = H::try_new(Repo::with(&files), Opts::default())
            .await
            .unwrap();
        let (pin, entry) = interrupted(&h, Stop::Checkout).await;
        let filtered = fusorignore::filtered_pin(&pin);
        let harness = &h.repo.harness;
        if matches!(issue, "marker" | "stale") {
            append(&h, entry.unwrap());
            if issue == "marker" {
                fs::remove_file(h.task_dir(1).join(MARK_FILE)).unwrap();
            }
        } else {
            let target = if issue == "base" { &pin } else { &filtered };
            let old = harness.resolve(target).unwrap().unwrap();
            let tree = |rev: String| harness.resolve(&rev).unwrap().unwrap();
            // Commits with a filtered checkout's identity, but another tree.
            let filter = |of: &_| harness.filtered_commit(of, &[], "refs/fusor/base/x/t1");
            let other = match issue {
                "filtered" => harness
                    .commit_tree(&tree(format!("{old}^{{tree}}")), &[], "not a checkout")
                    .unwrap(),
                "nothing removed" => filter(&harness.resolve(&pin).unwrap().unwrap()).unwrap(),
                "added file" => {
                    let dir = tree(format!("{old}:dir"));
                    filter(&harness.commit_tree(&dir, &[], "dir").unwrap()).unwrap()
                }
                _ => harness.resolve("HEAD").unwrap().unwrap(),
            };
            assert_ne!(other, old);
            harness.update_ref(target, &other, Some(&old)).unwrap();
        }
        let pins = |h: &H| [&pin, &filtered].map(|name| h.repo.harness.resolve(name).unwrap());
        let before = pins(&h);
        let kept = h.task_dir(1).join("work/kept");
        fs::write(&kept, "kept").unwrap();
        let h = resume_with(h, true, |journal| {
            if issue == "stale" {
                journal.retain(|r| !matches!(r.entry, J::MarkCreated { .. }));
            }
        })
        .await;
        h.until_state_within(1, S::LeadDecision, 60).await;
        assert_eq!(pins(&h), before);
        assert_eq!(fs::read_to_string(kept).unwrap(), "kept");
        assert!(h.router.sidekick_requests("t1").is_empty());
    }
}
