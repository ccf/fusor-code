//! Harness writes under the tasks root: private directories and create-only files that refuse a
//! planted file or link (Rulings 71 and 76).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use fusor_git::TasksRoot;
use fusor_git::task_fs::{create_new, create_private_dir, open_read, write_new};

fn mode(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// A tasks root under a fresh temp dir, the canonical temp dir, and the root's path.
fn root() -> (tempfile::TempDir, PathBuf, TasksRoot, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir(base.join("tasks")).unwrap();
    let root = TasksRoot::open(&base.join("tasks")).unwrap();
    let path = root.path().to_path_buf();
    (tmp, base, root, path)
}

#[test]
fn write_new_refuses_a_planted_symlink_or_file() {
    let (_tmp, base, root, rp) = root();
    let task = create_private_dir(&root, &rp, "t1").unwrap();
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
    let link_task = rp.join("link-task");
    symlink(&task, &link_task).unwrap();
    assert!(write_new(&root, &link_task, Path::new("notes/new"), b"x").is_err());
    assert!(!notes.join("new").exists());

    // Paths that climb out are refused.
    assert!(write_new(&root, &task, Path::new("../escape"), b"x").is_err());
    assert!(write_new(&root, &task, Path::new("/abs"), b"x").is_err());
    assert!(!rp.join("escape").exists());

    // A fresh name is written.
    write_new(&root, &task, Path::new("notes/fresh"), b"ok").unwrap();
    assert_eq!(fs::read(notes.join("fresh")).unwrap(), b"ok");
}

#[test]
fn writes_refuse_a_link_anywhere_below_the_root() {
    let (_tmp, base, root, rp) = root();
    let elsewhere = base.join("elsewhere");
    fs::create_dir_all(elsewhere.join("t1/notes")).unwrap();
    // `<root>/s1` is a link, two components before the final directory.
    symlink(&elsewhere, rp.join("s1")).unwrap();
    let through = rp.join("s1/t1");
    assert!(write_new(&root, &through, Path::new("notes/log"), b"x").is_err());
    assert!(create_private_dir(&root, &through, "work").is_err());
    assert!(!elsewhere.join("t1/notes/log").exists());
    assert!(!elsewhere.join("t1/work").exists());

    // A directory outside the root, or named through a link to the root, is refused.
    assert!(write_new(&root, &elsewhere, Path::new("t1/notes/log"), b"x").is_err());
    assert!(create_private_dir(&root, &rp.join("../elsewhere"), "w").is_err());
    let alias = base.join("alias");
    symlink(&rp, &alias).unwrap();
    assert!(create_private_dir(&root, &alias, "t9").is_err());
    assert!(!rp.join("t9").exists() && !elsewhere.join("w").exists());
}

#[test]
fn private_dirs_and_files_have_modes_0700_and_0600() {
    let (_tmp, _base, root, rp) = root();
    let dir = create_private_dir(&root, &rp, "t1").unwrap();
    assert_eq!(dir, rp.join("t1"));
    assert_eq!(mode(&dir), 0o700);
    write_new(&root, &dir, Path::new("f"), b"x").unwrap();
    assert_eq!(mode(&dir.join("f")), 0o600);

    // An existing name, directory or link, is refused.
    assert!(create_private_dir(&root, &rp, "t1").is_err());
    symlink(&dir, rp.join("l")).unwrap();
    assert!(create_private_dir(&root, &rp, "l").is_err());
    // A name with more than one component, or a symlinked parent, is refused.
    assert!(create_private_dir(&root, &rp, "a/b").is_err());
    assert!(create_private_dir(&root, &rp, "..").is_err());
    assert!(create_private_dir(&root, &rp.join("l"), "inner").is_err());
    assert!(!dir.join("inner").exists());
}

#[test]
fn tasks_root_is_canonical_under_a_linked_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("real/tasks")).unwrap();
    symlink(base.join("real"), base.join("link")).unwrap();
    let configured = base.join("link/tasks");

    let root = TasksRoot::open(&configured).unwrap();
    assert_eq!(root.path(), base.join("real/tasks"));
    // Paths built from the root work; the configured, linked form is refused.
    let t1 = create_private_dir(&root, root.path(), "t1").unwrap();
    write_new(&root, &t1, Path::new("f"), b"x").unwrap();
    assert!(create_private_dir(&root, &configured, "t2").is_err());
    assert!(!base.join("real/tasks/t2").exists());

    // Not a directory, or missing: refused.
    fs::write(base.join("file"), "").unwrap();
    assert!(TasksRoot::open(&base.join("file")).is_err());
    assert!(TasksRoot::open(&base.join("missing")).is_err());
}

#[test]
fn create_new_returns_the_file_it_made_and_refuses_a_planted_one() {
    use std::io::{Read, Seek, Write};
    use std::os::unix::fs::MetadataExt;

    let (_tmp, base, root, rp) = root();
    let task = create_private_dir(&root, &rp, "t1").unwrap();
    let mut f = create_new(&root, &task, Path::new("mark")).unwrap();
    f.write_all(b"s/t1").unwrap();
    f.rewind().unwrap();
    let mut back = String::new();
    f.read_to_string(&mut back).unwrap();
    assert_eq!(back, "s/t1");
    let (held, named) = (
        f.metadata().unwrap(),
        fs::metadata(task.join("mark")).unwrap(),
    );
    assert_eq!((held.dev(), held.ino()), (named.dev(), named.ino()));
    assert_eq!(mode(&task.join("mark")), 0o600);

    assert!(create_new(&root, &task, Path::new("mark")).is_err());
    symlink(base.join("x"), task.join("link")).unwrap();
    assert!(create_new(&root, &task, Path::new("link")).is_err());
    assert!(!base.join("x").exists());
}

#[test]
fn open_read_opens_read_only_and_refuses_a_link() {
    use std::io::{Read, Write};

    let (_tmp, base, root, rp) = root();
    let task = create_private_dir(&root, &rp, "t1").unwrap();
    write_new(&root, &task, Path::new("mark"), b"s/t1").unwrap();
    let mut f = open_read(&root, &task, Path::new("mark")).unwrap();
    let mut back = String::new();
    f.read_to_string(&mut back).unwrap();
    assert_eq!(back, "s/t1");
    assert!(f.write_all(b"x").is_err(), "opened for writing");

    fs::write(base.join("x"), "theirs").unwrap();
    symlink(base.join("x"), task.join("link")).unwrap();
    assert!(open_read(&root, &task, Path::new("link")).is_err());
}
