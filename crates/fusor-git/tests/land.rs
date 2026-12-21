//! Snapshots of the user's tree and file-level landing (Rulings 26, 30, 33, 48, 61, 74 and 90),
//! against real git and throwaway user repos with a fixture `HOME`. Crash points are simulated
//! with `apply_with_hooks`: a hook that panics stops the landing where it stands, as a killed
//! process would, and the test then looks at what was left.

mod common;

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use common::Fixture;
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::land::{
    self, LandError, LandHooks, LandPlan, Landed, Settle, Settled, Stage, StageStatus,
};
use fusor_git::snapshot::{self, Snapshot};
use fusor_git::{Caps, CaptureError, HarnessRepo, LandingLock, UserRepo};
use fusor_protocol::journal::{BranchState, FileChange, LandingId};
use fusor_protocol::task::{Flag, GitSha};

const FILE: u32 = 0o100644;
const EXEC: u32 = 0o100755;
const LINK: u32 = 0o120000;
/// The file whose stage slot the crash tests read.
const SLOT_FILE: &str = "a.txt";

struct Env {
    fx: Fixture,
    dir: PathBuf,
    user: UserRepo,
    h: HarnessRepo,
    lock: LandingLock,
    n: Cell<u32>,
}

/// A user repo holding `README.md`, `src/lib.rs` and `files` (`(path, mode, bytes)`, with
/// `LINK` for a symlink whose bytes are its target), committed, and its harness repo.
fn setup_with(files: &[(&str, u32, &[u8])], init_args: &[&str]) -> Env {
    let fx = Fixture::new();
    let dir = fx.user_repo_with("u", init_args);
    for (path, mode, data) in files {
        put(&dir, path, *mode, data);
    }
    fx.git(&dir, &["add", "-A", "-f"]);
    fx.git(&dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let user = fx.discover(&dir);
    let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    Env {
        fx,
        dir,
        user,
        h,
        lock,
        n: Cell::new(0),
    }
}

fn setup(files: &[(&str, u32, &[u8])]) -> Env {
    setup_with(files, &[])
}

/// Writes `data` at `root/path` with `mode`, making parents.
fn put(root: &Path, path: &str, mode: u32, data: &[u8]) {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    if mode == LINK {
        symlink(OsStr::from_bytes(data), &p).unwrap();
    } else {
        fs::write(&p, data).unwrap();
        let perm = if mode == EXEC { 0o755 } else { 0o644 };
        fs::set_permissions(&p, fs::Permissions::from_mode(perm)).unwrap();
    }
}

impl Env {
    /// The session's `.fusorignore` matcher, read afresh.
    fn ignore(&self) -> SessionIgnore {
        SessionIgnore::load(&self.dir, &self.fx.fusor, None, None).unwrap()
    }

    fn snapshot(&self) -> Snapshot {
        self.try_snapshot().unwrap()
    }

    fn try_snapshot(&self) -> Result<Snapshot, CaptureError> {
        let n = self.n.get() + 1;
        self.n.set(n);
        snapshot::take(
            &self.h,
            &self.user,
            &self.lock,
            &format!("refs/fusor/snapshot/s1/{n}"),
            Caps::default(),
            &self.ignore(),
        )
    }

    /// A commit in the harness repo on `parent` that writes each `(path, mode, Some(bytes))`
    /// and deletes each `(path, _, None)`: the merged work a landing brings in.
    fn theirs(&self, parent: &GitSha, files: &[(&str, u32, Option<&[u8]>)]) -> GitSha {
        let n = self.n.get() + 1;
        self.n.set(n);
        let name = format!("refs/fusor/test/{n}");
        let mut s = format!(
            "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {parent}\n"
        )
        .into_bytes();
        for (path, mode, data) in files {
            match data {
                Some(d) => {
                    s.extend_from_slice(
                        format!("M {mode:o} inline {path}\ndata {}\n", d.len()).as_bytes(),
                    );
                    s.extend_from_slice(d);
                    s.push(b'\n');
                }
                None => s.extend_from_slice(format!("D {path}\n").as_bytes()),
            }
        }
        self.h.fast_import(&s).unwrap();
        self.h.resolve(&name).unwrap().unwrap()
    }

    /// `(mode, object)` for `bytes` as a blob in the harness repo.
    fn side(&self, mode: u32, bytes: &[u8]) -> Option<(u32, String)> {
        Some((mode, self.h.hash_blob(bytes).unwrap().to_string()))
    }

    fn change(
        &self,
        path: &str,
        before: Option<(u32, &[u8])>,
        after: Option<(u32, &[u8])>,
    ) -> FileChange {
        FileChange {
            path: path.into(),
            before: before.and_then(|(m, b)| self.side(m, b)),
            after: after.and_then(|(m, b)| self.side(m, b)),
        }
    }

    fn stage(&self) -> Stage {
        Stage {
            path: land::stage_dir(&self.dir, "9f3c2a71d0e4", LandingId(1)),
            nonce: "nonce-1".into(),
        }
    }

    fn branch(&self) -> BranchState {
        self.user.branch().unwrap()
    }

    fn apply(&self, files: &[FileChange]) -> Result<Landed, LandError> {
        land::apply(
            &self.user,
            &self.h,
            &self.lock,
            files,
            &self.stage(),
            &self.branch(),
        )
    }

    fn apply_hooked(&self, files: &[FileChange], hooks: &LandHooks) -> Result<Landed, LandError> {
        land::apply_with_hooks(
            &self.user,
            &self.h,
            &self.lock,
            files,
            &self.stage(),
            &self.branch(),
            hooks,
        )
    }

    /// Runs `apply_with_hooks` where one hook panics, as a killed process stops, and returns
    /// once it has stopped.
    fn apply_crashing(&self, files: &[FileChange], hooks: &LandHooks) {
        let r = catch_unwind(AssertUnwindSafe(|| self.apply_hooked(files, hooks)));
        assert!(r.is_err(), "the landing did not stop at the crash hook");
    }

    fn settle(&self, files: &[FileChange]) -> Settled {
        land::settle(&self.dir, &self.h, &self.lock, files, &self.stage())
    }

    fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.dir.join(path)).unwrap()
    }

    fn exists(&self, path: &str) -> bool {
        self.dir.join(path).symlink_metadata().is_ok()
    }

    fn stage_exists(&self) -> bool {
        self.stage().path.symlink_metadata().is_ok()
    }

    /// Every path under the user's tree except `.git`, with its bytes (or link target, or
    /// `None` for a directory) and permission bits.
    fn tree_state(&self) -> Vec<(PathBuf, Option<Vec<u8>>, u32)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>, u32)>) {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            names.sort();
            for p in names {
                if p.file_name() == Some(OsStr::new(".git")) {
                    continue;
                }
                let md = p.symlink_metadata().unwrap();
                let rel = p.strip_prefix(root).unwrap().to_path_buf();
                if md.file_type().is_symlink() {
                    let t = fs::read_link(&p).unwrap();
                    out.push((rel, Some(t.as_os_str().as_bytes().to_vec()), md.mode()));
                } else if md.is_dir() {
                    out.push((rel, None, md.mode()));
                    walk(root, &p, out);
                } else {
                    out.push((rel, Some(fs::read(&p).unwrap()), md.mode()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir, &self.dir, &mut out);
        out
    }

    /// The user tree's paths at `tree` in the harness repo: `path -> (mode, object)`.
    fn tree(&self, tree: &GitSha) -> Vec<(PathBuf, u32, String)> {
        self.h
            .ls_tree(tree)
            .unwrap()
            .into_iter()
            .map(|e| (e.path, e.mode, e.sha.to_string()))
            .collect()
    }

    fn head(&self) -> GitSha {
        self.fx.head(&self.dir)
    }
}

fn paths(v: &[&str]) -> Vec<PathBuf> {
    v.iter().map(PathBuf::from).collect()
}

fn mode_of(p: &Path) -> u32 {
    p.symlink_metadata().unwrap().mode() & 0o777
}

/// A hook that fails `pred`'s matching call with `err` and passes every other one.
type Hook<'a, T> = Option<Box<dyn Fn(&T) -> std::io::Result<()> + 'a>>;

/// Fails `pred`'s matching call with `err`, passing every other one.
fn fail_on<'a, T: ?Sized + 'a>(
    pred: impl Fn(&T) -> bool + 'a,
    err: impl Fn() -> std::io::Error + 'a,
) -> Hook<'a, T> {
    Some(Box::new(
        move |x: &T| if pred(x) { Err(err()) } else { Ok(()) },
    ))
}

// ---------------------------------------------------------------------------------------------
// Snapshots

#[test]
fn snapshot_takes_dirty_tree_without_touching_index() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let index = env.dir.join(".git/index");
    let (bytes, mtime) = (
        fs::read(&index).unwrap(),
        fs::metadata(&index).unwrap().modified().unwrap(),
    );
    put(&env.dir, "a.txt", FILE, b"edited\n");
    put(&env.dir, "new/b.txt", EXEC, b"b\n");
    fs::remove_file(env.dir.join("README.md")).unwrap();

    let snap = env.snapshot();
    let tree = env.tree(&snap.tree);
    let get = |p: &str| tree.iter().find(|(q, ..)| q == Path::new(p)).cloned();
    assert_eq!(
        get("a.txt").unwrap().2,
        env.h.hash_blob(b"edited\n").unwrap().to_string()
    );
    assert_eq!(get("new/b.txt").unwrap().1, EXEC);
    assert!(get("README.md").is_none());
    assert_eq!(
        env.h.resolve(&format!("{}^", snap.commit)).unwrap(),
        Some(env.head())
    );

    assert_eq!(fs::read(&index).unwrap(), bytes, "the user's index changed");
    assert_eq!(fs::metadata(&index).unwrap().modified().unwrap(), mtime);
}

#[test]
fn snapshot_refuses_untracked_dotenv() {
    let env = setup(&[]);
    put(&env.dir, ".env", FILE, b"SECRET=1\n");
    let snap = env.snapshot();
    assert!(
        env.tree(&snap.tree)
            .iter()
            .all(|(p, ..)| p != Path::new(".env"))
    );
    assert!(
        snap.flags.contains(&Flag::SecretName {
            path: ".env".into()
        }),
        "{:?}",
        snap.flags
    );
}

#[test]
fn snapshot_after_user_commit_mid_session_succeeds() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let first = env.snapshot();
    assert_eq!(
        env.h.resolve(&format!("{}^", first.commit)).unwrap(),
        Some(env.head())
    );
    // The user commits after the session opened; the next snapshot builds on that commit.
    let new_head = env.fx.commit(&env.dir, "a.txt", "committed\n");
    put(&env.dir, "a.txt", FILE, b"dirty again\n");
    let snap = env.snapshot();
    assert_eq!(
        env.h.resolve(&format!("{}^", snap.commit)).unwrap(),
        Some(new_head)
    );
    let a = env
        .tree(&snap.tree)
        .into_iter()
        .find(|(p, ..)| p == Path::new("a.txt"))
        .unwrap();
    assert_eq!(a.2, env.h.hash_blob(b"dirty again\n").unwrap().to_string());
}

#[test]
fn filtered_paths_keep_head_blob_in_snapshot() {
    let env = setup(&[
        (".gitattributes", FILE, b"*.bin filter=fake\n"),
        ("a.bin", FILE, b"stored\n"),
    ]);
    // The filter is configured only now, so committing the fixture never ran it either.
    let marker = env.fx.root.join("filter-ran");
    let script = env.fx.root.join("clean.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    env.fx.global_config(&format!(
        "[filter \"fake\"]\n\tclean = {}\n\tsmudge = {}\n",
        script.display(),
        script.display()
    ));
    let head_blob = env.h.hash_blob(b"stored\n").unwrap().to_string();
    put(&env.dir, "a.bin", FILE, b"edited\n");

    let snap = env.snapshot();
    let a = env
        .tree(&snap.tree)
        .into_iter()
        .find(|(p, ..)| p == Path::new("a.bin"))
        .unwrap();
    assert_eq!(a.2, head_blob, "the filtered path did not keep HEAD's blob");
    assert!(
        snap.flags
            .iter()
            .any(|f| matches!(f, Flag::Filtered { path, .. } if path == Path::new("a.bin"))),
        "{:?}",
        snap.flags
    );
    assert!(!marker.exists(), "the filter ran");
}

#[test]
fn snapshot_excludes_landing_temp_files() {
    let env = setup(&[]);
    let stage = land::stage_dir(&env.dir, "9f3c2a71d0e4", LandingId(3));
    assert_eq!(stage, env.dir.join(".fusor-9f3c2a71d0e4-L3.stage"));
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("0"), b"temp\n").unwrap();
    fs::write(stage.join(".owner"), b"n").unwrap();
    let snap = env.snapshot();
    let names: Vec<_> = env.tree(&snap.tree).into_iter().map(|(p, ..)| p).collect();
    assert!(
        names
            .iter()
            .all(|p| !p.starts_with(".fusor-9f3c2a71d0e4-L3.stage")),
        "{names:?}"
    );
    assert!(snap.flags.is_empty(), "{:?}", snap.flags);
}

// ---------------------------------------------------------------------------------------------
// Plans and landing

#[test]
fn land_apply_writes_changes_deletes_and_modes() {
    let env = setup(&[
        ("a.txt", FILE, b"a\n"),
        ("gone.txt", FILE, b"gone\n"),
        ("run.sh", FILE, b"#!/bin/sh\n"),
        ("old/only.txt", FILE, b"only\n"),
    ]);
    let ours = env.snapshot();
    let base = env.head();
    let theirs = env.theirs(
        &base,
        &[
            ("a.txt", FILE, Some(b"a changed\n")),
            ("gone.txt", FILE, None),
            ("old/only.txt", FILE, None),
            ("run.sh", EXEC, Some(b"#!/bin/sh\n")),
            ("new/deep/b.txt", FILE, Some(b"b\n")),
            ("link", LINK, Some(b"a.txt")),
        ],
    );
    let LandPlan::Clean { files } = land::plan(&env.h, &env.user, &ours, &base, &theirs).unwrap()
    else {
        panic!("expected a clean plan");
    };
    assert_eq!(files.len(), 6, "{files:?}");
    env.apply(&files).unwrap();

    assert_eq!(env.read("a.txt"), b"a changed\n");
    assert!(!env.exists("gone.txt"));
    assert!(!env.exists("old"), "the emptied directory was left");
    assert_eq!(mode_of(&env.dir.join("run.sh")) & 0o100, 0o100);
    assert_eq!(env.read("new/deep/b.txt"), b"b\n");
    assert_eq!(
        fs::read_link(env.dir.join("link")).unwrap(),
        Path::new("a.txt")
    );
    assert!(!env.stage_exists());
    // The tree now snapshots to the merged tree.
    let after = env.snapshot();
    let merged = env
        .h
        .resolve(&format!("{theirs}^{{tree}}"))
        .unwrap()
        .unwrap();
    assert_eq!(after.tree, merged);
}

#[test]
fn edit_between_snapshot_and_write_is_tree_moved() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("b.txt", FILE, b"b\n")]);
    let ours = env.snapshot();
    let base = env.head();
    let theirs = env.theirs(
        &base,
        &[
            ("a.txt", FILE, Some(b"theirs\n")),
            ("b.txt", FILE, Some(b"b2\n")),
        ],
    );
    let LandPlan::Clean { files } = land::plan(&env.h, &env.user, &ours, &base, &theirs).unwrap()
    else {
        panic!("expected a clean plan");
    };
    // The user edits a.txt after the landing's snapshot.
    put(&env.dir, "a.txt", FILE, b"user edit\n");
    let before = env.tree_state();
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["a.txt"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"user edit\n");
    assert_eq!(env.tree_state(), before, "something was written");
}

#[test]
fn edit_after_temps_are_written_is_tree_moved() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        after_temps: Some(Box::new(move || {
            // Same size, so only the hash can tell.
            fs::write(dir.join("b.txt"), b"B\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["b.txt"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"a\n");
    assert_eq!(env.read("b.txt"), b"B\n");
    assert!(!env.stage_exists(), "a temp was left");
}

#[test]
fn rename_failure_mid_landing_is_partial() {
    let env = setup(&[
        ("f1", FILE, b"1\n"),
        ("f2", FILE, b"2\n"),
        ("f3", FILE, b"3\n"),
    ]);
    let files = vec![
        env.change("f1", Some((FILE, b"1\n")), Some((FILE, b"one\n"))),
        env.change("f2", Some((FILE, b"2\n")), Some((FILE, b"two\n"))),
        env.change("f3", Some((FILE, b"3\n")), Some((FILE, b"three\n"))),
    ];
    let hooks = LandHooks {
        before_rename: fail_on(
            |p: &Path| p == Path::new("f2"),
            || std::io::Error::other("injected"),
        ),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Partial { renamed, error }) => {
            assert_eq!(renamed, paths(&["f1"]));
            assert!(error.to_string().contains("injected"), "{error}");
        }
        other => panic!("expected Partial, got {other:?}"),
    }
    assert_eq!(env.read("f1"), b"one\n");
    assert_eq!(env.read("f2"), b"2\n");
    assert!(!env.stage_exists(), "a temp was left");
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(files[1..].to_vec()));
    assert_eq!(settled.stage, StageStatus::Absent);
}

#[test]
fn edit_just_before_its_own_rename_is_never_overwritten() {
    // Each target is checked again right before its rename (Ruling 74), so an edit after the
    // verify step still stops the landing there.
    let env = setup(&[("f1", FILE, b"1\n"), ("f2", FILE, b"2\n")]);
    let files = vec![
        env.change("f1", Some((FILE, b"1\n")), Some((FILE, b"one\n"))),
        env.change("f2", Some((FILE, b"2\n")), Some((FILE, b"two\n"))),
    ];
    for (target, expect_partial) in [("f1", false), ("f2", true)] {
        let dir = env.dir.clone();
        let hooks = LandHooks {
            before_rename: Some(Box::new(move |p: &Path| {
                if p == Path::new(target) {
                    fs::write(dir.join(target), b"user\n")?;
                }
                Ok(())
            })),
            ..LandHooks::default()
        };
        match (env.apply_hooked(&files, &hooks), expect_partial) {
            (Err(LandError::Moved { paths: p, .. }), false) => assert_eq!(p, paths(&["f1"])),
            (Err(LandError::Partial { renamed, .. }), true) => assert_eq!(renamed, paths(&["f1"])),
            (other, _) => panic!("{target}: got {other:?}"),
        }
        assert_eq!(env.read(target), b"user\n", "{target} was overwritten");
        assert!(!env.stage_exists());
        // Back to `before` for the next round.
        put(&env.dir, "f1", FILE, b"1\n");
        put(&env.dir, "f2", FILE, b"2\n");
    }
}

#[test]
fn edit_just_before_its_unlink_is_never_deleted() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        before_unlink: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("gone"), b"kept\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["gone"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("gone"), b"kept\n");
    assert!(!env.stage_exists());
}

#[test]
fn land_apply_writes_no_conflict_markers() {
    let env = setup(&[("a.txt", FILE, b"1\n2\n3\n"), ("b.txt", FILE, b"b\n")]);
    put(&env.dir, "a.txt", FILE, b"1\nuser\n3\n");
    let ours = env.snapshot();
    let base = env.head();
    let theirs = env.theirs(
        &base,
        &[
            ("a.txt", FILE, Some(b"1\ntask\n3\n")),
            ("b.txt", FILE, Some(b"b2\n")),
        ],
    );
    let before = env.tree_state();
    let plan = land::plan(&env.h, &env.user, &ours, &base, &theirs).unwrap();
    assert_eq!(
        plan,
        LandPlan::TreeMoved {
            paths: paths(&["a.txt"])
        }
    );
    assert_eq!(env.tree_state(), before);
    for (path, data, _) in env.tree_state() {
        if let Some(d) = data {
            assert!(
                !d.windows(7).any(|w| w == b"<<<<<<<"),
                "{} holds a marker",
                path.display()
            );
        }
    }
}

#[test]
fn landing_never_writes_through_symlinked_parent() {
    let env = setup(&[(".gitignore", FILE, b"target\n")]);
    let elsewhere = env.fx.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, env.dir.join("target")).unwrap();
    let files = vec![
        env.change("ok.txt", None, Some((FILE, b"ok\n"))),
        env.change("target/x", None, Some((FILE, b"x\n"))),
    ];
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["target/x"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(
        fs::read_dir(&elsewhere).unwrap().count(),
        0,
        "wrote through the link"
    );
    assert!(!env.exists("ok.txt"));
    assert!(!env.stage_exists());
}

#[test]
fn failed_write_leaves_no_temp_files() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", None, Some((FILE, b"b\n"))),
        env.change("c.txt", None, Some((FILE, b"c\n"))),
    ];
    let before = env.tree_state();
    let hooks = LandHooks {
        before_temp: fail_on(
            |i: &usize| *i == 1,
            || std::io::Error::from_raw_os_error(libc::ENOSPC),
        ),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Io(e)) => assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{e}"),
        other => panic!("expected Io, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
    assert!(!env.stage_exists());
}

#[test]
fn target_on_another_filesystem_fails_before_any_rename() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("sub/s.txt", FILE, b"s\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("sub/new/x.txt", None, Some((FILE, b"x\n"))),
    ];
    let before = env.tree_state();
    let seen = RefCell::new(Vec::new());
    let hooks = LandHooks {
        st_dev: Some(Box::new(|p: &Path, dev: u64| {
            seen.borrow_mut().push(p.to_path_buf());
            if p == Path::new("sub") { dev + 1 } else { dev }
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Io(e)) => {
            assert_eq!(e.kind(), std::io::ErrorKind::CrossesDevices, "{e}");
            assert!(e.to_string().contains("sub/new/x.txt"), "{e}");
        }
        other => panic!("expected Io(EXDEV), got {other:?}"),
    }
    // The nearest existing ancestor of sub/new/x.txt is sub.
    assert!(
        seen.borrow().contains(&PathBuf::from("sub")),
        "{:?}",
        seen.borrow()
    );
    assert_eq!(env.tree_state(), before);
    assert!(!env.stage_exists());
}

/// Whether `dir`'s filesystem folds case.
fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe");
    fs::write(&probe, b"").unwrap();
    let folded = dir.join("caseprobe").exists();
    fs::remove_file(probe).unwrap();
    folded
}

#[test]
fn case_only_rename_lands_on_a_case_insensitive_fs() {
    let env = setup(&[("Foo.rs", FILE, b"old\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![
        env.change("Foo.rs", Some((FILE, b"old\n")), None),
        env.change("foo.rs", None, Some((FILE, b"new\n"))),
    ];
    env.apply(&files).unwrap();
    let names: Vec<_> = fs::read_dir(&env.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.eq_ignore_ascii_case("foo.rs"))
        .collect();
    assert_eq!(names, vec![OsStr::new("foo.rs").to_owned()]);
    assert_eq!(env.read("foo.rs"), b"new\n");
    assert!(!env.stage_exists());
}

#[test]
fn file_replaced_by_a_directory_lands() {
    let env = setup(&[("x", FILE, b"file\n")]);
    let files = vec![
        env.change("x", Some((FILE, b"file\n")), None),
        env.change("x/y", None, Some((FILE, b"y\n"))),
    ];
    env.apply(&files).unwrap();
    assert!(env.dir.join("x").is_dir());
    assert_eq!(env.read("x/y"), b"y\n");
    assert!(!env.stage_exists());
}

#[test]
fn directory_replaced_by_a_file_lands() {
    let env = setup(&[("x/y", FILE, b"y\n")]);
    let files = vec![
        env.change("x/y", Some((FILE, b"y\n")), None),
        env.change("x", None, Some((FILE, b"file\n"))),
    ];
    env.apply(&files).unwrap();
    assert!(env.dir.join("x").is_file());
    assert_eq!(env.read("x"), b"file\n");
    assert!(!env.stage_exists());
}

#[test]
fn directory_with_unplanned_content_is_not_replaced() {
    let env = setup(&[("x/y", FILE, b"y\n")]);
    put(&env.dir, "x/z", FILE, b"untracked\n");
    let files = vec![
        env.change("x/y", Some((FILE, b"y\n")), None),
        env.change("x", None, Some((FILE, b"file\n"))),
    ];
    let before = env.tree_state();
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["x"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
    assert_eq!(env.read("x/y"), b"y\n");
    assert_eq!(env.read("x/z"), b"untracked\n");
    assert!(!env.stage_exists());
}

#[test]
fn a_symlink_or_file_in_the_way_of_an_addition_is_tree_moved() {
    // An untracked file where the plan needs a directory, and an untracked file at an added
    // path, are both content the plan did not check.
    let env = setup(&[]);
    put(&env.dir, "x", FILE, b"untracked\n");
    put(&env.dir, "z", FILE, b"untracked\n");
    let files = vec![
        env.change("x/y", None, Some((FILE, b"y\n"))),
        env.change("z", None, Some((FILE, b"z\n"))),
    ];
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["x/y", "z"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("x"), b"untracked\n");
    assert_eq!(env.read("z"), b"untracked\n");
}

// ---------------------------------------------------------------------------------------------
// Crashes and settling

#[test]
fn crash_after_the_temps_settles_pending_and_rolls_forward() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", None, Some((FILE, b"b\n"))),
    ];
    let hooks = LandHooks {
        after_temps: Some(Box::new(|| panic!("crash after the temps"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert!(env.stage_exists(), "a crash leaves the stage");
    assert_eq!(env.read("a.txt"), b"a\n");
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(files.clone()));
    assert_eq!(settled.stage, StageStatus::Removed);
    assert!(!env.stage_exists());
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    assert_eq!(env.read("a.txt"), b"a2\n");
    assert_eq!(env.read("b.txt"), b"b\n");
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

fn with_landing_session(mut env: Env) -> Env {
    let sessions = env.fx.fusor.join("sessions");
    for dir in [&sessions, &sessions.join("s1")] {
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    env.lock = env.lock.with_session("s1").unwrap();
    env
}

#[test]
fn recording_deletions_clears_both_names_of_a_hard_link() {
    let env = with_landing_session(setup(&[("first", FILE, b"one")]));
    fs::hard_link(env.dir.join("first"), env.dir.join("second")).unwrap();
    let files = [
        env.change("first", Some((FILE, b"one")), None),
        env.change("second", Some((FILE, b"one")), None),
    ];
    assert_eq!(env.apply(&files).unwrap().stage, StageStatus::Removed);
}

#[test]
fn failed_deletion_record_keeps_the_original_in_the_owned_stage() {
    let env = with_landing_session(setup(&[("old", FILE, b"original")]));
    let files = [env.change("old", Some((FILE, b"original")), None)];
    let stage = env.stage();
    let key = land::slot_name(Path::new(&stage.nonce));
    let blocked = env
        .fx
        .fusor
        .join(format!("sessions/s1/landing-{key}.deletions"));
    fs::create_dir(&blocked).unwrap();
    let landed = env.apply(&files).unwrap();
    assert!(matches!(landed.stage, StageStatus::NotRemoved { .. }));
    assert_eq!(
        fs::read(stage.path.join(land::slot_name(Path::new("old")))).unwrap(),
        b"original"
    );
    fs::remove_dir(&blocked).unwrap();
    let recover = || {
        land::settle_interrupted(
            &env.dir,
            &env.h,
            &env.lock,
            &files,
            &stage,
            &env.branch(),
            &[],
        )
    };
    // Recovery must not replace a record it could not read with just the
    // subset of originals still present after an earlier cleanup attempt.
    fs::write(&blocked, b"truncated").unwrap();
    assert!(matches!(recover().stage, StageStatus::NotRemoved { .. }));
    assert_eq!(fs::read(&blocked).unwrap(), b"truncated");
    fs::remove_file(&blocked).unwrap();
    assert_eq!(recover().stage, StageStatus::Removed);
    assert_eq!(recover().state, Settle::AllAfter);
}

#[test]
fn only_a_deletion_renamed_into_the_owned_stage_counts_after_a_crash() {
    let env = with_landing_session(setup(&[("first", FILE, b"one"), ("second", FILE, b"two")]));
    let files = vec![
        env.change("first", Some((FILE, b"one")), None),
        env.change("second", Some((FILE, b"two")), None),
    ];
    env.apply_crashing(
        &files,
        &LandHooks {
            at_write: Some(Box::new(|path| {
                assert_ne!(path, Path::new("second"), "crash after the first deletion");
                Ok(())
            })),
            ..LandHooks::default()
        },
    );
    fs::remove_file(env.dir.join("second")).unwrap();
    let settled = land::settle_interrupted(
        &env.dir,
        &env.h,
        &env.lock,
        &files,
        &env.stage(),
        &env.branch(),
        &[],
    );
    assert_eq!(
        settled.state,
        Settle::Moved {
            moved: paths(&["second"]),
            landed: paths(&["first"]),
        }
    );
    assert_eq!(settled.stage, StageStatus::Removed);
    // A second crash before the terminal record must not turn the missing
    // stage into evidence for the person's deletion.
    let recover = |stage: &Stage| {
        land::settle_interrupted(
            &env.dir,
            &env.h,
            &env.lock,
            &files,
            stage,
            &env.branch(),
            &[],
        )
    };
    assert_eq!(recover(&env.stage()).state, settled.state);
    let mut other = env.stage();
    other.nonce = "different-intent".into();
    assert_eq!(
        recover(&other).state,
        Settle::Moved {
            moved: paths(&["first", "second"]),
            landed: vec![]
        }
    );
}

#[test]
fn crash_between_delete_and_add_settles_pending() {
    let env = setup(&[("x", FILE, b"file\n")]);
    let files = vec![
        env.change("x", Some((FILE, b"file\n")), None),
        env.change("x/y", None, Some((FILE, b"y\n"))),
    ];
    let hooks = LandHooks {
        before_rename: Some(Box::new(|_: &Path| panic!("crash before the add"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert!(!env.exists("x"), "x was not deleted before the crash");
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(vec![files[1].clone()]));
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    assert_eq!(env.read("x/y"), b"y\n");
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn settle_classifies_partial_landing() {
    let env = setup(&[
        ("f1", FILE, b"1\n"),
        ("f2", FILE, b"2\n"),
        ("f3", FILE, b"3\n"),
        ("f4", FILE, b"4\n"),
    ]);
    let files: Vec<_> = (1..=4)
        .map(|i| {
            let b = format!("{i}\n");
            let a = format!("{i}{i}\n");
            env.change(
                &format!("f{i}"),
                Some((FILE, b.as_bytes())),
                Some((FILE, a.as_bytes())),
            )
        })
        .collect();
    let hooks = LandHooks {
        before_rename: Some(Box::new(|p: &Path| {
            if p == Path::new("f3") {
                panic!("crash mid-rename");
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert_eq!(env.read("f2"), b"22\n");
    assert_eq!(env.read("f3"), b"3\n");
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(files[2..].to_vec()));
    assert_eq!(settled.stage, StageStatus::Removed);
}

#[test]
fn settle_removes_the_stage() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let hooks = LandHooks {
        before_rename: Some(Box::new(|_: &Path| panic!("crash"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    let stage = env.stage().path;
    let mut names: Vec<_> = fs::read_dir(&stage)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            OsStr::new(".owner").to_owned(),
            land::slot_name(Path::new("a.txt")).into()
        ]
    );
    assert_eq!(fs::read(stage.join(".owner")).unwrap(), b"nonce-1");
    assert_eq!(mode_of(&stage), 0o700);
    let settled = env.settle(&files);
    assert_eq!(settled.stage, StageStatus::Removed);
    assert!(!env.stage_exists());
    // A second settle finds no stage.
    assert_eq!(env.settle(&files).stage, StageStatus::Absent);
}

#[test]
fn foreign_stage_directory_is_left_untouched() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let stage = env.stage().path;
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("0"), b"user file\n").unwrap();
    let before = env.tree_state();
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    match env.apply(&files) {
        Err(LandError::Io(e)) => {
            assert!(e.to_string().contains(&*stage.to_string_lossy()), "{e}");
        }
        other => panic!("expected Io, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
    assert_eq!(fs::read(stage.join("0")).unwrap(), b"user file\n");
}

#[test]
fn settle_never_removes_from_an_unowned_stage() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    let stage = env.stage().path;
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("0"), b"zero\n").unwrap();
    fs::write(stage.join("1"), b"one\n").unwrap();
    for marker in [None, Some(&b"another nonce"[..])] {
        if let Some(m) = marker {
            fs::write(stage.join(".owner"), m).unwrap();
        }
        let before = env.tree_state();
        let settled = env.settle(&files);
        assert_eq!(settled.state, Settle::Pending(files.clone()));
        assert!(
            matches!(settled.stage, StageStatus::Unowned { .. }),
            "{:?}",
            settled.stage
        );
        assert_eq!(env.tree_state(), before, "settle removed something");
    }
}

#[test]
fn a_global_config_override_can_exclude_the_second_write() {
    change_config_override(
        "a_global_config_override_can_exclude_the_second_write",
        "GIT_CONFIG_GLOBAL",
    );
}

#[test]
fn a_system_config_override_can_exclude_the_second_write() {
    change_config_override(
        "a_system_config_override_can_exclude_the_second_write",
        "GIT_CONFIG_SYSTEM",
    );
}

fn change_config_override(test: &str, variable: &str) {
    if !common::is_child() {
        let fx = Fixture::new();
        common::rerun_in_child(
            test,
            &[
                ("HOME", fx.home.clone().into()),
                ("XDG_CONFIG_HOME", fx.home.join(".config").into()),
                ("GIT_CONFIG_GLOBAL", fx.home.join("custom-global").into()),
                ("GIT_CONFIG_SYSTEM", fx.home.join("custom-system").into()),
                ("GIT_CONFIG_NOSYSTEM", "0".into()),
                ("GIT_CONFIG_COUNT", "0".into()),
                ("GIT_CONFIG_PARAMETERS", "".into()),
            ],
        );
        return;
    }
    let config = PathBuf::from(std::env::var_os(variable).unwrap());
    fs::write(&config, "").unwrap();
    let mut env = setup(&[]);
    drop(env.lock);
    env.user = UserRepo::discover(&env.dir).unwrap();
    env.lock = LandingLock::for_tests(&env.fx.fusor, &env.user).unwrap();
    change_selected_rule(&env, &config, "excludesFile");
}

#[test]
fn a_repository_config_change_can_exclude_the_second_write() {
    let env = setup(&[]);
    change_selected_rule(&env, &env.dir.join(".git/config"), "excludesFile");
}

#[test]
fn a_worktree_config_change_can_exclude_the_second_write() {
    let env = setup(&[]);
    env.fx
        .git(&env.dir, &["config", "extensions.worktreeConfig", "true"]);
    let config = env.dir.join(".git/config.worktree");
    fs::write(&config, "").unwrap();
    change_selected_rule(&env, &config, "excludesFile");
}

#[test]
fn an_unresolvable_inactive_include_does_not_block_a_landing() {
    let env = setup(&[]);
    symlink("loop", env.fx.home.join("loop")).unwrap();
    env.fx.global_config(
        "[includeIf \"onbranch:unrelated\"]\n path = ~fusor-nonexistent-fixture/config\n path = /dev/null/config\n path = loop\n",
    );
    let files = [env.change("one", None, Some((FILE, b"first")))];
    env.apply(&files).unwrap();
    assert_eq!(env.read("one"), b"first");
}

#[test]
fn an_included_config_can_apply_attributes_to_the_second_write() {
    let env = setup(&[]);
    env.fx
        .global_config("[includeIf \"onbranch:main\"]\n path = conditional\n");
    fs::write(
        env.fx.home.join("conditional"),
        "[include]\n path = settings\n",
    )
    .unwrap();
    let config = env.fx.home.join("settings");
    fs::write(&config, "").unwrap();
    change_selected_rule(&env, &config, "attributesFile");
}

/// Leave both rule files alone throughout the landing. Only their selector
/// changes, in place, so the config directory itself does not change.
fn change_selected_rule(env: &Env, config: &Path, key: &str) {
    let original = fs::read_to_string(config).unwrap();
    let set = |rules: &Path| {
        fs::write(
            config,
            format!("{original}\n[core]\n {key} = \"{}\"\n", rules.display()),
        )
    };
    let initial = env.fx.home.join("initial");
    let changed = env.fx.home.join("changed");
    fs::write(&initial, "").unwrap();
    let rule = if key == "attributesFile" {
        "two filter=private\n"
    } else {
        "two\n"
    };
    fs::write(&changed, rule).unwrap();
    set(&initial).unwrap();
    exclude_second_write(env, || set(&changed).unwrap());
}

#[test]
fn a_new_default_git_ignore_can_exclude_the_second_write() {
    let env = setup(&[]);
    let config = env.fx.home.join(".config/git");
    fs::create_dir_all(&config).unwrap();
    exclude_second_write(&env, || fs::write(config.join("ignore"), "two\n").unwrap());
}

fn exclude_second_write(env: &Env, change: impl Fn()) {
    let files = [
        env.change("one", None, Some((FILE, b"first"))),
        env.change("two", None, Some((FILE, b"second"))),
    ];
    let result = env.apply_hooked(
        &files,
        &LandHooks {
            at_write: Some(Box::new(|path| {
                if path == Path::new("two") {
                    assert_eq!(env.read("one"), b"first");
                    change();
                }
                Ok(())
            })),
            ..LandHooks::default()
        },
    );
    assert!(
        matches!(&result, Err(LandError::Partial { renamed, error })
            if *renamed == paths(&["one"]) && error.to_string().contains("excluded")),
        "{result:?}"
    );
    assert_eq!(env.read("one"), b"first");
    assert!(!env.exists("two"));
    assert!(!env.stage_exists());
}

#[test]
fn a_branch_change_at_the_second_write_leaves_a_partial_landing() {
    let env = setup(&[]);
    let files = vec![
        env.change("one", None, Some((FILE, b"first"))),
        env.change("two", None, Some((FILE, b"second"))),
    ];
    let hooks = LandHooks {
        at_write: Some(Box::new(|p| {
            if p == Path::new("two") {
                env.fx
                    .git(&env.dir, &["symbolic-ref", "HEAD", "refs/heads/other"]);
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    assert!(matches!(
        env.apply_hooked(&files, &hooks),
        Err(LandError::Partial { renamed, .. }) if renamed == paths(&["one"])
    ));
    assert_eq!(env.read("one"), b"first");
    assert!(!env.exists("two"));
}

#[test]
fn a_branch_switch_before_an_addition_never_creates_its_parents() {
    let env = setup(&[]);
    let files = [env.change("new/sub/note", None, Some((FILE, b"ours")))];
    let hooks = LandHooks {
        before_rename: Some(Box::new(|_| {
            env.fx.git(&env.dir, &["checkout", "-q", "-b", "other"]);
            Ok(())
        })),
        ..LandHooks::default()
    };
    assert!(env.apply_hooked(&files, &hooks).is_err());
    assert!(!env.exists("new"));
}

#[test]
fn a_modification_never_recreates_a_parent_that_moved() {
    let env = setup(&[("docs/note", FILE, b"before")]);
    let files = [env.change("docs/note", Some((FILE, b"before")), Some((FILE, b"after")))];
    let hooks = LandHooks {
        before_rename: Some(Box::new(|_| {
            fs::rename(env.dir.join("docs"), env.dir.join("moved"))
        })),
        ..LandHooks::default()
    };
    assert!(matches!(
        env.apply_hooked(&files, &hooks),
        Err(LandError::Moved { .. })
    ));
    assert!(!env.exists("docs"));
    assert_eq!(env.read("moved/note"), b"before");
}

#[test]
fn a_branch_switch_after_a_deletion_preserves_the_directory() {
    let env = setup(&[("docs/note", FILE, b"before")]);
    let files = [env.change("docs/note", Some((FILE, b"before")), None)];
    let hooks = LandHooks {
        wrote: Some(Box::new(|_, _| {
            env.fx.git(&env.dir, &["checkout", "-q", "-b", "other"]);
            assert!(env.exists("docs"));
        })),
        ..LandHooks::default()
    };
    let result = env.apply_hooked(&files, &hooks);
    assert!(env.exists("docs"), "{result:?}");
    assert!(!env.exists("docs/note"));
}

#[test]
fn a_replaced_parent_or_new_nested_repository_stops_the_atomic_write() {
    for replace in [false, true] {
        let env = setup(&[]);
        let files = vec![env.change("src/note", None, Some((FILE, b"ours")))];
        let hooks = LandHooks {
            at_write: Some(Box::new(|_| {
                if replace {
                    fs::rename(env.dir.join("src"), env.dir.join("old"))?;
                    fs::create_dir(env.dir.join("src"))
                } else {
                    fs::create_dir(env.dir.join("src/.git"))
                }
            })),
            ..LandHooks::default()
        };
        assert!(env.apply_hooked(&files, &hooks).is_err());
        assert!(!env.exists("old/note") && !env.exists("src/note"));
    }
}

#[test]
fn an_excluded_addition_stops_the_plan_before_its_first_deletion() {
    let env = setup(&[("old.txt", FILE, b"keep\n")]);
    let files = vec![
        env.change("old.txt", Some((FILE, b"keep\n")), None),
        env.change("data.csv", None, Some((FILE, b"new\n"))),
    ];
    let hooks = LandHooks {
        after_temps: Some(Box::new(|| {
            fs::write(env.dir.join(".gitignore"), "*.csv\n")
        })),
        ..LandHooks::default()
    };
    let result = env.apply_hooked(&files, &hooks);
    assert!(matches!(result, Err(LandError::Io(_))), "{result:?}");
    assert_eq!(env.read("old.txt"), b"keep\n");
    assert!(!env.exists("data.csv"));
    assert!(!env.stage_exists());
}

#[test]
fn a_new_exclusion_stops_an_addition_even_when_its_path_is_absent() {
    for (file, rule) in [
        (".fusorignore", "src/\n"),
        (".gitignore", "src/\n"),
        ("src/.gitattributes", "note filter=private\n"),
        ("src/.GITIGNORE", "note\n"),
    ] {
        let env = setup(&[]);
        let files = vec![env.change("src/note", None, Some((FILE, b"ours")))];
        let hooks = LandHooks {
            at_write: Some(Box::new(|_| fs::write(env.dir.join(file), rule))),
            ..LandHooks::default()
        };
        assert!(env.apply_hooked(&files, &hooks).is_err(), "{file}");
        assert!(!env.exists("src/note"));
    }
}

#[test]
fn recovery_leaves_even_a_matching_stage_in_a_replaced_root_alone() {
    let env = setup(&[]);
    let files = vec![env.change("note", None, Some((FILE, b"ours")))];
    env.apply_crashing(
        &files,
        &LandHooks {
            after_temps: Some(Box::new(|| panic!("stop after staging"))),
            ..LandHooks::default()
        },
    );
    let old = env.dir.with_file_name("old");
    fs::rename(&env.dir, &old).unwrap();
    fs::create_dir(&env.dir).unwrap();
    let stage = env.stage().path;
    fs::rename(old.join(stage.file_name().unwrap()), &stage).unwrap();
    let report = env.settle(&files);
    assert!(matches!(report.stage, StageStatus::NotRemoved { .. }));
    assert!(stage.join(".owner").exists());
    assert!(stage.join(land::slot_name(Path::new("note"))).exists());
}

#[test]
fn branch_change_before_the_first_rename_writes_nothing() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("gone.txt", FILE, b"g\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("gone.txt", Some((FILE, b"g\n")), None),
    ];
    let before = env.tree_state();
    let (fx, dir) = (&env.fx, env.dir.clone());
    let hooks = LandHooks {
        after_temps: Some(Box::new(move || {
            // Same contents, another branch.
            fx.git(&dir, &["checkout", "-q", "-b", "other"]);
            Ok(())
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::BranchChanged { .. }) => {}
        other => panic!("expected BranchChanged, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
    assert!(!env.stage_exists());
}

#[test]
fn branch_switch_after_a_crash_is_branch_changed() {
    let env = setup(&[("f1", FILE, b"1\n"), ("f2", FILE, b"2\n")]);
    let files = vec![
        env.change("f1", Some((FILE, b"1\n")), Some((FILE, b"one\n"))),
        env.change("f2", Some((FILE, b"2\n")), Some((FILE, b"two\n"))),
    ];
    let branch = env.branch();
    let hooks = LandHooks {
        before_rename: Some(Box::new(|p: &Path| {
            if p == Path::new("f2") {
                panic!("crash mid-rename");
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    // The user switches branch before the restart, with f1 already landed.
    env.fx.git(&env.dir, &["checkout", "-q", "-b", "other"]);
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(vec![files[1].clone()]));
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    let before = env.tree_state();
    match land::apply(&env.user, &env.h, &env.lock, &rest, &env.stage(), &branch) {
        Err(LandError::BranchChanged { .. }) => {}
        other => panic!("expected BranchChanged, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
    assert_eq!(env.read("f1"), b"one\n");
}

#[test]
fn settle_with_a_moved_path_writes_nothing_more() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    put(&env.dir, "b.txt", FILE, b"neither\n");
    let before = env.tree_state();
    let settled = env.settle(&files);
    assert_eq!(
        settled.state,
        Settle::Moved {
            moved: paths(&["b.txt"]),
            landed: vec![]
        }
    );
    assert_eq!(env.tree_state(), before);
    assert_eq!(env.read("a.txt"), b"a\n");
}

#[test]
fn settle_reports_paths_already_landed() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    put(&env.dir, "a.txt", FILE, b"a2\n");
    put(&env.dir, "b.txt", FILE, b"neither\n");
    let settled = env.settle(&files);
    assert_eq!(
        settled.state,
        Settle::Moved {
            moved: paths(&["b.txt"]),
            landed: paths(&["a.txt"])
        }
    );
}

#[test]
fn settle_reads_modes_and_links() {
    // A mode-only change and a link: settle compares mode as well as content.
    let env = setup(&[("run.sh", FILE, b"#!/bin/sh\n"), ("l", LINK, b"a")]);
    let files = vec![
        env.change(
            "run.sh",
            Some((FILE, b"#!/bin/sh\n")),
            Some((EXEC, b"#!/bin/sh\n")),
        ),
        env.change("l", Some((LINK, b"a")), Some((LINK, b"b"))),
    ];
    assert_eq!(env.settle(&files).state, Settle::Pending(files.clone()));
    env.apply(&files).unwrap();
    assert_eq!(fs::read_link(env.dir.join("l")).unwrap(), Path::new("b"));
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

// ---------------------------------------------------------------------------------------------
// The landing lock

#[tokio::test]
async fn landing_lock_waits_off_the_runtime() {
    let env = setup(&[]);
    drop(env.lock);
    let (fusor, user) = (env.fx.fusor.clone(), env.user.clone());
    let first = LandingLock::acquire(&fusor, &user, || panic!("the first acquire waited"))
        .await
        .unwrap();

    let waited = Arc::new(AtomicBool::new(false));
    let w = waited.clone();
    let (f2, u2) = (fusor.clone(), user.clone());
    let second = tokio::spawn(async move {
        LandingLock::acquire(&f2, &u2, move || w.store(true, Ordering::SeqCst)).await
    });
    let ticks = Arc::new(AtomicU64::new(0));
    let t = ticks.clone();
    let ticker = tokio::spawn(async move {
        loop {
            t.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
        }
    });
    // This is a current-thread runtime: if the second acquire blocked it, nothing below runs.
    while !waited.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    let at_wait = ticks.load(Ordering::SeqCst);
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(
        ticks.load(Ordering::SeqCst) > at_wait,
        "other tasks stopped running"
    );
    assert!(!second.is_finished(), "the second acquire did not wait");

    drop(first);
    let second = tokio::time::timeout(std::time::Duration::from_secs(10), second)
        .await
        .expect("the second acquire never got the lock")
        .unwrap()
        .unwrap();
    ticker.abort();
    drop(second);
}

#[test]
fn a_plan_path_inside_any_stage_is_refused_in_any_case() {
    // On a case-insensitive filesystem `.FUSOR-…STAGE/0` is the live stage's temp.
    let env = setup(&[]);
    for path in [
        ".fusor-9f3c2a71d0e4-L1.stage/0",
        ".FUSOR-9f3c2a71d0e4-L1.STAGE/0",
        ".Fusor-other-L7.Stage/x",
    ] {
        let files = vec![env.change(path, None, Some((FILE, b"x\n")))];
        match env.apply(&files) {
            Err(LandError::Io(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{path}: {e}")
            }
            other => panic!("{path}: expected Io, got {other:?}"),
        }
        assert!(!env.stage_exists());
    }
}

#[test]
fn a_plan_path_inside_a_stage_spelled_with_a_long_s_is_refused() {
    // APFS folds case fully: U+017F is `s` and the U+FB06 ligature is `st`, so
    // `.fu\u{17f}or-…\u{17f}tage` and `.fusor-….\u{fb06}age` are the live stage there. On a
    // case-sensitive filesystem these are other directories, and refusing them only fails closed.
    let env = setup(&[]);
    for path in [
        ".fu\u{17f}or-9f3c2a71d0e4-L1.\u{17f}tage/0",
        ".fusor-9f3c2a71d0e4-L1.\u{17f}tage/0",
        ".FU\u{17f}OR-other-L7.STAGE/x",
        ".fusor-x.\u{fb06}age/0",
        // The fold may only widen what is refused, never narrow it: NFKC makes U+FF0F a `/`,
        // which the folded name must not count against it (the sweep after Greptile on PR #48).
        ".fusor-a\u{ff0f}b.stage/0",
    ] {
        let files = vec![env.change(path, None, Some((FILE, b"x\n")))];
        match env.apply(&files) {
            Err(LandError::Io(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{path}: {e}")
            }
            other => panic!("{path}: expected Io, got {other:?}"),
        }
        assert!(!env.stage_exists());
    }
}

#[test]
fn landing_and_snapshots_need_the_lock_of_their_own_repo() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let other_dir = env.fx.user_repo("v");
    let other = env.fx.discover(&other_dir);
    let wrong = LandingLock::for_tests(&env.fx.fusor, &other).unwrap();
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    match land::apply(
        &env.user,
        &env.h,
        &wrong,
        &files,
        &env.stage(),
        &env.branch(),
    ) {
        Err(LandError::Io(e)) => assert!(e.to_string().contains("landing lock"), "{e}"),
        other => panic!("expected Io, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"a\n");
    assert!(!env.stage_exists());
    let settled = land::settle(&env.dir, &env.h, &wrong, &files, &env.stage());
    assert!(matches!(settled.state, Settle::Moved { .. }), "{settled:?}");
    let snap = snapshot::take(
        &env.h,
        &env.user,
        &wrong,
        "refs/fusor/snapshot/s1/9",
        Caps::default(),
        &env.ignore(),
    );
    assert!(snap.is_err());
    assert_eq!(env.h.resolve("refs/fusor/snapshot/s1/9").unwrap(), None);
}

#[test]
fn a_parent_the_user_cannot_write_fails_before_any_write() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root writes through any mode");
        return;
    }
    let env = setup(&[("a.txt", FILE, b"a\n"), ("ro/b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("ro/b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    let ro = env.dir.join("ro");
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let result = env.apply(&files);
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    match result {
        Err(LandError::Io(e)) => {
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
            assert!(e.to_string().contains("ro/b.txt"), "{e}");
        }
        other => panic!("expected Io, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"a\n");
    assert!(!env.stage_exists());
}

#[test]
fn case_only_rename_after_a_partial_rolls_forward_and_keeps_the_file() {
    // Review finding 1: on a case-insensitive filesystem `Foo.rs` must not read as the landed
    // `foo.rs`, or settle calls it pending and the roll-forward deletes the landed file.
    let env = setup(&[("Foo.rs", FILE, b"same\n"), ("zzz.txt", FILE, b"z\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![
        env.change("Foo.rs", Some((FILE, b"same\n")), None),
        env.change("foo.rs", None, Some((FILE, b"same\n"))),
        env.change("zzz.txt", Some((FILE, b"z\n")), Some((FILE, b"zz\n"))),
    ];
    let hooks = LandHooks {
        before_rename: fail_on(
            |p: &Path| p == Path::new("zzz.txt"),
            || std::io::Error::other("injected"),
        ),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Partial { renamed, .. }) => {
            assert_eq!(renamed, paths(&["Foo.rs", "foo.rs"]))
        }
        other => panic!("expected Partial, got {other:?}"),
    }
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(vec![files[2].clone()]));
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    let names: Vec<_> = fs::read_dir(&env.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.eq_ignore_ascii_case("foo.rs"))
        .collect();
    assert_eq!(names, vec![OsStr::new("foo.rs").to_owned()]);
    assert_eq!(env.read("foo.rs"), b"same\n");
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn a_complete_case_only_landing_settles_all_after() {
    let env = setup(&[("Foo.rs", FILE, b"old\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![
        env.change("Foo.rs", Some((FILE, b"old\n")), None),
        env.change("foo.rs", None, Some((FILE, b"new\n"))),
    ];
    env.apply(&files).unwrap();
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn a_path_present_only_in_another_case_is_not_the_target() {
    // `a.txt` to modify, but the tree holds `A.txt`: that is not the planned file.
    let env = setup(&[("A.txt", FILE, b"a\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["a.txt"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("A.txt"), b"a\n");
    // To settle, a.txt is absent: at neither side here.
    assert!(matches!(env.settle(&files).state, Settle::Moved { .. }));
}

#[test]
fn crash_between_an_unlink_and_the_rmdir_pass_still_rolls_forward() {
    // Review finding 2: x/y is gone but its emptied directory x is still there when the
    // landing stops; the roll-forward must take the empty x as absent.
    let env = setup(&[("x/y", FILE, b"y\n"), ("zz", FILE, b"z\n")]);
    let files = vec![
        env.change("x", None, Some((FILE, b"file\n"))),
        env.change("x/y", Some((FILE, b"y\n")), None),
        env.change("zz", Some((FILE, b"z\n")), None),
    ];
    let hooks = LandHooks {
        before_unlink: Some(Box::new(|p: &Path| {
            if p == Path::new("zz") {
                panic!("crash before the second unlink");
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert!(env.dir.join("x").is_dir());
    assert!(!env.exists("x/y"));
    let settled = env.settle(&files);
    assert_eq!(
        settled.state,
        Settle::Pending(vec![files[0].clone(), files[2].clone()])
    );
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    assert_eq!(env.read("x"), b"file\n");
    assert!(!env.exists("zz"));
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn a_directory_of_empty_directories_and_deletions_is_replaced() {
    let env = setup(&[("x/y", FILE, b"y\n")]);
    fs::create_dir_all(env.dir.join("x/e/f")).unwrap();
    let files = vec![
        env.change("x/y", Some((FILE, b"y\n")), None),
        env.change("x", None, Some((FILE, b"file\n"))),
    ];
    env.apply(&files).unwrap();
    assert_eq!(env.read("x"), b"file\n");
}

#[test]
fn a_directory_a_later_add_needs_keeps_its_inode_and_mode() {
    // Review finding 6: x is emptied by the deletion of x/y and refilled by x/z.
    let env = setup(&[("x/y", FILE, b"y\n")]);
    let x = env.dir.join("x");
    fs::set_permissions(&x, fs::Permissions::from_mode(0o700)).unwrap();
    let ino = x.metadata().unwrap().ino();
    let files = vec![
        env.change("x/y", Some((FILE, b"y\n")), None),
        env.change("x/z", None, Some((FILE, b"z\n"))),
    ];
    env.apply(&files).unwrap();
    assert_eq!(env.read("x/z"), b"z\n");
    assert_eq!(x.metadata().unwrap().ino(), ino);
    assert_eq!(mode_of(&x), 0o700);
}

// ---------------------------------------------------------------------------------------------
// Atomic writes (review finding 4): the `at_write` hook runs after every check, just before
// the rename, exchange or move into the stage, which is where only an atomic call is safe.

#[test]
fn a_file_created_at_an_added_path_at_the_last_moment_is_kept() {
    let env = setup(&[]);
    let files = vec![env.change("new.txt", None, Some((FILE, b"ours\n")))];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("new.txt"), b"user\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["new.txt"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("new.txt"), b"user\n");
    assert!(!env.stage_exists());
}

#[test]
fn an_edit_at_the_last_moment_before_a_modify_is_swapped_back() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        // A rename-save: a new file over the old name.
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("a.txt.tmp"), b"user\n")?;
            fs::rename(dir.join("a.txt.tmp"), dir.join("a.txt"))
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["a.txt"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"user\n");
    assert!(!env.stage_exists());
}

#[test]
fn an_edit_at_the_last_moment_before_a_delete_is_put_back() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("gone"), b"G\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["gone"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("gone"), b"G\n");
    assert!(!env.stage_exists());
}

#[test]
fn the_atomic_calls_run_where_the_filesystem_has_them() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("gone", FILE, b"g\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("gone", Some((FILE, b"g\n")), None),
        env.change("new.txt", None, Some((FILE, b"n\n"))),
    ];
    let ran = RefCell::new(Vec::new());
    let hooks = LandHooks {
        wrote: Some(Box::new(|p: &Path, how: &str| {
            ran.borrow_mut().push((p.to_path_buf(), how.to_owned()))
        })),
        ..LandHooks::default()
    };
    let landed = env.apply_hooked(&files, &hooks).unwrap();
    assert_eq!(
        landed,
        Landed {
            fallback: vec![],
            stage: StageStatus::Removed
        }
    );
    drop(hooks);
    let ran = ran.into_inner();
    eprintln!("write paths: {ran:?}");
    let how = |p: &str| {
        ran.iter()
            .find(|(q, _)| q == Path::new(p))
            .unwrap()
            .1
            .clone()
    };
    // The temp filesystems of macOS (APFS) and Linux CI (ext4, tmpfs) all have both calls.
    assert_eq!(how("a.txt"), "exchange");
    assert_eq!(how("gone"), "stage-then-unlink");
    assert_eq!(how("new.txt"), "no-replace");
    assert_eq!(env.read("a.txt"), b"a2\n");
    assert!(!env.exists("gone"));
}

#[test]
fn without_the_atomic_calls_the_fallback_still_lands_and_says_so() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("gone", FILE, b"g\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("gone", Some((FILE, b"g\n")), None),
        env.change("new.txt", None, Some((FILE, b"n\n"))),
    ];
    let ran = RefCell::new(Vec::new());
    let hooks = LandHooks {
        force_fallback: true,
        wrote: Some(Box::new(|p: &Path, how: &str| {
            ran.borrow_mut().push((p.to_path_buf(), how.to_owned()))
        })),
        ..LandHooks::default()
    };
    let mut landed = env.apply_hooked(&files, &hooks).unwrap();
    landed.fallback.sort();
    assert_eq!(landed.fallback, paths(&["a.txt", "gone", "new.txt"]));
    drop(hooks);
    let mut ran = ran.into_inner();
    ran.sort();
    assert_eq!(
        ran,
        vec![
            ("a.txt".into(), "restat-rename".to_owned()),
            ("gone".into(), "restat-rename".to_owned()),
            ("new.txt".into(), "restat-rename".to_owned()),
        ]
    );
    assert_eq!(env.read("a.txt"), b"a2\n");
    assert!(!env.exists("gone"));
    assert_eq!(env.read("new.txt"), b"n\n");
    assert!(!env.stage_exists());
}

#[test]
fn on_the_fallback_an_edit_before_a_delete_is_kept_and_named_truly() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        force_fallback: true,
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("gone"), b"G\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["gone"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("gone"), b"G\n");
    assert!(!env.stage_exists());
}

// Crash points with an original held in the stage.

#[test]
fn crash_after_a_modify_swap_settles_landed() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let hooks = LandHooks {
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the swap"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert_eq!(env.read("a.txt"), b"a2\n");
    assert_eq!(
        fs::read(env.stage().path.join(land::slot_name(Path::new(SLOT_FILE)))).unwrap(),
        b"a\n"
    );
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::AllAfter);
    assert_eq!(settled.stage, StageStatus::Removed);
}

#[test]
fn crash_after_swapping_out_a_user_edit_puts_the_edit_back() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("a.txt"), b"user\n")
        })),
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the swap"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert_eq!(
        fs::read(env.stage().path.join(land::slot_name(Path::new(SLOT_FILE)))).unwrap(),
        b"user\n"
    );
    let settled = env.settle(&files);
    assert_eq!(
        settled.state,
        Settle::Moved {
            moved: paths(&["a.txt"]),
            landed: vec![]
        }
    );
    assert_eq!(settled.stage, StageStatus::Removed);
    assert_eq!(env.read("a.txt"), b"user\n");
}

#[test]
fn crash_after_a_delete_moved_into_the_stage_settles_landed() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let hooks = LandHooks {
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the move"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    assert!(!env.exists("gone"));
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::AllAfter);
    assert_eq!(settled.stage, StageStatus::Removed);
}

#[test]
fn crash_after_moving_out_a_user_edit_puts_the_edit_back() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("gone"), b"user\n")
        })),
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the move"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    let settled = env.settle(&files);
    assert_eq!(
        settled.state,
        Settle::Moved {
            moved: paths(&["gone"]),
            landed: vec![]
        }
    );
    assert_eq!(settled.stage, StageStatus::Removed);
    assert_eq!(env.read("gone"), b"user\n");
}

#[test]
fn settle_keeps_an_original_it_cannot_put_back() {
    // The user's edit was swapped out, and the landed file was then edited too: neither copy
    // is the plan's, so settle writes nothing and keeps the stage.
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("a.txt"), b"user\n")
        })),
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the swap"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    put(&env.dir, "a.txt", FILE, b"later\n");
    let settled = env.settle(&files);
    assert!(
        matches!(settled.stage, StageStatus::NotRemoved { .. }),
        "{:?}",
        settled.stage
    );
    assert_eq!(
        fs::read(env.stage().path.join(land::slot_name(Path::new(SLOT_FILE)))).unwrap(),
        b"user\n"
    );
    assert_eq!(env.read("a.txt"), b"later\n");
    assert!(matches!(settled.state, Settle::Moved { .. }));
}

#[test]
fn settle_removes_an_empty_stage_a_crash_left_before_its_marker() {
    // Review finding 7: a crash right after the stage's mkdirat (or after the marker was
    // created and before its nonce was written) left a stage no apply can reuse.
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let stage = env.stage().path;
    for marker in [None, Some(&b""[..]), Some(&b"nonce"[..])] {
        fs::create_dir(&stage).unwrap();
        if let Some(m) = marker {
            fs::write(stage.join(".owner"), m).unwrap();
        }
        let settled = env.settle(&files);
        assert_eq!(settled.stage, StageStatus::RemovedEmpty, "{marker:?}");
        assert!(!env.stage_exists());
    }
    env.apply(&files).unwrap();
    assert_eq!(env.read("a.txt"), b"a2\n");
    // A marker that is not a prefix of this nonce is someone else's: left alone.
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join(".owner"), b"other").unwrap();
    assert!(matches!(
        env.settle(&files).stage,
        StageStatus::Unowned { .. }
    ));
    assert!(env.stage_exists());
}

#[test]
fn every_touched_directory_is_synced_once() {
    // Review finding 5.
    let env = setup(&[
        ("a.txt", FILE, b"a\n"),
        ("sub/b.txt", FILE, b"b\n"),
        ("sub/c.txt", FILE, b"c\n"),
        ("gone", FILE, b"g\n"),
    ]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("sub/b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
        env.change("sub/c.txt", Some((FILE, b"c\n")), Some((FILE, b"c2\n"))),
        env.change("new/deep/d.txt", None, Some((FILE, b"d\n"))),
        env.change("gone", Some((FILE, b"g\n")), None),
    ];
    let synced = RefCell::new(Vec::new());
    let hooks = LandHooks {
        fsync: Some(Box::new(|p: &Path| {
            synced.borrow_mut().push(p.to_path_buf());
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_hooked(&files, &hooks).unwrap();
    drop(hooks);
    let mut synced = synced.into_inner();
    synced.sort();
    let stage = PathBuf::from(env.stage().path.file_name().unwrap());
    let mut want = vec![
        PathBuf::new(),
        stage,
        "new".into(),
        "new/deep".into(),
        "sub".into(),
    ];
    want.sort();
    assert_eq!(synced, want);
}

#[test]
fn a_failed_directory_sync_after_the_renames_is_partial() {
    let env = setup(&[("a.txt", FILE, b"a\n"), ("sub/b.txt", FILE, b"b\n")]);
    let files = vec![
        env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n"))),
        env.change("sub/b.txt", Some((FILE, b"b\n")), Some((FILE, b"b2\n"))),
    ];
    let hooks = LandHooks {
        fsync: fail_on(
            |p: &Path| p == Path::new("sub"),
            || std::io::Error::from_raw_os_error(libc::EIO),
        ),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Partial { renamed, error }) => {
            assert_eq!(renamed, paths(&["a.txt", "sub/b.txt"]));
            assert_eq!(error.raw_os_error(), Some(libc::EIO), "{error}");
        }
        other => panic!("expected Partial, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Stage slots are named for their file (re-review round 1, finding 1).

#[test]
fn a_second_crash_in_a_roll_forward_settles_every_slot_into_its_own_file() {
    // The reviewer's sequence: A lands, the landing stops at B; settle says B and C are
    // pending; the roll-forward over [B, C] stops after B's swap. Settling over the full list
    // must not read B's original as A's, nor C's temp as B's.
    let env = setup(&[
        ("A", FILE, b"a\n"),
        ("B", FILE, b"b\n"),
        ("C", FILE, b"c\n"),
    ]);
    let files = vec![
        env.change("A", Some((FILE, b"a\n")), Some((FILE, b"A2\n"))),
        env.change("B", Some((FILE, b"b\n")), Some((FILE, b"B2\n"))),
        env.change("C", Some((FILE, b"c\n")), Some((FILE, b"C2\n"))),
    ];
    let stop_at_b = LandHooks {
        before_rename: Some(Box::new(|p: &Path| {
            if p == Path::new("B") {
                panic!("first crash");
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &stop_at_b);
    let first = env.settle(&files);
    assert_eq!(first.state, Settle::Pending(files[1..].to_vec()));
    let Settle::Pending(rest) = first.state else {
        unreachable!()
    };
    let after_b_swap = LandHooks {
        after_swap: Some(Box::new(|p: &Path| {
            if p == Path::new("B") {
                panic!("second crash");
            }
            Ok(())
        })),
        ..LandHooks::default()
    };
    env.apply_crashing(&rest, &after_b_swap);
    let second = env.settle(&files);
    assert_eq!(env.read("A"), b"A2\n");
    assert!(
        [&b"b\n"[..], b"B2\n"].contains(&env.read("B").as_slice()),
        "{:?}",
        env.read("B")
    );
    assert!(
        [&b"c\n"[..], b"C2\n"].contains(&env.read("C").as_slice()),
        "{:?}",
        env.read("C")
    );
    assert_eq!(second.stage, StageStatus::Removed);
    assert_eq!(second.state, Settle::Pending(vec![files[2].clone()]));
    let Settle::Pending(rest) = second.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn settling_with_a_shorter_list_keeps_the_slots_it_cannot_map() {
    let env = setup(&[
        ("A", FILE, b"a\n"),
        ("B", FILE, b"b\n"),
        ("C", FILE, b"c\n"),
    ]);
    let files = vec![
        env.change("A", Some((FILE, b"a\n")), Some((FILE, b"A2\n"))),
        env.change("B", Some((FILE, b"b\n")), Some((FILE, b"B2\n"))),
        env.change("C", Some((FILE, b"c\n")), Some((FILE, b"C2\n"))),
    ];
    let hooks = LandHooks {
        after_temps: Some(Box::new(|| panic!("crash after the temps"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    // Only B is named: A's and C's temps are not this list's, so they and the stage stay.
    let short = vec![files[1].clone()];
    let settled = env.settle(&short);
    assert_eq!(settled.state, Settle::Pending(short.clone()));
    match &settled.stage {
        StageStatus::NotRemoved { reason } => {
            for p in ["A", "C"] {
                let slot = land::slot_name(Path::new(p));
                assert!(reason.contains(&slot), "{reason}");
            }
        }
        other => panic!("expected NotRemoved, got {other:?}"),
    }
    let stage = env.stage().path;
    assert!(stage.join(land::slot_name(Path::new("A"))).exists());
    assert!(stage.join(land::slot_name(Path::new("C"))).exists());
    assert!(!stage.join(land::slot_name(Path::new("B"))).exists());
    assert_eq!(env.read("A"), b"a\n");
    assert_eq!(env.read("B"), b"b\n");
    // The full list maps every slot, and clears the stage.
    assert_eq!(env.settle(&files).stage, StageStatus::Removed);
}

#[test]
fn case_only_directory_rename_lands() {
    // Re-review round 1, finding 3: `Dir/x` becomes `dir/x`.
    let env = setup(&[("Dir/x", FILE, b"x\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![
        env.change("Dir/x", Some((FILE, b"x\n")), None),
        env.change("dir/x", None, Some((FILE, b"x2\n"))),
    ];
    env.apply(&files).unwrap();
    let names: Vec<_> = fs::read_dir(&env.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.eq_ignore_ascii_case("dir"))
        .collect();
    assert_eq!(names, vec![OsStr::new("dir").to_owned()]);
    assert_eq!(env.read("dir/x"), b"x2\n");
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

#[test]
fn a_folded_parent_with_unplanned_content_is_tree_moved() {
    let env = setup(&[("Dir/x", FILE, b"x\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    put(&env.dir, "Dir/z", FILE, b"untracked\n");
    let files = vec![
        env.change("Dir/x", Some((FILE, b"x\n")), None),
        env.change("dir/x", None, Some((FILE, b"x2\n"))),
    ];
    let before = env.tree_state();
    match env.apply(&files) {
        Err(LandError::Moved { paths: p, .. }) => assert_eq!(p, paths(&["dir/x"])),
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.tree_state(), before);
}

// ---------------------------------------------------------------------------------------------
// Case folding decided per directory (re-review round 2, finding 1). `probe_only` switches off
// macOS's volume answer, as on Linux, where ext4 and f2fs casefold, vfat, exfat, ntfs3, CIFS and
// WSL drvfs all fold case.

fn probe_only() -> land::TestFs {
    land::TestFs {
        probe_only: true,
        ..land::TestFs::default()
    }
}

#[test]
fn on_a_folding_directory_found_by_probe_a_case_only_roll_forward_keeps_the_file() {
    let env = setup(&[("Foo.rs", FILE, b"same\n"), ("zzz.txt", FILE, b"z\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    land::with_test_fs(probe_only(), || {
        let files = vec![
            env.change("Foo.rs", Some((FILE, b"same\n")), None),
            env.change("foo.rs", None, Some((FILE, b"same\n"))),
            env.change("zzz.txt", Some((FILE, b"z\n")), Some((FILE, b"zz\n"))),
        ];
        let hooks = LandHooks {
            before_rename: fail_on(
                |p: &Path| p == Path::new("zzz.txt"),
                || std::io::Error::other("injected"),
            ),
            ..LandHooks::default()
        };
        assert!(matches!(
            env.apply_hooked(&files, &hooks),
            Err(LandError::Partial { .. })
        ));
        let settled = env.settle(&files);
        assert_eq!(settled.state, Settle::Pending(vec![files[2].clone()]));
        let Settle::Pending(rest) = settled.state else {
            unreachable!()
        };
        env.apply(&rest).unwrap();
        let names: Vec<_> = fs::read_dir(&env.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.eq_ignore_ascii_case("foo.rs"))
            .collect();
        assert_eq!(names, vec![OsStr::new("foo.rs").to_owned()]);
        assert_eq!(env.settle(&files).state, Settle::AllAfter);
    });
}

#[test]
fn on_a_folding_directory_found_by_probe_a_case_only_landing_settles_all_after() {
    let env = setup(&[("Foo.rs", FILE, b"old\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    land::with_test_fs(probe_only(), || {
        let files = vec![
            env.change("Foo.rs", Some((FILE, b"old\n")), None),
            env.change("foo.rs", None, Some((FILE, b"new\n"))),
        ];
        env.apply(&files).unwrap();
        assert_eq!(env.settle(&files).state, Settle::AllAfter);
    });
}

// ---------------------------------------------------------------------------------------------
// A restore never overwrites (re-review round 2, finding 3): without the no-replace rename, a
// taken original stays in its slot, reported, rather than being renamed back by a plain
// renameat that could land on a file created in between.

#[test]
fn without_no_replace_settle_keeps_a_taken_original_in_its_slot() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let dir = env.dir.clone();
    let hooks = LandHooks {
        at_write: Some(Box::new(move |_: &Path| {
            fs::write(dir.join("gone"), b"user\n")
        })),
        after_swap: Some(Box::new(|_: &Path| panic!("crash after the move"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    let slot = env.stage().path.join(land::slot_name(Path::new("gone")));
    let no_atomic = land::TestFs {
        no_atomic_calls: true,
        ..land::TestFs::default()
    };
    let settled = land::with_test_fs(no_atomic, || env.settle(&files));
    match &settled.stage {
        StageStatus::NotRemoved { reason } => {
            assert!(
                reason.contains(&land::slot_name(Path::new("gone"))),
                "{reason}"
            )
        }
        other => panic!("expected NotRemoved, got {other:?}"),
    }
    assert!(
        !env.exists("gone"),
        "settle renamed back without no-replace"
    );
    assert_eq!(fs::read(&slot).unwrap(), b"user\n");
    // With the call available, the next settle puts it back.
    let settled = env.settle(&files);
    assert_eq!(settled.stage, StageStatus::Removed);
    assert_eq!(env.read("gone"), b"user\n");
}

#[test]
fn without_no_replace_apply_keeps_a_taken_original_in_its_slot() {
    let env = setup(&[("gone", FILE, b"g\n")]);
    let files = vec![env.change("gone", Some((FILE, b"g\n")), None)];
    let slot = env.stage().path.join(land::slot_name(Path::new("gone")));
    let s2 = slot.clone();
    let hooks = LandHooks {
        force_fallback: true,
        // What was moved in is not what was checked: it must go back, and cannot.
        after_swap: Some(Box::new(move |_: &Path| fs::write(&s2, b"user\n"))),
        ..LandHooks::default()
    };
    // The target changed (its content is in the slot), so this is Partial, naming the slot.
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Partial { renamed, error }) => {
            assert_eq!(renamed, paths(&["gone"]));
            assert!(
                error.to_string().contains(&*slot.to_string_lossy()),
                "{error}"
            )
        }
        other => panic!("expected Partial, got {other:?}"),
    }
    assert!(!env.exists("gone"));
    assert_eq!(fs::read(&slot).unwrap(), b"user\n");
}

#[test]
fn a_stage_kept_after_a_successful_landing_is_reported() {
    // Re-review round 2: a foreign file dropped into the stage keeps it, and the landing's
    // own result says so.
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let stage = env.stage().path;
    let s2 = stage.clone();
    let hooks = LandHooks {
        after_temps: Some(Box::new(move || {
            fs::write(s2.join("foreign"), b"not ours\n")
        })),
        ..LandHooks::default()
    };
    let landed = env.apply_hooked(&files, &hooks).unwrap();
    match &landed.stage {
        StageStatus::NotRemoved { reason } => assert!(reason.contains("foreign"), "{reason}"),
        other => panic!("expected NotRemoved, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"a2\n");
    assert_eq!(fs::read(stage.join("foreign")).unwrap(), b"not ours\n");
}

#[test]
fn a_stage_kept_after_a_tree_moved_landing_is_reported() {
    // Final review: a foreign file in the stage, and an edit that makes the landing Moved.
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let (stage, dir) = (env.stage().path, env.dir.clone());
    let s2 = stage.clone();
    let hooks = LandHooks {
        after_temps: Some(Box::new(move || {
            fs::write(s2.join("notes.txt"), b"mine\n")?;
            fs::write(dir.join("a.txt"), b"edited\n")
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::Moved {
            paths: p,
            stage: kept,
        }) => {
            assert_eq!(p, paths(&["a.txt"]));
            match kept {
                StageStatus::NotRemoved { reason } => {
                    assert!(reason.contains("notes.txt"), "{reason}")
                }
                other => panic!("expected NotRemoved, got {other:?}"),
            }
        }
        other => panic!("expected Moved, got {other:?}"),
    }
    assert_eq!(env.read("a.txt"), b"edited\n");
    assert_eq!(fs::read(stage.join("notes.txt")).unwrap(), b"mine\n");
}

#[test]
fn a_branch_changed_landing_reports_its_stage() {
    let env = setup(&[("a.txt", FILE, b"a\n")]);
    let files = vec![env.change("a.txt", Some((FILE, b"a\n")), Some((FILE, b"a2\n")))];
    let (fx, dir) = (&env.fx, env.dir.clone());
    let hooks = LandHooks {
        after_temps: Some(Box::new(move || {
            fx.git(&dir, &["checkout", "-q", "-b", "other"]);
            Ok(())
        })),
        ..LandHooks::default()
    };
    match env.apply_hooked(&files, &hooks) {
        Err(LandError::BranchChanged { stage, renamed }) => {
            assert!(renamed.is_empty());
            assert_eq!(stage, StageStatus::Removed);
        }
        other => panic!("expected BranchChanged, got {other:?}"),
    }
}

#[test]
fn a_new_file_under_a_filter_rule_is_never_streamed_into_the_snapshot() {
    // Greptile on PR #33: attributes were read only for HEAD's paths, so a new untracked file
    // under `private/** filter=git-crypt` went into the harness repo as plaintext.
    let env = setup(&[
        (".gitattributes", FILE, b"private/** filter=git-crypt\n"),
        ("private/old.txt", FILE, b"ciphertext\n"),
    ]);
    let secret = b"PLAINTEXT THE USER ENCRYPTS\n";
    put(&env.dir, "private/new.txt", FILE, secret);
    put(&env.dir, "public.txt", FILE, b"fine\n");
    let snap = env.snapshot();
    let tree = env.tree(&snap.tree);
    assert!(
        tree.iter().all(|(p, ..)| p != Path::new("private/new.txt")),
        "{tree:?}"
    );
    assert!(tree.iter().any(|(p, ..)| p == Path::new("public.txt")));
    assert!(
        snap.flags
            .iter()
            .any(|f| matches!(f, Flag::Filtered { path, attr }
            if path == Path::new("private/new.txt") && attr.contains("filter=git-crypt"))),
        "{:?}",
        snap.flags
    );
    // The bytes never reached the harness repo.
    let out = std::process::Command::new("git")
        .args(["hash-object", "--no-filters", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(secret)?;
            c.wait_with_output()
        })
        .unwrap();
    let sha = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    let present = env.fx.git_output(
        &env.fx.root,
        &[
            &format!("--git-dir={}", env.h.path().display()),
            "cat-file",
            "-e",
            &sha,
        ],
    );
    assert!(
        !present.status.success(),
        "the plaintext blob is in the harness repo"
    );
}

#[test]
fn a_failure_right_after_a_change_is_partial_for_every_kind() {
    // Greptile on PR #33: a path whose target had changed was recorded only after later
    // fallible steps, so an error there read as "nothing written".
    for (kind, files_at, change) in [
        ("add", &[][..], ("new.txt", None, Some(&b"n\n"[..]))),
        (
            "modify",
            &[("a.txt", FILE, &b"a\n"[..])][..],
            ("a.txt", Some(&b"a\n"[..]), Some(&b"a2\n"[..])),
        ),
        (
            "delete",
            &[("gone", FILE, &b"g\n"[..])][..],
            ("gone", Some(&b"g\n"[..]), None),
        ),
    ] {
        let env = setup(files_at);
        let (path, before, after) = change;
        let files = vec![env.change(path, before.map(|b| (FILE, b)), after.map(|a| (FILE, a)))];
        let hooks = LandHooks {
            after_change: fail_on(
                |_: &Path| true,
                || std::io::Error::from_raw_os_error(libc::EMFILE),
            ),
            ..LandHooks::default()
        };
        match env.apply_hooked(&files, &hooks) {
            Err(LandError::Partial { renamed, error }) => {
                assert_eq!(renamed, paths(&[path]), "{kind}");
                assert_eq!(error.raw_os_error(), Some(libc::EMFILE), "{kind}: {error}");
            }
            other => panic!("{kind}: expected Partial, got {other:?}"),
        }
        let settled = env.settle(&files);
        assert_eq!(settled.state, Settle::AllAfter, "{kind}");
        assert!(!env.stage_exists(), "{kind}");
    }
}

#[test]
fn a_crash_before_the_rmdir_of_a_case_only_directory_rename_rolls_forward() {
    // Greptile on PR #33: `Dir/x` is gone but the emptied `Dir` is not, so the roll-forward
    // over `[dir/x add]` met a folded, empty `Dir` and was Moved on every retry.
    let env = setup(&[("Dir/x", FILE, b"x\n")]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    let files = vec![
        env.change("Dir/x", Some((FILE, b"x\n")), None),
        env.change("dir/x", None, Some((FILE, b"x2\n"))),
    ];
    let hooks = LandHooks {
        after_swap: Some(Box::new(|_: &Path| panic!("crash before the rmdir pass"))),
        ..LandHooks::default()
    };
    env.apply_crashing(&files, &hooks);
    let settled = env.settle(&files);
    assert_eq!(settled.state, Settle::Pending(vec![files[1].clone()]));
    assert!(env.dir.join("Dir").is_dir());
    let Settle::Pending(rest) = settled.state else {
        unreachable!()
    };
    env.apply(&rest).unwrap();
    let names: Vec<_> = fs::read_dir(&env.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.eq_ignore_ascii_case("dir"))
        .collect();
    assert_eq!(names, vec![OsStr::new("dir").to_owned()]);
    assert_eq!(env.read("dir/x"), b"x2\n");
    assert_eq!(env.settle(&files).state, Settle::AllAfter);
}

/// Whether `bytes` are a blob in the harness repo.
fn in_harness(env: &Env, bytes: &[u8]) -> bool {
    let out = std::process::Command::new("git")
        .args(["hash-object", "--no-filters", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(bytes)?;
            c.wait_with_output()
        })
        .unwrap();
    let sha = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    env.fx
        .git_output(
            &env.fx.root,
            &[
                &format!("--git-dir={}", env.h.path().display()),
                "cat-file",
                "-e",
                &sha,
            ],
        )
        .status
        .success()
}

fn filtered(snap: &Snapshot, path: &str) -> bool {
    snap.flags
        .iter()
        .any(|f| matches!(f, Flag::Filtered { path: p, .. } if p == Path::new(path)))
}

fn in_tree(env: &Env, snap: &Snapshot, path: &str) -> Option<String> {
    env.tree(&snap.tree)
        .into_iter()
        .find(|(p, ..)| p == Path::new(path))
        .map(|(_, _, id)| id)
}

#[test]
fn a_new_gitattributes_with_a_filter_keeps_its_subtree_out() {
    // PR #33 re-review: git-crypt's pre-commit layout, a new vault/.gitattributes with a
    // filter, is read by no committed rule.
    let env = setup(&[]);
    put(
        &env.dir,
        "vault/.gitattributes",
        FILE,
        b"* filter=fake diff=fake\n",
    );
    let secret = b"TOKEN PLAINTEXT\n";
    put(&env.dir, "vault/token", FILE, secret);
    put(&env.dir, "elsewhere.txt", FILE, b"fine\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "vault/token").is_none());
    assert!(filtered(&snap, "vault/token"), "{:?}", snap.flags);
    assert!(
        !in_harness(&env, secret),
        "the plaintext blob is in the harness repo"
    );
    assert!(in_tree(&env, &snap, "elsewhere.txt").is_some());
}

#[test]
fn a_harmless_gitattributes_edit_blocks_nothing() {
    let env = setup(&[(".gitattributes", FILE, b"*.md diff\n")]);
    let edited = b"*.md diff\n*.md linguist-documentation\n# note\n";
    put(&env.dir, ".gitattributes", FILE, edited);
    put(&env.dir, "docs/new.md", FILE, b"new\n");
    let snap = env.snapshot();
    assert!(
        in_tree(&env, &snap, "docs/new.md").is_some(),
        "{:?}",
        snap.flags
    );
    assert!(snap.flags.is_empty(), "{:?}", snap.flags);
    assert_eq!(
        in_tree(&env, &snap, ".gitattributes"),
        Some(env.h.hash_blob(edited).unwrap().to_string())
    );
}

#[test]
fn a_changed_root_gitattributes_with_a_filter_covers_the_whole_tree() {
    let env = setup(&[(".gitattributes", FILE, b"*.md diff\n")]);
    put(
        &env.dir,
        ".gitattributes",
        FILE,
        b"*.md diff\nsecret/** filter=git-crypt\n",
    );
    put(&env.dir, "secret/key", FILE, b"KEY\n");
    put(&env.dir, "anywhere/new.txt", FILE, b"NEW\n");
    put(&env.dir, "README.md", FILE, b"edited readme\n");
    let base_readme = env.h.hash_blob(b"hello\n").unwrap().to_string();
    let snap = env.snapshot();
    for p in ["secret/key", "anywhere/new.txt"] {
        assert!(in_tree(&env, &snap, p).is_none(), "{p}");
        assert!(filtered(&snap, p), "{p}: {:?}", snap.flags);
    }
    // A tracked file under the changed rules keeps its base, flagged; never streamed.
    assert_eq!(in_tree(&env, &snap, "README.md"), Some(base_readme));
    assert!(filtered(&snap, "README.md"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"edited readme\n"));
    assert!(!in_harness(&env, b"KEY\n"));
}

#[test]
fn a_new_gitattributes_spelled_with_a_long_s_keeps_its_subtree_out() {
    // APFS folds U+017F to `s`, so git in the user's checkout reads `.gitattribute\u{17f}` as
    // `.gitattributes`. On a case-sensitive filesystem git ignores the file, and holding the
    // subtree fails closed.
    let env = setup(&[]);
    put(
        &env.dir,
        "vault/.gitattribute\u{17f}",
        FILE,
        b"* filter=fake\n",
    );
    let secret = b"LONG S PLAINTEXT\n";
    put(&env.dir, "vault/token", FILE, secret);
    put(&env.dir, "elsewhere.txt", FILE, b"fine\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "vault/token").is_none());
    assert!(filtered(&snap, "vault/token"), "{:?}", snap.flags);
    assert!(!in_harness(&env, secret));
    assert!(in_tree(&env, &snap, "elsewhere.txt").is_some());
}

/// The premise of the two tests around it, on the Mac itself: APFS opens
/// `.gitattribute\u{17f}` as `.gitattributes`, so git in the checkout applies its rules.
#[cfg(target_os = "macos")]
#[test]
fn apfs_git_reads_a_gitattributes_spelled_with_a_long_s() {
    let env = setup(&[]);
    if !case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem is case-sensitive");
        return;
    }
    put(
        &env.dir,
        "vault/.gitattribute\u{17f}",
        FILE,
        b"* filter=fake\n",
    );
    let out = env
        .fx
        .git(&env.dir, &["check-attr", "filter", "vault/token"]);
    assert_eq!(out.trim(), "vault/token: filter: fake");
}

#[test]
fn a_committed_gitattributes_spelled_with_a_long_s_is_still_checked() {
    // `check-attr --source=<base>` matches tree names exactly, so it applies no rule of a
    // committed `.gitattribute\u{17f}`, while git in an APFS checkout reads it. Being committed
    // does not exempt it: its rules may convert content, so the tree fails closed.
    let env = setup(&[(
        ".gitattribute\u{17f}",
        FILE,
        b"secret/** filter=git-crypt\n",
    )]);
    put(&env.dir, "secret/key", FILE, b"KEY LONG S\n");
    put(&env.dir, "README.md", FILE, b"edited readme long s\n");
    let base_readme = env.h.hash_blob(b"hello\n").unwrap().to_string();
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "secret/key").is_none());
    assert!(filtered(&snap, "secret/key"), "{:?}", snap.flags);
    assert_eq!(in_tree(&env, &snap, "README.md"), Some(base_readme));
    assert!(filtered(&snap, "README.md"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"KEY LONG S\n"));
    assert!(!in_harness(&env, b"edited readme long s\n"));
}

#[test]
fn a_committed_gitattributes_in_upper_case_is_still_checked() {
    // Review m1: on bb45328 the guard matched `.GITATTRIBUTES` by ASCII case and then exempted
    // it as committed, though `check-attr --source=<base>` reads only the exact name.
    let env = setup(&[(".GITATTRIBUTES", FILE, b"secret/** filter=git-crypt\n")]);
    put(&env.dir, "secret/key", FILE, b"KEY UPPER\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "secret/key").is_none());
    assert!(filtered(&snap, "secret/key"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"KEY UPPER\n"));
}

#[test]
fn a_gitignore_in_upper_case_keeps_what_it_ignores_out() {
    // Review m2: git in a case-insensitive checkout reads `.GITIGNORE` as `.gitignore`. On a
    // case-sensitive filesystem git does not, and leaving the files out only fails closed.
    let env = setup(&[]);
    put(&env.dir, ".GITIGNORE", FILE, b"local.cfg\n");
    put(&env.dir, "local.cfg", FILE, b"LOCAL SETTING\n");
    put(&env.dir, "sub/.gitignor\u{e9}", FILE, b"other.cfg\n");
    put(&env.dir, "sub/other.cfg", FILE, b"OTHER\n");
    put(&env.dir, "kept.txt", FILE, b"kept\n");
    let snap = env.snapshot();
    assert!(
        in_tree(&env, &snap, "local.cfg").is_none(),
        "{:?}",
        snap.flags
    );
    assert!(!in_harness(&env, b"LOCAL SETTING\n"));
    assert!(in_tree(&env, &snap, ".GITIGNORE").is_some());
    assert!(in_tree(&env, &snap, "kept.txt").is_some());
    // A name that only looks alike is not an ignore file.
    assert!(in_tree(&env, &snap, "sub/other.cfg").is_some());
}

#[test]
fn an_alias_gitignore_never_re_includes_what_a_real_one_ignores() {
    // PR #48: where names do not fold, git reads only `.gitignore`, so a `!` line in a
    // `.GITIGNORE` must not bring back a file git ignores. A deeper directory's rules are
    // checked first, so `sub/.GITIGNORE` would otherwise undo the root's `*.cfg`. Both files
    // exist on any filesystem; where names fold, git reads the alias and would capture
    // `sub/local.cfg`, so leaving it out there only fails closed.
    let env = setup(&[]);
    put(&env.dir, ".gitignore", FILE, b"*.cfg\n");
    put(&env.dir, "sub/.GITIGNORE", FILE, b"!local.cfg\n");
    put(&env.dir, "sub/local.cfg", FILE, b"LOCAL NESTED\n");
    put(&env.dir, "sub/kept.txt", FILE, b"kept\n");
    let snap = env.snapshot();
    assert!(
        in_tree(&env, &snap, "sub/local.cfg").is_none(),
        "{:?}",
        snap.flags
    );
    assert!(!in_harness(&env, b"LOCAL NESTED\n"));
    assert!(in_tree(&env, &snap, "sub/kept.txt").is_some());
}

#[test]
fn an_alias_gitignore_beside_the_real_one_never_re_includes() {
    // The same directory, possible only where names do not fold.
    let env = setup(&[]);
    if case_insensitive(&env.dir) {
        eprintln!("skipped: the temp filesystem folds case, so both files cannot exist");
        return;
    }
    put(&env.dir, ".gitignore", FILE, b"local.cfg\n");
    put(&env.dir, ".GITIGNORE", FILE, b"!local.cfg\n");
    put(&env.dir, "local.cfg", FILE, b"LOCAL BESIDE\n");
    let snap = env.snapshot();
    assert!(
        in_tree(&env, &snap, "local.cfg").is_none(),
        "{:?}",
        snap.flags
    );
    assert!(!in_harness(&env, b"LOCAL BESIDE\n"));
}

#[test]
fn an_alias_gitignore_applies_only_its_ignore_lines() {
    // Runs on any filesystem: an alias's negations are dropped, so `!local.cfg` cannot undo
    // its own `*.cfg`. Where names fold git would capture `local.cfg`; leaving it out only
    // fails closed.
    let env = setup(&[]);
    put(&env.dir, ".GITIGNORE", FILE, b"*.cfg\n!local.cfg\n");
    put(&env.dir, "local.cfg", FILE, b"LOCAL ALONE\n");
    put(&env.dir, "kept.txt", FILE, b"kept\n");
    let snap = env.snapshot();
    assert!(
        in_tree(&env, &snap, "local.cfg").is_none(),
        "{:?}",
        snap.flags
    );
    assert!(in_tree(&env, &snap, "kept.txt").is_some());
}

fn mkfifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

/// Whether `snap` flags `path` as not read for its rules, without refusing it.
fn rules_not_read(snap: &Snapshot, path: &str) -> bool {
    snap.flags.iter().any(|f| {
        matches!(f, Flag::CaptureRefused { path: p, reason }
            if p == Path::new(path) && reason.contains("not a regular file"))
    })
}

#[test]
fn a_directory_named_with_a_fullwidth_dot_is_not_an_ignore_file() {
    // Post-merge review of PR #48: U+FF0E folds to `.` under NFKC only, which no filesystem
    // does, so "\u{ff0e}gitignore" is an ordinary name. As a directory at the root it made every
    // snapshot fail; in `sub/` it kept `sub/` at its base.
    let env = setup(&[]);
    put(&env.dir, "\u{ff0e}gitignore/inner.txt", FILE, b"inner\n");
    put(&env.dir, "sub/\u{ff0e}gitignore/x", FILE, b"x\n");
    put(&env.dir, "sub/new.txt", FILE, b"SUB NEW\n");
    put(
        &env.dir,
        "README.md",
        FILE,
        b"edited past a fullwidth dot\n",
    );
    // As a file it holds rules no git reads, on any filesystem.
    put(&env.dir, "other/\u{ff0e}gitignore", FILE, b"*.cfg\n");
    put(&env.dir, "other/local.cfg", FILE, b"NOT IGNORED\n");
    let snap = env.snapshot();
    for p in [
        "other/local.cfg",
        "\u{ff0e}gitignore/inner.txt",
        "sub/\u{ff0e}gitignore/x",
        "sub/new.txt",
    ] {
        assert!(in_tree(&env, &snap, p).is_some(), "{p}: {:?}", snap.flags);
    }
    assert_eq!(
        in_tree(&env, &snap, "README.md"),
        Some(
            env.h
                .hash_blob(b"edited past a fullwidth dot\n")
                .unwrap()
                .to_string()
        )
    );
    assert!(snap.flags.is_empty(), "{:?}", snap.flags);
}

#[test]
fn a_directory_named_as_an_alias_gitignore_gives_no_rules_and_a_flag() {
    // `.GITIGNORE/` folds to `.gitignore` on every filesystem, but git reads no rules from a
    // directory: it is walked as one and flagged, never refused, at the root or below.
    let env = setup(&[]);
    put(&env.dir, ".GITIGNORE/inner.txt", FILE, b"root inner\n");
    put(&env.dir, "sub/.GITIGNORE/x", FILE, b"sub inner\n");
    put(&env.dir, "sub/new.txt", FILE, b"SUB NEW 2\n");
    put(&env.dir, "README.md", FILE, b"edited past an alias dir\n");
    let snap = env.snapshot();
    for p in [".GITIGNORE/inner.txt", "sub/.GITIGNORE/x", "sub/new.txt"] {
        assert!(in_tree(&env, &snap, p).is_some(), "{p}: {:?}", snap.flags);
    }
    assert!(rules_not_read(&snap, ".GITIGNORE"), "{:?}", snap.flags);
    assert!(rules_not_read(&snap, "sub/.GITIGNORE"), "{:?}", snap.flags);
    assert_eq!(
        in_tree(&env, &snap, "README.md"),
        Some(
            env.h
                .hash_blob(b"edited past an alias dir\n")
                .unwrap()
                .to_string()
        )
    );
}

#[test]
fn an_unreadable_alias_gitignore_leaves_out_everything_untracked_under_it() {
    // PR #49 review Q4: rules that cannot be read safely are unknown, so every untracked path
    // under an alias holding them is left out, as if ignored, and flagged; tracked edits still
    // flow, and the tree is not frozen at its base. Only the exact `.gitignore` keeps its
    // directory at its base (and fails the snapshot at the root).
    let env = setup(&[("sub/tracked.txt", FILE, b"tracked\n")]);
    let mut big = b"local.cfg\n".to_vec();
    big.extend(std::iter::repeat_n(b'#', 200));
    put(&env.dir, ".GITIGNORE", FILE, &big);
    put(&env.dir, "local.cfg", FILE, b"OVERSIZE ALIAS\n");
    put(&env.dir, "sub/new.txt", FILE, b"UNTRACKED UNDER ALIAS\n");
    put(&env.dir, "README.md", FILE, b"edited under an alias\n");
    put(&env.dir, "sub/tracked.txt", FILE, b"tracked edit\n");
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let snap = snapshot::take(
        &env.h,
        &env.user,
        &env.lock,
        "refs/fusor/snapshot/s1/78",
        caps,
        &env.ignore(),
    )
    .unwrap();
    for p in ["local.cfg", "sub/new.txt"] {
        assert!(in_tree(&env, &snap, p).is_none(), "{p}: {:?}", snap.flags);
    }
    assert!(!in_harness(&env, b"OVERSIZE ALIAS\n"));
    assert!(!in_harness(&env, b"UNTRACKED UNDER ALIAS\n"));
    for (p, data) in [
        ("README.md", &b"edited under an alias\n"[..]),
        ("sub/tracked.txt", b"tracked edit\n"),
    ] {
        assert_eq!(
            in_tree(&env, &snap, p),
            Some(env.h.hash_blob(data).unwrap().to_string()),
            "{p}: {:?}",
            snap.flags
        );
    }
    assert!(
        snap.flags
            .iter()
            .any(|f| matches!(f, Flag::Oversize { path } if path == Path::new(".GITIGNORE"))),
        "{:?}",
        snap.flags
    );
}

#[test]
fn an_alias_gitattributes_that_is_a_fifo_still_holds_its_subtree() {
    // PR #49 review m1: git reads a FIFO `.GITATTRIBUTES` (check-attr gives its filter), so only
    // a directory alias holds no rules. Any other kind still holds the subtree.
    let env = setup(&[]);
    fs::create_dir_all(env.dir.join("v")).unwrap();
    mkfifo(&env.dir.join("v/.GITATTRIBUTES"));
    put(&env.dir, "v/token", FILE, b"FIFO TOKEN\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "v/token").is_none());
    assert!(filtered(&snap, "v/token"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"FIFO TOKEN\n"));
}

#[test]
fn rules_files_named_with_hfs_ignorable_code_points_are_read() {
    // PR #49 review: HFS+ ignores the TN1150 zero-width code points, so
    // `.git\u{200c}attributes` and `.gitignore\u{feff}` open the exact names there and git
    // applies them. The fold decides, so this holds on any filesystem.
    let env = setup(&[]);
    put(
        &env.dir,
        "v/.git\u{200c}attributes",
        FILE,
        b"* filter=fake\n",
    );
    put(&env.dir, "v/token", FILE, b"ZWNJ TOKEN\n");
    put(
        &env.dir,
        "w/.gitignore\u{feff}",
        FILE,
        b"*.cfg\n!keep.cfg\n",
    );
    put(&env.dir, "w/local.cfg", FILE, b"BOM IGNORED\n");
    put(&env.dir, "w/keep.cfg", FILE, b"BOM NEGATED\n");
    put(&env.dir, "w/kept.txt", FILE, b"kept\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "v/token").is_none());
    assert!(filtered(&snap, "v/token"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"ZWNJ TOKEN\n"));
    // Its `!` lines are dropped, as any alias's are.
    for p in ["w/local.cfg", "w/keep.cfg"] {
        assert!(in_tree(&env, &snap, p).is_none(), "{p}: {:?}", snap.flags);
    }
    assert!(in_tree(&env, &snap, "w/kept.txt").is_some());
}

#[test]
fn a_directory_named_as_a_gitattributes_alias_taints_nothing() {
    // The `.gitattributes` equivalents: a fullwidth-dot name is not an alias at all, and an
    // alias that is a directory holds no rules, so neither holds its subtree's new files.
    let env = setup(&[]);
    put(&env.dir, "\u{ff0e}gitattributes/x", FILE, b"x\n");
    put(&env.dir, "new-root.txt", FILE, b"NEW ROOT\n");
    put(&env.dir, "a/\u{ff0e}gitattributes/x", FILE, b"x\n");
    put(&env.dir, "a/new.txt", FILE, b"NEW A\n");
    put(&env.dir, "b/.GITATTRIBUTES/x", FILE, b"x\n");
    put(&env.dir, "b/new.txt", FILE, b"NEW B\n");
    // As a file it holds rules no git reads, on any filesystem.
    put(
        &env.dir,
        "c/\u{ff0e}gitattributes",
        FILE,
        b"* filter=fake\n",
    );
    put(&env.dir, "c/new.txt", FILE, b"NEW C\n");
    let snap = env.snapshot();
    for p in [
        "new-root.txt",
        "a/new.txt",
        "b/new.txt",
        "b/.GITATTRIBUTES/x",
        "c/new.txt",
    ] {
        assert!(in_tree(&env, &snap, p).is_some(), "{p}: {:?}", snap.flags);
        assert!(!filtered(&snap, p), "{p}: {:?}", snap.flags);
    }
    assert!(
        rules_not_read(&snap, "b/.GITATTRIBUTES"),
        "{:?}",
        snap.flags
    );
}

#[test]
fn a_root_directory_named_as_a_rules_alias_never_fails_a_snapshot() {
    // Greptile on PR #49: the snapshot read the root's macros by opening the exact
    // `.gitattributes`, which a case-folding filesystem serves from a `.GITATTRIBUTES/`
    // directory, and failed on "is not a regular file". The root's entry is decided by its
    // name as listed: an alias that is not a file gives no macros. `.GITIGNORE/` too.
    for alias in [".GITATTRIBUTES", ".GITIGNORE", ".gitattribute\u{17f}"] {
        let env = setup(&[]);
        put(&env.dir, &format!("{alias}/inner.txt"), FILE, b"inner\n");
        put(&env.dir, "new.txt", FILE, b"NEW AT ROOT\n");
        let snap = snapshot::take(
            &env.h,
            &env.user,
            &env.lock,
            "refs/fusor/snapshot/s1/79",
            Caps::default(),
            &env.ignore(),
        )
        .unwrap_or_else(|e| panic!("{alias}: {e}"));
        for p in ["new.txt".to_owned(), format!("{alias}/inner.txt")] {
            assert!(
                in_tree(&env, &snap, &p).is_some(),
                "{alias}: {p}: {:?}",
                snap.flags
            );
            assert!(!filtered(&snap, &p), "{alias}: {p}: {:?}", snap.flags);
        }
        assert!(rules_not_read(&snap, alias), "{alias}: {:?}", snap.flags);
    }
}

#[test]
fn a_task_root_directory_named_as_an_attributes_alias_never_fails_its_capture() {
    // `capture_task` reads its work tree's root macros the same way.
    let env = setup(&[]);
    let snap = env.snapshot();
    let work = env.fx.root.join("work");
    put(&work, "README.md", FILE, b"hello\n");
    put(&work, "src/lib.rs", FILE, b"lib\n");
    put(&work, ".GITATTRIBUTES/inner.txt", FILE, b"inner\n");
    put(&work, "new.txt", FILE, b"NEW IN TASK\n");
    let c = snapshot::capture_task(
        &env.h,
        &env.user,
        &work,
        &snap.commit,
        "refs/fusor/task/t1/1",
        Caps::default(),
        &env.ignore(),
        "refs/fusor/base/s1/t1",
        &fusor_secrets::Scanner::empty(),
    )
    .unwrap();
    let tree = env.tree(&c.tree);
    for p in ["new.txt", ".GITATTRIBUTES/inner.txt"] {
        assert!(
            tree.iter().any(|(q, ..)| q == Path::new(p)),
            "{p}: {tree:?}"
        );
    }
    assert!(
        !c.flags.iter().any(|f| matches!(f, Flag::Filtered { .. })),
        "{:?}",
        c.flags
    );
}

#[test]
fn many_alias_rules_files_in_one_directory_share_one_byte_budget() {
    // Greptile on PR #49: each alias's rules were read up to the cap and kept, so thousands of
    // aliases in one directory could hold gigabytes. Aliases there read at most the cap
    // together; past it their rules are unknown, so the directory fails closed as for an
    // unreadable alias: untracked paths under ignore aliases are left out, new files under
    // attributes aliases are held. HFS+'s ignored code points make many aliases on any
    // filesystem.
    let env = setup(&[("w/tracked.txt", FILE, b"tracked\n")]);
    let benign = format!("*.md diff\n{}\n", "#".repeat(40));
    for zw in ['\u{200c}', '\u{200d}', '\u{200e}'] {
        put(
            &env.dir,
            &format!("v/.git{zw}attributes"),
            FILE,
            benign.as_bytes(),
        );
        put(
            &env.dir,
            &format!("w/.git{zw}ignore"),
            FILE,
            benign.as_bytes(),
        );
    }
    put(&env.dir, "v/new.txt", FILE, b"NEW UNDER ATTR ALIASES\n");
    put(&env.dir, "w/new.txt", FILE, b"NEW UNDER IGNORE ALIASES\n");
    put(&env.dir, "w/tracked.txt", FILE, b"tracked edit\n");
    put(&env.dir, "elsewhere.txt", FILE, b"fine\n");
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let snap = snapshot::take(
        &env.h,
        &env.user,
        &env.lock,
        "refs/fusor/snapshot/s1/80",
        caps,
        &env.ignore(),
    )
    .unwrap();
    assert!(in_tree(&env, &snap, "v/new.txt").is_none());
    assert!(filtered(&snap, "v/new.txt"), "{:?}", snap.flags);
    assert!(
        in_tree(&env, &snap, "w/new.txt").is_none(),
        "{:?}",
        snap.flags
    );
    assert!(!in_harness(&env, b"NEW UNDER IGNORE ALIASES\n"));
    assert_eq!(
        in_tree(&env, &snap, "w/tracked.txt"),
        Some(env.h.hash_blob(b"tracked edit\n").unwrap().to_string())
    );
    assert!(in_tree(&env, &snap, "elsewhere.txt").is_some());
}

#[test]
fn a_rule_in_info_attributes_keeps_a_new_file_out() {
    // info/attributes is read live by check-attr, --source or not.
    let env = setup(&[]);
    fs::write(
        env.dir.join(".git/info/attributes"),
        b"*.secret filter=crypt\n",
    )
    .unwrap();
    put(&env.dir, "a.secret", FILE, b"S\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "a.secret").is_none());
    assert!(filtered(&snap, "a.secret"));
}

#[test]
fn an_over_cap_changed_gitattributes_fails_closed() {
    let env = setup(&[]);
    let mut big = b"*.md diff\n".to_vec();
    big.extend(std::iter::repeat_n(b'#', 200));
    big.push(b'\n');
    put(&env.dir, "d/.gitattributes", FILE, &big);
    put(&env.dir, "d/new.txt", FILE, b"small\n");
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let snap = snapshot::take(
        &env.h,
        &env.user,
        &env.lock,
        "refs/fusor/snapshot/s1/77",
        caps,
        &env.ignore(),
    )
    .unwrap();
    assert!(in_tree(&env, &snap, "d/new.txt").is_none());
    assert!(filtered(&snap, "d/new.txt"), "{:?}", snap.flags);
}

#[test]
fn a_macro_redefining_an_allowlisted_name_fails_closed() {
    // PR #33 re-review: `[attr]delta filter=fake` makes `* delta` set a filter.
    let env = setup(&[(".gitattributes", FILE, b"[attr]delta filter=fake\n")]);
    put(&env.dir, "vault/.gitattributes", FILE, b"* delta\n");
    put(&env.dir, "vault/token", FILE, b"TOKEN\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "vault/token").is_none());
    assert!(filtered(&snap, "vault/token"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"TOKEN\n"));
}

#[test]
fn a_macro_in_the_global_attributes_file_also_counts() {
    let env = setup(&[]);
    let global = env.fx.root.join("attrs");
    fs::write(&global, b"[attr]binary filter=fake\n").unwrap();
    env.fx.global_config(&format!(
        "[core]\n\tattributesFile = {}\n",
        global.display()
    ));
    put(&env.dir, "vault/.gitattributes", FILE, b"* binary\n");
    put(&env.dir, "vault/token", FILE, b"TOKEN2\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "vault/token").is_none());
    assert!(filtered(&snap, "vault/token"), "{:?}", snap.flags);
}

#[test]
fn a_macro_redefining_a_linguist_name_fails_closed() {
    // Greptile on PR #33: `linguist-*` is allowed by prefix, so a macro of that name must be
    // denied too.
    let env = setup(&[(
        ".gitattributes",
        FILE,
        b"[attr]linguist-secret filter=fake\n",
    )]);
    put(
        &env.dir,
        "vault/.gitattributes",
        FILE,
        b"* linguist-secret\n",
    );
    put(&env.dir, "vault/token", FILE, b"TOKEN3\n");
    let snap = env.snapshot();
    assert!(in_tree(&env, &snap, "vault/token").is_none());
    assert!(filtered(&snap, "vault/token"), "{:?}", snap.flags);
    assert!(!in_harness(&env, b"TOKEN3\n"));
}

/// Runs `f` on its own thread and fails if it has not returned within 20 seconds, so a read
/// that blocks fails the test instead of hanging it.
fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(20))
        .expect("the snapshot blocked")
}

fn make_fifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is NUL-terminated.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

/// The error of a snapshot of a repo set up by `prepare`, as text.
fn snapshot_error(prepare: impl FnOnce(&Env) + Send + 'static) -> String {
    within(move || {
        let env = setup(&[]);
        prepare(&env);
        match env.try_snapshot() {
            Ok(s) => format!("unexpectedly Ok: {:?}", s.flags),
            Err(e) => e.to_string(),
        }
    })
}

#[test]
fn an_oversize_root_gitattributes_fails_the_snapshot() {
    let err = snapshot_error(|env| {
        let mut big = b"*.md diff\n".to_vec();
        big.resize((1 << 20) + 10, b'#');
        fs::write(env.dir.join(".gitattributes"), big).unwrap();
    });
    assert!(!err.starts_with("unexpectedly Ok"), "{err}");
    assert!(
        err.contains(".gitattributes") && err.contains("over"),
        "{err}"
    );
}

#[test]
fn a_fifo_root_gitattributes_fails_the_snapshot_without_blocking() {
    let err = snapshot_error(|env| make_fifo(&env.dir.join(".gitattributes")));
    assert!(!err.starts_with("unexpectedly Ok"), "{err}");
    assert!(
        err.contains(".gitattributes") && err.contains("regular file"),
        "{err}"
    );
}

#[test]
fn a_fifo_global_attributes_file_fails_the_snapshot_without_blocking() {
    let err = snapshot_error(|env| {
        let fifo = env.fx.root.join("attrs.fifo");
        make_fifo(&fifo);
        env.fx
            .global_config(&format!("[core]\n\tattributesFile = {}\n", fifo.display()));
    });
    assert!(!err.starts_with("unexpectedly Ok"), "{err}");
    assert!(
        err.contains("attrs.fifo") && err.contains("regular file"),
        "{err}"
    );
}
