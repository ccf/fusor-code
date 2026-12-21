//! Repeated private captures and changes during a walk.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::SnapshotSource;
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

fn source(fx: &Fixture, root: &Path) -> SnapshotSource {
    try_source(fx, root).unwrap()
}

fn try_source(fx: &Fixture, root: &Path) -> Result<SnapshotSource, fusor_git::CaptureError> {
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, root, &StdFs::new(&env));
    SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "refresh",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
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
    let (first, n) = capture();
    assert_eq!(n, 12);
    assert_eq!(capture(), (first.clone(), 0));
    std::thread::sleep(std::time::Duration::from_millis(20));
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
