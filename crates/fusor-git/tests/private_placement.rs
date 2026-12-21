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
