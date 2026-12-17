//! `.fusorignore` (Rulings S12 and S13): loading its two files, the generations that only
//! grow, what a snapshot of the user's tree does with listed paths, and the filtered commit a
//! task or gate checkout is built from. Against real git and throwaway repos with a fixture
//! `HOME`.

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use common::Fixture;
use fusor_git::fusorignore::{self, FusorIgnoreError, SessionIgnore};
use fusor_git::snapshot::{self, Snapshot};
use fusor_git::{
    Borrower, Caps, CaptureError, FreshBorrower, HarnessRepo, LandingLock, TasksRoot, UserRepo,
};
use fusor_protocol::task::{Flag, GitSha};

/// A user repo holding `README.md`, `src/lib.rs` and `files`, committed, its harness repo and
/// its landing lock.
struct Env {
    fx: Fixture,
    dir: PathBuf,
    user: UserRepo,
    h: HarnessRepo,
    lock: LandingLock,
    n: std::cell::Cell<u32>,
}

fn setup(files: &[(&str, &str)]) -> Env {
    let fx = Fixture::new();
    let dir = fx.user_repo("u");
    for (p, text) in files {
        let p = dir.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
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
        n: std::cell::Cell::new(0),
    }
}

impl Env {
    fn load(&self) -> Result<SessionIgnore, FusorIgnoreError> {
        SessionIgnore::load(&self.dir, &self.fx.fusor, None, None)
    }

    fn snapshot(&self, ig: &SessionIgnore) -> Result<Snapshot, CaptureError> {
        let n = self.n.get() + 1;
        self.n.set(n);
        snapshot::take(
            &self.h,
            &self.user,
            &self.lock,
            &format!("refs/fusor/snapshot/s1/{n}"),
            Caps::default(),
            ig,
        )
    }

    fn head(&self) -> GitSha {
        self.fx.head(&self.dir)
    }

    /// The blob at `path` in `commit` (a harness commit), if any.
    fn blob_at(&self, commit: &GitSha, path: &str) -> Option<GitSha> {
        self.h
            .ls_tree(commit)
            .unwrap()
            .into_iter()
            .find(|e| e.path == Path::new(path))
            .map(|e| e.sha)
    }

    fn paths_at(&self, commit: &GitSha) -> Vec<PathBuf> {
        self.h
            .ls_tree(commit)
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect()
    }
}

/// A matcher over a scratch user root holding only `.fusorignore` with `text`.
fn matcher(text: &str) -> (Fixture, PathBuf, SessionIgnore) {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(".fusorignore"), text).unwrap();
    let ig = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    (fx, root, ig)
}

fn m(ig: &SessionIgnore, p: &str) -> bool {
    ig.matches(Path::new(p), false)
}

fn is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

// ---- loading ----

#[test]
fn fusorignore_uses_gitignore_syntax() {
    let (_fx, _root, ig) = matcher(
        "# a comment\n*.yaml\n!public.yaml\n/rootonly.txt\nsecrets/**/key\n\\#hash\n  \nbuild/\n",
    );
    assert!(m(&ig, "config.yaml"));
    assert!(m(&ig, "deep/dir/config.yaml"));
    assert!(
        !m(&ig, "public.yaml"),
        "a negation in the same file re-includes"
    );
    assert!(m(&ig, "rootonly.txt"));
    assert!(
        !m(&ig, "sub/rootonly.txt"),
        "an anchored pattern matches only at the root"
    );
    assert!(m(&ig, "secrets/a/b/key"));
    assert!(m(&ig, "secrets/key"));
    assert!(!m(&ig, "secrets/a/keys"));
    assert!(m(&ig, "#hash"));
    assert!(!m(&ig, "# a comment"));
    assert!(ig.matches(Path::new("build"), true));
    assert!(
        !ig.matches(Path::new("build"), false),
        "a dir-only pattern skips a file"
    );
    assert!(m(&ig, "build/out.o"));
    assert!(!m(&ig, "README.md"));
    // Matching is broad: a case variant is listed too.
    assert!(m(&ig, "CONFIG.YAML"));
    assert!(m(&ig, "RootOnly.txt"));
}

#[test]
fn missing_fusorignore_is_no_patterns() {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    let ig = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    for p in ["README.md", ".env", "a/b/c", ".fusorignore"] {
        assert!(!m(&ig, p), "{p}");
    }
    // The user's file alone is read too.
    fs::write(fx.fusor.join("fusorignore"), "*.key\n").unwrap();
    let ig = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    assert!(m(&ig, "a/server.key"));
    assert!(!m(&ig, "README.md"));
}

#[test]
fn repo_fusorignore_link_is_refused() {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    fs::write(fx.root.join("elsewhere"), "secret.yaml\n").unwrap();
    symlink(fx.root.join("elsewhere"), root.join(".fusorignore")).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert_eq!(e.path, root.join(".fusorignore"));
    assert!(e.reason.contains("symbolic link"), "{e}");
    assert!(e.to_string().contains(".fusorignore"), "{e}");
    // A dangling link is refused as well, not taken as missing.
    fs::remove_file(fx.root.join("elsewhere")).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert!(e.reason.contains("symbolic link"), "{e}");
}

#[test]
fn user_fusorignore_may_be_a_link_to_a_regular_file() {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    let dotfiles = fx.root.join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::write(dotfiles.join("fusorignore"), "private/\n").unwrap();
    symlink(dotfiles.join("fusorignore"), fx.fusor.join("fusorignore")).unwrap();
    let ig = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    assert!(m(&ig, "private/x"));
    // Its target must be a regular file.
    fs::remove_file(fx.fusor.join("fusorignore")).unwrap();
    symlink(&dotfiles, fx.fusor.join("fusorignore")).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert_eq!(e.path, fx.fusor.join("fusorignore"));
    assert!(e.reason.contains("not a regular file"), "{e}");
}

#[test]
fn user_fusorignore_broken_link_is_refused() {
    // PR bot round 1, finding 1: a dangling link (or a link loop) at `~/.fusor/fusorignore`
    // was taken as a missing file, so every user-level pattern silently fell away. An absent
    // entry is still no patterns; a link whose target cannot be read stops the run.
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    let user = fx.fusor.join("fusorignore");
    symlink(fx.root.join("dotfiles/gone"), &user).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert_eq!(e.path, user);
    assert!(e.reason.contains("link"), "{e}");
    // A link loop.
    fs::remove_file(&user).unwrap();
    symlink(fx.fusor.join("loop"), &user).unwrap();
    symlink(&user, fx.fusor.join("loop")).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert_eq!(e.path, user);
    // A refresh that finds the link broken fails and keeps the patterns it had.
    fs::remove_file(&user).unwrap();
    fs::remove_file(fx.fusor.join("loop")).unwrap();
    let target = fx.root.join("dotfiles-fusorignore");
    fs::write(&target, "private/\n").unwrap();
    symlink(&target, &user).unwrap();
    let ig = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    assert!(m(&ig, "private/x"));
    fs::remove_file(&target).unwrap();
    let e = ig.refresh().unwrap_err();
    assert_eq!(e.path, user);
    assert!(m(&ig, "private/x"), "the old patterns are kept");
    assert_eq!(ig.generation_count(), 1);
}

#[test]
fn fusorignore_fifo_or_oversize_is_refused_without_blocking() {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    let fifo = root.join(".fusorignore");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: `c` is a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    // No writer ever opens the FIFO: a load that blocked on it would never answer.
    let (tx, rx) = mpsc::channel();
    let (r, f) = (root.clone(), fx.fusor.clone());
    std::thread::spawn(move || {
        let _ = tx.send(SessionIgnore::load(&r, &f, None, None).map(|_| ()));
    });
    let e = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("loading a FIFO blocked")
        .unwrap_err();
    assert_eq!(e.path, fifo);
    assert!(e.reason.contains("not a regular file"), "{e}");
    // Over 1 MiB.
    fs::remove_file(&fifo).unwrap();
    fs::write(&fifo, vec![b'a'; 2 << 20]).unwrap();
    let e = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap_err();
    assert!(e.reason.contains("over"), "{e}");
    // Exactly 1 MiB is read.
    fs::write(&fifo, vec![b'a'; 1 << 20]).unwrap();
    assert!(SessionIgnore::load(&root, &fx.fusor, None, None).is_ok());
}

// ---- matching and generations ----

#[test]
fn listed_directory_covers_its_subtree() {
    let (_fx, root, ig) = matcher("private/\n");
    assert!(m(&ig, "private/a/key"));
    assert!(m(&ig, "private/key"));
    assert!(ig.matches(Path::new("private"), true));
    assert!(!m(&ig, "privatex/a"));
    assert!(!m(&ig, "src/private.rs"));
    // Through a link: a path reached through `alias` is checked with the link resolved.
    fs::create_dir_all(root.join("private/a")).unwrap();
    fs::write(root.join("private/a/key"), "k").unwrap();
    symlink("private", root.join("alias")).unwrap();
    symlink("private/a/key", root.join("key-link")).unwrap();
    assert!(m(&ig, "alias/a/key"));
    assert!(ig.matches(Path::new("alias"), false));
    assert!(m(&ig, "key-link"));
    // As written alone, they are not.
    assert!(!ig.matches_as_written(Path::new("alias/a/key"), false));
    // A path outside the root is never listed, and `..` cannot reach a listed one from
    // outside.
    assert!(!m(&ig, "../u/private/a/key"));
    assert!(m(&ig, "src/../private/a"));
}

#[test]
fn negation_added_mid_session_never_unignores() {
    let (fx, root, ig) = matcher("secret.yaml\n");
    assert!(m(&ig, "secret.yaml"));
    fs::write(root.join(".fusorignore"), "secret.yaml\n!secret.yaml\n").unwrap();
    ig.refresh().unwrap();
    assert_eq!(ig.generation_count(), 2);
    assert!(
        m(&ig, "secret.yaml"),
        "the older generation still ignores it"
    );
    // Through the user's file too.
    fs::write(fx.fusor.join("fusorignore"), "!secret.yaml\n").unwrap();
    ig.refresh().unwrap();
    assert!(m(&ig, "secret.yaml"));
    // A new session reads only the current text.
    let fresh = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    assert!(!m(&fresh, "secret.yaml"));
}

/// A scratch root whose own file holds `folder`, with `own` in the person's file.
fn two_files(own: &str, folder: &str) -> (Fixture, PathBuf) {
    let fx = Fixture::new();
    let root = fx.root.join("u");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(".fusorignore"), folder).unwrap();
    fs::write(fx.fusor.join("fusorignore"), own).unwrap();
    (fx, root)
}

#[test]
fn a_folders_file_that_may_only_add_cannot_unhide_what_the_persons_file_hides() {
    let (fx, root) = two_files("private/\n*.pem\n", "!private/\n!*.pem\n");
    let only_adds = SessionIgnore::load_adding_only(&root, &fx.fusor, None, None).unwrap();
    for p in ["private/key.pem", "top.pem", "private/notes.txt", "a/b.pem"] {
        assert!(m(&only_adds, p), "{p}");
    }
    assert!(only_adds.matches(Path::new("private"), true));
    assert!(!m(&only_adds, "README.md"));
    assert_eq!(only_adds.dropped_negations(), 2);
    // A session that loads the folder's files keeps the precedence it had: the folder's
    // file is read after the person's and outranks it.
    let trusted = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    for p in ["private/key.pem", "top.pem"] {
        assert!(!m(&trusted, p), "{p}");
    }
    assert_eq!(trusted.dropped_negations(), 0);
}

#[test]
fn a_folders_negation_of_a_file_cannot_reach_under_a_directory_the_person_hides() {
    // The matcher checks a path before its parents, so a negation naming the file would
    // answer before the person's directory pattern is asked.
    for folder in [
        "!key.pem\n",
        "!*.pem\n",
        "!private/key.pem\n",
        "!/private/key.pem\n",
    ] {
        let (fx, root) = two_files("private/\n", folder);
        let ig = SessionIgnore::load_adding_only(&root, &fx.fusor, None, None).unwrap();
        assert!(m(&ig, "private/key.pem"), "{folder:?}");
        assert_eq!(ig.dropped_negations(), 1, "{folder:?}");
    }
}

#[test]
fn a_folders_file_that_may_only_add_still_hides_more() {
    let (fx, root) = two_files(
        "*.pem\n!public.pem\n",
        "extra/\n*.log\n!keep.log\n\\!bang\n",
    );
    let ig = SessionIgnore::load_adding_only(&root, &fx.fusor, None, None).unwrap();
    assert!(m(&ig, "extra/a.txt"));
    assert!(m(&ig, "a.log"));
    // Its own negation is dropped with the rest, so it hides more, never less.
    assert!(m(&ig, "keep.log"));
    assert_eq!(ig.dropped_negations(), 1);
    // An escaped `!` is a name, not a negation.
    assert!(m(&ig, "!bang"));
    // The person's own negation is the person's, and stands.
    assert!(m(&ig, "server.pem"));
    assert!(!m(&ig, "public.pem"));
    assert!(!m(&ig, "README.md"));
    // With no folder file, the person's patterns are all there is.
    fs::remove_file(root.join(".fusorignore")).unwrap();
    let ig = SessionIgnore::load_adding_only(&root, &fx.fusor, None, None).unwrap();
    assert!(m(&ig, "server.pem") && !m(&ig, "a.log"));
    assert_eq!(ig.dropped_negations(), 0);
}

#[test]
fn a_refresh_of_a_file_that_may_only_add_still_only_adds() {
    let (fx, root) = two_files("*.pem\n", "extra/\n");
    let ig = SessionIgnore::load_adding_only(&root, &fx.fusor, None, None).unwrap();
    // What the person lists only from now on is not the folder's to un-list either.
    fs::write(fx.fusor.join("fusorignore"), "*.pem\n*.key\n").unwrap();
    fs::write(
        root.join(".fusorignore"),
        "!*.pem\n!*.key\n!extra/\nmore/\n",
    )
    .unwrap();
    ig.refresh().unwrap();
    assert_eq!(ig.generation_count(), 2);
    for p in ["a.pem", "a.key", "extra/a", "more/a"] {
        assert!(m(&ig, p), "{p}");
    }
    assert_eq!(ig.dropped_negations(), 3);
}

#[test]
fn refresh_reads_the_root_given_at_load() {
    // Review of Task 11, minor 2: a refresh took the root as an argument, and one compiled at
    // another spelling of it (a link to it, say) made every match panic in the `ignore` crate.
    // It now always reads, and roots its generation at, the root given at load.
    let (_fx, root, ig) = matcher("a.txt\n");
    fs::write(root.join(".fusorignore"), "b.txt\n").unwrap();
    ig.refresh().unwrap();
    assert_eq!(ig.generation_count(), 2);
    assert!(m(&ig, "a.txt"));
    assert!(m(&ig, "b.txt"));
    assert!(!m(&ig, "c.txt"));
}

#[test]
fn removed_line_stays_in_force_for_the_session() {
    let (fx, root, ig) = matcher("a.txt\nb.txt\n");
    fs::write(root.join(".fusorignore"), "b.txt\n").unwrap();
    ig.refresh().unwrap();
    assert!(m(&ig, "a.txt"));
    assert!(m(&ig, "b.txt"));
    // The file deleted: still in force.
    fs::remove_file(root.join(".fusorignore")).unwrap();
    ig.refresh().unwrap();
    assert!(m(&ig, "a.txt"));
    // An unchanged text adds no generation.
    let n = ig.generation_count();
    ig.refresh().unwrap();
    assert_eq!(ig.generation_count(), n);
    let fresh = SessionIgnore::load(&root, &fx.fusor, None, None).unwrap();
    assert!(!m(&fresh, "a.txt"));
}

#[test]
fn failed_refresh_keeps_patterns_and_fails_the_snapshot() {
    let env = setup(&[(".fusorignore", "secret.yaml\n"), ("secret.yaml", "v1\n")]);
    let ig = env.load().unwrap();
    env.snapshot(&ig).unwrap();
    let n = ig.generation_count();
    // The file replaced by a link mid-session.
    fs::write(env.fx.root.join("other"), "!secret.yaml\n").unwrap();
    fs::remove_file(env.dir.join(".fusorignore")).unwrap();
    symlink(env.fx.root.join("other"), env.dir.join(".fusorignore")).unwrap();
    let e = ig.refresh().unwrap_err();
    assert!(e.reason.contains("symbolic link"), "{e}");
    let e = env.snapshot(&ig).unwrap_err();
    assert!(e.to_string().contains(".fusorignore"), "{e}");
    assert!(m(&ig, "secret.yaml"), "the old patterns are kept");
    assert_eq!(ig.generation_count(), n);
    // No snapshot ref was written for the failed one.
    assert!(env.h.resolve("refs/fusor/snapshot/s1/2").unwrap().is_none());
}

// ---- snapshots ----

#[test]
fn snapshot_keeps_head_blob_for_a_fusorignored_tracked_file() {
    let env = setup(&[(".fusorignore", "secret.yaml\n"), ("secret.yaml", "v1\n")]);
    let head_blob = env.blob_at(&env.head(), "secret.yaml").unwrap();
    let ig = env.load().unwrap();
    fs::write(env.dir.join("secret.yaml"), "v2: changed\n").unwrap();
    // Never read: unreadable, it is kept all the same, with no refusal.
    let unreadable = !is_root();
    if unreadable {
        fs::set_permissions(
            env.dir.join("secret.yaml"),
            fs::Permissions::from_mode(0o000),
        )
        .unwrap();
    }
    fs::write(env.dir.join("README.md"), "changed\n").unwrap();
    let snap = env.snapshot(&ig).unwrap();
    assert_eq!(env.blob_at(&snap.commit, "secret.yaml"), Some(head_blob));
    assert!(
        snap.flags.contains(&Flag::Filtered {
            path: PathBuf::from("secret.yaml"),
            attr: ".fusorignore".into(),
        }),
        "{:?}",
        snap.flags
    );
    assert!(
        !snap
            .flags
            .iter()
            .any(|f| matches!(f, Flag::CaptureRefused { .. })),
        "{:?}",
        snap.flags
    );
    // The rest of the tree is captured as usual.
    let readme = env
        .h
        .read_blob(&env.blob_at(&snap.commit, "README.md").unwrap());
    assert_eq!(readme.unwrap(), b"changed\n");
    if unreadable {
        fs::set_permissions(
            env.dir.join("secret.yaml"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
}

#[test]
fn snapshot_leaves_out_a_fusorignored_untracked_file() {
    let env = setup(&[(".fusorignore", "notes/\n*.secret\n")]);
    let ig = env.load().unwrap();
    fs::create_dir_all(env.dir.join("notes/deep")).unwrap();
    fs::write(env.dir.join("notes/deep/plan.txt"), "private\n").unwrap();
    fs::write(env.dir.join("src/db.secret"), "pw\n").unwrap();
    fs::write(env.dir.join("src/new.rs"), "fn g() {}\n").unwrap();
    let snap = env.snapshot(&ig).unwrap();
    let paths = env.paths_at(&snap.commit);
    assert!(paths.contains(&PathBuf::from("src/new.rs")), "{paths:?}");
    assert!(
        !paths.contains(&PathBuf::from("notes/deep/plan.txt")),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&PathBuf::from("src/db.secret")),
        "{paths:?}"
    );
    // Left out like an ignored file: nothing flags them.
    assert!(
        snap.flags.iter().all(|f| !format!("{f:?}").contains("notes")
            && !format!("{f:?}").contains("db.secret")),
        "{:?}",
        snap.flags
    );
    // A pattern added mid-session leaves out a file the next snapshot finds.
    fs::write(env.dir.join("src/later.txt"), "x\n").unwrap();
    fs::write(
        env.dir.join(".fusorignore"),
        "notes/\n*.secret\nlater.txt\n",
    )
    .unwrap();
    let snap = env.snapshot(&ig).unwrap();
    assert!(
        !env.paths_at(&snap.commit)
            .contains(&PathBuf::from("src/later.txt"))
    );
}

#[test]
fn tracked_files_under_a_listed_directory_are_dropped() {
    let env = setup(&[
        (".fusorignore", "private/\n"),
        ("private/a.txt", "a\n"),
        ("private/b/c.txt", "c\n"),
        ("public/d.txt", "d\n"),
        ("conf/.env", "TOKEN=x\n"),
        ("conf/.env.example", "TOKEN=\n"),
    ]);
    let ig = env.load().unwrap();
    let snap = env.snapshot(&ig).unwrap();
    for p in ["private/a.txt", "private/b/c.txt"] {
        assert!(
            snap.flags.contains(&Flag::Filtered {
                path: PathBuf::from(p),
                attr: ".fusorignore".into(),
            }),
            "{p}: {:?}",
            snap.flags
        );
    }
    let base = env.head();
    let drop = fusorignore::checkout_drops(&env.h, &base, Some(&ig)).unwrap();
    assert_eq!(
        drop,
        vec![
            PathBuf::from("conf/.env"),
            PathBuf::from("private/a.txt"),
            PathBuf::from("private/b/c.txt"),
        ]
    );
    // Without a matcher only the `.env` family goes.
    assert_eq!(
        fusorignore::checkout_drops(&env.h, &base, None).unwrap(),
        vec![PathBuf::from("conf/.env")]
    );
    let pin = "refs/fusor/filtered/s1/t1";
    let filtered = env.h.filtered_commit(&base, &drop, pin).unwrap();
    assert_eq!(env.h.resolve(pin).unwrap(), Some(filtered.clone()));
    let paths = env.paths_at(&filtered);
    for p in &drop {
        assert!(!paths.contains(p), "{}: {paths:?}", p.display());
    }
    for p in [
        "README.md",
        "src/lib.rs",
        "public/d.txt",
        "conf/.env.example",
    ] {
        assert!(paths.contains(&PathBuf::from(p)), "{p}: {paths:?}");
    }
    // A root commit: no parent, so nothing in its history names the dropped blobs.
    let parents = env.fx.git_dir(
        env.h.path(),
        &["rev-list", "--parents", "-n", "1", filtered.as_str()],
    );
    assert_eq!(parents.trim(), filtered.as_str());
    // A pin already in use is refused, not moved.
    assert!(env.h.filtered_commit(&base, &drop[..1], pin).is_err());
    assert_eq!(env.h.resolve(pin).unwrap(), Some(filtered));
}

// ---- task checkouts and their captures ----

/// A repo listing `private/`, tracking `private/key` and a link `cfg -> private`, snapshotted;
/// with the snapshot's commit, the checkout's drops and a task checkout of it pinned as
/// `refs/fusor/base/s1/t1`.
fn linked_into_listed() -> (Env, SessionIgnore, GitSha, Vec<PathBuf>, Borrower) {
    let env = setup(&[(".fusorignore", "private/\n"), ("private/key", "KEY\n")]);
    symlink("private", env.dir.join("cfg")).unwrap();
    env.fx.git(&env.dir, &["add", "-A", "-f"]);
    env.fx.git(&env.dir, &["commit", "-q", "-m", "link"]);
    let ig = env.load().unwrap();
    let base = env.snapshot(&ig).unwrap().commit;
    let drop = fusorignore::checkout_drops(&env.h, &base, Some(&ig)).unwrap();
    let root = env.fx.root.join("tasks");
    fs::create_dir_all(&root).unwrap();
    let root = TasksRoot::open(&root).unwrap();
    let b = FreshBorrower::build_filtered(
        &env.h,
        &root,
        &root.path().join("t1"),
        "refs/fusor/base/s1/t1",
        &base,
        &drop,
    )
    .unwrap()
    .hand_over();
    (env, ig, base, drop, b)
}

#[test]
fn tracked_link_into_a_listed_directory_is_absent_from_work() {
    // Review of Task 11, minor 1: the link is dropped by its resolved path, so `work/cfg`
    // never reads the user's listed files.
    let (env, _ig, base, drop, b) = linked_into_listed();
    assert_eq!(
        drop,
        vec![PathBuf::from("cfg"), PathBuf::from("private/key")]
    );
    for p in ["cfg", "private"] {
        assert!(
            fs::symlink_metadata(b.dir().join(p)).is_err(),
            "{p} is in work/"
        );
    }
    assert!(b.dir().join("README.md").exists());
    let filtered = env
        .h
        .resolve(&fusorignore::filtered_pin("refs/fusor/base/s1/t1"))
        .unwrap()
        .unwrap();
    assert!(!env.paths_at(&filtered).contains(&PathBuf::from("cfg")));
    assert!(env.blob_at(&base, "cfg").is_some());
}

#[test]
fn capture_keeps_a_dropped_link_after_the_user_removes_its_target() {
    // Review of Task 11, major 1: link resolution looks at the user's current tree, so with
    // `private/` gone the drops recomputed at capture no longer name `cfg`. The capture keeps
    // every path the checkout dropped at its base entry, so no deletion the sidekick never
    // made reaches the packet.
    let (env, ig, base, _drop, b) = linked_into_listed();
    fs::remove_dir_all(env.dir.join("private")).unwrap();
    assert_eq!(
        fusorignore::checkout_drops(&env.h, &base, Some(&ig)).unwrap(),
        vec![PathBuf::from("private/key")]
    );
    let c = snapshot::capture_task(
        &env.h,
        &env.user,
        b.dir(),
        &base,
        "refs/fusor/capture/s1/t1/1",
        Caps::default(),
        &ig,
        "refs/fusor/base/s1/t1",
        &fusor_secrets::Scanner::empty(),
    )
    .unwrap();
    assert_eq!(env.paths_at(&c.commit), env.paths_at(&base));
    for p in ["cfg", "private/key"] {
        assert_eq!(env.blob_at(&c.commit, p), env.blob_at(&base, p), "{p}");
    }
    assert!(
        !c.flags
            .iter()
            .any(|f| matches!(f, Flag::CaptureRefused { .. })),
        "{:?}",
        c.flags
    );
}

#[test]
fn a_listed_path_is_never_scanned_for_secrets() {
    // Ruling S11 composed with S13: a listed path the sidekick made is refused and never
    // read, so its content is never scanned and raises no `SecretContent`; a new file
    // elsewhere holding the same made-up key is flagged.
    let (env, ig, base, _drop, b) = linked_into_listed();
    let key = ["AKIA", "FAKEEXAMPLE00000"].concat();
    fs::create_dir_all(b.dir().join("private")).unwrap();
    fs::write(b.dir().join("private/new.txt"), format!("{key}\n")).unwrap();
    fs::write(b.dir().join("config.txt"), format!("{key}\n")).unwrap();
    let c = snapshot::capture_task(
        &env.h,
        &env.user,
        b.dir(),
        &base,
        "refs/fusor/capture/s1/t1/1",
        Caps::default(),
        &ig,
        "refs/fusor/base/s1/t1",
        &fusor_secrets::Scanner::empty(),
    )
    .unwrap();
    let secrets: Vec<&Flag> = c
        .flags
        .iter()
        .filter(|f| matches!(f, Flag::SecretContent { .. }))
        .collect();
    assert_eq!(
        secrets,
        vec![&Flag::SecretContent {
            path: "config.txt".into(),
            kind: "aws_access_key_id".into()
        }],
        "{:?}",
        c.flags
    );
    assert!(refused(&c.flags, "private"), "{:?}", c.flags);
}

// ---- links into listed paths (PR bot round 1, finding 3) ----

/// Whether `flags` hold a `CaptureRefused` for `path`.
fn refused(flags: &[Flag], path: &str) -> bool {
    flags
        .iter()
        .any(|f| matches!(f, Flag::CaptureRefused { path: p, .. } if p == Path::new(path)))
}

#[test]
fn snapshot_leaves_out_an_untracked_link_into_a_listed_path() {
    // A path is checked with its links resolved (Ruling S13), so a new link whose own name is
    // not listed but whose target is stays out of the snapshot, as the listed path does. The
    // target is resolved lexically in the tree: relative, absolute, through another link, and
    // through a linked directory.
    let env = setup(&[(".fusorignore", "private/\n"), ("private/key", "KEY\n")]);
    let ig = env.load().unwrap();
    fs::create_dir_all(env.dir.join("deep")).unwrap();
    symlink("private", env.dir.join("alias")).unwrap();
    symlink("../private/key", env.dir.join("deep/k")).unwrap();
    symlink(env.dir.join("private/key"), env.dir.join("abs")).unwrap();
    symlink("alias", env.dir.join("hop")).unwrap();
    symlink("alias/key", env.dir.join("via")).unwrap();
    symlink("loop-b", env.dir.join("loop-a")).unwrap();
    symlink("loop-a", env.dir.join("loop-b")).unwrap();
    symlink("README.md", env.dir.join("ok")).unwrap();
    symlink("../src/lib.rs", env.dir.join("deep/ok")).unwrap();
    let snap = env.snapshot(&ig).unwrap();
    let paths = env.paths_at(&snap.commit);
    for p in ["alias", "deep/k", "abs", "hop", "via", "loop-a", "loop-b"] {
        assert!(!paths.contains(&PathBuf::from(p)), "{p}: {paths:?}");
    }
    for p in ["ok", "deep/ok"] {
        assert!(paths.contains(&PathBuf::from(p)), "{p}: {paths:?}");
    }
    assert!(
        !snap
            .flags
            .iter()
            .any(|f| matches!(f, Flag::CaptureRefused { .. })),
        "{:?}",
        snap.flags
    );
}

#[test]
fn sidekick_created_link_into_a_listed_path_is_left_out_and_flagged() {
    // In a task's `work/` the listed directory is absent, so the link is resolved lexically
    // against `work/`; an absolute one may name the user's real file.
    let env = setup(&[(".fusorignore", "private/\n"), ("private/key", "KEY\n")]);
    let ig = env.load().unwrap();
    let base = env.snapshot(&ig).unwrap().commit;
    let drop = fusorignore::checkout_drops(&env.h, &base, Some(&ig)).unwrap();
    let root = env.fx.root.join("tasks");
    fs::create_dir_all(&root).unwrap();
    let root = TasksRoot::open(&root).unwrap();
    let pin = "refs/fusor/base/s1/t1";
    let b =
        FreshBorrower::build_filtered(&env.h, &root, &root.path().join("t1"), pin, &base, &drop)
            .unwrap()
            .hand_over();
    let work = b.dir();
    symlink("private", work.join("alias")).unwrap();
    symlink(env.dir.join("private/key"), work.join("abs-user")).unwrap();
    symlink(work.join("private/key"), work.join("abs-work")).unwrap();
    symlink("src/../private/key", work.join("dots")).unwrap();
    symlink("README.md", work.join("ok")).unwrap();
    let c = snapshot::capture_task(
        &env.h,
        &env.user,
        work,
        &base,
        "refs/fusor/capture/s1/t1/1",
        Caps::default(),
        &ig,
        pin,
        &fusor_secrets::Scanner::empty(),
    )
    .unwrap();
    let paths = env.paths_at(&c.commit);
    for p in ["alias", "abs-user", "abs-work", "dots"] {
        assert!(!paths.contains(&PathBuf::from(p)), "{p}: {paths:?}");
        assert!(refused(&c.flags, p), "{p}: {:?}", c.flags);
    }
    assert!(paths.contains(&PathBuf::from("ok")), "{paths:?}");
    assert!(!refused(&c.flags, "ok"), "{:?}", c.flags);
    // The listed file itself is kept at its base entry.
    assert_eq!(
        env.blob_at(&c.commit, "private/key"),
        env.blob_at(&base, "private/key")
    );
}

#[test]
fn listed_gitignore_is_applied_but_never_stored() {
    // PR bot round 1, finding 2: a listed rule file is read by the walk only to apply its
    // rules. Its content never reaches the snapshot (the tracked file keeps `HEAD`'s blob),
    // and its rules still keep the files it ignores out.
    let env = setup(&[(".fusorignore", ".gitignore\n"), (".gitignore", "*.log\n")]);
    let head_blob = env.blob_at(&env.head(), ".gitignore").unwrap();
    let ig = env.load().unwrap();
    fs::write(env.dir.join(".gitignore"), "*.log\n*.tmp\n# private note\n").unwrap();
    for p in ["a.log", "b.tmp", "c.txt"] {
        fs::write(env.dir.join(p), "x\n").unwrap();
    }
    let snap = env.snapshot(&ig).unwrap();
    assert_eq!(env.blob_at(&snap.commit, ".gitignore"), Some(head_blob));
    assert!(snap.flags.contains(&Flag::Filtered {
        path: PathBuf::from(".gitignore"),
        attr: ".fusorignore".into(),
    }));
    let paths = env.paths_at(&snap.commit);
    assert!(paths.contains(&PathBuf::from("c.txt")), "{paths:?}");
    for p in ["a.log", "b.tmp"] {
        assert!(!paths.contains(&PathBuf::from(p)), "{p}: {paths:?}");
    }
}
