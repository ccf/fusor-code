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
