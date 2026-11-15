//! Harness writes under the tasks root: private directories and create-only files that refuse a
//! planted file or link (Rulings 71 and 76).

use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use fusor_git::TasksRoot;
use fusor_git::task_fs::{
    RemoveStep, create_new, create_private_dir, open_read, read_dir_names, remove_tree,
    remove_tree_with_hook, write_new,
};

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

/// A directory outside the tasks root holding `keep`, with `sub/keep` below it.
fn outside(base: &Path, name: &str) -> PathBuf {
    let out = base.join(name);
    fs::create_dir_all(out.join("sub")).unwrap();
    fs::write(out.join("keep"), "keep").unwrap();
    fs::write(out.join("sub/keep"), "keep").unwrap();
    out
}

fn outside_intact(out: &Path) {
    assert_eq!(fs::read_to_string(out.join("keep")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(out.join("sub/keep")).unwrap(), "keep");
}

/// `t1/{f, .hidden, a/{g, b/{h, c/}}}` under `parent`.
fn tree(parent: &Path) -> PathBuf {
    let t = parent.join("t1");
    fs::create_dir_all(t.join("a/b/c")).unwrap();
    for f in ["f", ".hidden", "a/g", "a/b/h"] {
        fs::write(t.join(f), f).unwrap();
    }
    t
}

#[test]
fn remove_tree_removes_a_nested_tree() {
    let (_tmp, _base, root, rp) = root();
    let t1 = tree(&rp);
    fs::create_dir(rp.join("t2")).unwrap();
    fs::write(rp.join("t2/f"), "x").unwrap();
    remove_tree(&root, &rp, "t1").unwrap();
    assert!(fs::symlink_metadata(&t1).is_err(), "t1 left");
    assert_eq!(fs::read_to_string(rp.join("t2/f")).unwrap(), "x");

    // Below a nested parent, and a missing name is done already.
    let s = rp.join("s/.gates");
    fs::create_dir_all(&s).unwrap();
    let t1 = tree(&s);
    remove_tree(&root, &s, "t1").unwrap();
    assert!(fs::symlink_metadata(&t1).is_err());
    remove_tree(&root, &s, "t1").unwrap();
    // A plain file is removed as a file.
    fs::write(s.join("file"), "x").unwrap();
    remove_tree(&root, &s, "file").unwrap();
    assert!(fs::symlink_metadata(s.join("file")).is_err());
    // A missing parent is not done already.
    assert_eq!(
        remove_tree(&root, &rp.join("missing"), "t1")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    // Names that are not one plain component are refused.
    fs::create_dir_all(rp.join("t3/x")).unwrap();
    for bad in ["", ".", "..", "t3/x"] {
        assert!(remove_tree(&root, &rp, bad).is_err(), "{bad:?}");
    }
    assert!(rp.join("t3/x").is_dir());
    assert!(s.is_dir());

    // The listing reads the same directory.
    let mut names = read_dir_names(&root, &rp).unwrap();
    names.sort();
    assert_eq!(names, ["s", "t2", "t3"]);
}

#[test]
fn remove_tree_unlinks_a_link_without_following_it() {
    let (_tmp, base, root, rp) = root();
    let out = outside(&base, "out");
    let t1 = tree(&rp);
    // A link at every level the walk descends through, to a directory and to a file.
    symlink(&out, t1.join("l0")).unwrap();
    symlink(&out, t1.join("a/l1")).unwrap();
    symlink(&out, t1.join("a/b/l2")).unwrap();
    symlink(&out, t1.join("a/b/c/l3")).unwrap();
    symlink(out.join("keep"), t1.join("a/fl")).unwrap();
    // A dangling one.
    symlink(base.join("nowhere"), t1.join("a/b/dangling")).unwrap();
    let r = remove_tree(&root, &rp, "t1");
    outside_intact(&out);
    r.unwrap();
    assert!(fs::symlink_metadata(&t1).is_err(), "t1 left");

    // The name itself a link: the link goes, its target stays.
    symlink(&out, rp.join("t2")).unwrap();
    let r = remove_tree(&root, &rp, "t2");
    outside_intact(&out);
    r.unwrap();
    assert!(fs::symlink_metadata(rp.join("t2")).is_err());
}

#[test]
fn remove_tree_never_follows_a_link_planted_mid_walk() {
    // Review Focus 8. At each directory the walk opens, the directory is swapped for a link
    // to an outside directory just before it is opened, or just after it was emptied and
    // before it is removed. Nothing outside the run directory is removed.
    for at in ["t1", "t1/a", "t1/a/b", "t1/a/b/c"] {
        for step in [RemoveStep::Open, RemoveStep::RemoveDir] {
            let (_tmp, base, root, rp) = root();
            let out = outside(&base, "out");
            let gates = rp.join("s/.gates");
            fs::create_dir_all(&gates).unwrap();
            tree(&gates);
            let target = gates.join(at);
            let aside = base.join("aside");
            let fired = std::cell::Cell::new(false);
            let hook = |s: RemoveStep, p: &Path| {
                if s == step && p == target && !fired.replace(true) {
                    fs::rename(&target, &aside).unwrap();
                    symlink(&out, &target).unwrap();
                }
            };
            let r = remove_tree_with_hook(&root, &gates, "t1", &hook);
            assert!(fired.get(), "{at} {step:?}: the hook never fired");
            outside_intact(&out);
            assert_eq!(names(&out), ["keep", "sub"], "{at} {step:?}");
            // The link the swap left is never kept in place of the tree.
            assert!(
                r.is_ok() && fs::symlink_metadata(gates.join("t1")).is_err(),
                "{at} {step:?}: {r:?}"
            );
            assert!(gates.is_dir());
        }
    }

    // A parent component swapped for a link between two steps of the walk: refused, and
    // the same-named tree under the link's target is untouched.
    for at in ["s", "s/.gates"] {
        let (_tmp, base, root, rp) = root();
        let out = base.join("out");
        fs::create_dir_all(out.join(".gates")).unwrap();
        tree(&out.join(".gates"));
        tree(&out);
        let gates = rp.join("s/.gates");
        fs::create_dir_all(&gates).unwrap();
        tree(&gates);
        let target = rp.join(at);
        let fired = std::cell::Cell::new(false);
        let hook = |s: RemoveStep, p: &Path| {
            if s == RemoveStep::Open && p == target && !fired.replace(true) {
                fs::rename(&target, base.join("aside")).unwrap();
                let to = if at == "s" {
                    out.clone()
                } else {
                    out.join(".gates")
                };
                symlink(&to, &target).unwrap();
            }
        };
        let r = remove_tree_with_hook(&root, &gates, "t1", &hook);
        assert!(fired.get(), "{at}: the hook never fired");
        assert!(r.is_err(), "{at}: {r:?}");
        assert!(out.join(".gates/t1/a/b/h").is_file(), "{at}");
        assert!(out.join("t1/a/b/h").is_file(), "{at}");
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut n: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    n.sort();
    n
}

#[test]
fn remove_tree_refuses_a_linked_parent() {
    let (_tmp, base, root, rp) = root();
    let out = base.join("out");
    fs::create_dir_all(out.join(".gates")).unwrap();
    tree(&out.join(".gates"));
    // `<root>/s` a link, and `<root>/s2/.gates` a link: each level of the parent.
    symlink(&out, rp.join("s")).unwrap();
    fs::create_dir(rp.join("s2")).unwrap();
    symlink(out.join(".gates"), rp.join("s2/.gates")).unwrap();
    for parent in [rp.join("s/.gates"), rp.join("s2/.gates"), rp.join("s")] {
        let r = remove_tree(&root, &parent, "t1");
        let e = r.expect_err(&parent.display().to_string());
        assert!(e.to_string().contains("link"), "{e}");
        assert!(
            out.join(".gates/t1/a/b/h").is_file(),
            "{}",
            parent.display()
        );
    }
    // Listing through a link is refused too.
    assert!(read_dir_names(&root, &rp.join("s/.gates")).is_err());
    assert!(read_dir_names(&root, &rp.join("s2/.gates")).is_err());

    // A parent outside the root, or reached through `..` or a link to the root: refused.
    let alias = base.join("alias");
    symlink(&rp, &alias).unwrap();
    fs::create_dir(rp.join("s3")).unwrap();
    tree(&rp.join("s3"));
    for parent in [out.join(".gates"), rp.join("s3/../s3"), alias.join("s3")] {
        assert!(
            remove_tree(&root, &parent, "t1").is_err(),
            "{}",
            parent.display()
        );
    }
    assert!(out.join(".gates/t1/a/b/h").is_file());
    assert!(rp.join("s3/t1/a/b/h").is_file());
}

#[test]
fn tasks_root_open_refuses_a_swapped_path() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("p/tasks")).unwrap();
    fs::create_dir_all(base.join("other/tasks")).unwrap();
    let path = base.join("p/tasks");

    // Nothing swapped: opens.
    let root = TasksRoot::open_with_hook(&path, &|| {}).unwrap();
    assert_eq!(root.path(), path);

    // The root renamed away and another directory put in its place.
    let r = TasksRoot::open_with_hook(&path, &|| {
        fs::rename(&path, base.join("p/old")).unwrap();
        fs::create_dir(&path).unwrap();
    });
    assert!(r.is_err(), "a replaced root was opened");
    fs::remove_dir(&path).unwrap();
    fs::rename(base.join("p/old"), &path).unwrap();

    // The root replaced by a link.
    let r = TasksRoot::open_with_hook(&path, &|| {
        fs::rename(&path, base.join("p/old")).unwrap();
        symlink(base.join("other/tasks"), &path).unwrap();
    });
    assert!(r.is_err(), "a linked root was opened");
    fs::remove_file(&path).unwrap();
    fs::rename(base.join("p/old"), &path).unwrap();

    // A directory above it replaced by a link to a tree with the same shape.
    let r = TasksRoot::open_with_hook(&path, &|| {
        fs::rename(base.join("p"), base.join("p-old")).unwrap();
        symlink(base.join("other"), base.join("p")).unwrap();
    });
    assert!(r.is_err(), "a root under a swapped ancestor was opened");
}

/// A chain of `depth` nested directories, `name/a/a/...`, under `parent`.
fn deep_chain(parent: &Path, name: &str, depth: usize) {
    let mut leaf = parent.join(name);
    for _ in 1..depth {
        leaf.push("a");
    }
    fs::create_dir_all(&leaf).unwrap();
}

/// How deep the chains below are: deep enough that a walk of one call per level overflows
/// [`SMALL_STACK`], and shallow enough that the walk's one descriptor per level stays well
/// inside a descriptor limit of 256, with the harness's and other tests' own open.
const DEPTH: usize = 150;

/// A thread stack the heap-stacked walk needs a fraction of (it removes [`DEPTH`] on 16 KiB),
/// and on which the recursive walk it replaced, at about 0.9 KiB a level in a debug build,
/// overflowed past about 80 levels.
const SMALL_STACK: usize = 64 << 10;

#[test]
fn remove_tree_of_a_deep_chain_never_overflows_the_stack() {
    // A sidekick can nest its directories far deeper than a recursive walk can follow on a
    // tokio thread's 2 MiB stack, and an overflow aborts the process. The walk's depth must
    // not touch the thread's stack at all: a chain of `DEPTH` is removed on `SMALL_STACK`,
    // which a walk of one call per level overflows.
    let (_tmp, _base, root, rp) = root();
    deep_chain(&rp, "t1", DEPTH);
    let r = std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || remove_tree(&root, &rp, "t1").map(|()| rp))
        .unwrap()
        .join()
        .expect("the removal panicked");
    let rp = r.unwrap();
    assert!(fs::symlink_metadata(rp.join("t1")).is_err(), "t1 left");
}

/// Set in the child process [`remove_tree_deeper_than_the_descriptor_limit_is_an_error`]
/// runs itself in.
const LOW_LIMIT_CHILD: &str = "FUSOR_TASK_FS_LOW_LIMIT_CHILD";

#[test]
fn remove_tree_deeper_than_the_descriptor_limit_is_an_error() {
    // The walk holds one descriptor per level, so a tree nested deeper than the descriptor
    // limit cannot be removed in one pass: that is an error, never a crash, and the
    // descriptors the walk held are closed again. The limit is lowered in a child process,
    // the test re-run alone, so no test running alongside sees it.
    if std::env::var_os(LOW_LIMIT_CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "remove_tree_deeper_than_the_descriptor_limit_is_an_error",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(LOW_LIMIT_CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("1 passed"), "the child ran no test: {text}");
        return;
    }
    let (_tmp, _base, root, rp) = root();
    deep_chain(&rp, "t1", DEPTH);
    let soft = 64;
    let lim = libc::rlimit {
        rlim_cur: soft,
        rlim_max: libc::RLIM_INFINITY,
    };
    let mut old = lim;
    // SAFETY: both pointers are to live `rlimit`s.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut old), 0);
        let lim = libc::rlimit {
            rlim_max: old.rlim_max,
            ..lim
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &lim), 0);
    }
    let r = remove_tree(&root, &rp, "t1");
    // Every descriptor the walk opened was closed: most of the lowered limit opens again.
    let held: io::Result<Vec<_>> = (0..soft - 16).map(|_| fs::File::open(&rp)).collect();
    // SAFETY: as above.
    unsafe { assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &old), 0) };
    assert_eq!(r.unwrap_err().raw_os_error(), Some(libc::EMFILE));
    held.expect("the failed walk left descriptors open");
    assert!(
        rp.join("t1").exists(),
        "the chain is left for the next pass"
    );
    remove_tree(&root, &rp, "t1").unwrap();
}

#[test]
fn remove_tree_that_cannot_finish_is_an_error() {
    // A file that cannot be unlinked (its directory is mode 0500), and a directory that
    // cannot be opened (mode 000), met below the name or as the name itself: the removal
    // reports it, never `Ok`.
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root removes through any mode");
        return;
    }
    let (_tmp, _base, root, rp) = root();
    for (sub, m) in [("ro", 0o500), ("shut", 0o000)] {
        let t = rp.join(sub);
        fs::create_dir_all(t.join("d")).unwrap();
        fs::write(t.join("d/f"), "x").unwrap();
        fs::set_permissions(t.join("d"), fs::Permissions::from_mode(m)).unwrap();
        let below = remove_tree(&root, &rp, sub);
        let named = remove_tree(&root, &t, "d");
        fs::set_permissions(t.join("d"), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            below.is_err(),
            "{sub}: a removal that did not finish was Ok"
        );
        assert!(
            named.is_err(),
            "{sub}/d: a removal that did not finish was Ok"
        );
        assert!(t.join("d/f").exists(), "{sub}");
    }
}
