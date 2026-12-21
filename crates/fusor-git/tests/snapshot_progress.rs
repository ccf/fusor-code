//! A critic can stop waiting for a landing or cancel a work-tree walk.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::{Progress, SnapshotSource};
use fusor_git::{Caps, LandingLock, UserEnv};
use fusor_secrets::Scanner;

fn source(fx: &Fixture, root: &Path) -> SnapshotSource {
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, root, &StdFs::new(&env));
    SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "critic",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap()
}

#[test]
fn the_null_device_disables_global_ignores_for_snapshots_and_tasks() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    fx.global_config("[core]\nexcludesFile = /dev/null\n");
    fs::write(root.join("draft"), "new work").unwrap();
    let mut source = source(&fx, &root);
    let base = source.take(Caps::default(), |_| true).unwrap();
    let h = source.repo().unwrap();
    assert!(
        h.ls_tree(&base.tree)
            .unwrap()
            .iter()
            .any(|e| e.path == Path::new("draft"))
    );

    let work = fx.root.join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("note"), "task edit").unwrap();
    let ignore = fusor_git::fusorignore::SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    let task = fusor_git::snapshot::capture_task(
        h,
        &fx.discover(&root),
        &work,
        &base.commit,
        "refs/fusor/capture/s1/t1/1",
        Caps::default(),
        &ignore,
        "refs/fusor/base/s1/t1",
        &Scanner::empty(),
    )
    .unwrap();
    assert_eq!(h.ls_tree(&task.tree).unwrap()[0].path, Path::new("note"));
}

#[test]
fn a_committed_snapshot_rechecks_external_rules_before_publishing() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let mut source = source(&fx, &root);
    source.take(Caps::default(), |_| true).unwrap();
    let repo = source.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    fs::write(root.join("draft"), "new work").unwrap();
    fs::write(root.join("z-last"), vec![b'x'; 2 << 20]).unwrap();
    let config = fx.home.join(".gitconfig");
    fs::create_dir_all(fx.home.join(".config/git")).unwrap();
    fs::write(fx.home.join("exclude"), "draft\n").unwrap();
    fs::write(fx.home.join("attrs"), "draft filter=private\n").unwrap();
    for (file, rule) in [
        (root.join(".fusorignore"), "draft\n"),
        (fx.fusor.join("fusorignore"), "draft\n"),
        (root.join(".git/info/attributes"), "draft filter=private\n"),
        (
            fx.home.join(".config/git/attributes"),
            "draft filter=private\n",
        ),
        (config.clone(), "[core]\nattributesFile = ~/attrs\n"),
        (config, "[core]\nexcludesFile = ~/exclude\n"),
        // The first change is already in the session's ignore generations.
        // Check the bytes again even when the generation count stays fixed.
        (root.join(".fusorignore"), "draft\n"),
    ] {
        let mut changed = false;
        let result = source.take(Caps::default(), |p| {
            if !changed && p.bytes_streamed >= 1 << 20 {
                changed = true;
                fs::write(&file, rule).unwrap();
            }
            true
        });
        assert!(changed);
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("changed during capture"),
            "{}: {error}",
            file.display()
        );
        assert_eq!(fx.refs(&repo), refs);
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn task_capture_refreshes_the_users_exclusions_and_keeps_the_fed_attributes() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    fs::write(
        root.join(".git/info/attributes"),
        "converted filter=private\n",
    )
    .unwrap();
    let mut source = source(&fx, &root);
    let base = source.take(Caps::default(), |_| true).unwrap();
    let h = source.repo().unwrap();
    let ignore = fusor_git::fusorignore::SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    fs::write(root.join(".fusorignore"), "draft\n").unwrap();
    fs::remove_file(root.join(".git/info/attributes")).unwrap();
    let work = fx.root.join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join(".fusorignore"), "visible\n").unwrap();
    for file in ["draft", "converted", "visible"] {
        fs::write(work.join(file), "task edit").unwrap();
    }
    let capture = fusor_git::snapshot::capture_task(
        h,
        &fx.discover(&root),
        &work,
        &base.commit,
        "refs/fusor/capture/s1/t1/1",
        Caps::default(),
        &ignore,
        "refs/fusor/base/s1/t1",
        &Scanner::empty(),
    )
    .unwrap();
    let paths: Vec<_> = h
        .ls_tree(&capture.tree)
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(paths, [Path::new(".fusorignore"), Path::new("visible")]);
}

#[test]
fn waiting_for_another_landing_can_be_cancelled_without_releasing_its_lock() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let mut source = source(&fx, &root);
    let user = fx.discover(&root);
    let held = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    let (send, recv) = mpsc::channel();
    let result = std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut polls = 0;
            let result = source.take(Caps::default(), |counts| {
                assert_eq!(counts, Progress::default());
                polls += 1;
                polls < 3
            });
            send.send(result).unwrap();
        });
        let result = recv.recv_timeout(Duration::from_secs(5));
        // Also unblock a regressed implementation so the test can fail cleanly.
        drop(held);
        result
    })
    .expect("cancellation must finish while the landing lock is held");
    assert!(result.unwrap_err().to_string().contains("cancel"));
    assert!(
        !fx.fusor
            .join("repos")
            .join(format!("{}.git", user.repo_hash()))
            .exists()
    );
}

#[test]
fn cancelling_a_nested_listing_or_a_blob_stops_the_entire_snapshot() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let mut source = source(&fx, &root);
    source.take(Caps::default(), |_| true).unwrap();
    let repo = source.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    for i in 0..600 {
        fs::write(root.join(format!("src/empty-{i}")), "").unwrap();
    }
    let mut seen = Progress::default();
    let err = source
        .take(Caps::default(), |p| {
            seen = p;
            p.entries < 256
        })
        .unwrap_err();
    assert!(err.to_string().contains("cancel"));
    assert!((256..600).contains(&seen.entries));
    assert_eq!(fx.refs(&repo), refs);

    let size = 3 << 20;
    fs::File::create(root.join("large"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let err = source
        .take(Caps::default(), |p| {
            seen = p;
            p.bytes_streamed == 0
        })
        .unwrap_err();
    assert!(err.to_string().contains("cancel"));
    assert!((1..size).contains(&seen.bytes_streamed));
    assert_eq!(fx.refs(&repo), refs);

    let completed = source
        .take(Caps::default(), |p| {
            seen = p;
            true
        })
        .unwrap();
    assert!(seen.entries > 600);
    assert!(seen.bytes_read > size, "also counts tracked files");
    assert_eq!(seen.bytes_streamed, completed.bytes_streamed);
    assert_eq!(seen.bytes_streamed, size);
}
