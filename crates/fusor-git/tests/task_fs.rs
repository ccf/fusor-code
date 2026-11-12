//! Harness writes under the tasks root: private directories and create-only files that refuse a
//! planted file or link (Rulings 71 and 76).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use fusor_git::task_fs::{create_private_dir, write_new};

fn mode(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn write_new_refuses_a_planted_symlink_or_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let task = create_private_dir(&root, "t1").unwrap();
    let notes = create_private_dir(&task, "notes").unwrap();

    // A link at the file's name: the target is never written.
    let target = root.join("x");
    fs::write(&target, "original").unwrap();
    symlink(&target, notes.join("log")).unwrap();
    assert!(write_new(&task, Path::new("notes/log"), b"planted").is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");

    // An existing file at the name: refused, not overwritten.
    fs::write(notes.join("log2"), "theirs").unwrap();
    assert!(write_new(&task, Path::new("notes/log2"), b"ours").is_err());
    assert_eq!(fs::read_to_string(notes.join("log2")).unwrap(), "theirs");

    // A link in place of a parent directory: refused, nothing written through it.
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, task.join("logs")).unwrap();
    assert!(write_new(&task, Path::new("logs/gate"), b"x").is_err());
    assert!(!elsewhere.join("gate").exists());

    // The top directory itself must not be a link.
    let link_task = root.join("link-task");
    symlink(&task, &link_task).unwrap();
    assert!(write_new(&link_task, Path::new("notes/new"), b"x").is_err());
    assert!(!notes.join("new").exists());

    // Paths that climb out are refused.
    assert!(write_new(&task, Path::new("../escape"), b"x").is_err());
    assert!(write_new(&task, Path::new("/abs"), b"x").is_err());
    assert!(!root.join("escape").exists());

    // A fresh name is written.
    write_new(&task, Path::new("notes/fresh"), b"ok").unwrap();
    assert_eq!(fs::read(notes.join("fresh")).unwrap(), b"ok");
}

#[test]
fn private_dirs_and_files_have_modes_0700_and_0600() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = create_private_dir(&root, "t1").unwrap();
    assert_eq!(dir, root.join("t1"));
    assert_eq!(mode(&dir), 0o700);
    write_new(&dir, Path::new("f"), b"x").unwrap();
    assert_eq!(mode(&dir.join("f")), 0o600);

    // An existing name, directory or link, is refused.
    assert!(create_private_dir(&root, "t1").is_err());
    symlink(&dir, root.join("l")).unwrap();
    assert!(create_private_dir(&root, "l").is_err());
    // A name with more than one component, or a symlinked parent, is refused.
    assert!(create_private_dir(&root, "a/b").is_err());
    assert!(create_private_dir(&root, "..").is_err());
    assert!(create_private_dir(&root.join("l"), "inner").is_err());
    assert!(!dir.join("inner").exists());
}
