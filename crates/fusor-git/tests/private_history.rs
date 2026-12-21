//! Live snapshots taken without a supervisor, a checkout or a landing.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::{LiveSnapshot, Omission, SnapshotSource};
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

fn paths(fx: &Fixture, root: &Path) -> ConfigPaths {
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
        (
            "FUSOR_TASKS_DIR".into(),
            fx.root.join("tasks").display().to_string(),
        ),
    ]);
    ConfigPaths::from_env(&env, root, &StdFs::new(&env))
}

fn source(fx: &Fixture, root: &Path) -> SnapshotSource {
    SnapshotSource::new_with_env(
        &paths(fx, root),
        TrustState::Trusted,
        "test-session",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap()
}

fn take(s: &mut SnapshotSource) -> LiveSnapshot {
    s.take(Caps::default(), |_| true).unwrap()
}

fn files(s: &SnapshotSource, snapshot: &LiveSnapshot) -> BTreeMap<PathBuf, Vec<u8>> {
    let h = s.repo().unwrap();
    h.ls_tree(&snapshot.tree)
        .unwrap()
        .into_iter()
        .map(|e| (e.path, h.read_blob(&e.sha).unwrap()))
        .collect()
}

#[test]
fn checkpoint_recovers_the_pinned_tree_and_accumulated_exclusions() {
    for committed in [false, true] {
        let fx = Fixture::new();
        let root = if committed {
            fx.user_repo("project")
        } else {
            fx.root.join("project")
        };
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join(".fusorignore"), "future-*\n# private comment\n").unwrap();
        fs::write(root.join("src/.gitignore"), "/new-*\n!new-ok\n").unwrap();
        fs::write(root.join("note"), "original text").unwrap();
        symlink("absent", root.join("link")).unwrap();
        let mut first = source(&fx, &root);
        take(&mut first);
        fs::remove_file(root.join(".fusorignore")).unwrap();
        fs::remove_file(root.join("src/.gitignore")).unwrap();
        let before = take(&mut first);
        let bytes = first.checkpoint(&before).unwrap();
        let json = String::from_utf8_lossy(&bytes);
        assert!(!json.contains("original text"));
        assert!(!json.contains("private comment"));
        drop(first);
        fs::write(root.join("note"), "changed").unwrap();
        fs::write(root.join("future-secret"), "hidden").unwrap();
        fs::write(root.join("src/new-secret"), "hidden").unwrap();
        fs::write(root.join("src/new-ok"), "visible").unwrap();
        let mut resumed = source(&fx, &root);
        let baseline = resumed.restore(&bytes).unwrap();
        assert_eq!(baseline.commit, before.commit);
        assert_eq!(baseline.tree, before.tree);
        assert_eq!(baseline.reference, before.reference);
        assert_eq!(baseline.flags, before.flags);
        assert_eq!(baseline.omissions, before.omissions);
        let after = take(&mut resumed);
        let delta = resumed.changes(&baseline, &after).unwrap();
        let changed: Vec<_> = delta.changes.iter().map(|c| c.path.as_path()).collect();
        assert!(changed.contains(&Path::new("note")));
        assert!(changed.contains(&Path::new("src/new-ok")));
        assert!(!changed.contains(&Path::new("future-secret")));
        if !committed {
            assert!(!changed.contains(&Path::new("src/new-secret")));
        }
    }
}

#[test]
fn checkpoint_refuses_another_session_a_changed_root_or_a_lost_pin() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let mut first = source(&fx, &root);
    let before = take(&mut first);
    let bytes = first.checkpoint(&before).unwrap();
    let mut other = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "other-session",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    assert!(other.restore(&bytes).is_err());
    assert!(other.repo().is_none());
    let different = fx.user_repo("different");
    assert!(source(&fx, &different).restore(&bytes).is_err());
    fs::write(root.join("new"), "after").unwrap();
    let after = take(&mut first);
    let repo = first.repo().unwrap();
    repo.update_ref(&before.reference, &after.commit, Some(&before.commit))
        .unwrap();
    assert!(source(&fx, &root).restore(&bytes).is_err());
    assert_eq!(repo.resolve(&before.reference).unwrap(), Some(after.commit));
    repo.unpin(&before.reference).unwrap();
    assert!(source(&fx, &root).restore(&bytes).is_err());
}

#[test]
fn checkpoint_checks_sensitive_names_before_json_escaping() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let secret = "secret-\"fixture-value";
    fs::write(root.join(secret), "hidden").unwrap();
    let scanner = Scanner::empty();
    scanner.learn("fixture", secret);
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "session",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    let before = take(&mut s);
    assert!(s.checkpoint(&before).is_err());
}

// Include directories, dot files, the index and git internals, and never follow links.
type Tree = BTreeMap<PathBuf, (u32, i64, i64, Vec<u8>)>;
fn tree(root: &Path) -> Tree {
    fn visit(out: &mut Tree, p: &Path) {
        let m = p.symlink_metadata().unwrap();
        let bytes = if m.is_symlink() {
            fs::read_link(p)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else if m.is_file() {
            fs::read(p).unwrap()
        } else {
            Vec::new()
        };
        out.insert(p.to_owned(), (m.mode(), m.mtime(), m.mtime_nsec(), bytes));
        if m.is_dir() {
            for child in fs::read_dir(p).unwrap() {
                visit(out, &child.unwrap().path());
            }
        }
    }
    let mut out = Tree::new();
    visit(&mut out, root);
    out
}

#[test]
fn lazy_private_history_for_an_empty_folder_without_writing_there() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let before = tree(&root);
    let mut s = source(&fx, &root);
    assert!(!fx.fusor.join("folders").exists());
    let first = take(&mut s);
    assert!(files(&s, &first).is_empty());
    let h = s.repo().unwrap();
    assert!(h.path().starts_with(fx.fusor.join("folders")));
    assert!(h.path().ends_with("test-session.git"));
    let base = h.resolve(&format!("{}^", first.commit)).unwrap().unwrap();
    assert!(h.ls_tree(&base).unwrap().is_empty());
    assert!(h.resolve(&format!("{base}^")).unwrap().is_none());
    assert_eq!(tree(&root), before);
    assert!(!fx.root.join("tasks").exists());
}

#[test]
fn snapshots_compare_live_bytes_and_modes_with_or_without_a_commit() {
    for committed in [false, true] {
        let fx = Fixture::new();
        let root = if committed {
            fx.user_repo("project")
        } else {
            let dir = fx.root.join("folder");
            fs::create_dir(&dir).unwrap();
            dir
        };
        for name in ["README.md", "delete", "unchanged", "chmod"] {
            fs::write(root.join(name), b"preexisting edit").unwrap();
        }
        let before = tree(&root);
        let mut s = source(&fx, &root);
        let a = take(&mut s);
        assert_eq!(tree(&root), before);
        fs::write(root.join("README.md"), "new").unwrap();
        fs::write(root.join("untracked"), "new").unwrap();
        fs::remove_file(root.join("delete")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("chmod"), fs::Permissions::from_mode(0o755)).unwrap();
        let after = tree(&root);
        let b = take(&mut s);
        assert_eq!(tree(&root), after);
        let result = s.changes(&a, &b).unwrap();
        assert!(result.withheld.is_empty());
        let changes = result.changes;
        assert_eq!(
            changes.iter().map(|c| c.path.as_path()).collect::<Vec<_>>(),
            ["README.md", "chmod", "delete", "untracked"].map(Path::new)
        );
        assert_eq!(changes[1].after.as_ref().unwrap().0, 0o100755);
        assert!(changes[2].after.is_none());
        assert!(changes[3].before.is_none());
        assert_eq!(files(&s, &a)[Path::new("README.md")], b"preexisting edit");
        let h = s.repo().unwrap();
        assert_eq!(h.resolve(&a.reference).unwrap().as_ref(), Some(&a.commit));
        assert_eq!(h.resolve(&b.reference).unwrap().as_ref(), Some(&b.commit));
        assert_eq!(h.path().starts_with(fx.fusor.join("repos")), committed);
        if !committed {
            assert_eq!(
                h.resolve(&format!("{}^", a.commit)).unwrap(),
                h.resolve(&format!("{}^", b.commit)).unwrap()
            );
        }
    }
}

#[test]
fn an_unborn_branch_uses_live_files_leaving_the_staged_version_and_metadata_untouched() {
    let fx = Fixture::new();
    fx.git(&fx.root, &["init", "-q", "-b", "main", "repo"]);
    let root = fx.root.join("repo");
    fs::write(root.join("note"), "staged").unwrap();
    fx.git(&root, &["add", "note"]);
    fs::write(root.join("note"), "live").unwrap();
    fs::write(root.join(".git/info/exclude"), "excluded\n").unwrap();
    fs::write(root.join("excluded"), "excluded").unwrap();
    fs::write(
        root.join(".git/info/attributes"),
        "filtered filter=unsafe\n",
    )
    .unwrap();
    fs::write(root.join("filtered"), "no").unwrap();
    fx.git(
        &root,
        &["config", "filter.unsafe.clean", "touch ran-filter"],
    );
    let before = tree(&root);
    let mut s = source(&fx, &root);
    let snap = take(&mut s);
    assert_eq!(tree(&root), before);
    assert_eq!(
        files(&s, &snap),
        BTreeMap::from([(PathBuf::from("note"), b"live".to_vec())])
    );
    fx.git(&root, &["symbolic-ref", "HEAD", "refs/heads/changed"]);
    assert!(s.take(Caps::default(), |_| true).is_err());
    fx.git(&root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fx.git(&root, &["commit", "-qm", "first"]);
    assert!(s.take(Caps::default(), |_| true).is_err());
}

#[test]
fn every_walk_applies_rules_to_old_and_new_files_without_reviving_hidden_data() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("notes")).unwrap();
    for p in [
        "personal",
        "global",
        "hide",
        "also-hide",
        "ok",
        "notes/no",
        "notes/yes",
        "notes/converted",
        "notes/global-attr",
    ] {
        fs::write(root.join(p), "data").unwrap();
    }
    fs::write(fx.fusor.join("fusorignore"), "personal\n").unwrap();
    fx.global_config("[core]\n excludesFile = ~/exclude\n attributesFile = ~/attrs\n");
    fs::write(fx.home.join("exclude"), "global\n").unwrap();
    fs::write(fx.home.join("attrs"), "global-attr ident\n").unwrap();
    fs::write(root.join("notes/.gitignore"), "/no\n!yes\n").unwrap();
    fs::write(
        root.join("notes/.gitattributes"),
        "converted filter=some-filter\n",
    )
    .unwrap();
    let mut s = source(&fx, &root);
    let a = take(&mut s);
    let captured = files(&s, &a);
    for excluded in [
        "personal",
        "global",
        "notes/no",
        "notes/converted",
        "notes/global-attr",
    ] {
        assert!(!captured.contains_key(Path::new(excluded)), "{excluded}");
        assert!(a.omissions.contains_key(Path::new(excluded)), "{excluded}");
    }
    for path in ["hide", "also-hide", "ok", "notes/yes"] {
        assert!(captured.contains_key(Path::new(path)), "{path}");
    }
    fs::write(root.join(".fusorignore"), "hide\nfuture-*\n").unwrap();
    fs::write(root.join(".gitignore"), "also-hide\n").unwrap();
    let b = take(&mut s);
    let result = s.changes(&a, &b).unwrap();
    for p in ["hide", "also-hide"] {
        assert!(!files(&s, &b).contains_key(Path::new(p)));
        assert!(!result.changes.iter().any(|c| c.path == Path::new(p)));
        assert_eq!(result.withheld[Path::new(p)].after, Some(Omission::Ignored));
    }
    fs::remove_file(root.join(".fusorignore")).unwrap();
    fs::remove_file(root.join(".gitignore")).unwrap();
    fs::write(root.join("future-note"), "hidden").unwrap();
    let c = take(&mut s);
    for p in ["hide", "also-hide", "future-note"] {
        assert!(!files(&s, &c).contains_key(Path::new(p)));
    }
}

#[test]
fn no_link_special_file_stage_or_part_of_a_nested_repo_is_copied() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    fx.git(&root, &["init", "-q", "nested"]);
    fx.git(&root, &["init", "--bare", "-q", "bare"]);
    for name in ["nested", "bare", ".fusor-x.stage", "linked"] {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(root.join(name).join("omit"), "no").unwrap();
    }
    fs::write(root.join("linked/.git"), "gitdir: elsewhere").unwrap();
    symlink("missing", root.join("nested/.gitignore")).unwrap();
    symlink(&fx.home, root.join("link")).unwrap();
    fs::write(root.join("file"), "yes").unwrap();
    symlink("file", root.join("relative")).unwrap();
    let _socket = UnixListener::bind(root.join("socket")).unwrap();
    let huge = fs::File::create(root.join("huge")).unwrap();
    huge.set_len(Caps::default().per_file + 1).unwrap();
    let mut s = source(&fx, &root);
    let snap = take(&mut s);
    assert_eq!(
        files(&s, &snap),
        BTreeMap::from([(PathBuf::from("file"), b"yes".to_vec())])
    );
    for name in [
        "nested",
        "linked",
        "bare",
        ".fusor-x.stage",
        "link",
        "relative",
        "socket",
    ] {
        assert!(snap.omissions.contains_key(Path::new(name)), "{name}");
    }
    assert_eq!(snap.omissions[Path::new("huge")], Omission::Oversize);
    assert!(snap.protects(Path::new("nested/omit")));
}

#[test]
fn not_even_unreachable_objects_contain_secret_paths_or_bytes() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("dir")).unwrap();
    let scanner = Scanner::empty();
    let secret = "known-test-secret-value";
    scanner.learn("fixture", secret);
    fs::write(root.join(".env"), "named-secret").unwrap();
    fs::write(root.join(secret), "path-secret").unwrap();
    let mut bytes = vec![0xff; (1 << 20) - 2];
    bytes.extend_from_slice(secret.as_bytes());
    fs::write(root.join("dir/data"), bytes).unwrap();
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "safe",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    let snap = take(&mut s);
    assert!(snap.protects(Path::new("dir")));
    assert!(files(&s, &snap).is_empty());
    let objects = fx.git_dir(
        s.repo().unwrap().path(),
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objecttype)",
        ],
    );
    assert!(!objects.lines().any(|line| line == "blob"), "{objects}");
}

#[test]
fn thousands_of_files_report_progress_and_unchanged_blobs_are_reused() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    for n in 0..2200 {
        fs::write(root.join(format!("entry-{n}")), format!("text {n}")).unwrap();
    }
    let mut s = source(&fx, &root);
    let mut seen = Vec::new();
    let a = s
        .take(Caps::default(), |p| {
            seen.push(p.entries);
            true
        })
        .unwrap();
    assert!(seen.iter().any(|n| (1..2200).contains(n)));
    assert_eq!(s.repo().unwrap().ls_tree(&a.tree).unwrap().len(), 2200);
    let b = take(&mut s);
    assert_eq!(b.bytes_streamed, 0);
    assert_eq!(a.tree, b.tree);
    let result = s.changes(&a, &b).unwrap();
    assert!(result.changes.is_empty() && result.withheld.is_empty());
}

#[test]
fn cancelled_over_limit_and_unsafe_walks_never_publish_a_partial_snapshot() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("sub")).unwrap();
    let mut s = source(&fx, &root);
    let first = take(&mut s);
    let before = fx.refs(s.repo().unwrap().path());
    fs::write(root.join("a"), "small").unwrap();
    fs::write(root.join("b"), vec![b'x'; 1000]).unwrap();
    for caps in [
        Caps {
            entries: 1,
            ..Caps::default()
        },
        Caps {
            total_streamed: 500,
            ..Caps::default()
        },
    ] {
        let reason = s.take(caps, |_| true).unwrap_err().to_string();
        assert!(reason.contains("smaller folder"), "{reason}");
    }
    let err = s.take(Caps::default(), |p| p.entries < 1).unwrap_err();
    assert!(err.to_string().contains("cancel"));
    for rule in [
        ".fusorignore",
        "sub/.gitignore",
        "sub/.gitattributes",
        ".gitignore",
    ] {
        symlink("missing", root.join(rule)).unwrap();
        assert!(s.take(Caps::default(), |_| true).is_err(), "{rule}");
        fs::remove_file(root.join(rule)).unwrap();
    }
    assert_eq!(fx.refs(s.repo().unwrap().path()), before);
    assert!(files(&s, &first).is_empty());
    let next = take(&mut s);
    assert_eq!(files(&s, &next).len(), 2);
}

#[test]
fn a_full_volume_discards_the_in_progress_capture() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    fs::create_dir(fx.root.join("tasks")).unwrap();
    let mut s = source(&fx, &root);
    let _first = take(&mut s);
    let refs = fx.refs(s.repo().unwrap().path());
    fs::write(root.join("new"), "bytes").unwrap();
    for volume in [fx.fusor.clone(), fx.root.join("tasks")] {
        let mut probes = 0;
        let err = s
            .take_with_space(
                Caps::default(),
                |_| true,
                |dir| {
                    if dir.starts_with(&volume) {
                        probes += 1;
                        if probes > 1 {
                            return Ok(0);
                        }
                    }
                    Ok(u64::MAX)
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("free space"), "{err}");
        assert_eq!(fx.refs(s.repo().unwrap().path()), refs);
    }
    let next = take(&mut s);
    assert_eq!(files(&s, &next)[Path::new("new")], b"bytes");
}

#[test]
fn nested_contents_do_not_spend_the_entry_budget() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("project/.git")).unwrap();
    for n in 0..5 {
        fs::write(root.join(format!("project/{n}")), "nested").unwrap();
    }
    let mut s = source(&fx, &root);
    let snap = s
        .take(
            Caps {
                entries: 1,
                ..Caps::default()
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(
        snap.omissions[Path::new("project")],
        Omission::NestedRepository
    );
}

#[test]
fn cancellation_is_checked_while_reading_many_small_files() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    for n in 0..600 {
        fs::write(root.join(n.to_string()), "x").unwrap();
    }
    let mut s = source(&fx, &root);
    let mut read = 0;
    assert!(
        s.take(Caps::default(), |p| {
            read = p.bytes_read;
            read == 0
        })
        .is_err()
    );
    assert!((1..600).contains(&read), "{read}");
}

#[test]
fn a_rules_change_while_walking_discards_the_capture() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("note"), "now private").unwrap();
    let global = fx.home.join(".config/git");
    fs::create_dir_all(&global).unwrap();
    for rule in [
        root.join(".fusorignore"),
        fx.fusor.join("fusorignore"),
        global.join("ignore"),
    ] {
        fs::write(&rule, "").unwrap();
        let mut s = source(&fx, &root);
        let mut changed = false;
        let result = s.take(Caps::default(), |p| {
            if p.entries > 0 && !changed {
                changed = true;
                fs::write(&rule, "note\n").unwrap();
            }
            true
        });
        assert!(result.is_err(), "{}", rule.display());
        fs::remove_file(rule).unwrap();
    }
}

#[test]
fn failed_import_keeps_checked_exclusions_for_earlier_comparisons_and_future_walks() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let mut s = source(&fx, &root);
    let before = take(&mut s);
    for name in ["global", "local", "converted"] {
        fs::write(root.join(name), "previously visible").unwrap();
    }
    let visible = take(&mut s);
    let repo = s.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    let exclude = fx.home.join("exclude");
    fx.global_config("[core]\n excludesFile = ~/exclude\n");
    fs::write(&exclude, "global\n").unwrap();
    fs::write(root.join(".fusorignore"), "local\n").unwrap();
    fs::write(root.join(".gitattributes"), "converted ident\n").unwrap();

    // Let the walk finish, then prevent fast-import from creating its pack.
    let pack = repo.join("objects/pack");
    let saved = fx.root.join("saved-pack");
    let mut blocked = false;
    let result = s.take(Caps::default(), |p| {
        if !blocked && p.bytes_streamed > 0 {
            fs::rename(&pack, &saved).unwrap();
            fs::write(&pack, "").unwrap();
            blocked = true;
        }
        true
    });
    assert!(blocked);
    fs::remove_file(&pack).unwrap();
    fs::rename(saved, pack).unwrap();
    assert!(
        matches!(result, Err(fusor_git::CaptureError::FastImport(_))),
        "{result:?}"
    );
    assert_eq!(fx.refs(&repo), refs);

    fs::remove_file(exclude).unwrap();
    fs::remove_file(root.join(".fusorignore")).unwrap();
    fs::remove_file(root.join(".gitattributes")).unwrap();
    let diff = s.changes(&before, &visible).unwrap();
    assert!(diff.changes.is_empty(), "{diff:?}");
    assert_eq!(diff.withheld.len(), 3);
    let next = take(&mut s);
    assert!(files(&s, &next).is_empty());
    for name in ["global", "local", "converted"] {
        assert_eq!(next.omissions[Path::new(name)], Omission::Ignored);
    }
}

#[test]
fn older_git_rules_also_cover_new_names_and_earlier_comparisons() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("dir")).unwrap();
    let mut s = source(&fx, &root);
    let a = take(&mut s);
    fs::write(root.join("dir/data-one"), "private").unwrap();
    let b = take(&mut s);
    fs::write(root.join("dir/.gitignore"), "data-*\n!data-public\n").unwrap();
    take(&mut s);
    let result = s.changes(&a, &b).unwrap();
    assert!(result.changes.is_empty());
    let hidden = result.withheld[Path::new("dir/data-one")];
    assert_eq!(hidden.before, Some(Omission::Ignored));
    assert_eq!(hidden.after, Some(Omission::Ignored));
    fs::remove_file(root.join("dir/.gitignore")).unwrap();
    fs::write(root.join("dir/data-two"), "private").unwrap();
    fs::write(root.join("dir/data-public"), "public").unwrap();
    let next = take(&mut s);
    assert_eq!(
        files(&s, &next),
        BTreeMap::from([(PathBuf::from("dir/data-public"), b"public".to_vec())])
    );
}

#[test]
fn configured_rules_cannot_read_secret_names_and_limit_errors_hide_secret_paths() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(".env"), "*.txt filter=secret").unwrap();
    fx.global_config("[core]\n attributesFile = .env\n");
    let mut s = source(&fx, &root);
    assert!(s.take(Caps::default(), |_| true).is_err());
    fx.global_config("");
    fs::remove_file(root.join(".env")).unwrap();
    let scanner = Scanner::empty();
    let secret = "sensitive-filename-value";
    scanner.learn("fixture", secret);
    fs::write(root.join(secret), "no").unwrap();
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "limits",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    let err = s
        .take(
            Caps {
                total_streamed: 10,
                ..Caps::default()
            },
            |_| true,
        )
        .unwrap_err();
    assert!(!err.to_string().contains(secret));
}

#[test]
fn moving_head_does_not_attribute_an_unchanged_local_edit_to_the_request() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    fs::write(root.join("README.md"), "local edit").unwrap();
    let mut s = source(&fx, &root);
    let before = take(&mut s);
    fx.commit(&root, "other", "concurrent change");
    let after = take(&mut s);
    let changes = s.changes(&before, &after).unwrap().changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, Path::new("other"));
}

#[test]
fn request_snapshots_survive_a_branch_switch_and_reversal_without_syncing() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let main = fx.head(&root);
    fx.git(&root, &["checkout", "-qb", "other"]);
    let other = fx.commit(&root, "added", "new branch");
    fx.git(&root, &["checkout", "-q", "main"]);
    fs::write(root.join("README.md"), "staged").unwrap();
    fx.git(&root, &["add", "README.md"]);
    fs::write(root.join("README.md"), "local edit").unwrap();

    let mut s = source(&fx, &root);
    let lock = fusor_git::LandingLock::path(&fx.fusor, &fx.discover(&root));
    let index = root.join(".git/index");
    let snapshot = |s: &mut SnapshotSource| {
        let staged = fs::read(&index).unwrap();
        let snap = take(s);
        fs::File::open(&lock).unwrap().try_lock().unwrap();
        assert_eq!(fs::read(&index).unwrap(), staged);
        snap
    };
    let before = snapshot(&mut s);
    let integration = "refs/fusor/integration/test-session";
    s.repo().unwrap().pin(integration, &main).unwrap();
    fx.git(&root, &["checkout", "-q", "other"]);
    let first = snapshot(&mut s);
    let changes = s.changes(&before, &first).unwrap().changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, Path::new("added"));
    assert!(changes[0].before.is_none());

    // Undo the change in the working tree only. HEAD and the index still contain it.
    fs::remove_file(root.join("added")).unwrap();
    let fixed = snapshot(&mut s);
    assert!(s.changes(&before, &fixed).unwrap().changes.is_empty());
    assert_eq!(fx.head(&root), other);
    let h = s.repo().unwrap();
    for snap in [&first, &before, &fixed] {
        assert_eq!(
            h.resolve(&snap.reference).unwrap().as_ref(),
            Some(&snap.commit)
        );
        h.unpin(&snap.reference).unwrap();
        assert_eq!(h.resolve(&snap.reference).unwrap(), None);
    }
    assert_eq!(h.resolve(integration).unwrap(), Some(main));
}

#[test]
fn refresh_rescans_bytes_before_reusing_an_object() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let scanner = Scanner::empty();
    let value = "test-newly-sensitive-text";
    fs::write(root.join("note"), value).unwrap();
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "scan",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    let before = take(&mut s);
    assert_eq!(files(&s, &before).len(), 1);
    scanner.learn("fixture", value);
    let after = take(&mut s);
    assert!(files(&s, &after).is_empty());
    assert_eq!(after.omissions[Path::new("note")], Omission::SecretContent);
    let result = s.changes(&before, &after).unwrap();
    assert!(result.changes.is_empty());
    let hidden = result.withheld[Path::new("note")];
    assert_eq!(hidden.before, None);
    assert_eq!(hidden.after, Some(Omission::SecretContent));
    assert!(
        !s.repo()
            .unwrap()
            .is_ancestor(&before.commit, &after.commit)
            .unwrap()
    );
}

#[test]
fn comparison_cancels_while_processing_omissions_and_changed_files() {
    use fusor_git::GitError;
    use std::io::ErrorKind;

    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let mut s = source(&fx, &root);
    let before = take(&mut s);
    for i in 0..600 {
        symlink("missing", root.join(format!("link-{i}"))).unwrap();
        fs::write(root.join(format!("file-{i}")), "data").unwrap();
    }
    let after = take(&mut s);
    let repo = s.repo().unwrap().path();
    let refs = fx.refs(repo);
    // Each pass must check for cancellation before it runs to completion.
    for (start, end) in [(0, 600), (600, 1200)] {
        let mut seen = 0;
        let result = s.changes_with_progress(&before, &after, |p| {
            seen = p.entries;
            seen <= start
        });
        let err = result.unwrap_err();
        assert!(matches!(err, GitError::Io(ref e) if e.kind() == ErrorKind::Interrupted));
        assert_eq!(err.to_string(), "snapshot cancelled");
        assert!(seen < end, "cancelled too late at {seen}");
    }
    assert_eq!(fx.refs(repo), refs);
    let mut seen = 0;
    let result = s
        .changes_with_progress(&before, &after, |p| {
            seen = p.entries;
            true
        })
        .unwrap();
    assert_eq!(seen, 1200);
    assert_eq!(result.changes.len(), 600);
    assert_eq!(result.withheld.len(), 600);
    assert_eq!(result, s.changes(&before, &after).unwrap());
}

#[test]
fn comparison_reports_blind_spots_in_both_directions_even_when_git_sees_no_change() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("sub")).unwrap();
    for name in ["visible", "link", "large", "sub/child", "parent"] {
        fs::write(root.join(name), "old").unwrap();
    }
    let scanner = Scanner::empty();
    let secret = "sensitive-filename-in-comparison";
    scanner.learn("fixture", secret);
    fs::write(root.join(secret), "hidden").unwrap();
    symlink("missing", root.join("both")).unwrap();
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "withheld",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    let a = take(&mut s);
    for name in ["link", "parent", "both"] {
        fs::remove_file(root.join(name)).unwrap();
    }
    symlink("missing", root.join("link")).unwrap();
    fs::create_dir(root.join("parent")).unwrap();
    symlink("missing", root.join("parent/link")).unwrap();
    fs::create_dir(root.join("sub/.git")).unwrap();
    for name in ["large", "both"] {
        fs::File::create(root.join(name))
            .unwrap()
            .set_len(Caps::default().per_file + 1)
            .unwrap();
    }
    fs::write(root.join("visible"), "new").unwrap();
    let b = take(&mut s);
    let forward = s.changes(&a, &b).unwrap();
    let reverse = s.changes(&b, &a).unwrap();
    assert_eq!(forward.changes.len(), 1);
    assert_eq!(forward.changes[0].path, Path::new("visible"));
    for (name, reason) in [
        ("link", Omission::Link),
        ("parent", Omission::Link),
        ("parent/link", Omission::Link),
        ("sub", Omission::NestedRepository),
        ("sub/child", Omission::NestedRepository),
        ("large", Omission::Oversize),
    ] {
        let path = Path::new(name);
        assert_eq!(forward.withheld[path].after, Some(reason), "{name}");
        assert_eq!(reverse.withheld[path].before, Some(reason), "{name}");
    }
    let both = forward.withheld[Path::new("both")];
    assert_eq!(both.before, Some(Omission::Link));
    assert_eq!(both.after, Some(Omission::Oversize));
    assert_eq!(
        forward.withheld[Path::new(secret)].after,
        Some(Omission::SecretName)
    );
    assert!(!format!("{forward:?}").contains(secret));
}

#[test]
fn committed_capture_flags_report_withheld_changes_even_when_the_base_was_kept() {
    let fx = Fixture::new();
    let root = fx.user_repo("project");
    let mut s = source(&fx, &root);
    let a = take(&mut s);
    fs::File::create(root.join("README.md"))
        .unwrap()
        .set_len(Caps::default().per_file + 1)
        .unwrap();
    let b = take(&mut s);
    assert_eq!(a.tree, b.tree);
    let result = s.changes(&a, &b).unwrap();
    assert!(result.changes.is_empty());
    let hidden = result.withheld[Path::new("README.md")];
    assert_eq!(hidden.before, None);
    assert_eq!(hidden.after, Some(Omission::Oversize));
    fs::remove_file(root.join("README.md")).unwrap();
    symlink("missing", root.join("README.md")).unwrap();
    fs::create_dir(root.join("src/.git")).unwrap();
    fs::write(root.join("src/lib.rs"), "nested change").unwrap();
    let c = take(&mut s);
    let result = s.changes(&a, &c).unwrap();
    assert!(result.changes.is_empty());
    assert_eq!(
        result.withheld[Path::new("README.md")].after,
        Some(Omission::Link)
    );
    assert_eq!(
        result.withheld[Path::new("src/lib.rs")].after,
        Some(Omission::NestedRepository)
    );
}

#[test]
fn attributes_use_the_projects_case_setting_and_nested_precedence() {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join(".gitattributes"), "*.txt filter=private\n").unwrap();
    fs::write(root.join("sub/.gitattributes"), "yes.txt -filter\n").unwrap();
    for name in ["maybe.TXT", "no.txt", "sub/no.txt", "sub/yes.txt"] {
        fs::write(root.join(name), "data").unwrap();
    }
    for icase in [true, false] {
        fx.global_config(&format!("[core]\n ignorecase = {icase}\n"));
        let mut s = source(&fx, &root);
        let snap = take(&mut s);
        let items = files(&s, &snap);
        assert!(items.contains_key(Path::new("sub/yes.txt")));
        assert!(!items.contains_key(Path::new("no.txt")));
        assert!(!items.contains_key(Path::new("sub/no.txt")));
        assert_eq!(items.contains_key(Path::new("maybe.TXT")), !icase);
    }
}

// The progress callback runs in z, after the rule and note in a/sub have
// already been processed. No refused walk may leave a ref or even a blob.
fn late_local_rule(committed: bool, name: &str, old: Option<&str>, new: &str) {
    let fx = Fixture::new();
    let root = if committed {
        fx.user_repo("project")
    } else {
        let p = fx.root.join("project");
        fs::create_dir(&p).unwrap();
        p
    };
    let mut s = source(&fx, &root);
    take(&mut s);
    let repo = s.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    let objects = || {
        fx.git_dir(
            &repo,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        )
    };
    let before = objects();
    fs::create_dir_all(root.join("a/sub")).unwrap();
    let rule = root.join("a/sub").join(name);
    if let Some(data) = old {
        fs::write(&rule, data).unwrap();
    }
    fs::write(root.join("a/sub/note"), "private after this save").unwrap();
    fs::create_dir(root.join("z")).unwrap();
    fs::write(root.join("z/last"), vec![b'z'; 1 << 20]).unwrap();
    let mut changed = false;
    let result = s.take(Caps::default(), |p| {
        if !changed && p.bytes_read >= 1 << 20 {
            changed = true;
            fs::write(&rule, new).unwrap();
        }
        true
    });
    assert!(changed);
    let error = result.unwrap_err().to_string();
    assert!(error.contains(name), "{error}");
    assert_eq!(fx.refs(&repo), refs);
    assert_eq!(objects(), before);
    let next = take(&mut s);
    let tree = files(&s, &next);
    assert!(!tree.contains_key(Path::new("a/sub/note")));
    assert!(tree.contains_key(Path::new("z/last")));
}

#[test]
fn a_late_nested_ignore_change_refuses_the_private_snapshot() {
    late_local_rule(false, ".gitignore", Some("#ote\n"), "note\n");
}

#[test]
fn a_late_nested_attributes_change_refuses_the_private_snapshot() {
    late_local_rule(
        false,
        ".gitattributes",
        Some("#ote filter=private\n"),
        "note filter=private\n",
    );
}

#[test]
fn a_late_new_rules_file_or_alias_refuses_the_private_snapshot() {
    late_local_rule(false, ".gitignore", None, "note\n");
    late_local_rule(false, ".GITIGNORE", None, "note\n");
    late_local_rule(false, ".gitattributes", None, "note filter=private\n");
}

#[test]
fn a_late_nested_ignore_change_refuses_the_committed_snapshot() {
    late_local_rule(true, ".gitignore", Some("#ote\n"), "note\n");
}

#[test]
fn a_late_nested_attributes_change_refuses_the_committed_snapshot() {
    late_local_rule(
        true,
        ".gitattributes",
        Some("#ote filter=private\n"),
        "note filter=private\n",
    );
}

fn change_scanner_after_read(poll: usize) {
    let fx = Fixture::new();
    let root = fx.root.join("folder");
    fs::create_dir(&root).unwrap();
    let scanner = Scanner::empty();
    let mut s = SnapshotSource::new_with_env(
        &paths(&fx, &root),
        TrustState::Trusted,
        "scan",
        &scanner,
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    take(&mut s);
    let repo = s.repo().unwrap().path().to_owned();
    let refs = fx.refs(&repo);
    let value = "fixture-learned-during-capture";
    fs::write(root.join("note"), value).unwrap();
    let mut reports = 0;
    let result = s.take(Caps::default(), |p| {
        if p.bytes_read > 0 {
            reports += 1;
        }
        if reports == poll {
            scanner.learn("fixture", value);
        }
        true
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("secret scan rules")
    );
    assert_eq!(fx.refs(&repo), refs);
    let next = take(&mut s);
    assert_eq!(next.omissions[Path::new("note")], Omission::SecretContent);
}

#[test]
fn a_changed_scanner_still_refuses_the_entire_snapshot() {
    change_scanner_after_read(1);
}

#[test]
fn a_scanner_update_after_rule_replay_also_refuses_the_snapshot() {
    // End of walk, the one directory's recheck, then the import.
    change_scanner_after_read(3);
}

#[test]
fn a_late_parent_link_or_identical_rule_replacement_cannot_pass_validation() {
    for swap_parent in [false, true] {
        let fx = Fixture::new();
        let root = fx.root.join("project");
        let sub = root.join("a");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(".gitignore"), "other\n").unwrap();
        fs::write(sub.join("note"), "kept").unwrap();
        let mut s = source(&fx, &root);
        let mut probes = 0;
        let result = s.take_with_space(
            Caps::default(),
            |_| true,
            |dir| {
                if dir == fx.fusor {
                    probes += 1;
                    if probes == 2 {
                        if swap_parent {
                            let moved = fx.root.join("moved");
                            fs::rename(&sub, &moved).unwrap();
                            symlink(&moved, &sub).unwrap();
                        } else {
                            let temp = fx.root.join("replacement");
                            fs::write(&temp, "other\n").unwrap();
                            fs::rename(temp, sub.join(".gitignore")).unwrap();
                        }
                    }
                }
                Ok(u64::MAX)
            },
        );
        assert_eq!(probes, 2);
        assert!(result.is_err(), "{result:?}");
    }
}
