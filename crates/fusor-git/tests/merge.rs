//! Merges, commits, ref advances and patches in the bare harness repo, against real git and
//! throwaway repos. Every commit here is written into the harness repo with `fast-import`, so
//! no test needs a work tree.

mod common;

use std::path::{Path, PathBuf};

use common::Fixture;
use fusor_git::{HarnessRepo, diff, merge};
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{ChangeKind, GitSha};

struct Env {
    _fx: Fixture,
    h: HarnessRepo,
    /// The user repo's head, as fed into the harness repo.
    base: GitSha,
    n: std::cell::Cell<u32>,
}

fn setup() -> Env {
    let fx = Fixture::new();
    let dir = fx.user_repo("u");
    let user = fx.discover(&dir);
    let h = HarnessRepo::open_or_create(&fx.fusor, &user).unwrap();
    let base = fx.head(&dir);
    Env {
        _fx: fx,
        h,
        base,
        n: std::cell::Cell::new(0),
    }
}

impl Env {
    /// A commit on `parent` that writes each `(path, Some(text))` and deletes each
    /// `(path, None)`, on a fresh ref under `refs/fusor/test/`.
    fn commit(&self, parent: &GitSha, files: &[(&str, Option<&str>)]) -> GitSha {
        let n = self.n.get() + 1;
        self.n.set(n);
        let name = format!("refs/fusor/test/{n}");
        let mut s = format!(
            "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {parent}\n"
        );
        for (path, text) in files {
            match text {
                Some(t) => s.push_str(&format!("M 100644 inline {path}\ndata {}\n{t}\n", t.len())),
                None => s.push_str(&format!("D {path}\n")),
            }
        }
        self.h.fast_import(s.as_bytes()).unwrap();
        self.h.resolve(&name).unwrap().unwrap()
    }

    fn blob_at(&self, tree: &GitSha, path: &str) -> Option<Vec<u8>> {
        self.h
            .ls_tree(tree)
            .unwrap()
            .into_iter()
            .find(|e| e.path == Path::new(path))
            .map(|e| self.h.read_blob(&e.sha).unwrap())
    }

    fn refs(&self) -> Vec<(String, GitSha)> {
        self.h.for_each_ref("refs/").unwrap()
    }
}

const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

#[test]
fn clean_three_way_merges_non_overlapping_edits() {
    let env = setup();
    let base = env.commit(&env.base, &[("a.txt", Some(LINES))]);
    let ours = env.commit(&base, &[("a.txt", Some("one\n2\n3\n4\n5\n6\n7\n8\n9\n"))]);
    let theirs = env.commit(
        &base,
        &[
            ("a.txt", Some("1\n2\n3\n4\n5\n6\n7\n8\nnine\n")),
            ("b.txt", Some("new\n")),
        ],
    );
    let merge::MergeOutcome::Clean { tree } =
        merge::three_way(&env.h, &base, &ours, &theirs).unwrap()
    else {
        panic!("expected a clean merge");
    };
    assert_eq!(
        env.blob_at(&tree, "a.txt").unwrap(),
        b"one\n2\n3\n4\n5\n6\n7\n8\nnine\n"
    );
    assert_eq!(env.blob_at(&tree, "b.txt").unwrap(), b"new\n");
    assert_eq!(env.blob_at(&tree, "README.md").unwrap(), b"hello\n");

    // The merged tree commits with both sides as parents, as the harness identity.
    let commit = merge::commit(&env.h, &tree, &[ours.clone(), theirs.clone()], "merge\n").unwrap();
    assert_eq!(
        env.h.resolve(&format!("{commit}^{{tree}}")).unwrap(),
        Some(tree)
    );
    assert_eq!(env.h.resolve(&format!("{commit}^1")).unwrap(), Some(ours));
    assert_eq!(env.h.resolve(&format!("{commit}^2")).unwrap(), Some(theirs));
}

#[test]
fn overlapping_edits_conflict_and_write_nothing() {
    let env = setup();
    let base = env.commit(&env.base, &[("a.txt", Some(LINES))]);
    let ours = env.commit(&base, &[("a.txt", Some("1\nours\n3\n4\n5\n6\n7\n8\n9\n"))]);
    let theirs = env.commit(
        &base,
        &[
            ("a.txt", Some("1\ntheirs\n3\n4\n5\n6\n7\n8\n9\n")),
            ("c.txt", Some("clean\n")),
        ],
    );
    let refs = env.refs();
    let outcome = merge::three_way(&env.h, &base, &ours, &theirs).unwrap();
    assert_eq!(
        outcome,
        merge::MergeOutcome::Conflict {
            paths: vec![PathBuf::from("a.txt")]
        }
    );
    assert_eq!(env.refs(), refs, "a conflicted merge moved a ref");
}

#[test]
fn advance_fails_when_ref_moved() {
    let env = setup();
    let c1 = env.commit(&env.base, &[("a.txt", Some("1\n"))]);
    let c2 = env.commit(&c1, &[("a.txt", Some("2\n"))]);
    let c3 = env.commit(&c1, &[("a.txt", Some("3\n"))]);
    let name = "refs/fusor/integration/s1";
    env.h.pin(name, &c1).unwrap();
    merge::advance(&env.h, name, &c2, &c1).unwrap();
    assert_eq!(env.h.resolve(name).unwrap(), Some(c2.clone()));
    // The ref is at c2 now, so an advance that expects c1 fails and moves nothing.
    assert!(merge::advance(&env.h, name, &c3, &c1).is_err());
    assert_eq!(env.h.resolve(name).unwrap(), Some(c2));
    // Only harness refs.
    assert!(merge::advance(&env.h, "refs/heads/main", &c3, &env.base).is_err());
}

#[test]
fn patch_id_is_stable_across_rebase_without_change() {
    let env = setup();
    let base = env.commit(&env.base, &[("a.txt", Some(LINES)), ("b.txt", Some("b\n"))]);
    let change = env.commit(&base, &[("a.txt", Some("1\n2\n3\nfour\n5\n6\n7\n8\n9\n"))]);
    // The tip moves on with an unrelated change; the task's change is replayed onto it.
    let moved = env.commit(&base, &[("b.txt", Some("b moved\n"))]);
    let merge::MergeOutcome::Clean { tree } =
        merge::three_way(&env.h, &base, &moved, &change).unwrap()
    else {
        panic!("expected a clean merge");
    };
    let rebased = merge::commit(&env.h, &tree, std::slice::from_ref(&moved), "rebased\n").unwrap();

    let id = diff::patch_id(&env.h, &base, &change).unwrap();
    assert!(!id.is_empty());
    assert_eq!(diff::patch_id(&env.h, &moved, &rebased).unwrap(), id);
    // A different change has a different ID.
    assert_ne!(diff::patch_id(&env.h, &base, &moved).unwrap(), id);
    // The patch is a plain unified diff of the one change.
    let patch = String::from_utf8(diff::patch(&env.h, &base, &change).unwrap()).unwrap();
    assert!(
        patch.contains("a/a.txt") && patch.contains("-4\n+four\n"),
        "{patch}"
    );
    assert!(!patch.contains("b.txt"), "{patch}");
}

#[test]
fn stat_and_changes_list_each_changed_path() {
    let env = setup();
    let base = env.commit(
        &env.base,
        &[("a.txt", Some(LINES)), ("gone.txt", Some("g\n"))],
    );
    let to = env.commit(
        &base,
        &[
            ("a.txt", Some("1\n2\nthree\n4\n5\n6\n7\n8\n")),
            ("gone.txt", None),
            ("dir/new.txt", Some("n\n")),
        ],
    );
    let mut stat = diff::stat(&env.h, &base, &to).unwrap();
    stat.sort_by(|a, b| a.path.cmp(&b.path));
    let got: Vec<(PathBuf, u32, u32, ChangeKind)> = stat
        .into_iter()
        .map(|s| (s.path, s.added, s.removed, s.change))
        .collect();
    assert_eq!(
        got,
        vec![
            (PathBuf::from("a.txt"), 1, 2, ChangeKind::Modified),
            (PathBuf::from("dir/new.txt"), 1, 0, ChangeKind::Added),
            (PathBuf::from("gone.txt"), 0, 1, ChangeKind::Deleted),
        ]
    );

    let changes = diff::changes(&env.h, &base, &to).unwrap();
    let blob = |tree: &GitSha, p: &str| {
        env.h
            .ls_tree(tree)
            .unwrap()
            .into_iter()
            .find(|e| e.path == Path::new(p))
            .map(|e| (e.mode, e.sha.to_string()))
    };
    assert_eq!(
        changes,
        vec![
            FileChange {
                path: "a.txt".into(),
                before: blob(&base, "a.txt"),
                after: blob(&to, "a.txt"),
            },
            FileChange {
                path: "dir/new.txt".into(),
                before: None,
                after: blob(&to, "dir/new.txt"),
            },
            FileChange {
                path: "gone.txt".into(),
                before: blob(&base, "gone.txt"),
                after: None,
            },
        ]
    );
}

#[test]
fn a_conflict_git_reports_without_conflicted_files_is_still_a_conflict() {
    // A directory-rename split: ours moves z/b to y/b and z/c to w/c, theirs adds z/d. git
    // exits 1 and names z only in its messages; no file holds markers.
    let env = setup();
    let base = env.commit(&env.base, &[("z/b", Some("b\n")), ("z/c", Some("c\n"))]);
    let ours = env.commit(
        &base,
        &[
            ("z/b", None),
            ("z/c", None),
            ("y/b", Some("b\n")),
            ("w/c", Some("c\n")),
        ],
    );
    let theirs = env.commit(&base, &[("z/d", Some("d\n"))]);
    let m = env.h.merge_tree(&base, &ours, &theirs).unwrap();
    assert!(!m.clean);
    assert_eq!(
        merge::three_way(&env.h, &base, &ours, &theirs).unwrap(),
        merge::MergeOutcome::Conflict {
            paths: vec![PathBuf::from("z")]
        }
    );
    // A clean merge reports clean.
    let other = env.commit(&base, &[("e.txt", Some("e\n"))]);
    assert!(env.h.merge_tree(&base, &other, &theirs).unwrap().clean);
}

#[test]
fn capped_patch_stops_past_the_cap() {
    let env = setup();
    let big: String = (0..200_000).map(|i| format!("line {i}\n")).collect();
    let head = env.commit(&env.base, &[("big.txt", Some(&big))]);
    let whole = diff::patch(&env.h, &env.base, &head).unwrap();
    assert!(whole.len() > 2_000_000);
    // Under the cap: the same bytes. One byte short of the whole patch: nothing.
    let len = whole.len() as u64;
    assert_eq!(
        diff::patch_capped(&env.h, &env.base, &head, len).unwrap(),
        Some(whole.clone())
    );
    assert_eq!(
        diff::patch_capped(&env.h, &env.base, &head, len - 1).unwrap(),
        None
    );
    assert_eq!(
        diff::patch_capped(&env.h, &env.base, &head, 1 << 10).unwrap(),
        None
    );
    // The patch ID of the bytes is the patch ID of the commits.
    assert_eq!(
        diff::patch_id_of(&env.h, &whole).unwrap(),
        diff::patch_id(&env.h, &env.base, &head).unwrap()
    );
}

#[test]
fn is_ancestor_follows_history() {
    let env = setup();
    let c1 = env.commit(&env.base, &[("a.txt", Some("1\n"))]);
    let c2 = env.commit(&c1, &[("a.txt", Some("2\n"))]);
    let side = env.commit(&env.base, &[("b.txt", Some("b\n"))]);
    assert!(env.h.is_ancestor(&env.base, &c2).unwrap());
    assert!(env.h.is_ancestor(&c1, &c2).unwrap());
    // A commit is its own ancestor, as `merge-base --is-ancestor` counts it.
    assert!(env.h.is_ancestor(&c2, &c2).unwrap());
    assert!(!env.h.is_ancestor(&c2, &c1).unwrap());
    assert!(!env.h.is_ancestor(&side, &c2).unwrap());
    // An object that is not there is an error, never `false`.
    let missing = GitSha::parse(&"1".repeat(env.base.as_str().len())).unwrap();
    assert!(env.h.is_ancestor(&missing, &c2).is_err());
}

#[test]
fn commit_edits_sets_and_deletes_paths_by_object_only() {
    // A tree with some paths set to existing objects and others deleted, written without a
    // work tree; paths with quotes, backslashes, newlines and non-ASCII bytes stay exact.
    let env = setup();
    let base = env.commit(
        &env.base,
        &[("keep.txt", Some("k\n")), ("gone.txt", Some("g\n"))],
    );
    let blob = env.h.hash_blob(b"new\n").unwrap();
    let odd = "we\"ird\\na\nme \u{e9}.txt";
    let edits = vec![
        merge::Edit {
            path: PathBuf::from(odd),
            entry: Some((0o100644, blob.clone())),
        },
        merge::Edit {
            path: PathBuf::from("dir/link"),
            entry: Some((0o160000, env.base.clone())),
        },
        merge::Edit {
            path: PathBuf::from("gone.txt"),
            entry: None,
        },
    ];
    let c = merge::commit_edits(&env.h, &base, &edits, "refs/fusor/test/edits", "edits\n").unwrap();
    assert_eq!(
        env.h.resolve("refs/fusor/test/edits").unwrap(),
        Some(c.clone())
    );
    assert_eq!(env.blob_at(&c, odd).as_deref(), Some(&b"new\n"[..]));
    assert_eq!(env.blob_at(&c, "keep.txt").as_deref(), Some(&b"k\n"[..]));
    assert_eq!(env.blob_at(&c, "gone.txt"), None);
    let link = env
        .h
        .ls_tree(&c)
        .unwrap()
        .into_iter()
        .find(|e| e.path == Path::new("dir/link"))
        .unwrap();
    assert_eq!(link.sha, env.base);
    // A path that is not a plain relative one is refused, and so is a ref outside refs/fusor/.
    for bad in ["/abs", "a/../b", ""] {
        let e = vec![merge::Edit {
            path: PathBuf::from(bad),
            entry: None,
        }];
        assert!(
            merge::commit_edits(&env.h, &base, &e, "refs/fusor/test/bad", "x\n").is_err(),
            "{bad:?}"
        );
    }
    assert!(merge::commit_edits(&env.h, &base, &[], "refs/heads/main", "x\n").is_err());
}

#[test]
fn commit_edits_refuses_raw_empty_dot_and_dotdot_components() {
    // `Path::components` folds `a//b`, `a/./b` and `a/` into plain paths; the raw bytes split
    // on `/` must not hold an empty, `.` or `..` component (Task 19, carried item 7).
    let env = setup();
    let blob = env.h.hash_blob(b"x\n").unwrap();
    for bad in [
        "a//b", "a/./b", "./a", "a/", "a/.", "a/..", "..", ".", "/a", "a/b/../c", "a\0b",
    ] {
        let e = vec![merge::Edit {
            path: PathBuf::from(bad),
            entry: Some((0o100644, blob.clone())),
        }];
        // Refused by the check itself, before any fast-import stream is built.
        match merge::commit_edits(&env.h, &env.base, &e, "refs/fusor/test/raw", "x\n") {
            Err(fusor_git::GitError::Refused(m)) => {
                assert!(m.contains("is not a plain relative path"), "{bad:?}: {m}")
            }
            other => panic!("{bad:?}: {other:?}"),
        }
    }
    // The ref goes through the same check `update_ref` uses.
    for bad_ref in ["refs/heads/main", "refs/fusorx/a", "fusor/a"] {
        match merge::commit_edits(&env.h, &env.base, &[], bad_ref, "x\n") {
            Err(fusor_git::GitError::Refused(m)) => {
                assert!(m.contains("refs/fusor/"), "{bad_ref}: {m}")
            }
            other => panic!("{bad_ref}: {other:?}"),
        }
    }
    // A plain nested path still commits.
    let e = vec![merge::Edit {
        path: PathBuf::from("a/b/c.txt"),
        entry: Some((0o100644, blob)),
    }];
    merge::commit_edits(&env.h, &env.base, &e, "refs/fusor/test/raw", "x\n").unwrap();
}
