//! Harness writes under the tasks root: private directories and create-only files that refuse a
//! planted file or link (Rulings 71 and 76).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use fusor_git::task_fs::{create_private_dir, write_new};

fn mode(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// A canonical tasks root under a fresh temp dir, and that temp dir.
fn root() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("tasks");
    fs::create_dir(&root).unwrap();
    (tmp, base, root)
}

#[test]
fn write_new_refuses_a_planted_symlink_or_file() {
    let (_tmp, base, root) = root();
    let task = create_private_dir(&root, &root, "t1").unwrap();
    let notes = create_private_dir(&root, &task, "notes").unwrap();

    // A link at the file's name: the target is never written.
    let target = base.join("x");
    fs::write(&target, "original").unwrap();
    symlink(&target, notes.join("log")).unwrap();
    assert!(write_new(&root, &task, Path::new("notes/log"), b"planted").is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");

    // An existing file at the name: refused, not overwritten.
    fs::write(notes.join("log2"), "theirs").unwrap();
    assert!(write_new(&root, &task, Path::new("notes/log2"), b"ours").is_err());
    assert_eq!(fs::read_to_string(notes.join("log2")).unwrap(), "theirs");

    // A link in place of a parent directory: refused, nothing written through it.
    let elsewhere = base.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, task.join("logs")).unwrap();
    assert!(write_new(&root, &task, Path::new("logs/gate"), b"x").is_err());
    assert!(!elsewhere.join("gate").exists());

    // The directory itself must not be a link.
    let link_task = root.join("link-task");
    symlink(&task, &link_task).unwrap();
    assert!(write_new(&root, &link_task, Path::new("notes/new"), b"x").is_err());
    assert!(!notes.join("new").exists());

    // Paths that climb out are refused.
    assert!(write_new(&root, &task, Path::new("../escape"), b"x").is_err());
    assert!(write_new(&root, &task, Path::new("/abs"), b"x").is_err());
    assert!(!root.join("escape").exists());

    // A fresh name is written.
    write_new(&root, &task, Path::new("notes/fresh"), b"ok").unwrap();
    assert_eq!(fs::read(notes.join("fresh")).unwrap(), b"ok");
}

#[test]
fn writes_refuse_a_link_anywhere_below_the_root() {
    let (_tmp, base, root) = root();
    let elsewhere = base.join("elsewhere");
    fs::create_dir_all(elsewhere.join("t1/notes")).unwrap();
    // `<root>/s1` is a link, two components before the final directory.
    symlink(&elsewhere, root.join("s1")).unwrap();
    let through = root.join("s1/t1");
    assert!(write_new(&root, &through, Path::new("notes/log"), b"x").is_err());
    assert!(create_private_dir(&root, &through, "work").is_err());
    assert!(!elsewhere.join("t1/notes/log").exists());
    assert!(!elsewhere.join("t1/work").exists());

    // A directory outside the root, or a root that is not canonical, is refused.
    assert!(write_new(&root, &elsewhere, Path::new("t1/notes/log"), b"x").is_err());
    assert!(create_private_dir(&root, &root.join("../elsewhere"), "w").is_err());
    let alias = base.join("alias");
    symlink(&root, &alias).unwrap();
    assert!(create_private_dir(&alias, &alias, "t9").is_err());
    assert!(!root.join("t9").exists() && !elsewhere.join("w").exists());
}

#[test]
fn private_dirs_and_files_have_modes_0700_and_0600() {
    let (_tmp, _base, root) = root();
    let dir = create_private_dir(&root, &root, "t1").unwrap();
    assert_eq!(dir, root.join("t1"));
    assert_eq!(mode(&dir), 0o700);
    write_new(&root, &dir, Path::new("f"), b"x").unwrap();
    assert_eq!(mode(&dir.join("f")), 0o600);

    // An existing name, directory or link, is refused.
    assert!(create_private_dir(&root, &root, "t1").is_err());
    symlink(&dir, root.join("l")).unwrap();
    assert!(create_private_dir(&root, &root, "l").is_err());
    // A name with more than one component, or a symlinked parent, is refused.
    assert!(create_private_dir(&root, &root, "a/b").is_err());
    assert!(create_private_dir(&root, &root, "..").is_err());
    assert!(create_private_dir(&root, &root.join("l"), "inner").is_err());
    assert!(!dir.join("inner").exists());
}
