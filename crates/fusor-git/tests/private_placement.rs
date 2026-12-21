//! Trust, placement and identity checks across live folder snapshots.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::SnapshotSource;
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

fn project() -> (Fixture, ConfigPaths) {
    let fx = Fixture::new();
    let root = fx.root.join("project");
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
    (fx, paths)
}

fn open(paths: &ConfigPaths, trust: TrustState) -> Option<SnapshotSource> {
    SnapshotSource::new_with_env(
        paths,
        trust,
        "same-session",
        &Scanner::empty(),
        UserEnv::isolated(&paths.home),
    )
    .ok()
}

fn refuses_snapshot(paths: &ConfigPaths) {
    if let Some(mut source) = open(paths, TrustState::Trusted) {
        assert!(source.take(Caps::default(), |_| true).is_err());
    }
}

#[test]
fn untrusted_home_and_root_are_refused_before_any_walk() {
    let (fx, mut paths) = project();
    assert!(open(&paths, TrustState::Untrusted).is_none());
    for root in [fx.home.as_path(), fx.root.as_path(), Path::new("/")] {
        paths.project_root = root.to_owned();
        paths.cwd = root.to_owned();
        assert!(open(&paths, TrustState::Trusted).is_none());
    }
    assert!(!fx.fusor.join("folders").exists());
}

#[test]
fn storage_and_task_aliases_cannot_put_history_inside_the_project() {
    let (fx, paths) = project();
    let alias = fx.root.join("alias");
    symlink(&paths.project_root, &alias).unwrap();
    let mut storage = paths.clone();
    storage.fusor_dir = alias.join("missing/storage");
    refuses_snapshot(&storage);
    let mut tasks = paths.clone();
    tasks.tasks_dir = alias.join("tasks");
    refuses_snapshot(&tasks);
    assert!(!fx.fusor.join("folders").exists());
    symlink(&paths.project_root, fx.fusor.join("folders")).unwrap();
    refuses_snapshot(&paths);
    assert_eq!(fs::read_dir(&paths.project_root).unwrap().count(), 0);
}

fn replace(root: &Path) {
    // Keep the old inode alive so a new directory cannot reuse it.
    fs::rename(root, root.with_file_name("previous")).unwrap();
    fs::create_dir(root).unwrap();
    fs::write(root.join("new"), "a different folder").unwrap();
}

#[test]
fn changing_the_folder_at_the_same_path_refuses_refresh_and_reopen() {
    let (fx, paths) = project();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    source.take(Caps::default(), |_| true).unwrap();
    let repo = source.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    replace(&paths.project_root);
    assert!(source.take(Caps::default(), |_| true).is_err());
    drop(source);
    refuses_snapshot(&paths);
    assert_eq!(fx.refs(&repo), refs);
}

#[test]
fn replacing_the_folder_during_capture_publishes_no_snapshot() {
    let (fx, paths) = project();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    source.take(Caps::default(), |_| true).unwrap();
    let repo = source.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    fs::write(paths.project_root.join("file"), "changed").unwrap();
    let mut replaced = false;
    let result = source.take(Caps::default(), |progress| {
        if !replaced && progress.entries > 0 {
            replace(&paths.project_root);
            replaced = true;
        }
        true
    });
    assert!(replaced);
    assert!(result.is_err());
    assert_eq!(fx.refs(&repo), refs);
}

#[test]
fn a_plain_folder_that_gains_a_repository_cannot_reuse_the_session() {
    let (fx, paths) = project();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    source.take(Caps::default(), |_| true).unwrap();
    let repo = source.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    fx.git(&paths.project_root, &["init", "-q", "-b", "main"]);
    assert!(source.take(Caps::default(), |_| true).is_err());
    assert_eq!(fx.refs(&repo), refs);
}

#[test]
fn a_changed_storage_path_cannot_redirect_publication_into_the_folder() {
    let (_fx, paths) = project();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    source.take(Caps::default(), |_| true).unwrap();
    let pack = source.repo().unwrap().path().join("objects/pack");
    fs::write(paths.project_root.join("note"), "live").unwrap();
    let mut swapped = false;
    let result = source.take(Caps::default(), |p| {
        if p.entries > 0 && !swapped {
            fs::rename(&pack, pack.with_file_name("saved")).unwrap();
            symlink(&paths.project_root, &pack).unwrap();
            swapped = true;
        }
        true
    });
    assert!(swapped);
    assert!(result.is_err());
    assert_eq!(fs::read_dir(&paths.project_root).unwrap().count(), 1);
}

#[test]
fn neither_history_backend_can_write_inside_git_metadata_or_the_worktree() {
    let (fx, mut paths) = project();
    let metadata = fx.root.join("metadata");
    let root = &paths.project_root;
    fx.git(
        root,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            metadata.to_str().unwrap(),
        ],
    );
    paths.fusor_dir = metadata.join("storage");
    refuses_snapshot(&paths);
    assert!(!paths.fusor_dir.exists());
    paths.fusor_dir = fx.fusor.clone();
    fx.git(root, &["commit", "--allow-empty", "-qm", "first"]);
    symlink(root, fx.fusor.join("repos")).unwrap();
    refuses_snapshot(&paths);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let e = entry.unwrap();
        let dest = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            fs::copy(e.path(), dest).unwrap();
        }
    }
}

#[test]
fn private_git_does_not_reopen_a_swapped_ancestor() {
    let (fx, paths) = project();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    let snap = source.take(Caps::default(), |_| true).unwrap();
    let h = source.repo().unwrap();
    let folders = fx.fusor.join("folders");
    let fake = paths
        .project_root
        .join(h.path().strip_prefix(&folders).unwrap());
    fs::create_dir(fake.parent().unwrap()).unwrap();
    copy_tree(h.path(), &fake);
    fs::rename(&folders, fx.fusor.join("moved")).unwrap();
    symlink(&paths.project_root, &folders).unwrap();
    let refs = fx.refs(&fake);
    let _ = h.pin("refs/fusor/swap", &snap.commit);
    assert_eq!(fx.refs(&fake), refs);
}

#[test]
fn unwritable_storage_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let (fx, paths) = project();
    let mut s = open(&paths, TrustState::Trusted).unwrap();
    let saved = fs::metadata(&fx.fusor).unwrap().permissions();
    fs::set_permissions(&fx.fusor, fs::Permissions::from_mode(0o500)).unwrap();
    let result = s.take(Caps::default(), |_| true);
    fs::set_permissions(&fx.fusor, saved).unwrap();
    // Root can still create files in a read-only directory.
    if !rustix::process::geteuid().is_root() {
        let e = result.unwrap_err().to_string();
        assert!(e.contains(fx.fusor.to_str().unwrap()), "{e}");
    }
}

#[test]
fn swapping_folders_during_sixty_captures_never_writes_into_the_project() {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use std::sync::mpsc;
    use std::time::Duration;
    fn stamps(path: &Path) -> BTreeMap<std::path::PathBuf, std::time::SystemTime> {
        let mut tree = BTreeMap::new();
        let meta = path.symlink_metadata().unwrap();
        tree.insert(path.to_owned(), meta.modified().unwrap());
        if meta.is_dir() {
            for child in fs::read_dir(path).unwrap() {
                tree.extend(stamps(&child.unwrap().path()));
            }
        }
        tree
    }

    let (fx, paths) = project();
    let root = &paths.project_root;
    fs::write(root.join("note"), "keep").unwrap();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    source.take(Caps::default(), |_| true).unwrap();
    let folders = fx.fusor.join("folders");
    let other = fx.fusor.join("switch");
    let real = source.repo().unwrap().path().to_owned();
    let fake = root.join(real.strip_prefix(&folders).unwrap());
    fs::create_dir(fake.parent().unwrap()).unwrap();
    copy_tree(&real, &fake);
    symlink(root, &other).unwrap();
    // Force rules scratch creation and a fresh object on each successful take.
    fs::write(root.join(".gitattributes"), "*.secret filter=private\n").unwrap();
    let mut before = stamps(root);
    let mut results = Vec::new();
    std::thread::scope(|scope| {
        let (stop, receiver) = mpsc::channel::<()>();
        let folders = &folders;
        let other = &other;
        let toggler = scope.spawn(move || {
            let swap = || renameat_with(CWD, folders, CWD, other, RenameFlags::EXCHANGE).unwrap();
            while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                swap();
                std::thread::sleep(Duration::from_micros(250));
                swap();
                std::thread::sleep(Duration::from_micros(500));
            }
        });
        for n in 0..60 {
            let note = root.join("note");
            fs::write(&note, format!("snapshot {n}")).unwrap();
            before.insert(note.clone(), note.metadata().unwrap().modified().unwrap());
            results.push(source.take(Caps::default(), |_| true));
        }
        drop(stop);
        toggler.join().unwrap();
    });
    assert_eq!(stamps(root), before);
    let refs = fx.refs(&real);
    for result in results {
        match result {
            Ok(s) => assert!(refs.contains(&format!("{} {}", s.commit, s.reference))),
            Err(e) => assert!(e.to_string().contains("storage"), "{e}"),
        }
    }
}

#[test]
fn placement_errors_identify_the_directory_without_exposing_a_known_value() {
    let (fx, mut paths) = project();
    let known = "known-private-directory";
    let scanner = Scanner::empty();
    scanner.learn("fixture", known);
    let new = |paths: &ConfigPaths| {
        SnapshotSource::new_with_env(
            paths,
            TrustState::Trusted,
            "redacted",
            &scanner,
            UserEnv::isolated(&fx.home),
        )
    };
    let missing = fx.root.join(known);
    paths.project_root = missing.clone();
    let err = new(&paths).err().unwrap().to_string();
    assert!(err.contains("project") && !err.contains(known), "{err}");
    paths.project_root = paths.cwd.clone();
    symlink("missing", &missing).unwrap();
    paths.fusor_dir = missing;
    let err = new(&paths).err().unwrap().to_string();
    assert!(err.contains("storage") && !err.contains(known), "{err}");
}

#[test]
fn failed_space_probes_name_the_unavailable_volume() {
    let (_fx, paths) = project();
    fs::create_dir(&paths.tasks_dir).unwrap();
    let mut source = open(&paths, TrustState::Trusted).unwrap();
    for volume in [&paths.fusor_dir, &paths.tasks_dir] {
        let err = source
            .take_with_space(
                Caps::default(),
                |_| true,
                |dir| {
                    if dir == volume {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    } else {
                        Ok(u64::MAX)
                    }
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains(volume.to_str().unwrap()), "{err}");
    }
}
