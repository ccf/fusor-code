//! Protected paths, flags, the review packet and the paged diff, against real git in
//! throwaway repos.

mod common;

use std::path::{Path, PathBuf};

use common::{Fx, brief};
use fusor_git::diff;
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, HunkReason, ProtectedClass};
use fusor_supervisor::Limits;
use fusor_supervisor::flags::{compute, exec_key, needs_merge_approval};
use fusor_supervisor::packet::{self, PacketError, read_diff};
use fusor_supervisor::protected::classify;
use fusor_tools::envelope::Cursor;

const SHA_A: &str = "1111111111111111111111111111111111111111";
const SHA_B: &str = "2222222222222222222222222222222222222222";

fn modified(path: &str) -> FileChange {
    FileChange {
        path: path.into(),
        before: Some((0o100644, SHA_A.into())),
        after: Some((0o100644, SHA_B.into())),
    }
}

fn removed(path: &str) -> FileChange {
    FileChange {
        path: path.into(),
        before: Some((0o100644, SHA_A.into())),
        after: None,
    }
}

#[test]
fn protected_table_matches_spec_list() {
    use ProtectedClass::*;
    let table: &[(&str, ProtectedClass)] = &[
        ("test/a.c", Tests),
        ("tests/a.rs", Tests),
        ("web/__tests__/a.js", Tests),
        ("spec/a_spec.rb", Tests),
        ("pkg/foo_test.go", Tests),
        ("test_foo.py", Tests),
        ("src/a.test.ts", Tests),
        ("src/a.spec.js", Tests),
        ("src/__snapshots__/a.txt", Snapshots),
        ("src/a.snap", Snapshots),
        (".eslintrc.json", LintConfig),
        ("eslint.config.mjs", LintConfig),
        (".prettierrc", LintConfig),
        ("tsconfig.build.json", LintConfig),
        ("clippy.toml", LintConfig),
        ("rustfmt.toml", LintConfig),
        (".rustfmt.toml", LintConfig),
        ("ruff.toml", LintConfig),
        (".flake8", LintConfig),
        ("mypy.ini", LintConfig),
        ("pyproject.toml", LintConfig),
        ("crates/x/build.rs", BuildScripts),
        ("Makefile", BuildScripts),
        ("rules.mk", BuildScripts),
        ("justfile", BuildScripts),
        ("CMakeLists.txt", BuildScripts),
        ("build.gradle.kts", BuildScripts),
        ("setup.py", BuildScripts),
        ("noxfile.py", BuildScripts),
        ("tox.ini", BuildScripts),
        (".github/workflows/ci.yml", Ci),
        (".gitlab-ci.yml", Ci),
        (".circleci/config.yml", Ci),
        ("azure-pipelines.yml", Ci),
        ("Jenkinsfile", Ci),
        (".buildkite/pipeline.yml", Ci),
        (".fusor/settings.json", AgentConfig),
        (".claude/settings.json", AgentConfig),
        (".mcp.json", AgentConfig),
        ("CLAUDE.md", Instructions),
        ("docs/deep/AGENTS.md", Instructions),
        (".fusorignore", Instructions),
        (".gitattributes", GitMeta),
        (".gitmodules", GitMeta),
        // An executable class wins over a test directory.
        ("tests/build.rs", BuildScripts),
    ];
    for (path, class) in table {
        assert_eq!(classify(Path::new(path)), Some(*class), "{path}");
    }
    for path in [
        "src/lib.rs",
        "README.md",
        "src/testing.rs",
        "latest/x.rs",
        "a.test",
    ] {
        assert_eq!(classify(Path::new(path)), None, "{path}");
    }
}

#[test]
fn may_edit_tests_unflags_edits_but_not_removals() {
    let changes = [
        modified("tests/a.rs"),
        removed("tests/b.rs"),
        modified("src/__snapshots__/x.snap"),
    ];
    let b = brief(&["tests/a.rs"], &["true"], true);
    let flags = compute(&changes, &b, &[], vec![]);
    assert!(
        !flags
            .iter()
            .any(|f| matches!(f, Flag::ProtectedPath { .. })),
        "{flags:?}"
    );
    assert!(flags.contains(&Flag::RemovedTest {
        path: "tests/b.rs".into()
    }));

    let b = brief(&["tests/a.rs"], &["true"], false);
    let flags = compute(&changes, &b, &[], vec![]);
    assert!(flags.contains(&Flag::ProtectedPath {
        path: "tests/a.rs".into(),
        class: ProtectedClass::Tests
    }));
    assert!(flags.contains(&Flag::ProtectedPath {
        path: "src/__snapshots__/x.snap".into(),
        class: ProtectedClass::Snapshots
    }));
    assert!(flags.contains(&Flag::RemovedTest {
        path: "tests/b.rs".into()
    }));
}

#[test]
fn hooks_path_change_is_in_tree_program() {
    let programs = vec![("core.hookspath".to_owned(), PathBuf::from(".githooks"))];
    let b = brief(&["src/lib.rs"], &["true"], false);
    let flags = compute(
        &[modified(".githooks/pre-commit"), modified("src/lib.rs")],
        &b,
        &programs,
        vec![],
    );
    assert!(flags.contains(&Flag::InTreeProgram {
        path: ".githooks/pre-commit".into(),
        setting: "core.hookspath".into()
    }));
    assert!(
        !flags.iter().any(
            |f| matches!(f, Flag::InTreeProgram { path, .. } if path == Path::new("src/lib.rs"))
        )
    );
}

#[test]
fn outside_brief_mode_symlink_and_lockfile_are_flagged() {
    let b = brief(&["src/lib.rs", "Cargo.toml"], &["true"], false);
    let capture = vec![Flag::CrossDevice { path: "mnt".into() }];
    let changes = [
        modified("src/other.rs"),
        modified("docs/x.md"),
        modified("Cargo.lock"),
        FileChange {
            path: "run.sh".into(),
            before: Some((0o100644, SHA_A.into())),
            after: Some((0o100755, SHA_A.into())),
        },
        FileChange {
            path: "link".into(),
            before: None,
            after: Some((0o120000, SHA_B.into())),
        },
    ];
    let flags = compute(&changes, &b, &[], capture.clone());
    assert_eq!(flags[0], capture[0], "capture flags come first");
    // `src/` is the parent of a brief file; a top-level brief file does not widen to the root.
    assert!(!flags.contains(&Flag::OutsideBrief {
        path: "src/other.rs".into()
    }));
    for p in ["docs/x.md", "Cargo.lock", "run.sh", "link"] {
        assert!(
            flags.contains(&Flag::OutsideBrief { path: p.into() }),
            "{p}"
        );
    }
    assert!(flags.contains(&Flag::LockfileChanged {
        path: "Cargo.lock".into()
    }));
    assert!(flags.contains(&Flag::ModeChange {
        path: "run.sh".into()
    }));
    assert!(flags.contains(&Flag::Symlink {
        path: "link".into()
    }));
    let mut seen = flags.clone();
    seen.dedup();
    assert_eq!(seen.len(), flags.len());
}

#[test]
fn merge_approval_covers_build_ci_agent_git_meta_and_programs() {
    let programs = vec![("core.hookspath".to_owned(), PathBuf::from(".githooks"))];
    let paths = [
        "build.rs",
        ".github/x",
        ".mcp.json",
        ".gitattributes",
        ".githooks/pre-commit",
        "tests/a.rs",
        "CLAUDE.md",
    ];
    let changes: Vec<FileChange> = paths.iter().map(|p| modified(p)).collect();
    let b = brief(&["src/lib.rs"], &["true"], false);
    let flags = compute(&changes, &b, &programs, vec![]);
    let want: Vec<PathBuf> = [
        ".gitattributes",
        ".githooks/pre-commit",
        ".github/x",
        ".mcp.json",
        "build.rs",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    let got = needs_merge_approval(&flags);
    assert_eq!(got, want);

    // The key covers the paths and their after blobs, in any order.
    let key = exec_key(&got, &changes);
    let mut reversed = got.clone();
    reversed.reverse();
    assert_eq!(exec_key(&reversed, &changes), key);
    let mut changed = changes.clone();
    changed[0].after = Some((0o100644, SHA_A.into()));
    assert_ne!(exec_key(&got, &changed), key);
    assert_ne!(exec_key(&got[..4], &changes), key);
}

#[test]
fn generated_from_base_gitattributes_is_left_out_of_hunks() {
    let fx = Fx::new();
    let base = fx.commit(
        &fx.base,
        &[
            (
                ".gitattributes",
                Some("gen/** linguist-generated\n*.min.js -diff\n"),
            ),
            ("gen/a.rs", Some("one\n")),
            ("x.min.js", Some("one\n")),
            ("src/lib.rs", Some("one\n")),
            ("Cargo.lock", Some("one\n")),
        ],
    );
    // The change also marks src/lib.rs generated; only the base's attributes count.
    let head = fx.commit(
        &base,
        &[
            (
                ".gitattributes",
                Some("gen/** linguist-generated\n*.min.js -diff\nsrc/** linguist-generated\n"),
            ),
            ("gen/a.rs", Some("two\n")),
            ("x.min.js", Some("two\n")),
            ("src/lib.rs", Some("two\n")),
            ("Cargo.lock", Some("two\n")),
        ],
    );
    let b = brief(
        &["gen/a.rs", "src/lib.rs", "x.min.js", "Cargo.lock"],
        &["true"],
        false,
    );
    let (p, _) = packet::build(&fx.h, &base, &head, &b, &[], true, &Limits::default()).unwrap();
    assert!(p.full);
    let hunk_paths: Vec<&Path> = p.hunks.iter().map(|h| h.path.as_path()).collect();
    assert!(
        hunk_paths.contains(&Path::new("src/lib.rs")),
        "{hunk_paths:?}"
    );
    assert!(
        hunk_paths.contains(&Path::new(".gitattributes")),
        "{hunk_paths:?}"
    );
    for left_out in ["gen/a.rs", "x.min.js", "Cargo.lock"] {
        assert!(!hunk_paths.contains(&Path::new(left_out)), "{left_out}");
        assert!(
            p.omitted.iter().any(|o| o.path == Path::new(left_out)),
            "{left_out} not in {:?}",
            p.omitted
        );
    }
}

#[test]
fn flagged_or_sampled_packet_is_full() {
    let fx = Fx::new();
    let head = fx.commit(
        &fx.base,
        &[
            ("src/lib.rs", Some("a\n")),
            ("docs/a.md", Some("b\n")),
            ("other/x.rs", Some("c\n")),
        ],
    );
    let b = brief(&["src/lib.rs"], &["true"], false);
    let limits = Limits::default();

    let (plain, _) = packet::build(&fx.h, &fx.base, &head, &b, &[], false, &limits).unwrap();
    assert!(!plain.full && !plain.sampled);
    assert_eq!(plain.hunks.len(), 1);
    assert_eq!(plain.hunks[0].path, Path::new("src/lib.rs"));
    assert_eq!(plain.hunks[0].why, HunkReason::InBrief);
    let omitted: Vec<&Path> = plain.omitted.iter().map(|o| o.path.as_path()).collect();
    assert_eq!(omitted, [Path::new("docs/a.md"), Path::new("other/x.rs")]);

    let flag = Flag::OutsideBrief {
        path: "other/x.rs".into(),
    };
    let (flagged, _) = packet::build(&fx.h, &fx.base, &head, &b, &[flag], false, &limits).unwrap();
    assert!(flagged.full && !flagged.sampled);
    assert!(flagged.omitted.is_empty());
    // Flagged paths come first.
    assert_eq!(flagged.hunks[0].path, Path::new("other/x.rs"));
    assert_eq!(flagged.hunks[0].why, HunkReason::Flagged);
    assert_eq!(flagged.hunks[1].why, HunkReason::InBrief);
    assert_eq!(flagged.hunks[2].why, HunkReason::Full);

    let (sampled, _) = packet::build(&fx.h, &fx.base, &head, &b, &[], true, &limits).unwrap();
    assert!(sampled.full && sampled.sampled);
    assert_eq!(sampled.hunks.len(), 3);
}

#[test]
fn inline_size_sends_the_rest_to_omitted() {
    let fx = Fx::new();
    let big = "x\n".repeat(200);
    let head = fx.commit(
        &fx.base,
        &[("src/a.rs", Some("small\n")), ("src/b.rs", Some(&big))],
    );
    let b = brief(&["src/a.rs", "src/b.rs"], &["true"], false);
    let limits = Limits {
        packet_inline_chars: 100,
        ..Limits::default()
    };
    let (p, _) = packet::build(&fx.h, &fx.base, &head, &b, &[], false, &limits).unwrap();
    assert_eq!(p.hunks.len(), 1);
    assert_eq!(p.hunks[0].path, Path::new("src/a.rs"));
    assert_eq!(p.omitted.len(), 1);
    assert_eq!(p.omitted[0].path, Path::new("src/b.rs"));
    assert_eq!(p.omitted[0].lines, 200);
}

#[test]
fn over_hard_limit_is_too_large_not_summarized() {
    let fx = Fx::new();
    let head = fx.commit(&fx.base, &[("src/a.rs", Some(&"x\n".repeat(50)))]);
    let b = brief(&["src/a.rs"], &["true"], false);
    let by_lines = Limits {
        diff_max_lines: 49,
        ..Limits::default()
    };
    match packet::build(&fx.h, &fx.base, &head, &b, &[], false, &by_lines) {
        Err(PacketError::TooLarge(t)) => assert_eq!(t.lines, 50),
        other => panic!("{other:?}"),
    }
    let by_bytes = Limits {
        diff_max_bytes: 10,
        ..Limits::default()
    };
    assert!(matches!(
        packet::build(&fx.h, &fx.base, &head, &b, &[], false, &by_bytes),
        Err(PacketError::TooLarge(_))
    ));
    let exact = Limits {
        diff_max_lines: 50,
        ..Limits::default()
    };
    assert!(packet::build(&fx.h, &fx.base, &head, &b, &[], false, &exact).is_ok());
}

#[test]
fn packet_patch_id_matches_diff_patch_id() {
    let fx = Fx::new();
    let head = fx.commit(&fx.base, &[("src/a.rs", Some("a\n")), ("README.md", None)]);
    let b = brief(&["src/a.rs"], &["true"], false);
    let (p, bytes) =
        packet::build(&fx.h, &fx.base, &head, &b, &[], false, &Limits::default()).unwrap();
    let want = diff::patch_id(&fx.h, &fx.base, &head).unwrap();
    assert!(!want.is_empty());
    assert_eq!(p.patch_id.as_deref(), Some(want.as_str()));
    assert_eq!(bytes, diff::patch(&fx.h, &fx.base, &head).unwrap());
    assert_eq!(p.patch, None);
    assert_eq!(p.diffstat, diff::stat(&fx.h, &fx.base, &head).unwrap());
}

/// Reads every page of `path`'s diff with `budget`, checking each fits and advances.
fn read_all(
    fx: &Fx,
    head: &fusor_protocol::task::GitSha,
    path: &str,
    budget: usize,
) -> (String, usize) {
    let mut from = Cursor { line: 1, column: 0 };
    let (mut joined, mut pages) = (String::new(), 0);
    loop {
        let p = read_diff(&fx.h, &fx.base, head, Path::new(path), from, None, budget).unwrap();
        assert!(
            p.text.chars().count() <= budget,
            "page of {}",
            p.text.chars().count()
        );
        assert!(!p.text.is_empty());
        joined.push_str(&p.text);
        pages += 1;
        match p.next {
            Some(next) => {
                assert_ne!(next, from, "no progress");
                from = next;
            }
            None => return (joined, pages),
        }
    }
}

#[test]
fn read_diff_pages_a_large_file() {
    let fx = Fx::new();
    let text: String = (0..2_000)
        .map(|i| format!("line number {i} of the file\n"))
        .collect();
    let head = fx.commit(
        &fx.base,
        &[("src/big.rs", Some(&text)), ("src/other.rs", Some("o\n"))],
    );
    let whole = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("src/big.rs"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
    )
    .unwrap();
    assert!(whole.next.is_none());
    assert!(
        whole
            .text
            .starts_with("diff --git a/src/big.rs b/src/big.rs\n")
    );
    assert!(!whole.text.contains("src/other.rs"));
    assert!(whole.text.chars().count() > 10_000);
    let (joined, pages) = read_all(&fx, &head, "src/big.rs", 10_000);
    assert!(pages > 1);
    assert_eq!(joined, whole.text);

    // `end_line` ends the section after that line.
    let head5 = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("src/big.rs"),
        Cursor { line: 1, column: 0 },
        Some(5),
        usize::MAX,
    )
    .unwrap();
    assert_eq!(head5.text.lines().count(), 5);
    assert!(whole.text.starts_with(&head5.text));
}

#[test]
fn read_diff_pages_a_single_huge_line() {
    let fx = Fx::new();
    let line = format!("{}\n", "é".repeat(100_000));
    let head = fx.commit(&fx.base, &[("src/huge.txt", Some(&line))]);
    let whole = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("src/huge.txt"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
    )
    .unwrap();
    let (joined, pages) = read_all(&fx, &head, "src/huge.txt", 10_000);
    assert!(pages >= 10);
    assert_eq!(joined, whole.text);
}

#[test]
fn read_diff_of_an_unchanged_path_is_empty() {
    let fx = Fx::new();
    let head = fx.commit(&fx.base, &[("src/a.rs", Some("a\n"))]);
    let p = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("README.md"),
        Cursor { line: 1, column: 0 },
        None,
        10_000,
    )
    .unwrap();
    assert_eq!(p.text, "");
    assert_eq!(p.next, None);
}
