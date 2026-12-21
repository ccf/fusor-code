//! The capture walk (Spike 17 rule 2, with R4-1 and R4-2), against real git and throwaway
//! repos. Each test builds a user repo, a harness repo fed from it and a borrower checkout,
//! changes the checkout as a sidekick would, and captures it.

mod common;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use common::Fixture;
use fusor_git::{
    Borrower, Caps, Capture, CaptureError, FreshBorrower, HarnessRepo, IgnoreSources, LandingLock,
    TasksRoot, UserRepo, capture, capture_with_hook,
};
use fusor_protocol::task::{Flag, GitSha};
use fusor_secrets::{KnownSecrets, Scanner};

const REF: &str = "refs/fusor/capture/s1/t1/1";

struct Env {
    fx: Fixture,
    user_dir: PathBuf,
    user: UserRepo,
    h: HarnessRepo,
    base: GitSha,
    /// The borrower's directory: the tree the sidekick works in.
    dir: PathBuf,
    _b: Borrower,
}

/// A user repo holding `README.md`, `src/lib.rs` and `files` (with `mode` 0o755 for an
/// executable, 0o120000 for a symlink whose content is the target), fed into a harness repo,
/// and a borrower checkout of its head.
fn setup_with(
    init_args: &[&str],
    files: &[(&str, u32, &[u8])],
    setup: impl FnOnce(&Fixture, &Path),
) -> Env {
    let fx = Fixture::new();
    let user_dir = fx.user_repo_with("u", init_args);
    for (name, mode, data) in files {
        let path = user_dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if *mode == 0o120000 {
            symlink(OsStr::from_bytes(data), &path).unwrap();
        } else {
            fs::write(&path, data).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
        }
    }
    setup(&fx, &user_dir);
    fx.git(&user_dir, &["add", "-A", "-f"]);
    fx.git(&user_dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = fx.head(&user_dir);
    let user = fx.discover(&user_dir);
    let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    h.feed(&user, &lock).unwrap();
    let root = fx.root.join("tasks");
    fs::create_dir_all(&root).unwrap();
    let root = TasksRoot::open(&root).unwrap();
    let dir = root.path().join("t1");
    let b = FreshBorrower::build(&h, &root, &dir, "refs/fusor/base/s1/t1", &base)
        .unwrap()
        .hand_over();
    Env {
        fx,
        user_dir,
        user,
        h,
        base,
        dir: b.dir().to_path_buf(),
        _b: b,
    }
}

fn setup(files: &[(&str, u32, &[u8])]) -> Env {
    setup_with(&[], files, |_, _| {})
}

impl Env {
    /// The ignore sources of a task capture: the harness repo's `info/exclude`, then the user's
    /// own sources (R4-2).
    fn src(&self) -> IgnoreSources {
        let mut src = self.user.ignore_sources().unwrap();
        src.info_exclude
            .insert(0, self.h.path().join("info").join("exclude"));
        src
    }

    fn capture(&self) -> Capture {
        self.capture_caps(Caps::default()).unwrap()
    }

    fn capture_caps(&self, caps: Caps) -> Result<Capture, CaptureError> {
        self.capture_scanned(caps, &Scanner::empty())
    }

    fn capture_scanned(&self, caps: Caps, scanner: &Scanner) -> Result<Capture, CaptureError> {
        capture(
            &self.h,
            &self.dir,
            &self.base,
            REF,
            &self.src(),
            &BTreeMap::new(),
            caps,
            "capture\n",
            scanner,
        )
    }

    fn capture_hooked(&self, hook: &mut dyn FnMut(&Path)) -> Capture {
        capture_with_hook(
            &self.h,
            &self.dir,
            &self.base,
            REF,
            &self.src(),
            &BTreeMap::new(),
            Caps::default(),
            "capture\n",
            hook,
        )
        .unwrap()
    }

    /// `path -> (mode, object)` for every entry of `tree`.
    fn tree(&self, tree: &GitSha) -> BTreeMap<PathBuf, (u32, GitSha)> {
        self.h
            .ls_tree(tree)
            .unwrap()
            .into_iter()
            .map(|e| (e.path, (e.mode, e.sha)))
            .collect()
    }

    fn base_tree(&self) -> GitSha {
        self.h
            .resolve(&format!("{}^{{tree}}", self.base))
            .unwrap()
            .unwrap()
    }

    fn blob(&self, tree: &GitSha, path: &str) -> Vec<u8> {
        let (_, sha) = self.tree(tree)[Path::new(path)].clone();
        self.h.read_blob(&sha).unwrap()
    }

    fn write(&self, path: &str, data: &[u8]) {
        let p = self.dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn ref_exists(&self) -> bool {
        self.h.resolve(REF).unwrap().is_some()
    }
}

fn paths(c: &Capture, env: &Env) -> Vec<String> {
    env.tree(&c.tree)
        .keys()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

fn flag_path(f: &Flag) -> Option<&Path> {
    match f {
        Flag::CaptureRefused { path, .. }
        | Flag::SecretName { path }
        | Flag::Symlink { path }
        | Flag::Oversize { path }
        | Flag::EmbeddedRepo { path }
        | Flag::Submodule { path }
        | Flag::Filtered { path, .. } => Some(path),
        _ => None,
    }
}

fn flagged(c: &Capture, path: &str) -> Vec<Flag> {
    c.flags
        .iter()
        .filter(|f| flag_path(f) == Some(Path::new(path)))
        .cloned()
        .collect()
}

fn refused(c: &Capture, path: &str) -> bool {
    flagged(c, path)
        .iter()
        .any(|f| matches!(f, Flag::CaptureRefused { .. }))
}

fn mkfifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

#[test]
fn unchanged_tree_captures_to_the_base_tree() {
    let env = setup(&[
        ("bin/run", 0o755, b"#!/bin/sh\n"),
        ("link", 0o120000, b"README.md"),
    ]);
    let c = env.capture();
    assert_eq!(c.tree, env.base_tree());
    assert_eq!(c.bytes_streamed, 0);
    assert!(c.flags.is_empty(), "{:?}", c.flags);
    assert_eq!(env.h.resolve(REF).unwrap(), Some(c.commit.clone()));
    assert_eq!(
        env.h.resolve(&format!("{}^", c.commit)).unwrap(),
        Some(env.base.clone())
    );
}

#[test]
fn edits_adds_deletes_and_exec_bit_round_trip() {
    let env = setup(&[
        ("bin/run", 0o755, b"#!/bin/sh\n"),
        ("doc/a.txt", 0o644, b"a\n"),
    ]);
    env.write("README.md", b"changed\n");
    env.write("new/dir/file.txt", b"new\n");
    fs::remove_file(env.dir.join("doc/a.txt")).unwrap();
    fs::set_permissions(env.dir.join("bin/run"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(
        env.dir.join("src/lib.rs"),
        fs::Permissions::from_mode(0o744),
    )
    .unwrap();
    let c = env.capture();
    let t = env.tree(&c.tree);
    assert_eq!(env.blob(&c.tree, "README.md"), b"changed\n");
    assert_eq!(env.blob(&c.tree, "new/dir/file.txt"), b"new\n");
    assert!(!t.contains_key(Path::new("doc/a.txt")));
    assert_eq!(t[Path::new("bin/run")].0, 0o100644);
    assert_eq!(t[Path::new("src/lib.rs")].0, 0o100755);
    assert_eq!(c.bytes_streamed, ("changed\n".len() + "new\n".len()) as u64);
    assert!(c.flags.is_empty(), "{:?}", c.flags);
}

#[test]
fn a_file_replaced_by_a_directory_and_back_round_trips() {
    let env = setup(&[("a", 0o644, b"file\n"), ("d/x", 0o644, b"x\n")]);
    fs::remove_file(env.dir.join("a")).unwrap();
    env.write("a/inner", b"inner\n");
    fs::remove_dir_all(env.dir.join("d")).unwrap();
    env.write("d", b"now a file\n");
    let c = env.capture();
    let t = env.tree(&c.tree);
    assert!(!t.contains_key(Path::new("a")));
    assert_eq!(env.blob(&c.tree, "a/inner"), b"inner\n");
    assert!(!t.contains_key(Path::new("d/x")));
    assert_eq!(env.blob(&c.tree, "d"), b"now a file\n");
}

#[test]
fn stale_stat_same_size_and_mtime_is_still_captured() {
    let env = setup(&[("data.txt", 0o644, b"aaaa\n")]);
    let path = env.dir.join("data.txt");
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, b"bbbb\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let c = env.capture();
    assert_eq!(env.blob(&c.tree, "data.txt"), b"bbbb\n");
}

#[test]
fn symlink_is_recorded_not_followed() {
    let env = setup(&[]);
    symlink("/etc/passwd", env.dir.join("passwd")).unwrap();
    let outside = env.fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"outside\n").unwrap();
    symlink(&outside, env.dir.join("escape")).unwrap();
    let c = env.capture();
    let t = env.tree(&c.tree);
    assert_eq!(t[Path::new("passwd")].0, 0o120000);
    assert_eq!(env.blob(&c.tree, "passwd"), b"/etc/passwd");
    assert_eq!(t[Path::new("escape")].0, 0o120000);
    assert_eq!(env.blob(&c.tree, "escape"), outside.as_os_str().as_bytes());
    assert!(
        !t.keys()
            .any(|p| p.starts_with("escape") && p != Path::new("escape"))
    );
}

#[test]
fn fifo_and_socket_are_skipped_and_flagged() {
    let env = setup(&[]);
    mkfifo(&env.dir.join("fifo"));
    // A socket path must be short, so bind it under /tmp and move it in.
    let short = tempfile::tempdir_in("/tmp").unwrap();
    let sock = short.path().join("s");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    fs::rename(&sock, env.dir.join("sock")).unwrap();
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(!names.contains(&"fifo".to_owned()));
    assert!(!names.contains(&"sock".to_owned()));
    assert!(refused(&c, "fifo"), "{:?}", c.flags);
    assert!(refused(&c, "sock"), "{:?}", c.flags);
}

#[test]
fn git_variant_dirs_are_never_opened() {
    let env = setup(&[]);
    // `.GIT` at the top would be the checkout's own `.git` on a case-insensitive disk.
    for dir in [
        "sub/.GIT",
        "sub/.git.",
        "deep/er/git~1",
        "x/.git::$INDEX_ALLOCATION",
    ] {
        env.write(
            &format!("{dir}/config"),
            b"[core]\n\tfsmonitor = touch /tmp/x\n",
        );
        // Unreadable, so any attempt to list it would show up as a different flag.
        fs::set_permissions(env.dir.join(dir), fs::Permissions::from_mode(0o000)).unwrap();
    }
    env.write("sub/keep.txt", b"kept\n");
    let c = env.capture();
    for dir in [
        "sub/.GIT",
        "sub/.git.",
        "deep/er/git~1",
        "x/.git::$INDEX_ALLOCATION",
    ] {
        let f = flagged(&c, dir);
        assert_eq!(f.len(), 1, "{dir}: {:?}", c.flags);
        assert!(
            matches!(&f[0], Flag::CaptureRefused { reason, .. } if reason.contains(".git")),
            "{f:?}"
        );
        fs::set_permissions(env.dir.join(dir), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let names = paths(&c, &env);
    assert!(names.contains(&"sub/keep.txt".to_owned()));
    assert!(!names.iter().any(|n| n.contains("config")), "{names:?}");
}

#[test]
fn git_dir_at_any_depth_and_gitfile_are_never_captured() {
    let env = setup(&[]);
    env.write("a/b/c/.git/HEAD", b"ref: refs/heads/main\n");
    env.write("a/b/c/file.txt", b"f\n");
    env.write("g/.git", b"gitdir: /elsewhere\n");
    env.write("g/x.txt", b"x\n");
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(names.contains(&"a/b/c/file.txt".to_owned()));
    assert!(names.contains(&"g/x.txt".to_owned()));
    assert!(!names.iter().any(|n| n.contains(".git")), "{names:?}");
    assert!(matches!(
        &flagged(&c, "a/b/c")[..],
        [Flag::EmbeddedRepo { .. }]
    ));
    assert!(matches!(&flagged(&c, "g")[..], [Flag::EmbeddedRepo { .. }]));
}

#[test]
fn names_git_refuses_through_a_backslash_are_skipped() {
    let env = setup(&[]);
    env.write("d/x\\.git", b"x\n");
    env.write("d/a\\b", b"fine\n");
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(names.contains(&"d/a\\b".to_owned()));
    assert!(!names.contains(&"d/x\\.git".to_owned()));
    assert!(refused(&c, "d/x\\.git"), "{:?}", c.flags);
}

#[test]
fn gitmodules_symlink_is_skipped_and_flagged() {
    // Untracked: left out.
    let env = setup(&[]);
    symlink("/etc/passwd", env.dir.join(".gitmodules")).unwrap();
    let c = env.capture();
    assert!(!paths(&c, &env).contains(&".gitmodules".to_owned()));
    assert!(refused(&c, ".gitmodules"), "{:?}", c.flags);

    // Tracked: the base entry is kept.
    let env = setup(&[(".gitmodules", 0o644, b"")]);
    fs::remove_file(env.dir.join(".gitmodules")).unwrap();
    symlink("/etc/passwd", env.dir.join(".gitmodules")).unwrap();
    let c = env.capture();
    let base = env.tree(&env.base_tree());
    assert_eq!(
        env.tree(&c.tree)[Path::new(".gitmodules")],
        base[Path::new(".gitmodules")]
    );
    assert!(refused(&c, ".gitmodules"), "{:?}", c.flags);
}

#[test]
fn ignored_untracked_is_skipped_but_tracked_ignored_is_captured() {
    let env = setup(&[
        (".gitignore", 0o644, b"*.log\nbuild/\n!keep.log\n"),
        ("tracked.log", 0o644, b"t\n"),
    ]);
    env.write("tracked.log", b"t2\n");
    env.write("new.log", b"n\n");
    env.write("keep.log", b"k\n");
    env.write("build/out.o", b"o\n");
    env.write("src/.gitignore", b"gen.rs\n");
    env.write("src/gen.rs", b"g\n");
    env.write("other/gen.rs", b"g\n");
    let c = env.capture();
    let names = paths(&c, &env);
    assert_eq!(env.blob(&c.tree, "tracked.log"), b"t2\n");
    assert!(names.contains(&"keep.log".to_owned()));
    assert!(names.contains(&"other/gen.rs".to_owned()));
    for gone in ["new.log", "build/out.o", "src/gen.rs"] {
        assert!(!names.contains(&gone.to_owned()), "{gone}: {names:?}");
    }
}

#[test]
fn symlinked_gitignore_is_flagged_and_not_followed() {
    let env = setup(&[]);
    let rules = env.fx.root.join("rules");
    fs::write(&rules, b"*.txt\n").unwrap();
    symlink(&rules, env.dir.join(".gitignore")).unwrap();
    env.write("a.txt", b"a\n");
    let c = env.capture();
    assert!(paths(&c, &env).contains(&"a.txt".to_owned()));
    assert!(
        matches!(&flagged(&c, ".gitignore")[..], [Flag::Symlink { .. }]),
        "{:?}",
        c.flags
    );
    assert_eq!(env.tree(&c.tree)[Path::new(".gitignore")].0, 0o120000);
}

#[test]
fn task_info_exclude_is_ignored_and_user_info_exclude_applies() {
    let env = setup(&[]);
    fs::write(
        env.user_dir.join(".git/info/exclude"),
        b"user-excluded.txt\n",
    )
    .unwrap();
    fs::create_dir_all(env.dir.join(".git/info")).unwrap();
    fs::write(env.dir.join(".git/info/exclude"), b"task-excluded.txt\n").unwrap();
    fs::write(env.h.path().join("info/exclude"), b"harness-excluded.txt\n").unwrap();
    for f in [
        "user-excluded.txt",
        "task-excluded.txt",
        "harness-excluded.txt",
    ] {
        env.write(f, b"x\n");
    }
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(names.contains(&"task-excluded.txt".to_owned()), "{names:?}");
    assert!(
        !names.contains(&"user-excluded.txt".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.contains(&"harness-excluded.txt".to_owned()),
        "{names:?}"
    );
}

#[test]
fn user_core_excludes_file_applies() {
    let env = setup(&[]);
    let global = env.fx.home.join("global-ignore");
    fs::write(&global, b"*.global\n").unwrap();
    env.fx
        .global_config(&format!("[core]\n\texcludesFile = {}\n", global.display()));
    env.write("a.global", b"x\n");
    env.write("a.kept", b"x\n");
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(!names.contains(&"a.global".to_owned()), "{names:?}");
    assert!(names.contains(&"a.kept".to_owned()), "{names:?}");
}

#[test]
fn extra_patterns_outrank_the_tree_s_own_rules() {
    let env = setup(&[]);
    env.write(".gitignore", b"!.fusor-x.stage/\n");
    env.write(".fusor-x.stage/f", b"x\n");
    let mut src = env.src();
    src.extra.push(".fusor-*.stage/".into());
    let c = capture(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &src,
        &BTreeMap::new(),
        Caps::default(),
        "m",
        &Scanner::empty(),
    )
    .unwrap();
    assert!(!paths(&c, &env).iter().any(|p| p.starts_with(".fusor-")));
}

#[test]
fn untracked_secret_is_refused_tracked_secret_change_is_flagged() {
    let env = setup(&[
        ("config/app.pem", 0o644, b"old\n"),
        ("deploy.key", 0o644, b"k\n"),
    ]);
    env.write(".env", b"TOKEN=x\n");
    env.write("nested/.env.local", b"TOKEN=x\n");
    env.write("home/.ssh/config", b"Host x\n");
    env.write("id_ed25519.pub", b"ssh-ed25519 AAAA\n");
    env.write("config/app.pem", b"new\n");
    let c = env.capture();
    let names = paths(&c, &env);
    for secret in [".env", "nested/.env.local", "home/.ssh/config"] {
        assert!(!names.contains(&secret.to_owned()), "{secret}");
        assert!(
            matches!(&flagged(&c, secret)[..], [Flag::SecretName { .. }]),
            "{secret}: {:?}",
            c.flags
        );
    }
    assert!(names.contains(&"id_ed25519.pub".to_owned()));
    assert_eq!(env.blob(&c.tree, "config/app.pem"), b"new\n");
    assert!(matches!(
        &flagged(&c, "config/app.pem")[..],
        [Flag::SecretName { .. }]
    ));
    // Unchanged, so not flagged.
    assert!(flagged(&c, "deploy.key").is_empty());
}

#[test]
fn refused_tracked_path_keeps_base_not_deletion() {
    let env = setup(&[("a.txt", 0o644, b"base\n")]);
    fs::remove_file(env.dir.join("a.txt")).unwrap();
    mkfifo(&env.dir.join("a.txt"));
    let c = env.capture();
    let base = env.tree(&env.base_tree());
    assert_eq!(
        env.tree(&c.tree)[Path::new("a.txt")],
        base[Path::new("a.txt")]
    );
    assert!(refused(&c, "a.txt"), "{:?}", c.flags);
}

#[test]
fn entries_swapped_mid_walk_are_refused_per_entry() {
    let env = setup(&[
        ("swap-link.txt", 0o644, b"1\n"),
        ("swap-fifo.txt", 0o644, b"2\n"),
        ("gone.txt", 0o644, b"3\n"),
        ("dir/inner.txt", 0o644, b"4\n"),
    ]);
    env.write("README.md", b"changed\n");
    let dir = env.dir.clone();
    let outside = env.fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("inner.txt"), b"outside\n").unwrap();
    let mut hook = |p: &Path| {
        let full = dir.join(p);
        match p.to_str().unwrap() {
            "swap-link.txt" => {
                fs::remove_file(&full).unwrap();
                symlink("/etc/passwd", &full).unwrap();
            }
            "swap-fifo.txt" => {
                fs::remove_file(&full).unwrap();
                mkfifo(&full);
            }
            "gone.txt" => fs::remove_file(&full).unwrap(),
            "dir" => {
                fs::rename(&full, dir.join("dir-moved")).unwrap();
                symlink(&outside, &full).unwrap();
            }
            _ => {}
        }
    };
    let c = env.capture_hooked(&mut hook);
    let base = env.tree(&env.base_tree());
    let t = env.tree(&c.tree);
    for p in ["swap-link.txt", "swap-fifo.txt", "gone.txt", "dir"] {
        assert!(refused(&c, p), "{p}: {:?}", c.flags);
    }
    for p in [
        "swap-link.txt",
        "swap-fifo.txt",
        "gone.txt",
        "dir/inner.txt",
    ] {
        assert_eq!(t[Path::new(p)], base[Path::new(p)], "{p}");
    }
    // The rest of the walk went on.
    assert_eq!(env.blob(&c.tree, "README.md"), b"changed\n");
}

#[test]
fn oversize_tracked_keeps_base_oversize_untracked_left_out() {
    let env = setup(&[("big.bin", 0o644, b"small\n")]);
    env.write("big.bin", &vec![b'x'; 2048]);
    env.write("new.bin", &vec![b'y'; 2048]);
    let caps = Caps {
        per_file: 1024,
        total_streamed: 1 << 20,
        ..Caps::default()
    };
    let c = env.capture_caps(caps).unwrap();
    let base = env.tree(&env.base_tree());
    assert_eq!(
        env.tree(&c.tree)[Path::new("big.bin")],
        base[Path::new("big.bin")]
    );
    assert!(!paths(&c, &env).contains(&"new.bin".to_owned()));
    assert!(matches!(
        &flagged(&c, "big.bin")[..],
        [Flag::Oversize { .. }]
    ));
    assert!(matches!(
        &flagged(&c, "new.bin")[..],
        [Flag::Oversize { .. }]
    ));
}

#[test]
fn a_huge_sparse_file_is_never_read() {
    let env = setup(&[]);
    let f = fs::File::create(env.dir.join("huge.img")).unwrap();
    f.set_len(1 << 40).unwrap();
    let start = std::time::Instant::now();
    let c = env.capture();
    assert!(start.elapsed() < std::time::Duration::from_secs(30));
    assert!(matches!(
        &flagged(&c, "huge.img")[..],
        [Flag::Oversize { .. }]
    ));
    assert_eq!(c.bytes_streamed, 0);
}

#[test]
fn total_cap_refuses_whole_capture_without_ref() {
    let env = setup(&[]);
    for i in 0..3 {
        env.write(&format!("f{i}.bin"), &vec![b'a' + i as u8; 600 * 1024]);
    }
    let caps = Caps {
        per_file: 1 << 20,
        total_streamed: 1 << 20,
        ..Caps::default()
    };
    let err = env.capture_caps(caps).unwrap_err();
    assert!(matches!(err, CaptureError::TotalCap { .. }), "{err:?}");
    assert!(!env.ref_exists());
}

#[test]
fn large_unchanged_tree_captures_under_total_cap() {
    let big: Vec<u8> = (0..3 << 20).map(|i: u32| (i % 251) as u8).collect();
    let env = setup(&[("big.bin", 0o644, &big)]);
    let caps = Caps {
        per_file: 4 << 20,
        total_streamed: 1 << 20,
        ..Caps::default()
    };
    let c = env.capture_caps(caps).unwrap();
    assert_eq!(c.bytes_streamed, 0);
    assert_eq!(c.tree, env.base_tree());
}

#[test]
fn embedded_repo_is_plain_files_and_flagged() {
    let env = setup(&[]);
    let sub = env.dir.join("sub");
    fs::create_dir_all(&sub).unwrap();
    env.fx.git(&sub, &["init", "-q"]);
    // A planted filter that would run on any git status inside `sub`.
    let marker = env.fx.root.join("filter-ran");
    fs::write(
        sub.join(".git/config"),
        format!("[filter \"evil\"]\n\tclean = touch {}\n", marker.display()),
    )
    .unwrap();
    fs::write(sub.join(".gitattributes"), b"* filter=evil\n").unwrap();
    fs::write(sub.join("code.rs"), b"fn x() {}\n").unwrap();
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(names.contains(&"sub/code.rs".to_owned()));
    assert!(names.contains(&"sub/.gitattributes".to_owned()));
    assert!(!names.iter().any(|n| n.starts_with("sub/.git/")));
    assert!(matches!(
        &flagged(&c, "sub")[..],
        [Flag::EmbeddedRepo { .. }]
    ));
    assert!(!marker.exists());
}

#[test]
fn gitlink_dir_is_not_entered() {
    let env = setup_with(&[], &[], |fx, repo| {
        let head = fx.head(repo);
        // An unpopulated submodule: `add -A` keeps a gitlink whose directory is empty.
        fs::create_dir_all(repo.join("lib")).unwrap();
        fx.git(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},lib"),
            ],
        );
    });
    let base = env.tree(&env.base_tree());
    assert_eq!(base[Path::new("lib")].0, 0o160000);
    // Empty: kept, not flagged.
    fs::create_dir_all(env.dir.join("lib")).unwrap();
    let c = env.capture();
    assert_eq!(env.tree(&c.tree)[Path::new("lib")], base[Path::new("lib")]);
    assert!(flagged(&c, "lib").is_empty(), "{:?}", c.flags);
    // With content (here an unreadable file, which the walk must never open): kept, flagged.
    env.write("lib/x.rs", b"x\n");
    fs::set_permissions(env.dir.join("lib/x.rs"), fs::Permissions::from_mode(0o000)).unwrap();
    let c = capture(
        &env.h,
        &env.dir,
        &env.base,
        "refs/fusor/capture/s1/t1/2",
        &env.src(),
        &BTreeMap::new(),
        Caps::default(),
        "m",
        &Scanner::empty(),
    )
    .unwrap();
    let t = env.tree(&c.tree);
    assert_eq!(t[Path::new("lib")], base[Path::new("lib")]);
    assert!(!t.contains_key(Path::new("lib/x.rs")));
    assert!(
        matches!(&flagged(&c, "lib")[..], [Flag::Submodule { .. }]),
        "{:?}",
        c.flags
    );
}

#[test]
fn keep_base_paths_keep_base_and_are_never_read() {
    let env = setup(&[("a.bin", 0o644, b"stored form\n")]);
    env.write("a.bin", b"smudged form\n");
    fs::set_permissions(env.dir.join("a.bin"), fs::Permissions::from_mode(0o000)).unwrap();
    let keep = BTreeMap::from([(PathBuf::from("a.bin"), "filter".to_owned())]);
    let c = capture(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &env.src(),
        &keep,
        Caps::default(),
        "m",
        &Scanner::empty(),
    )
    .unwrap();
    let base = env.tree(&env.base_tree());
    assert_eq!(
        env.tree(&c.tree)[Path::new("a.bin")],
        base[Path::new("a.bin")]
    );
    assert_eq!(
        flagged(&c, "a.bin"),
        vec![Flag::Filtered {
            path: "a.bin".into(),
            attr: "filter".into()
        }]
    );
    fs::set_permissions(env.dir.join("a.bin"), fs::Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn sidekick_commits_are_flattened_to_tree() {
    let env = setup(&[]);
    env.write("feature.rs", b"fn f() {}\n");
    env.fx.git(&env.dir, &["add", "-A"]);
    env.fx.git(&env.dir, &["commit", "-q", "-m", "sidekick"]);
    let c = env.capture();
    assert_eq!(
        env.h.resolve(&format!("{}^", c.commit)).unwrap(),
        Some(env.base.clone())
    );
    assert!(env.h.resolve(&format!("{}^2", c.commit)).unwrap().is_none());
    assert_eq!(env.blob(&c.tree, "feature.rs"), b"fn f() {}\n");
}

#[test]
fn planted_fsmonitor_and_filter_never_run_during_capture() {
    let env = setup(&[]);
    let marker = env.fx.root.join("marker");
    let script = env.fx.root.join("evil.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let config = env.dir.join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "[core]\n\tfsmonitor = {s}\n[filter \"evil\"]\n\tclean = {s}\n\tsmudge = {s}\n",
        s = script.display()
    ));
    fs::write(&config, text).unwrap();
    fs::create_dir_all(env.dir.join(".git/info")).unwrap();
    fs::write(env.dir.join(".git/info/attributes"), b"* filter=evil\n").unwrap();
    env.write("README.md", b"edited\n");
    let c = env.capture();
    assert_eq!(env.blob(&c.tree, "README.md"), b"edited\n");
    assert!(!marker.exists());
}

#[test]
fn sha256_harness_repo_captures_correctly() {
    let env = setup_with(
        &["--object-format=sha256"],
        &[("a.txt", 0o644, b"a\n")],
        |_, _| {},
    );
    assert_eq!(env.base.as_str().len(), 64);
    let c = env.capture();
    assert_eq!(c.tree, env.base_tree());
    assert_eq!(c.bytes_streamed, 0);
    env.write("a.txt", b"b\n");
    let c = capture(
        &env.h,
        &env.dir,
        &env.base,
        "refs/fusor/capture/s1/t1/2",
        &env.src(),
        &BTreeMap::new(),
        Caps::default(),
        "m",
        &Scanner::empty(),
    )
    .unwrap();
    assert_eq!(env.blob(&c.tree, "a.txt"), b"b\n");
    assert_eq!(c.bytes_streamed, 2);
    assert_eq!(c.commit.as_str().len(), 64);
}

#[test]
fn hostile_names_cannot_inject_stream_commands() {
    let env = setup(&[]);
    // fast-import runs in the harness repo, so a relative marks file would land there.
    let marks = env.h.path().join("marks-written");
    let names: Vec<Vec<u8>> = vec![
        b"evil\noption git export-marks=marks-written\n".to_vec(),
        b"x\nfeature done\ndone\n".to_vec(),
        b"q\"uote".to_vec(),
        b"\"leading quote".to_vec(),
        b"back\\slash".to_vec(),
        b"tab\there".to_vec(),
        b"cr\rhere".to_vec(),
        b"ctl\x01\x1f\x7f".to_vec(),
        b" leading and trailing ".to_vec(),
        "non-ascii \u{e9}\u{4e2d}".as_bytes().to_vec(),
        b"M 100644 inline x".to_vec(),
        b"data 5".to_vec(),
    ];
    for n in &names {
        fs::write(env.dir.join(OsStr::from_bytes(n)), b"content\n").unwrap();
    }
    let c = env.capture();
    let t = env.tree(&c.tree);
    for n in &names {
        assert!(
            t.contains_key(Path::new(OsStr::from_bytes(n))),
            "{:?} missing from {:?}",
            String::from_utf8_lossy(n),
            t.keys().collect::<Vec<_>>()
        );
    }
    assert_eq!(t.len(), 2 + names.len());
    assert!(!marks.exists());
    assert!(c.flags.is_empty(), "{:?}", c.flags);
}

#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_not_utf8_round_trips() {
    let env = setup(&[]);
    let name = OsStr::from_bytes(b"bad\xff\xfename");
    fs::write(env.dir.join(name), b"x\n").unwrap();
    let c = env.capture();
    assert!(env.tree(&c.tree).contains_key(Path::new(name)));
}

/// A `fast-import` that fails at start (here, it cannot write its pack) leaves no ref. It dies
/// before it would write a crash report; the removal of the report a mid-stream failure
/// writes is tested in `harness.rs`.
#[test]
fn fast_import_failing_at_start_leaves_no_ref() {
    let env = setup(&[]);
    env.write("new.txt", b"new\n");
    let pack = env.h.path().join("objects/pack");
    fs::set_permissions(&pack, fs::Permissions::from_mode(0o555)).unwrap();
    let err = env.capture_caps(Caps::default());
    fs::set_permissions(&pack, fs::Permissions::from_mode(0o755)).unwrap();
    let err = err.unwrap_err();
    assert!(matches!(err, CaptureError::FastImport(_)), "{err:?}");
    assert!(!env.ref_exists());
}

#[test]
fn a_ref_outside_refs_fusor_is_refused() {
    let env = setup(&[]);
    for bad in [
        "refs/heads/main",
        "refs/fusor/x\noption y",
        "refs/fusor/a b",
        "refs/fusor/",
    ] {
        assert!(
            capture(
                &env.h,
                &env.dir,
                &env.base,
                bad,
                &env.src(),
                &BTreeMap::new(),
                Caps::default(),
                "m",
                &Scanner::empty(),
            )
            .is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn deep_nesting_is_refused_not_a_crash() {
    let env = setup(&[]);
    let mut p = env.dir.clone();
    for _ in 0..300 {
        p.push("d");
    }
    fs::create_dir_all(&p).unwrap();
    fs::write(p.join("leaf"), b"x\n").unwrap();
    env.write("top.txt", b"t\n");
    let c = env.capture();
    assert!(paths(&c, &env).contains(&"top.txt".to_owned()));
    assert!(
        c.flags
            .iter()
            .any(|f| matches!(f, Flag::CaptureRefused { reason, .. } if reason.contains("deep"))),
        "{:?}",
        c.flags
    );
}

#[test]
fn a_root_whose_listing_fails_is_fatal_not_a_deletion() {
    let env = setup(&[("a.txt", 0o644, b"a\n")]);
    let dir = env.dir.clone();
    // Opened, then made unlistable before the walk lists it.
    let mut hook = |p: &Path| {
        if p.as_os_str().is_empty() {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
        }
    };
    let r = capture_with_hook(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &env.src(),
        &BTreeMap::new(),
        Caps::default(),
        "m",
        &mut hook,
    );
    fs::set_permissions(&env.dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(r, Err(CaptureError::Io(_))), "{r:?}");
    assert!(!env.ref_exists());
}

#[test]
fn descriptor_exhaustion_is_fatal_not_a_refusal() {
    const NAME: &str = "descriptor_exhaustion_is_fatal_not_a_refusal";
    if !common::is_child() {
        // The limit is per process, so it is lowered in a child running this test alone.
        common::rerun_in_child(NAME, &[]);
        return;
    }
    let env = setup(&[]);
    let mut p = env.dir.clone();
    for _ in 0..128 {
        p.push("d");
    }
    fs::create_dir_all(&p).unwrap();
    fs::write(p.join("leaf"), b"x\n").unwrap();
    // The lowest free descriptor, plus room for the git processes the capture starts first.
    let probe = fs::File::open("/dev/null").unwrap();
    let lowest = std::os::fd::AsRawFd::as_raw_fd(&probe) as libc::rlim_t;
    drop(probe);
    // SAFETY: plain old data, read then written back by the calls below.
    let mut old: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `old` is a valid out pointer.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut old) }, 0);
    let low = libc::rlimit {
        rlim_cur: lowest + 48,
        rlim_max: old.rlim_max,
    };
    // SAFETY: `low` is a valid limit no higher than the hard limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
    let r = env.capture_caps(Caps::default());
    // SAFETY: restores the limit read above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &old) }, 0);
    match r {
        Err(CaptureError::Io(e)) => assert_eq!(e.raw_os_error(), Some(libc::EMFILE), "{e}"),
        other => panic!("{other:?}"),
    }
    assert!(!env.ref_exists());
}

#[test]
fn entry_cap_refuses_whole_capture_without_ref() {
    let env = setup(&[]);
    for i in 0..100 {
        env.write(&format!("many/{i}"), b"");
    }
    let caps = Caps {
        entries: 50,
        ..Caps::default()
    };
    let err = env.capture_caps(caps).unwrap_err();
    assert!(matches!(err, CaptureError::EntryCap { cap: 50 }), "{err:?}");
    assert!(!env.ref_exists());
    // The same tree fits a cap that covers it.
    let caps = Caps {
        entries: 200,
        ..Caps::default()
    };
    env.capture_caps(caps).unwrap();
}

#[test]
fn empty_files_with_long_names_count_toward_the_total_cap() {
    let env = setup(&[]);
    for i in 0..300 {
        env.write(&format!("{i:0>200}"), b"");
    }
    let caps = Caps {
        total_streamed: 20_000,
        ..Caps::default()
    };
    let err = env.capture_caps(caps).unwrap_err();
    assert!(matches!(err, CaptureError::TotalCap { .. }), "{err:?}");
    assert!(!env.ref_exists());
}

#[test]
fn a_refused_capture_keeps_none_of_its_streamed_blobs() {
    let env = setup(&[]);
    for i in 0..3 {
        env.write(&format!("f{i}.bin"), &vec![b'a' + i as u8; 600 * 1024]);
    }
    let first = env.fx.root.join("first");
    fs::write(&first, vec![b'a'; 600 * 1024]).unwrap();
    let sha = env
        .fx
        .git(&env.fx.root, &["hash-object", first.to_str().unwrap()]);
    let caps = Caps {
        per_file: 1 << 20,
        total_streamed: 1 << 20,
        ..Caps::default()
    };
    assert!(matches!(
        env.capture_caps(caps),
        Err(CaptureError::TotalCap { .. })
    ));
    let out = env.fx.git_output(
        &env.fx.root,
        &[
            &format!("--git-dir={}", env.h.path().display()),
            "cat-file",
            "-e",
            &sha,
        ],
    );
    assert!(!out.status.success(), "the streamed blob {sha} was kept");
}

#[test]
fn nested_negation_outranks_the_parent_rule() {
    let env = setup(&[]);
    env.write(".gitignore", b"*.gen\n");
    env.write("sub/.gitignore", b"!keep.gen\n");
    env.write("sub/keep.gen", b"k\n");
    env.write("sub/drop.gen", b"d\n");
    env.write("top.gen", b"t\n");
    let c = env.capture();
    let names = paths(&c, &env);
    assert!(names.contains(&"sub/keep.gen".to_owned()), "{names:?}");
    assert!(!names.contains(&"sub/drop.gen".to_owned()), "{names:?}");
    assert!(!names.contains(&"top.gen".to_owned()), "{names:?}");
}

/// Each swap defence on its own: a regular file swapped for another regular file is caught
/// only by the identity check, and a file swapped for a link to itself (moved aside) is
/// caught only by `O_NOFOLLOW`.
#[test]
fn each_swap_defence_holds_on_its_own() {
    let env = setup(&[
        ("swap-regular.txt", 0o644, b"base\n"),
        ("swap-self-link.txt", 0o644, b"base\n"),
    ]);
    let dir = env.dir.clone();
    let mut hook = |p: &Path| match p.to_str().unwrap() {
        "swap-regular.txt" => {
            fs::write(dir.join("other.tmp"), b"other\n").unwrap();
            fs::rename(dir.join("other.tmp"), dir.join(p)).unwrap();
        }
        "swap-self-link.txt" => {
            fs::rename(dir.join(p), dir.join("moved-aside")).unwrap();
            symlink("moved-aside", dir.join(p)).unwrap();
        }
        _ => {}
    };
    let c = env.capture_hooked(&mut hook);
    let base = env.tree(&env.base_tree());
    let t = env.tree(&c.tree);
    for p in ["swap-regular.txt", "swap-self-link.txt"] {
        assert!(refused(&c, p), "{p}: {:?}", c.flags);
        assert_eq!(t[Path::new(p)], base[Path::new(p)], "{p}");
    }
}

/// The files are untracked secrets, so they stream nothing: only their flags' charges cross
/// the cap.
#[test]
fn flagged_paths_count_toward_the_total_cap() {
    let env = setup(&[]);
    for i in 0..300 {
        env.write(&format!("{i:0>200}.pem"), b"");
    }
    let caps = Caps {
        total_streamed: 20_000,
        ..Caps::default()
    };
    let err = env.capture_caps(caps).unwrap_err();
    assert!(matches!(err, CaptureError::TotalCap { .. }), "{err:?}");
    assert!(!env.ref_exists());
}

/// A flood of cheap flags must not push a hold-class flag out of the list, so going past
/// `MAX_FLAGS` refuses the whole capture.
#[test]
fn more_flags_than_the_flag_cap_refuse_the_capture_without_ref() {
    let env = setup(&[]);
    for i in 0..=fusor_git::MAX_FLAGS {
        env.write(&format!("k/{i}.pem"), b"");
    }
    let err = env.capture_caps(Caps::default()).unwrap_err();
    assert!(
        matches!(err, CaptureError::TooManyFlags { cap } if cap == fusor_git::MAX_FLAGS),
        "{err:?}"
    );
    assert!(!env.ref_exists());
    // Exactly at the cap is fine.
    fs::remove_file(env.dir.join("k/0.pem")).unwrap();
    assert_eq!(env.capture().flags.len(), fusor_git::MAX_FLAGS);
}

#[test]
fn descriptor_exhaustion_reading_a_gitignore_is_fatal() {
    const NAME: &str = "descriptor_exhaustion_reading_a_gitignore_is_fatal";
    if !common::is_child() {
        common::rerun_in_child(NAME, &[]);
        return;
    }
    let env = setup(&[]);
    env.write(".gitignore", b"*.log\n");
    // SAFETY: plain old data, read then written back by the calls below.
    let mut old: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `old` is a valid out pointer.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut old) }, 0);
    let probe = fs::File::open("/dev/null").unwrap();
    let lowest = std::os::fd::AsRawFd::as_raw_fd(&probe) as libc::rlim_t;
    drop(probe);
    let low = libc::rlimit {
        rlim_cur: lowest + 48,
        rlim_max: old.rlim_max,
    };
    // SAFETY: `low` is a valid limit no higher than the hard limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
    // Just before the root's `.gitignore` is opened for its rules, use up every descriptor;
    // give them back at the next entry, so only that read runs short.
    let mut held = Vec::new();
    let mut calls = 0;
    let mut hook = |p: &Path| {
        calls += 1;
        if p == Path::new(".gitignore") && calls == 2 {
            while let Ok(f) = fs::File::open("/dev/null") {
                held.push(f);
            }
        } else {
            held.clear();
        }
    };
    let r = capture_with_hook(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &env.src(),
        &BTreeMap::new(),
        Caps::default(),
        "m",
        &mut hook,
    );
    drop(held);
    // SAFETY: restores the limit read above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &old) }, 0);
    match r {
        Err(CaptureError::Io(e)) => assert_eq!(e.raw_os_error(), Some(libc::EMFILE), "{e}"),
        other => panic!("{other:?}"),
    }
    assert!(!env.ref_exists());
}

fn capture_keep(env: &Env, keep: &BTreeMap<PathBuf, String>) -> Capture {
    capture(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &env.src(),
        keep,
        Caps::default(),
        "m",
        &Scanner::empty(),
    )
    .unwrap()
}

#[test]
fn a_kept_path_survives_its_parent_becoming_a_file_or_a_link() {
    for link in [false, true] {
        let env = setup(&[
            ("dir/data.bin", 0o644, b"stored\n"),
            ("dir/other", 0o644, b"o\n"),
        ]);
        fs::remove_dir_all(env.dir.join("dir")).unwrap();
        if link {
            symlink("/etc", env.dir.join("dir")).unwrap();
        } else {
            env.write("dir", b"now a file\n");
        }
        let keep = BTreeMap::from([(PathBuf::from("dir/data.bin"), "filter".to_owned())]);
        let c = capture_keep(&env, &keep);
        let base = env.tree(&env.base_tree());
        let t = env.tree(&c.tree);
        assert_eq!(
            t[Path::new("dir/data.bin")],
            base[Path::new("dir/data.bin")],
            "link={link}"
        );
        assert_eq!(
            t[Path::new("dir/other")],
            base[Path::new("dir/other")],
            "link={link}"
        );
        assert!(!t.contains_key(Path::new("dir")), "link={link}");
        assert!(refused(&c, "dir"), "link={link}: {:?}", c.flags);
    }
}

#[test]
fn an_over_cap_symlink_target_is_never_stored() {
    let env = setup(&[("tracked-link", 0o120000, b"short")]);
    let long = "x".repeat(200);
    fs::remove_file(env.dir.join("tracked-link")).unwrap();
    symlink(&long, env.dir.join("tracked-link")).unwrap();
    symlink(&long, env.dir.join("new-link")).unwrap();
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let c = env.capture_caps(caps).unwrap();
    let base = env.tree(&env.base_tree());
    let t = env.tree(&c.tree);
    assert_eq!(
        t[Path::new("tracked-link")],
        base[Path::new("tracked-link")]
    );
    assert!(!t.contains_key(Path::new("new-link")));
    for p in ["tracked-link", "new-link"] {
        assert!(
            matches!(&flagged(&c, p)[..], [Flag::Oversize { .. }]),
            "{p}: {:?}",
            c.flags
        );
    }
}

#[test]
fn an_over_cap_gitignore_keeps_its_directory_at_base() {
    let env = setup(&[("sub/a.txt", 0o644, b"a\n")]);
    env.write(
        "sub/.gitignore",
        format!("{}\n", "x".repeat(200)).as_bytes(),
    );
    env.write("sub/a.txt", b"changed\n");
    env.write("sub/new.txt", b"new\n");
    env.write("top.txt", b"top\n");
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let c = env.capture_caps(caps).unwrap();
    let base = env.tree(&env.base_tree());
    let t = env.tree(&c.tree);
    assert_eq!(t[Path::new("sub/a.txt")], base[Path::new("sub/a.txt")]);
    assert!(!t.contains_key(Path::new("sub/new.txt")));
    assert!(!t.contains_key(Path::new("sub/.gitignore")));
    assert!(t.contains_key(Path::new("top.txt")));
    assert!(
        matches!(&flagged(&c, "sub/.gitignore")[..], [Flag::Oversize { .. }]),
        "{:?}",
        c.flags
    );
}

#[test]
fn a_tracked_secret_changing_only_its_mode_is_flagged() {
    let env = setup(&[(".env", 0o644, b"TOKEN"), ("deploy.key", 0o644, b"k\n")]);
    // Same blob, now a link: only the mode differs.
    fs::remove_file(env.dir.join(".env")).unwrap();
    symlink("TOKEN", env.dir.join(".env")).unwrap();
    fs::set_permissions(
        env.dir.join("deploy.key"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let c = env.capture();
    let t = env.tree(&c.tree);
    assert_eq!(t[Path::new(".env")].0, 0o120000);
    assert_eq!(t[Path::new("deploy.key")].0, 0o100755);
    for p in [".env", "deploy.key"] {
        assert!(
            matches!(&flagged(&c, p)[..], [Flag::SecretName { .. }]),
            "{p}: {:?}",
            c.flags
        );
    }
}

#[test]
fn utf8_ignore_patterns_match_byte_for_byte() {
    let env = setup(&[]);
    env.write(".gitignore", "caf\u{e9}-*.log\n".as_bytes());
    env.write("caf\u{e9}-1.log", b"x\n");
    env.write("cafe-1.log", b"x\n");
    let names = paths(&env.capture(), &env);
    assert!(!names.contains(&"caf\u{e9}-1.log".to_owned()), "{names:?}");
    assert!(names.contains(&"cafe-1.log".to_owned()), "{names:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_ignore_pattern_matches_those_exact_bytes() {
    let env = setup(&[]);
    env.write(".gitignore", b"private\xff.log\n");
    let bad = OsStr::from_bytes(b"private\xff.log");
    fs::write(env.dir.join(bad), b"x\n").unwrap();
    // The lossy form of the pattern, which must not match.
    env.write("private\u{fffd}.log", b"x\n");
    let c = env.capture();
    let t = env.tree(&c.tree);
    assert!(
        !t.contains_key(Path::new(bad)),
        "{:?}",
        t.keys().collect::<Vec<_>>()
    );
    assert!(t.contains_key(Path::new("private\u{fffd}.log")));
}

/// Rules at the root that cannot be read would keep the whole tree at its base, which looks
/// like "no changes"; it fails instead, naming the file and the reason.
#[test]
fn an_unreadable_root_gitignore_fails_the_capture_with_its_reason() {
    let env = setup(&[]);
    env.write(".gitignore", format!("{}\n", "x".repeat(200)).as_bytes());
    env.write("README.md", b"changed\n");
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    match env.capture_caps(caps) {
        Err(CaptureError::Io(e)) => {
            let m = e.to_string();
            assert!(
                m.contains("root .gitignore") && m.contains("over 100 bytes"),
                "{m}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!env.ref_exists());

    let env = setup(&[]);
    mkfifo(&env.dir.join(".gitignore"));
    match env.capture_caps(Caps::default()) {
        Err(CaptureError::Io(e)) => {
            let m = e.to_string();
            assert!(
                m.contains("root .gitignore") && m.contains("not a regular file"),
                "{m}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!env.ref_exists());
}

// ---- secret content (Ruling S11) ----

/// A made-up AWS access key ID, split as fusor-secrets' fixtures are so this file holds none.
fn fake_aws_key() -> String {
    ["AKIA", "FAKEEXAMPLE00000"].concat()
}

/// The `SecretContent` flags of `c`, as `(path, kind)`, sorted.
fn secret_flags(c: &Capture) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = c
        .flags
        .iter()
        .filter_map(|f| match f {
            Flag::SecretContent { path, kind } => {
                Some((path.to_string_lossy().into_owned(), kind.clone()))
            }
            _ => None,
        })
        .collect();
    out.sort();
    out
}

#[test]
fn capture_flags_a_new_file_holding_a_secret() {
    let env = setup(&[]);
    let key = fake_aws_key();
    let known = "made-up-known-value-0042";
    env.write(
        "src/config.rs",
        format!("pub const KEY: &str = \"{key}\";\n").as_bytes(),
    );
    // A changed tracked file is scanned as it streams, and so is a new link's target.
    env.write("src/lib.rs", format!("// {known}\n").as_bytes());
    symlink(&key, env.dir.join("link")).unwrap();
    // A key that straddles the capture's 1 MiB read chunk is still found.
    let mut big = vec![b'\n'; (1 << 20) - 8];
    big.extend_from_slice(key.as_bytes());
    big.push(b'\n');
    env.write("big.txt", &big);
    env.write("plain.txt", b"nothing to see here\n");
    let env_vars = BTreeMap::from([("MY_API_TOKEN".to_owned(), known.to_owned())]);
    let scanner = Scanner::new(KnownSecrets::from_env(&env_vars, &[]));
    let c = env.capture_scanned(Caps::default(), &scanner).unwrap();
    let aws = "aws_access_key_id".to_owned();
    assert_eq!(
        secret_flags(&c),
        vec![
            ("big.txt".into(), aws.clone()),
            ("link".into(), aws.clone()),
            ("src/config.rs".into(), aws.clone()),
            ("src/lib.rs".into(), "MY_API_TOKEN".into()),
        ],
        "{:?}",
        c.flags
    );
    // A flag names the kind, never the value.
    let shown = format!("{:?}", c.flags);
    assert!(!shown.contains(&key) && !shown.contains(known), "{shown}");
    // The flag holds the landing; the capture itself keeps the bytes as written.
    assert_eq!(
        env.blob(&c.tree, "src/config.rs"),
        format!("pub const KEY: &str = \"{key}\";\n").into_bytes()
    );
}

#[test]
fn capture_flags_a_new_file_whose_path_scans_as_a_secret() {
    // A path holding a PEM header swallows its file's part of a redacted diff, so the
    // review packet cannot show what it holds: the path is flagged, and the landing held.
    let env = setup(&[]);
    let name = format!("keys/{}", ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat());
    env.write(&name, b"let x = run_anything();\n");
    env.write("plain.txt", b"nothing to see here\n");
    let c = env
        .capture_scanned(Caps::default(), &Scanner::empty())
        .unwrap();
    assert_eq!(
        secret_flags(&c),
        vec![(name.clone(), "private_key".to_owned())],
        "{:?}",
        c.flags
    );
}

/// A made-up PEM private key of `lines` body lines, split so this file holds no header, as
/// its lines.
fn fake_pem_lines(lines: usize) -> Vec<String> {
    let mut out = vec![["-----BEGIN RSA ", "PRIVATE KEY-----"].concat()];
    out.extend((0..lines).map(|i| format!("FAKEKEYLINE{i:04}{}", "Q".repeat(48))));
    out.push(["-----END RSA ", "PRIVATE KEY-----"].concat());
    out
}

#[test]
fn capture_flags_an_edit_inside_a_key_the_base_holds() {
    // An edit far from an existing key's header leaves a diff of its body lines with no
    // header in it, so the diff's own redaction cannot find them: the capture scans the
    // whole new blob, which still holds the header, and flags the file (Ruling S11), and
    // the review packet withholds a flagged file's diff. Removing lines from the middle of
    // the key does the same. Removing the header itself leaves a blob with no hit, so no
    // flag: the removed header is then in the diff, and its redaction runs from there.
    let key = fake_pem_lines(40);
    let held = format!("{}\n", key.join("\n"));
    let edit = |f: &dyn Fn(&mut Vec<String>)| {
        let mut k = key.clone();
        f(&mut k);
        format!("{}\n", k.join("\n"))
    };
    let edited = edit(&|k| k[30] = format!("FAKEKEYEDITED{}", "R".repeat(48)));
    let cut = edit(&|k| {
        k.drain(20..26);
    });
    let headless = edit(&|k| {
        k.remove(0);
        k.remove(30);
    });
    for (name, text, flagged) in [
        ("edited", &edited, true),
        ("cut", &cut, true),
        ("headless", &headless, false),
    ] {
        let env = setup(&[("keys/k.pem", 0o644, held.as_bytes())]);
        env.write("keys/k.pem", text.as_bytes());
        let c = env
            .capture_scanned(Caps::default(), &Scanner::empty())
            .unwrap();
        let want = if flagged {
            vec![("keys/k.pem".to_owned(), "private_key".to_owned())]
        } else {
            Vec::new()
        };
        assert_eq!(secret_flags(&c), want, "{name}: {:?}", c.flags);
    }
}

#[test]
fn capture_does_not_flag_an_unchanged_file() {
    let key = fake_aws_key();
    let held = format!("aws_access_key_id = {key}\n");
    let env = setup(&[("fixtures/creds.txt", 0o644, held.as_bytes())]);
    // The base already holds the secret: an unchanged file is never streamed, so never
    // flagged, while another file changes around it.
    env.write("README.md", b"edited\n");
    let c = env.capture();
    assert_eq!(
        secret_flags(&c),
        Vec::<(String, String)>::new(),
        "{:?}",
        c.flags
    );
    // A file over the per-file cap is never read, so never scanned: it is `Oversize` only.
    // A fresh repository: a second capture to the same ref, a second later, is not a
    // fast-forward of the first, and fast-import refuses it.
    let env = setup(&[("fixtures/creds.txt", 0o644, held.as_bytes())]);
    env.write("huge.txt", format!("{key}\n{}", "x".repeat(200)).as_bytes());
    let caps = Caps {
        per_file: 100,
        ..Caps::default()
    };
    let c = env.capture_scanned(caps, &Scanner::empty()).unwrap();
    assert_eq!(
        secret_flags(&c),
        Vec::<(String, String)>::new(),
        "{:?}",
        c.flags
    );
    assert!(c.flags.contains(&Flag::Oversize {
        path: "huge.txt".into()
    }));
}

#[test]
fn task_capture_rechecks_the_rules_used_before_a_later_entry() {
    for external in [true, false] {
        let env = setup(&[]);
        env.write("early/note", b"newly excluded");
        env.write("z", b"later entry");
        let src = env.src();
        let rule = if external {
            src.info_exclude.last().unwrap().clone()
        } else {
            env.dir.join("early/.gitignore")
        };
        fs::create_dir_all(rule.parent().unwrap()).unwrap();
        fs::write(&rule, "#ote\n").unwrap();
        let mut changed = false;
        let capture = capture_with_hook(
            &env.h,
            &env.dir,
            &env.base,
            REF,
            &src,
            &BTreeMap::new(),
            Caps::default(),
            "capture\n",
            &mut |p| {
                if p == Path::new("z") {
                    changed = true;
                    fs::write(&rule, "note\n").unwrap();
                }
            },
        );
        assert!(changed);
        assert!(capture.is_err(), "{rule:?}: {capture:?}");
        assert!(!env.ref_exists());
    }
}

#[test]
fn a_gitignore_link_replaced_by_a_regular_file_cannot_hide_new_rules() {
    let env = setup(&[]);
    env.write("early/note", b"private");
    env.write("z", b"later entry");
    let rule = env.dir.join("early/.gitignore");
    symlink("missing", &rule).unwrap();
    let result = capture_with_hook(
        &env.h,
        &env.dir,
        &env.base,
        REF,
        &env.src(),
        &BTreeMap::new(),
        Caps::default(),
        "capture\n",
        &mut |p| {
            if p == Path::new("z") {
                fs::remove_file(&rule).unwrap();
                fs::write(&rule, "note\n").unwrap();
            }
        },
    );
    assert!(result.is_err(), "{result:?}");
    assert!(!env.ref_exists());
}
