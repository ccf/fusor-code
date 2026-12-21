//! Repeated private captures and changes during a walk.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::SnapshotSource;
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

fn source(fx: &Fixture, root: &Path) -> SnapshotSource {
    try_source(fx, root).unwrap()
}

fn try_source(fx: &Fixture, root: &Path) -> Result<SnapshotSource, fusor_git::CaptureError> {
    source_with_scanner(fx, root, &Scanner::empty())
}

fn source_with_scanner(
    fx: &Fixture,
    root: &Path,
    scanner: &Scanner,
) -> Result<SnapshotSource, fusor_git::CaptureError> {
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, root, &StdFs::new(&env));
    SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "refresh",
        scanner,
        UserEnv::isolated(&fx.home),
    )
}

// Finish the current timestamp interval before testing a cache hit. The
// longest supported interval is two seconds, aligned to the Unix epoch.
fn wait_for_stable_timestamps() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let next = Duration::from_secs((now.as_secs() / 2 + 1) * 2);
    std::thread::sleep(next - now);
}

#[test]
#[ignore = "timing fixture, writes 200 MB"]
fn unchanged_folder_timing() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    for i in 0_u64..20_000 {
        let mut bytes = [b'a'; 10_000];
        bytes[..8].copy_from_slice(&i.to_le_bytes());
        fs::write(root.join(format!("note-{i}")), bytes).unwrap();
    }
    let mut s = source(&fx, &root);
    wait_for_stable_timestamps();
    let first = s.take(Caps::default(), |_| true).unwrap();
    let mut read = 0;
    let now = Instant::now();
    let second = s
        .take(Caps::default(), |p| {
            read = p.bytes_read;
            true
        })
        .unwrap();
    eprintln!(
        "unchanged second take: {:?}, {read} bytes read",
        now.elapsed()
    );
    assert_eq!(first.tree, second.tree);
    assert_eq!(read, 0);
}

#[test]
fn recreating_private_history_forgets_old_blobs_but_keeps_exclusions() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), "stored").unwrap();
    fs::write(root.join("other"), "omitted").unwrap();
    let rules = fx.fusor.join("fusorignore");
    fs::write(&rules, "other\n").unwrap();
    let mut s = source(&fx, &root);
    // Force a cache-eligible stamp even if both repositories are created
    // within a single timestamp interval.
    s.set_cache_clock_for_tests(101, false, Some((99, 99)));
    let first = s.take(Caps::default(), |_| true).unwrap();
    fs::remove_file(rules).unwrap();
    fs::remove_dir_all(fx.fusor.join("folders")).unwrap();

    let mut read = 0;
    let fresh = s
        .take(Caps::default(), |p| {
            read = p.bytes_read;
            true
        })
        .unwrap();
    assert_eq!(fresh.tree, first.tree);
    assert_eq!((read, fresh.bytes_streamed), (6, 6));
    assert!(fresh.protects(Path::new("other")));
    let h = s.repo().unwrap();
    let entries = h.ls_tree(&fresh.tree).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(h.read_blob(&entries[0].sha).unwrap(), b"stored");
    fx.git_dir(h.path(), &["fsck", "--strict"]);
}

#[test]
fn one_tick_rewrites_refresh_content_and_both_secret_scan_outcomes() {
    use fusor_git::snapshot::Omission;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let file = root.join("note");
    let scanner = Scanner::empty();
    let secret = "secret-value";
    scanner.learn("fixture", secret);
    let mut s = source_with_scanner(&fx, &root, &scanner).unwrap();

    // All four writes hit the same inode with the same length and the
    // same second-resolution mtime and ctime. Only the bytes differ.
    s.set_cache_clock_for_tests(101, false, Some((101, 101)));
    fs::write(&file, "clean-first!").unwrap();
    let first = s.take(Caps::default(), |_| true).unwrap();
    fs::write(&file, "clean-later!").unwrap();
    let next = s.take(Caps::default(), |_| true).unwrap();
    let visible = s.changes(&first, &next).unwrap();
    assert_eq!(visible.changes.len(), 1);
    assert_eq!(visible.changes[0].path, Path::new("note"));

    fs::write(&file, secret).unwrap();
    let hidden = s.take(Caps::default(), |_| true).unwrap();
    assert_eq!(hidden.omissions[Path::new("note")], Omission::SecretContent);
    assert!(s.repo().unwrap().ls_tree(&hidden.tree).unwrap().is_empty());
    fs::write(&file, "clean-again!").unwrap();
    // Even if the next walk starts much later the last scan was ambiguous.
    s.set_cache_clock_for_tests(200, false, Some((101, 101)));
    let last = s.take(Caps::default(), |_| true).unwrap();
    assert!(last.omissions.is_empty());
    let h = s.repo().unwrap();
    let entries = h.ls_tree(&last.tree).unwrap();
    assert_eq!(h.read_blob(&entries[0].sha).unwrap(), b"clean-again!");
    assert_eq!(
        s.changes(&hidden, &last).unwrap().withheld[Path::new("note")].before,
        Some(Omission::SecretContent)
    );
    let mut read = 0;
    s.take(Caps::default(), |p| {
        read = p.bytes_read;
        true
    })
    .unwrap();
    assert_eq!(read, 0);
}

#[test]
fn reuse_requires_both_stamps_before_the_previous_walks_tick() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let file = root.join("file");
    fs::write(&file, "one").unwrap();
    for (coarse, times, expected) in [
        (false, (100, 100), 0),
        (false, (101, 100), 3),
        (false, (100, 101), 3),
        (false, (100, 102), 3),
        (true, (100, 99), 3),
        (true, (99, 100), 3),
        (true, (99, 99), 0),
    ] {
        let mut s = source(&fx, &root);
        s.set_cache_clock_for_tests(101, coarse, Some(times));
        let first = s.take(Caps::default(), |_| true).unwrap();
        s.set_cache_clock_for_tests(110, coarse, Some(times));
        let mut read = 0;
        let second = s
            .take(Caps::default(), |p| {
                read = p.bytes_read;
                true
            })
            .unwrap();
        assert_eq!(read, expected, "two-second={coarse}, times={times:?}");
        assert_eq!(first.tree, second.tree);
        assert_eq!(second.bytes_streamed, 0);
    }
}

#[test]
fn equal_blobs_share_one_stream_mark_and_one_payload_charge() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let mut s = source(&fx, &root);
    for p in ["one", "two", "three"] {
        fs::write(root.join(p), [b'x'; 4096]).unwrap();
    }
    fs::set_permissions(root.join("two"), fs::Permissions::from_mode(0o755)).unwrap();
    let a = s
        .take(
            Caps {
                total_streamed: 5000,
                ..Caps::default()
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(a.bytes_streamed, 4096);
    let entries = s.repo().unwrap().ls_tree(&a.tree).unwrap();
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|e| e.sha == entries[0].sha));
    assert_eq!(entries[2].mode, 0o100755);
}

#[test]
fn cached_scans_require_the_same_ctime_and_exclusions() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let file = root.join("file");
    fs::write(&file, "before").unwrap();
    fs::write(root.join("other"), "stable").unwrap();
    let mtime = file.metadata().unwrap().modified().unwrap();
    let mut s = source(&fx, &root);
    let mut capture = || {
        let mut count = 0;
        let snap = s
            .take(Caps::default(), |p| {
                count = p.bytes_read;
                true
            })
            .unwrap();
        (snap.tree, count)
    };
    wait_for_stable_timestamps();
    let (first, n) = capture();
    assert_eq!(n, 12);
    assert_eq!(capture(), (first.clone(), 0));
    fs::write(&file, "after!").unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert_eq!(file.metadata().unwrap().modified().unwrap(), mtime);
    let (second, n) = capture();
    assert_ne!(first, second);
    assert_eq!(n, 6);
    wait_for_stable_timestamps();
    fs::write(fx.fusor.join("fusorignore"), "other\n").unwrap();
    let (third, n) = capture();
    assert_ne!(second, third);
    assert_eq!(n, 6);
    assert_eq!(capture().1, 0);
}

#[test]
fn linked_personal_rules_are_read_as_data() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    for name in ["global", "filtered", "personal", "keep"] {
        fs::write(root.join(name), name).unwrap();
    }
    let dots = fx.home.join("dots");
    fs::create_dir_all(dots.join("git")).unwrap();
    symlink("dots", fx.home.join(".config")).unwrap();
    let mut s = source(&fx, &root);
    s.take(Caps::default(), |_| true).unwrap();
    fs::write(dots.join("git/ignore"), "global\n").unwrap();
    fs::write(dots.join("git/attributes"), "filtered filter=secret\n").unwrap();
    fs::write(dots.join("hide"), "personal\n").unwrap();
    symlink(dots.join("hide"), fx.fusor.join("fusorignore")).unwrap();
    symlink("dots/git/ignore", fx.home.join("excludes")).unwrap();
    fx.global_config("[core]\n excludesFile = ~/excludes\n");
    let mut s = source(&fx, &root);
    let next = s.take(Caps::default(), |_| true).unwrap();
    let files = s.repo().unwrap().ls_tree(&next.tree).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, Path::new("keep"));
}

#[test]
fn errors_name_the_moved_folder_and_storage() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let mut s = source(&fx, &root);
    fs::rename(&root, fx.root.join("moved")).unwrap();
    let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
    assert!(e.contains(root.to_str().unwrap()), "{e}");
    fs::create_dir(&root).unwrap();
    fs::remove_dir(&fx.fusor).unwrap();
    std::os::unix::fs::symlink("dangling", &fx.fusor).unwrap();
    let e = try_source(&fx, &root).err().unwrap().to_string();
    assert!(e.contains(fx.fusor.to_str().unwrap()), "{e}");
}

#[test]
fn churn_during_read_omits_the_path_and_keeps_siblings() {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("stable"), "ok").unwrap();
    fs::write(root.join("active"), vec![0; 2 << 20]).unwrap();
    let mut s = source(&fx, &root);
    let mut once = false;
    let a = s
        .take(Caps::default(), |p| {
            if !once && p.bytes_read >= 1 << 20 {
                once = true;
                fs::write(root.join("active"), "editor").unwrap();
                fs::write(root.join("new"), "new").unwrap();
            }
            true
        })
        .unwrap();
    assert!(a.protects(Path::new("active")));
    assert!(a.omissions.contains_key(Path::new("active")));
    let entries = s.repo().unwrap().ls_tree(&a.tree).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, Path::new("stable"));
}

#[test]
fn unsafe_personal_rules_name_the_configured_file_instead_of_the_target() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let mut s = source(&fx, &root);
    let target = fx.home.join("too-large");
    fs::File::create(&target)
        .unwrap()
        .set_len((1 << 20) + 1)
        .unwrap();
    let personal = fx.fusor.join("fusorignore");
    let excludes = fx.home.join("excludes");
    fx.global_config("[core]\n excludesFile = ~/excludes\n");
    for (file, label) in [
        (&personal, "Fusor ignore file"),
        (&excludes, "Git rules file"),
    ] {
        symlink(&target, file).unwrap();
        let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
        assert!(
            e.contains(label) && e.contains(file.to_str().unwrap()),
            "{e}"
        );
        assert!(!e.contains(target.to_str().unwrap()), "{e}");
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn sensitive_rules_paths_and_link_targets_are_refused_without_naming_them() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, &root, &StdFs::new(&env));
    let scanner = Scanner::empty();
    let known = "known-sensitive-rule-name";
    scanner.learn("fixture", known);
    let mut s = SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "sensitive",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    for name in [".env", known] {
        let target = fx.home.join(name);
        fs::write(&target, "secret\n").unwrap();
        fx.global_config(&format!("[core]\n attributesFile = ~/{name}\n"));
        let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
        assert!(e.contains("Git rules file") && !e.contains(name), "{e}");
        fx.global_config("[core]\n attributesFile = ~/attrs\n");
        for (file, label) in [
            (fx.home.join("attrs"), "Git rules file"),
            (fx.fusor.join("fusorignore"), "Fusor ignore file"),
        ] {
            symlink(&target, &file).unwrap();
            let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
            assert!(
                e.contains(label) && e.contains("sensitive") && !e.contains(name),
                "{e}"
            );
            fs::remove_file(file).unwrap();
        }
    }
}

#[test]
fn repository_rules_still_refuse_links_to_regular_files() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fx.git(&fx.root, &["init", "-q", "-b", "main", "project"]);
    let target = fx.home.join("rules");
    fs::write(&target, "hidden\n").unwrap();
    let mut s = source(&fx, &root);
    for name in [".fusorignore", ".git/info/exclude", ".git/info/attributes"] {
        let file = root.join(name);
        if file.exists() {
            fs::remove_file(&file).unwrap();
        }
        symlink(&target, &file).unwrap();
        let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
        assert!(e.contains(name), "{e}");
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn dangling_personal_rules_fail_closed_and_name_the_link() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(fx.home.join(".config/git")).unwrap();
    let mut s = source(&fx, &root);
    let configured = "[core]\n excludesFile = ~/excludes\n attributesFile = ~/attrs\n";
    for (path, config, label) in [
        (fx.fusor.join("fusorignore"), "", "Fusor ignore file"),
        (fx.home.join(".config/git/ignore"), "", "Git rules file"),
        (fx.home.join(".config/git/attributes"), "", "Git rules file"),
        (fx.home.join("excludes"), configured, "Git rules file"),
        (fx.home.join("attrs"), configured, "Git rules file"),
    ] {
        fx.global_config(config);
        // An absent file has no rules. A present link to a missing file is unsafe.
        s.take(Caps::default(), |_| true).unwrap();
        let before = fx.refs(s.repo().unwrap().path());
        symlink("missing-personal-target", &path).unwrap();
        let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
        assert!(
            e.contains(label) && e.contains(path.to_str().unwrap()),
            "{e}"
        );
        assert!(!e.contains("missing-personal-target"), "{e}");
        assert_eq!(fx.refs(s.repo().unwrap().path()), before);
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn dangling_personal_rules_directory_differs_from_a_link_to_an_empty_directory() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    symlink("dotfiles", fx.home.join(".config")).unwrap();
    let mut s = source(&fx, &root);
    let e = s.take(Caps::default(), |_| true).unwrap_err().to_string();
    assert!(
        e.contains(".config/git/ignore") && !e.contains("dotfiles"),
        "{e}"
    );
    fs::create_dir(fx.home.join("dotfiles")).unwrap();
    s.take(Caps::default(), |_| true).unwrap();
}
