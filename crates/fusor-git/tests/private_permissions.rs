//! Permission failures on live entries, rules and private history have different consequences.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::{Omission, SnapshotSource};
use fusor_git::{Caps, UserEnv};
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
        "permissions",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap()
}

// Restore access before asserting on results so the fixture can always clean up.
fn with_mode<T>(path: &Path, mode: u32, run: impl FnOnce() -> T) -> T {
    let saved = fs::metadata(path).unwrap().permissions();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let result = run();
    fs::set_permissions(path, saved).unwrap();
    result
}

fn check_refusal(leaf: &str, mode: u32) {
    // Root can read through the mode bits.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let fx = Fixture::new();
    let root = fx.root.join("project");
    let leaf = Path::new(leaf);
    let entry = Path::new("entry");
    fs::create_dir_all(root.join(leaf).parent().unwrap()).unwrap();
    fs::write(root.join(leaf), "original").unwrap();
    fs::write(root.join("sibling"), "before").unwrap();
    let mut s = source(&fx, &root);
    // Make the first walk eligible for reuse while preserving real ctime changes.
    s.set_cache_clock_for_tests(i64::MAX, false, None);
    let before = s.take(Caps::default(), |_| true).unwrap();
    let mut read = 0;
    let warm = s
        .take(Caps::default(), |p| {
            read = p.bytes_read;
            true
        })
        .unwrap();
    assert_eq!(warm.tree, before.tree);
    assert_eq!(read, 0);
    fs::write(root.join("sibling"), "after").unwrap();
    let (denied, repeated) = with_mode(&root.join(entry), mode, || {
        (
            s.take(Caps::default(), |_| true),
            s.take(Caps::default(), |_| true),
        )
    });
    let denied = denied.unwrap();
    let repeated = repeated.unwrap();
    let refused = Some(Omission::CaptureRefused);
    assert_eq!(denied.omissions.get(entry).copied(), refused);
    assert!(denied.protects(leaf));
    let repo = s.repo().unwrap();
    let files = repo.ls_tree(&denied.tree).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, Path::new("sibling"));
    assert_eq!(repo.read_blob(&files[0].sha).unwrap(), b"after");

    let diff = s.changes(&before, &denied).unwrap();
    assert_eq!(diff.changes.len(), 1);
    assert_eq!(diff.changes[0].path, Path::new("sibling"));
    // Git sees a deletion of the leaf even for a refusal at its parent.
    assert_eq!(diff.withheld[leaf].before, None);
    assert_eq!(diff.withheld[leaf].after, refused);
    assert_eq!(denied.tree, repeated.tree);
    let same = s.changes(&denied, &repeated).unwrap();
    assert!(same.changes.is_empty());
    assert_eq!(same.withheld[entry].before, refused);
    assert_eq!(same.withheld[entry].after, refused);

    let restored = s.take(Caps::default(), |_| true).unwrap();
    assert!(!restored.protects(leaf));
    let recovery = s.changes(&repeated, &restored).unwrap();
    assert!(recovery.changes.is_empty());
    assert_eq!(recovery.withheld[leaf].before, refused);
    assert_eq!(recovery.withheld[leaf].after, None);
}

#[test]
fn an_unreadable_cached_file_is_withheld() {
    check_refusal("entry", 0o000);
}

#[test]
fn an_unlistable_directory_withholds_its_children() {
    check_refusal("entry/child", 0o000);
}

#[test]
fn a_readable_directory_without_search_permission_withholds_its_children() {
    check_refusal("entry/child", 0o400);
}

#[test]
fn losing_directory_access_during_a_read_discards_the_whole_subtree() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for staged in [true, false] {
        let fx = Fixture::new();
        let root = fx.root.join("project");
        let dir = root.join("entry");
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("before"), "keep").unwrap();
        if staged {
            fs::create_dir(dir.join("nested")).unwrap();
            fs::write(dir.join("nested/unique"), vec![b'x'; 16384]).unwrap();
            fs::write(dir.join("shared"), "same").unwrap();
        }
        // The last read reports progress after earlier files have been staged.
        fs::write(dir.join("z"), vec![0; 1 << 20]).unwrap();
        fs::write(root.join("sibling"), "same").unwrap();
        let mut s = source(&fx, &root);
        s.set_cache_clock_for_tests(i64::MAX, false, None);
        let saved = fs::metadata(&dir).unwrap().permissions();
        let mut denied = false;
        let result = s.take(Caps::default(), |p| {
            if !denied && p.bytes_read >= 1 << 20 {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
                denied = true;
            }
            true
        });
        fs::set_permissions(&dir, saved).unwrap();
        assert!(denied);
        let snap = result.unwrap();
        assert_eq!(snap.omissions[Path::new("entry")], Omission::CaptureRefused);
        assert_eq!(snap.bytes_streamed, 8);
        let repo = s.repo().unwrap();
        let files = repo.ls_tree(&snap.tree).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, Path::new("before"));
        assert_eq!(files[1].path, Path::new("sibling"));
        assert_eq!(repo.read_blob(&files[1].sha).unwrap(), b"same");
        // The unique blob must be absent even among unreachable objects.
        let objects = fx.git_dir(
            repo.path(),
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype)",
            ],
        );
        assert_eq!(objects.lines().filter(|s| *s == "blob").count(), 2);

        // The next walk must reread the withheld files, even on a warm cache.
        let mut read = 0;
        let restored = s
            .take(Caps::default(), |p| {
                read = p.bytes_read;
                true
            })
            .unwrap();
        assert!(restored.omissions.is_empty());
        assert_eq!(read, (1 << 20) + if staged { 16384 + 4 } else { 0 });
    }
}

#[test]
fn permission_denied_reading_rules_or_writing_history_still_aborts() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/data"), "private").unwrap();
    let mut s = source(&fx, &root);
    s.take(Caps::default(), |_| true).unwrap();
    let repo = s.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    fs::create_dir_all(fx.home.join(".config/git")).unwrap();
    for (dir, name) in [
        (&root, "sub/.gitignore"),
        (&root, "sub/.gitattributes"),
        (&root, ".fusorignore"),
        (&fx.fusor, "fusorignore"),
        (&fx.home, ".config/git/ignore"),
        (&fx.home, ".config/git/attributes"),
    ] {
        let path = dir.join(name);
        fs::write(&path, "data\n").unwrap();
        let result = with_mode(&path, 0o000, || s.take(Caps::default(), |_| true));
        let error = result.unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
        assert_eq!(fx.refs(&repo), refs);
        fs::remove_file(path).unwrap();
    }
    let result = with_mode(&repo, 0o500, || s.take(Caps::default(), |_| true));
    let error = result.unwrap_err().to_string();
    assert!(error.contains("storage"), "{error}");
    assert_eq!(fx.refs(&repo), refs);
}
