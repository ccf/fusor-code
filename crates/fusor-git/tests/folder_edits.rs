//! The same capture, task and gate checkouts before and after the first commit.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs};
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::{
    BorrowerFactory, Caps, CheckoutFactory, HarnessRepo, LandingLock, TasksRoot, UserEnv, UserRepo,
    snapshot,
};
use fusor_protocol::journal::BranchState;
use fusor_secrets::Scanner;

fn fixture() -> (Fixture, PathBuf, ConfigPaths) {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
        (
            "FUSOR_TASKS_DIR".into(),
            fx.root.join("tasks").display().to_string(),
        ),
    ]);
    let paths = ConfigPaths::from_env(&env, &root, &StdFs::new(&env));
    (fx, root, paths)
}

fn user(fx: &Fixture, paths: &ConfigPaths) -> UserRepo {
    UserRepo::discover_for_edits_with(&paths.project_root, UserEnv::isolated(&fx.home))
        .unwrap()
        .for_copy(paths, "session", &Scanner::empty())
        .unwrap()
}

#[test]
fn landing_loads_rules_once_for_many_files_in_the_same_directory() {
    use fusor_git::land::{self, Stage};
    use fusor_protocol::journal::{FileChange, LandingId};

    let mut counts = Vec::new();
    for kind in ["plain", "unborn", "committed"] {
        let (fx, root, paths) = fixture();
        fs::create_dir(root.join("notes")).unwrap();
        fs::write(root.join("notes/.gitignore"), "*.tmp\n").unwrap();
        fs::write(root.join(".fusorignore"), "*.private\n").unwrap();
        if kind != "plain" {
            fx.git(&root, &["init", "-q", "-b", "main"]);
            if kind == "committed" {
                fx.git(&root, &["commit", "--allow-empty", "-qm", "base"]);
            }
        }
        let user = user(&fx, &paths);
        let branch = user.branch().unwrap();
        let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
        let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
        let id = h.hash_blob(b"ready\n").unwrap().to_string();
        let files: Vec<_> = (0..16)
            .map(|n| FileChange {
                path: format!("notes/{n}.md").into(),
                before: None,
                after: Some((0o100644, id.clone())),
            })
            .collect();
        let stage = Stage {
            path: land::stage_dir(&root, "session", LandingId(1)),
            nonce: "landing".into(),
        };
        land::take_destination_counts_for_tests();
        land::apply(&user, &h, &lock, &files, &stage, &branch).unwrap();
        counts.push((kind, land::take_destination_counts_for_tests()));
        for file in &files {
            assert_eq!(fs::read(root.join(&file.path)).unwrap(), b"ready\n");
        }
    }
    for (_, (discoveries, checkers, directories)) in &counts {
        assert!(*discoveries <= 4, "{counts:?}");
        assert_eq!((*checkers, *directories), (1, 2), "{counts:?}");
    }
}

#[test]
fn landing_rechecks_ignored_files_when_the_same_branch_stops_tracking_them() {
    let (fx, root, paths) = fixture();
    fx.git(&root, &["init", "-q", "-b", "main"]);
    fx.git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    let base = fx.head(&root);
    fx.commit(&root, "second", "original\n");
    fs::write(root.join(".gitignore"), "second\n").unwrap();
    refuse_second_write(&fx, &paths, |_, _| {
        // Only the loose ref moves. HEAD and the index stay untouched.
        fs::write(root.join(".git/refs/heads/main"), format!("{base}\n")).unwrap();
        assert_eq!(fx.head(&root), base);
    });
}

#[test]
fn landing_rechecks_a_missing_global_include_in_a_plain_folder() {
    let (fx, root, paths) = fixture();
    fs::write(root.join("second"), "original\n").unwrap();
    fx.global_config("[include]\n path = additional-config\n");
    fs::write(fx.home.join("exclude"), "second\n").unwrap();
    refuse_second_write(&fx, &paths, |_, _| {
        fs::write(
            fx.home.join("additional-config"),
            "[core]\n excludesFile = ~/exclude\n",
        )
        .unwrap();
    });
}

#[test]
fn landing_rechecks_a_new_dangling_personal_ignore_link() {
    let (fx, root, paths) = fixture();
    fs::write(root.join("second"), "original\n").unwrap();
    refuse_second_write(&fx, &paths, |_, _| {
        std::os::unix::fs::symlink("missing", fx.fusor.join("fusorignore")).unwrap();
    });
}

#[test]
fn landing_rechecks_the_target_of_a_personal_ignore_link() {
    let (fx, root, paths) = fixture();
    fs::write(root.join("second"), "original\n").unwrap();
    let target = fx.home.join("ignore");
    fs::write(&target, "").unwrap();
    std::os::unix::fs::symlink(&target, fx.fusor.join("fusorignore")).unwrap();
    refuse_second_write(&fx, &paths, |_, _| {
        fs::write(&target, "second\n").unwrap();
    });
}

#[test]
fn landing_rechecks_omissions_saved_by_another_reader_of_the_private_copy() {
    let (fx, root, paths) = fixture();
    fs::write(root.join("second"), "original\n").unwrap();
    refuse_second_write(&fx, &paths, |h, base| {
        // A second reader remembers an omission. The live rules return to
        // their earlier state before the next destination is written.
        let other = user(&fx, &paths);
        let history = HarnessRepo::open_saved(
            &fx.fusor,
            &root,
            "session",
            &other.branch().unwrap(),
            h.path(),
        )
        .unwrap();
        let rules = fx.fusor.join("fusorignore");
        fs::write(&rules, "second\n").unwrap();
        assert!(other.check_base(&history, base).is_err());
        fs::remove_file(rules).unwrap();
        assert!(history.excluded(Path::new("second")).unwrap());
    });
}

fn refuse_second_write(
    fx: &Fixture,
    paths: &ConfigPaths,
    change: impl Fn(&HarnessRepo, &fusor_protocol::task::GitSha),
) {
    use fusor_git::land::{self, LandError, LandHooks, Stage};
    use fusor_protocol::journal::{FileChange, LandingId};

    let root = &paths.project_root;
    let user = user(fx, paths);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
    let ignore = SessionIgnore::load(root, &fx.fusor, None, None).unwrap();
    let base = snapshot::take(
        &h,
        &user,
        &lock,
        "refs/fusor/snapshot/session/1",
        Caps::default(),
        &ignore,
    )
    .unwrap()
    .commit;
    let files = ["first", "second"].map(|path| FileChange {
        path: path.into(),
        before: (path == "second")
            .then(|| (0o100644, h.hash_blob(b"original\n").unwrap().to_string())),
        after: Some((0o100644, h.hash_blob(b"landed\n").unwrap().to_string())),
    });
    let stage = Stage {
        path: land::stage_dir(root, "session", LandingId(1)),
        nonce: "landing".into(),
    };
    let hooks = LandHooks {
        wrote: Some(Box::new(|path, _| {
            if path == Path::new("first") {
                change(&h, &base);
            }
        })),
        ..LandHooks::default()
    };
    let result = land::apply_with_hooks(
        &user,
        &h,
        &lock,
        &files,
        &stage,
        &user.branch().unwrap(),
        &hooks,
    );
    assert!(
        matches!(&result, Err(LandError::Partial { renamed, .. }) if renamed == &[PathBuf::from("first")]),
        "{result:?}"
    );
    assert_eq!(fs::read(root.join("first")).unwrap(), b"landed\n");
    assert_eq!(fs::read(root.join("second")).unwrap(), b"original\n");
}

#[test]
fn changing_a_rule_with_the_first_write_refreshes_the_remaining_plan_once() {
    use fusor_git::land::{self, Stage};
    use fusor_protocol::journal::{FileChange, LandingId};

    for delete in [false, true] {
        let (fx, root, paths) = fixture();
        if delete {
            fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        }
        let user = user(&fx, &paths);
        let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
        let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
        let id = h.hash_blob(b"*.tmp\n").unwrap().to_string();
        let files: Vec<_> = std::iter::once(".gitignore".to_owned())
            .chain((0..8).map(|n| format!("{n}.md")))
            .map(|path| {
                let remove = delete && path == ".gitignore";
                FileChange {
                    path: path.into(),
                    before: remove.then(|| (0o100644, id.clone())),
                    after: (!remove).then(|| (0o100644, id.clone())),
                }
            })
            .collect();
        let stage = Stage {
            path: land::stage_dir(&root, "session", LandingId(1)),
            nonce: "landing".into(),
        };
        land::take_destination_counts_for_tests();
        land::apply(&user, &h, &lock, &files, &stage, &user.branch().unwrap()).unwrap();
        let (_, checkers, dirs) = land::take_destination_counts_for_tests();
        assert_eq!((checkers, dirs), (2, 2));
    }
}

#[test]
fn capture_and_reopen_without_touching_the_index_or_live_file() {
    for kind in ["plain", "unborn", "committed"] {
        let (fx, root, paths) = fixture();
        fx.global_config("[core]\n hooksPath = .hooks\n");
        fs::write(root.join("data.csv"), "name\nJune\n").unwrap();
        if kind != "plain" {
            fx.git(&root, &["init", "-q", "-b", "main"]);
            fx.git(&root, &["add", "data.csv"]);
            if kind == "committed" {
                fx.git(&root, &["commit", "-qm", "first"]);
            }
        }
        let index = fs::read(root.join(".git/index")).ok();
        let user = user(&fx, &paths);
        assert_eq!(user.is_private(), kind != "committed");
        assert!(!paths.tasks_dir.exists() && !fx.fusor.join("folders").exists());
        let branch = user.branch().unwrap();
        assert_eq!(
            matches!(branch, BranchState::Folder { .. }),
            kind != "committed"
        );
        assert!(
            user.program_paths()
                .unwrap()
                .iter()
                .any(|(_, p)| p == Path::new(".hooks"))
        );
        let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
        let h = Arc::new(HarnessRepo::open_or_create(&fx.fusor, &user).unwrap());
        let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
        let snap = snapshot::take(
            &h,
            &user,
            &lock,
            "refs/fusor/snapshot/session/1",
            Caps::default(),
            &ignore,
        )
        .unwrap();
        let tasks = TasksRoot::open(&paths.check_tasks_dir(&root).unwrap()).unwrap();
        let factory = BorrowerFactory::new(h.clone(), &tasks).with_user(user.clone());
        let pin = "refs/fusor/task/session/1";
        let work = factory
            .checkout(&snap.commit, &tasks.path().join("work"), pin)
            .unwrap();
        fs::write(work.dir().join("data.csv"), "first\nJune\n").unwrap();
        let edit = snapshot::capture_task(
            &h,
            &user,
            work.dir(),
            &snap.commit,
            "refs/fusor/result/session/1",
            Caps::default(),
            &ignore,
            pin,
            &Scanner::empty(),
        )
        .unwrap();
        let saved =
            HarnessRepo::open_saved(&fx.fusor, &root, "session", &branch, h.path()).unwrap();
        let gate = factory
            .checkout(
                &edit.commit,
                &tasks.path().join("gate"),
                "refs/fusor/gate/session/1",
            )
            .unwrap();
        assert_eq!(
            fs::read(gate.dir().join("data.csv")).unwrap(),
            b"first\nJune\n"
        );
        assert_eq!(
            saved.resolve("refs/fusor/result/session/1").unwrap(),
            Some(edit.commit)
        );
        assert_eq!(fs::read(root.join("data.csv")).unwrap(), b"name\nJune\n");
        assert_eq!(fs::read(root.join(".git/index")).ok(), index);
        assert_eq!(root.join(".git").exists(), kind != "plain");
    }
}

#[test]
fn private_copies_retire_unsafe_paths_and_recheck_unwritten_paths() {
    let (fx, root, paths) = fixture();
    fs::write(root.join("data"), "public").unwrap();
    let user = user(&fx, &paths);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    let h = Arc::new(HarnessRepo::open_or_create(&fx.fusor, &user).unwrap());
    let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    let take = |n| {
        snapshot::take(
            &h,
            &user,
            &lock,
            &format!("refs/fusor/snapshot/session/{n}"),
            Caps::default(),
            &ignore,
        )
        .unwrap()
    };
    let snap = take(1);
    let tasks = TasksRoot::open(&paths.check_tasks_dir(&root).unwrap()).unwrap();
    let factory = BorrowerFactory::new(h.clone(), &tasks).with_user(user.clone());
    user.check_base(&h, &snap.commit).unwrap();
    user.check_write(Path::new("new.txt")).unwrap();
    fs::write(root.join(".gitignore"), "data\n*.txt\n").unwrap();
    fs::write(root.join(".gitattributes"), "*.xml filter=lfs\n").unwrap();
    fs::write(root.join(".fusorignore"), "hidden\n").unwrap();
    for p in ["new.txt", "new.xml", "hidden", "hidden/sub"] {
        assert!(user.check_write(Path::new(p)).is_err(), "{p}");
    }
    fx.git(&root, &["init", "-q", "nested"]);
    assert!(user.check_write(Path::new("nested/new")).is_err());
    assert!(
        user.check_base(&h, &snap.commit).is_err(),
        "a gate must not revive data while the next sync is pending"
    );
    let fresh = take(2);
    assert!(user.check_base(&h, &snap.commit).is_err());
    assert!(
        factory
            .checkout(
                &snap.commit,
                &tasks.path().join("old"),
                "refs/fusor/task/session/2"
            )
            .is_err()
    );
    fs::remove_file(root.join(".gitignore")).unwrap();
    take(3);
    assert!(user.check_write(Path::new("data")).is_err());
    let merged = h.commit_tree(&fresh.tree, &[snap.commit], "merge").unwrap();
    let next = factory
        .checkout(
            &merged,
            &tasks.path().join("new"),
            "refs/fusor/task/session/3",
        )
        .unwrap();
    assert_eq!(fx.git(next.dir(), &["rev-list", "--count", "HEAD"]), "1");
    assert!(!next.dir().join("data").exists());
}

#[test]
fn discover_pins_identity_before_the_first_copy_and_saved_history_is_readable_after_replacement() {
    for change in ["init", "first commit", "branch", "root", "git dir"] {
        let (fx, root, paths) = fixture();
        if matches!(change, "first commit" | "branch" | "git dir") {
            fx.git(&root, &["init", "-q", "-b", "main"]);
        }
        let initial =
            UserRepo::discover_for_edits_with(&root, UserEnv::isolated(&fx.home)).unwrap();
        let user = user(&fx, &paths);
        let branch = user.branch().unwrap();
        let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
        match change {
            "init" => {
                fx.git(&root, &["init", "-q"]);
            }
            "first commit" => {
                fx.commit(&root, "first", "text");
            }
            "branch" => {
                fx.git(&root, &["symbolic-ref", "HEAD", "refs/heads/other"]);
            }
            "root" => {
                fs::rename(&root, fx.root.join("old")).unwrap();
                fs::create_dir(&root).unwrap();
            }
            "git dir" => {
                fs::rename(root.join(".git"), fx.root.join("backup")).unwrap();
                fx.git(&root, &["init", "-q", "-b", "main"]);
            }
            _ => unreachable!(),
        }
        assert!(
            initial.for_copy(&paths, "late", &Scanner::empty()).is_err(),
            "{change}"
        );
        assert!(user.check_identity().is_err(), "{change}");
        assert!(user.check_write(Path::new("new")).is_err(), "{change}");
        HarnessRepo::open_saved(&fx.fusor, &root, "session", &branch, h.path()).unwrap();
        fs::rename(h.path(), h.path().with_extension("old")).unwrap();
        assert!(HarnessRepo::open_saved(&fx.fusor, &root, "session", &branch, h.path()).is_err());
        assert!(!h.path().exists());
    }
}

#[tokio::test]
async fn a_first_commit_cannot_bypass_the_folder_lock() {
    let (fx, root, paths) = fixture();
    let private = user(&fx, &paths);
    let held = LandingLock::for_tests(&fx.fusor, &private).unwrap();
    fx.git(&root, &["init", "-q", "-b", "main"]);
    fx.commit(&root, "first", "text");
    let committed = user(&fx, &paths);
    let notified = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waited = notified.clone();
    let storage = fx.fusor.clone();
    let second = tokio::spawn(async move {
        LandingLock::acquire(&storage, &committed, move || {
            waited.store(true, std::sync::atomic::Ordering::SeqCst)
        })
        .await
        .unwrap()
    });
    tokio::task::yield_now().await;
    let blocked = notified.load(std::sync::atomic::Ordering::SeqCst) && !second.is_finished();
    drop(held);
    second.await.unwrap();
    assert!(blocked);
}

#[test]
fn omissions_stay_out_of_later_walks_and_capture_after_resume() {
    let (fx, root, paths) = fixture();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("docs/restricted"), "hidden").unwrap();
    fs::write(root.join("docs/visible"), "ok").unwrap();
    fs::write(root.join(".gitignore"), "docs/restricted\n").unwrap();
    let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    let initial = user(&fx, &paths);
    let h = HarnessRepo::open_or_create(&fx.fusor, &initial).unwrap();
    let lock = LandingLock::for_tests(&fx.fusor, &initial).unwrap();
    snapshot::take(
        &h,
        &initial,
        &lock,
        "refs/fusor/snapshot/session/1",
        Caps::default(),
        &ignore,
    )
    .unwrap();
    drop(lock);
    fs::remove_file(root.join(".gitignore")).unwrap();
    let resumed = user(&fx, &paths);
    let lock = LandingLock::for_tests(&fx.fusor, &resumed).unwrap();
    let h = Arc::new(
        HarnessRepo::open_saved(
            &fx.fusor,
            &root,
            "session",
            &initial.branch().unwrap(),
            h.path(),
        )
        .unwrap(),
    );
    for path in ["docs", "docs/restricted", "docs/restricted/child"] {
        assert!(h.excluded(Path::new(path)).unwrap());
        assert!(resumed.check_write(Path::new(path)).is_err());
    }
    assert!(!h.excluded(Path::new("docs/visible")).unwrap());
    let fresh = snapshot::take(
        &h,
        &resumed,
        &lock,
        "refs/fusor/snapshot/session/2",
        Caps::default(),
        &ignore,
    )
    .unwrap();
    assert_eq!(h.ls_tree(&fresh.tree).unwrap().len(), 1);
    let tasks = TasksRoot::open(&paths.check_tasks_dir(&root).unwrap()).unwrap();
    let factory = BorrowerFactory::new(h.clone(), &tasks).with_user(resumed.clone());
    let pin = "refs/fusor/task/session/2";
    let work = factory
        .checkout(&fresh.commit, &tasks.path().join("work"), pin)
        .unwrap();
    fs::write(work.dir().join("docs/restricted"), "replace").unwrap();
    fs::write(work.dir().join("docs/visible"), "edit").unwrap();
    let edit = snapshot::capture_task(
        &h,
        &resumed,
        work.dir(),
        &fresh.commit,
        "refs/fusor/result/session/2",
        Caps::default(),
        &ignore,
        pin,
        &Scanner::empty(),
    )
    .unwrap();
    assert!(!edit.flags.is_empty());
    let files = h.ls_tree(&edit.tree).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(h.read_blob(&files[0].sha).unwrap(), b"edit");
}

#[test]
fn new_task_files_follow_the_live_folders_rules_even_when_its_rules_are_not_in_the_copy() {
    for unborn in [false, true] {
        let (fx, root, paths) = fixture();
        if unborn {
            fx.git(&root, &["init", "-q", "-b", "main"]);
            fs::write(root.join(".git/info/attributes"), "*.private filter=test\n").unwrap();
        }
        fs::write(fx.home.join("attrs"), "*.personal filter=global\n").unwrap();
        fx.global_config("[core]\n attributesFile = ~/attrs\n");
        fs::write(root.join(".gitignore"), "*.excluded\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.converted filter=local\n").unwrap();
        fs::write(root.join(".fusorignore"), ".gitignore\n.gitattributes\n").unwrap();
        let user = user(&fx, &paths);
        let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
        let h = Arc::new(HarnessRepo::open_or_create(&fx.fusor, &user).unwrap());
        let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
        let snap = snapshot::take(
            &h,
            &user,
            &lock,
            "refs/fusor/snapshot/session/1",
            Caps::default(),
            &ignore,
        )
        .unwrap();
        let tasks = TasksRoot::open(&paths.check_tasks_dir(&root).unwrap()).unwrap();
        let factory = BorrowerFactory::new(h.clone(), &tasks).with_user(user.clone());
        let pin = "refs/fusor/task/session/1";
        let work = factory
            .checkout(&snap.commit, &tasks.path().join("work"), pin)
            .unwrap();
        fs::write(root.join(".gitignore"), "*.new\n").unwrap();
        for name in ["a.new", "b.excluded", "c.converted", "d.personal", "ok"] {
            fs::write(work.dir().join(name), "result").unwrap();
        }
        if unborn {
            fs::write(work.dir().join("e.private"), "result").unwrap();
        }
        let edit = snapshot::capture_task(
            &h,
            &user,
            work.dir(),
            &snap.commit,
            "refs/fusor/result/session/1",
            Caps::default(),
            &ignore,
            pin,
            &Scanner::empty(),
        )
        .unwrap();
        assert_eq!(
            h.ls_tree(&edit.tree)
                .unwrap()
                .into_iter()
                .map(|e| e.path)
                .collect::<Vec<_>>(),
            [PathBuf::from(".fusorignore"), PathBuf::from("ok")]
        );
        assert!(!edit.flags.is_empty());
    }
}

#[test]
fn a_held_addition_excluded_before_it_exists_stays_retired_after_resume() {
    for gate in [false, true] {
        let (fx, root, paths) = fixture();
        let original = user(&fx, &paths);
        let lock = LandingLock::for_tests(&fx.fusor, &original).unwrap();
        let h = HarnessRepo::open_or_create(&fx.fusor, &original).unwrap();
        let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
        let take = |n| {
            snapshot::take(
                &h,
                &original,
                &lock,
                &format!("refs/fusor/snapshot/session/{n}"),
                Caps::default(),
                &ignore,
            )
            .unwrap()
        };
        let base = take(1).commit;
        let reference = "refs/fusor/integration/session";
        h.fast_import(format!(
            "commit {reference}\ncommitter Test <fixture@example.com> 0 +0000\ndata 1\n\nfrom {base}\nM 100644 inline docs/a.txt\ndata 1\na\nM 100644 inline b.xml\ndata 1\nb\n\n"
        ).as_bytes()).unwrap();
        let held = h.resolve(reference).unwrap().unwrap();
        fs::write(root.join(".gitignore"), "docs/*.txt\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.xml filter=test\n").unwrap();
        // Inspection honours active rules without modifying the saved record.
        let a = Path::new("docs/a.txt");
        assert!(original.check_write(a).is_err());
        assert!(!h.path().join("fusor-omissions").exists());
        if gate {
            assert!(original.check_base(&h, &held).is_err());
        } else {
            take(2);
        }
        drop(lock);
        fs::remove_file(root.join(".gitignore")).unwrap();
        fs::remove_file(root.join(".gitattributes")).unwrap();
        let resumed = user(&fx, &paths);
        let saved = HarnessRepo::open_saved(
            &fx.fusor,
            &root,
            "session",
            &original.branch().unwrap(),
            h.path(),
        )
        .unwrap();
        for name in [a, Path::new("docs"), Path::new("b.xml")] {
            assert!(saved.excluded(name).unwrap(), "{name:?}, gate = {gate}");
            assert!(resumed.check_write(name).is_err());
        }
        assert!(resumed.check_base(&saved, &held).is_err());
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }
}

#[test]
fn failed_or_cancelled_publication_drops_only_the_temporary_pin() {
    let (fx, root, paths) = fixture();
    let user = user(&fx, &paths);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
    let ignore = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    let pin = "refs/fusor/snapshot/session/1";
    let take = || snapshot::take(&h, &user, &lock, pin, Caps::default(), &ignore);
    take().unwrap();
    let before = fx.refs(h.path());
    assert!(take().is_err());
    assert_eq!(before, fx.refs(h.path()));
    assert!(
        snapshot::take_with_progress(
            &h,
            &user,
            &lock,
            "refs/fusor/snapshot/session/2",
            Caps::default(),
            &ignore,
            |_| !fx
                .refs(h.path())
                .iter()
                .any(|r| r.contains("refs/fusor/live/")),
        )
        .is_err()
    );
    assert_eq!(before, fx.refs(h.path()));
}
