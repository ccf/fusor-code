//! Protected paths, flags, the review packet and the paged diff, against real git in
//! throwaway repos.

mod common;

use std::path::{Path, PathBuf};

use common::{Fx, brief};
use fusor_git::diff;
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, HunkReason, ProtectedClass};
use fusor_secrets::Scanner;
use fusor_supervisor::Limits;
use fusor_supervisor::flags::{compute, exec_key, needs_merge_approval};
use fusor_supervisor::packet::{self, PacketError, read_diff};
use fusor_supervisor::protected::classify;
use fusor_tools::envelope::Cursor;

const SHA_A: &str = "1111111111111111111111111111111111111111";
const SHA_B: &str = "2222222222222222222222222222222222222222";
const SHA_C: &str = "3333333333333333333333333333333333333333";
const SHA_D: &str = "4444444444444444444444444444444444444444";
const SHA_E: &str = "5555555555555555555555555555555555555555";

fn no_blobs(_: &str) -> Option<Vec<u8>> {
    None
}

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
        assert_eq!(classify(Path::new(path)).first(), Some(class), "{path}");
    }
    for path in [
        "src/lib.rs",
        "README.md",
        "src/testing.rs",
        "latest/x.rs",
        "a.test",
    ] {
        assert!(classify(Path::new(path)).is_empty(), "{path}");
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
    let flags = compute(&changes, &b, &[], vec![], &no_blobs, &Limits::default());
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
    let flags = compute(&changes, &b, &[], vec![], &no_blobs, &Limits::default());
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
        &no_blobs,
        &Limits::default(),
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
        FileChange {
            path: "retarget".into(),
            before: Some((0o120000, SHA_A.into())),
            after: Some((0o120000, SHA_B.into())),
        },
    ];
    let flags = compute(
        &changes,
        &b,
        &[],
        capture.clone(),
        &no_blobs,
        &Limits::default(),
    );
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
    assert!(flags.contains(&Flag::Symlink {
        path: "retarget".into()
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
    let flags = compute(
        &changes,
        &b,
        &programs,
        vec![],
        &no_blobs,
        &Limits::default(),
    );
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
    let mut mode_only = changes.clone();
    mode_only[0].after = Some((0o100755, SHA_B.into()));
    assert_ne!(
        exec_key(&got, &mode_only),
        key,
        "the mode is part of the key"
    );
}

#[test]
fn merge_yes_covers_both_entries_including_deletions_renames_and_links() {
    let fx = Fx::new();
    let script = "build.rs";
    let file = |text| Some((0o100644, text));
    let old = fx.commit_modes(&fx.base, &[(script, file("old"))]);
    let edited = fx.commit_modes(&fx.base, &[(script, file("edited"))]);
    let executable = fx.commit_modes(&fx.base, &[(script, Some((0o100755, "old")))]);
    let link = fx.commit_modes(&fx.base, &[(script, Some((0o120000, "old")))]);
    let paths = [PathBuf::from(script)];
    let key = |from, to| exec_key(&paths, &diff::changes(&fx.h, from, to).unwrap());
    // Same final text and mode, different original text or executable bit.
    let result = fx.commit_modes(&old, &[(script, Some((0o100755, "new")))]);
    assert_ne!(key(&old, &result), key(&edited, &result));
    assert_ne!(key(&old, &result), key(&executable, &result));
    // A missing change, deleting a file and deleting a link with the same
    // bytes as the file are three distinct comparisons.
    assert_ne!(key(&old, &fx.base), key(&fx.base, &fx.base));
    assert_ne!(key(&old, &fx.base), key(&edited, &fx.base));
    assert_ne!(key(&old, &fx.base), key(&link, &fx.base));
    assert_ne!(key(&old, &link), key(&executable, &link));
    // Git supplies both ends of a rename as separate paths.
    let rename = |name: &str| {
        let renamed = fx.commit_modes(&old, &[(script, None), (name, file("old"))]);
        let changes = diff::changes(&fx.h, &old, &renamed).unwrap();
        assert_eq!(changes.len(), 2);
        exec_key(&[script.into(), name.into()], &changes)
    };
    assert_ne!(rename("a/build.rs"), rename("b/build.rs"));
    let unrelated = fx.commit(&result, &[("other", Some("other"))]);
    assert_eq!(key(&old, &result), key(&old, &unrelated));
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
    let (p, _) = packet::build(
        &fx.h,
        &base,
        &head,
        &b,
        &[],
        true,
        &Limits::default(),
        &Scanner::empty(),
    )
    .unwrap();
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

    let (plain, _) = packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        false,
        &limits,
        &Scanner::empty(),
    )
    .unwrap();
    assert!(!plain.full && !plain.sampled);
    assert_eq!(plain.hunks.len(), 1);
    assert_eq!(plain.hunks[0].path, Path::new("src/lib.rs"));
    assert_eq!(plain.hunks[0].why, HunkReason::InBrief);
    let omitted: Vec<&Path> = plain.omitted.iter().map(|o| o.path.as_path()).collect();
    assert_eq!(omitted, [Path::new("docs/a.md"), Path::new("other/x.rs")]);

    let flag = Flag::OutsideBrief {
        path: "other/x.rs".into(),
    };
    let (flagged, _) = packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[flag],
        false,
        &limits,
        &Scanner::empty(),
    )
    .unwrap();
    assert!(flagged.full && !flagged.sampled);
    assert!(flagged.omitted.is_empty());
    // Flagged paths come first.
    assert_eq!(flagged.hunks[0].path, Path::new("other/x.rs"));
    assert_eq!(flagged.hunks[0].why, HunkReason::Flagged);
    assert_eq!(flagged.hunks[1].why, HunkReason::InBrief);
    assert_eq!(flagged.hunks[2].why, HunkReason::Full);

    let (sampled, _) = packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        true,
        &limits,
        &Scanner::empty(),
    )
    .unwrap();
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
    let (p, _) = packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        false,
        &limits,
        &Scanner::empty(),
    )
    .unwrap();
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
    match packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        false,
        &by_lines,
        &Scanner::empty(),
    ) {
        Err(PacketError::TooLarge(t)) => assert_eq!(t.lines, 50),
        other => panic!("{other:?}"),
    }
    let by_bytes = Limits {
        diff_max_bytes: 10,
        ..Limits::default()
    };
    assert!(matches!(
        packet::build(
            &fx.h,
            &fx.base,
            &head,
            &b,
            &[],
            false,
            &by_bytes,
            &Scanner::empty()
        ),
        Err(PacketError::TooLarge(_))
    ));
    let exact = Limits {
        diff_max_lines: 50,
        ..Limits::default()
    };
    assert!(
        packet::build(
            &fx.h,
            &fx.base,
            &head,
            &b,
            &[],
            false,
            &exact,
            &Scanner::empty()
        )
        .is_ok()
    );
}

#[test]
fn ordinary_review_keeps_its_default_limits_even_for_a_full_packet() {
    let fx = Fx::new();
    let b = brief(&["large"], &["true"], false);
    let limits = Limits::default();
    assert_eq!(
        (limits.diff_max_lines, limits.diff_max_bytes),
        (3_000, 1 << 20)
    );
    let build = |contents: &str| {
        let head = fx.commit(&fx.base, &[("large", Some(contents))]);
        packet::build(
            &fx.h,
            &fx.base,
            &head,
            &b,
            &[],
            true,
            &limits,
            &Scanner::empty(),
        )
    };
    assert!(build(&"a\n".repeat(3_000)).is_ok());
    assert!(matches!(
        build(&"a\n".repeat(3_001)),
        Err(PacketError::TooLarge(t)) if t.lines == 3_001
    ));
    assert!(matches!(
        build(&"a".repeat(1 << 20)),
        Err(PacketError::TooLarge(t)) if t.bytes == limits.diff_max_bytes + 1
    ));
}

#[test]
fn packet_patch_id_matches_diff_patch_id() {
    let fx = Fx::new();
    let head = fx.commit(&fx.base, &[("src/a.rs", Some("a\n")), ("README.md", None)]);
    let b = brief(&["src/a.rs"], &["true"], false);
    let (p, bytes) = packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        false,
        &Limits::default(),
        &Scanner::empty(),
    )
    .unwrap();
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
        let p = read_diff(
            &fx.h,
            &fx.base,
            head,
            Path::new(path),
            from,
            None,
            budget,
            &Scanner::empty(),
            &[],
        )
        .unwrap();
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
        &Scanner::empty(),
        &[],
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
        &Scanner::empty(),
        &[],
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
        &Scanner::empty(),
        &[],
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
        &Scanner::empty(),
        &[],
    )
    .unwrap();
    assert_eq!(p.text, "");
    assert_eq!(p.next, None);
}

#[test]
fn review_round_classes_are_flagged_and_gated() {
    use ProtectedClass::*;
    let table: &[(&str, ProtectedClass)] = &[
        (".cargo/config.toml", ToolConfig),
        ("rust-toolchain.toml", ToolConfig),
        ("rust-toolchain", ToolConfig),
        (".yarnrc.yml", ToolConfig),
        (".npmrc", ToolConfig),
        (".envrc", ToolConfig),
        (".vscode/tasks.json", ToolConfig),
        (".devcontainer/devcontainer.json", ToolConfig),
        ("pkg/conftest.py", Tests),
        ("pytest.ini", TestRunnerConfig),
        ("jest.config.js", TestRunnerConfig),
        ("vitest.config.ts", TestRunnerConfig),
        (".mocharc.yml", TestRunnerConfig),
        ("karma.conf.js", TestRunnerConfig),
        ("phpunit.xml.dist", TestRunnerConfig),
        ("sitecustomize.py", TestRunnerConfig),
        ("lib/usercustomize.py", TestRunnerConfig),
        ("venv/lib/x.pth", TestRunnerConfig),
        ("binding.gyp", ToolConfig),
        (".pnpmfile.cjs", ToolConfig),
        ("bunfig.toml", ToolConfig),
        ("mise.toml", ToolConfig),
        (".mise.toml", ToolConfig),
        ("AGENTS.override.md", Instructions),
        ("GEMINI.md", Instructions),
        (".cursorrules", Instructions),
        (".codex/config.toml", Instructions),
        (".ruff.toml", LintConfig),
        ("CLAUDE.local.md", Instructions),
    ];
    for (path, class) in table {
        assert!(
            classify(Path::new(path)).contains(class),
            "{path}: {:?}",
            classify(Path::new(path))
        );
    }
    // tox.ini and noxfile.py are both build scripts and test-runner config.
    for path in ["tox.ini", "noxfile.py"] {
        let c = classify(Path::new(path));
        assert!(
            c.contains(&BuildScripts) && c.contains(&TestRunnerConfig),
            "{path}: {c:?}"
        );
    }
    // Python startup hooks run code: they also need approval.
    for path in ["sitecustomize.py", "x.pth"] {
        assert!(classify(Path::new(path)).contains(&ToolConfig), "{path}");
    }
    // setup.cfg is a manifest, not a reset class.
    assert!(classify(Path::new("setup.cfg")).is_empty());
    // A `.cargo/config.toml` runner can bypass every gate: it needs approval to merge.
    let b = brief(&["src/lib.rs"], &["cargo test"], true);
    let flags = compute(
        &[modified(".cargo/config.toml")],
        &b,
        &[],
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    assert_eq!(
        needs_merge_approval(&flags),
        [PathBuf::from(".cargo/config.toml")]
    );
}

#[test]
fn classify_returns_every_class() {
    let c = classify(Path::new("tests/Makefile"));
    assert_eq!(c, [ProtectedClass::BuildScripts, ProtectedClass::Tests]);
    let b = brief(&["src/lib.rs"], &["true"], true);
    let flags = compute(
        &[removed("tests/Makefile")],
        &b,
        &[],
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    assert!(flags.contains(&Flag::RemovedTest {
        path: "tests/Makefile".into()
    }));
    assert!(flags.contains(&Flag::ProtectedPath {
        path: "tests/Makefile".into(),
        class: ProtectedClass::BuildScripts
    }));
}

#[test]
fn in_tree_program_matches_any_case() {
    let programs = vec![("core.hookspath".to_owned(), PathBuf::from(".githooks"))];
    let b = brief(&["src/lib.rs"], &["true"], false);
    let flags = compute(
        &[modified(".GitHooks/pre-commit")],
        &b,
        &programs,
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    assert!(flags.contains(&Flag::InTreeProgram {
        path: ".GitHooks/pre-commit".into(),
        setting: "core.hookspath".into()
    }));
}

#[test]
fn manifests_are_flagged_and_package_json_held_only_on_scripts() {
    let b = brief(&["src/lib.rs"], &["true"], false);
    for m in [
        "Cargo.toml",
        "crates/x/Cargo.toml",
        "pyproject.toml",
        "go.mod",
        "Gemfile",
        "build.gradle.kts",
        "pom.xml",
    ] {
        let flags = compute(
            &[modified(m)],
            &b,
            &[],
            vec![],
            &no_blobs,
            &Limits::default(),
        );
        assert!(
            flags.contains(&Flag::Manifest { path: m.into() }),
            "{m}: {flags:?}"
        );
    }
    let blobs = |sha: &str| -> Option<Vec<u8>> {
        match sha {
            SHA_A => Some(br#"{"scripts":{"test":"jest"},"dependencies":{"a":"1"}}"#.to_vec()),
            SHA_B => Some(br#"{"scripts":{"test":"jest"},"dependencies":{"a":"2"}}"#.to_vec()),
            SHA_C => Some(br#"{"scripts":{"test":"true"},"dependencies":{"a":"1"}}"#.to_vec()),
            SHA_D => Some(b"{ not json".to_vec()),
            _ => None,
        }
    };
    let change = |after: &str| FileChange {
        path: "web/package.json".into(),
        before: Some((0o100644, SHA_A.into())),
        after: Some((0o100644, after.into())),
    };
    let tool = Flag::ProtectedPath {
        path: "web/package.json".into(),
        class: ProtectedClass::ToolConfig,
    };
    let manifest = Flag::Manifest {
        path: "web/package.json".into(),
    };
    // Dependencies only: a manifest for review, no approval.
    let flags = compute(
        &[change(SHA_B)],
        &b,
        &[],
        vec![],
        &blobs,
        &Limits::default(),
    );
    assert!(
        flags.contains(&manifest) && !flags.contains(&tool),
        "{flags:?}"
    );
    assert!(needs_merge_approval(&flags).is_empty());
    // A changed `scripts` object needs approval.
    let flags = compute(
        &[change(SHA_C)],
        &b,
        &[],
        vec![],
        &blobs,
        &Limits::default(),
    );
    assert!(flags.contains(&tool), "{flags:?}");
    assert_eq!(
        needs_merge_approval(&flags),
        [PathBuf::from("web/package.json")]
    );
    // A side that does not parse, or cannot be read, counts as changed.
    for after in [SHA_D, SHA_E] {
        let flags = compute(
            &[change(after)],
            &b,
            &[],
            vec![],
            &blobs,
            &Limits::default(),
        );
        assert!(flags.contains(&tool), "{after}: {flags:?}");
    }
}

#[test]
fn read_diff_joins_every_section_of_a_type_change() {
    let fx = Fx::new();
    let base = fx.commit(&fx.base, &[("p", Some("file\n"))]);
    let head = fx.commit_modes(&base, &[("p", Some((0o120000, "target")))]);
    let page = read_diff(
        &fx.h,
        &base,
        &head,
        Path::new("p"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
        &Scanner::empty(),
        &[],
    )
    .unwrap();
    assert_eq!(
        page.text.matches("diff --git a/p b/p").count(),
        2,
        "{}",
        page.text
    );
    assert!(page.text.contains("deleted file mode") && page.text.contains("new file mode 120000"));
}

fn added(path: &str) -> FileChange {
    FileChange {
        path: path.into(),
        before: None,
        after: Some((0o100644, SHA_B.into())),
    }
}

#[test]
fn runner_config_and_conftest_are_flagged_even_when_tests_may_change() {
    let b = brief(&["src/lib.rs"], &["pytest"], true);
    // The reviewer's Q2: a new conftest.py that skips everything.
    let flags = compute(
        &[added("tests/conftest.py")],
        &b,
        &[],
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    assert!(
        flags.contains(&Flag::ProtectedPath {
            path: "tests/conftest.py".into(),
            class: ProtectedClass::Tests
        }),
        "{flags:?}"
    );
    for p in [
        "pytest.ini",
        "jest.config.js",
        "sitecustomize.py",
        "a/b.pth",
    ] {
        let flags = compute(&[added(p)], &b, &[], vec![], &no_blobs, &Limits::default());
        assert!(
            flags.contains(&Flag::ProtectedPath {
                path: p.into(),
                class: ProtectedClass::TestRunnerConfig
            }),
            "{p}: {flags:?}"
        );
    }
    // Other test files are still unflagged under may_edit_tests.
    let flags = compute(
        &[added("tests/test_a.py")],
        &b,
        &[],
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    assert!(
        !flags
            .iter()
            .any(|f| matches!(f, Flag::ProtectedPath { .. })),
        "{flags:?}"
    );
}

/// The flags of changing `path` from `before` to `after` (`None`: absent; bytes otherwise).
fn flags_of(path: &str, before: Option<&str>, after: Option<&str>) -> Vec<Flag> {
    let (b_sha, a_sha) = ("a".repeat(40), "b".repeat(40));
    let (bb, ab) = (before.map(str::to_owned), after.map(str::to_owned));
    let read = move |sha: &str| -> Option<Vec<u8>> {
        if sha == "a".repeat(40) {
            bb.clone().map(String::into_bytes)
        } else if sha == "b".repeat(40) {
            ab.clone().map(String::into_bytes)
        } else {
            None
        }
    };
    let c = FileChange {
        path: path.into(),
        before: before.map(|_| (0o100644, b_sha)),
        after: after.map(|_| (0o100644, a_sha)),
    };
    compute(
        &[c],
        &brief(&["src/lib.rs"], &["true"], true),
        &[],
        vec![],
        &read,
        &Limits::default(),
    )
}

fn gated(flags: &[Flag], path: &str, class: ProtectedClass) -> bool {
    flags.contains(&Flag::ProtectedPath {
        path: path.into(),
        class,
    })
}

#[test]
fn embedded_runner_and_build_config_in_manifests_is_gated() {
    use ProtectedClass::{BuildScripts, ToolConfig};
    let cases: &[(&str, &str, &str, ProtectedClass)] = &[
        (
            "package.json",
            r#"{"jest":{"a":1}}"#,
            r#"{"jest":{"a":2}}"#,
            ToolConfig,
        ),
        ("package.json", r#"{"nyc":{}}"#, r#"{}"#, ToolConfig),
        (
            "package.json",
            r#"{"scripts":{"t":"x"}}"#,
            r#"{"scripts":{"t":"y"},"scripts":{"t":"x"}}"#,
            ToolConfig,
        ),
        (
            "package.yaml",
            "scripts:\n  t: x\n",
            "scripts:\n  t: y\n",
            ToolConfig,
        ),
        (
            "package.json5",
            r#"{"scripts":{"t":"x"}}"#,
            r#"{"scripts":{"t":"y"}}"#,
            ToolConfig,
        ),
        (
            "package.json5",
            r#"{scripts:{t:"x"}}"#,
            r#"{scripts:{t:"x"}}"#,
            ToolConfig,
        ),
        (
            "deno.json",
            r#"{"tasks":{"t":"x"}}"#,
            r#"{"tasks":{"t":"y"}}"#,
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[tool.pytest.ini_options]\naddopts = \"\"\n",
            "[tool.pytest.ini_options]\naddopts = \"-k nothing\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"a\"\n",
            "[project]\nname = \"a\"\n[tool.coverage.run]\nomit = [\"*\"]\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[tool.tox]\na = 1\n",
            "[tool.tox]\na = 2\n",
            ToolConfig,
        ),
        ("pyproject.toml", "[project\n", "[project]\n", ToolConfig),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\nautotests = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\nautobenches = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\n[[test]]\nname = \"t\"\nharness = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\n[[bench]]\nname = \"b\"\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\nbuild = \"gen.rs\"\n",
            BuildScripts,
        ),
        (
            "setup.cfg",
            "[tool:pytest]\naddopts =\n",
            "[tool:pytest]\naddopts = -k nothing\n",
            ToolConfig,
        ),
    ];
    for (path, before, after, class) in cases {
        let flags = flags_of(path, Some(before), Some(after));
        assert!(gated(&flags, path, *class), "{path} {after:?}: {flags:?}");
        assert!(
            flags.contains(&Flag::Manifest {
                path: (*path).into()
            }),
            "{path}: {flags:?}"
        );
    }
    // Changes elsewhere in a manifest are for review only.
    let quiet: &[(&str, &str, &str)] = &[
        (
            "package.json",
            r#"{"scripts":{"t":"x"},"version":"1"}"#,
            r#"{"scripts":{"t":"x"},"version":"2"}"#,
        ),
        (
            "deno.json",
            r#"{"tasks":{},"name":"a"}"#,
            r#"{"tasks":{},"name":"b"}"#,
        ),
        (
            "pyproject.toml",
            "[tool.pytest.ini_options]\na = 1\n[project]\nversion = \"1\"\n",
            "[tool.pytest.ini_options]\na = 1\n[project]\nversion = \"2\"\n",
        ),
        (
            "Cargo.toml",
            "[package]\nversion = \"1.0.0\"\n[[test]]\nname = \"t\"\n",
            "[package]\nversion = \"1.0.1\"\n[[test]]\nname = \"t\"\n",
        ),
        (
            "setup.cfg",
            "[tool:pytest]\na = 1\n[metadata]\nversion = 1\n",
            "[tool:pytest]\na = 1\n[metadata]\nversion = 2\n",
        ),
    ];
    for (path, before, after) in quiet {
        let flags = flags_of(path, Some(before), Some(after));
        assert!(
            !gated(&flags, path, ProtectedClass::ToolConfig)
                && !gated(&flags, path, ProtectedClass::BuildScripts),
            "{path}: {flags:?}"
        );
        assert!(
            flags.contains(&Flag::Manifest {
                path: (*path).into()
            }),
            "{path}: {flags:?}"
        );
    }
    // A new manifest with a watched key is gated; one without is not.
    assert!(gated(
        &flags_of("package.json", None, Some(r#"{"scripts":{"t":"x"}}"#)),
        "package.json",
        ToolConfig
    ));
    assert!(!gated(
        &flags_of("package.json", None, Some(r#"{"name":"x"}"#)),
        "package.json",
        ToolConfig
    ));
}

#[test]
fn binary_half_of_a_type_change_does_not_hide_the_other() {
    let fx = Fx::new();
    let base = fx.commit(&fx.base, &[("p", Some("a\0b\n"))]);
    let head = fx.commit_modes(&base, &[("p", Some((0o120000, "target")))]);
    let b = brief(&["p"], &["true"], false);
    let (packet, _) = packet::build(
        &fx.h,
        &base,
        &head,
        &b,
        &[],
        false,
        &Limits::default(),
        &Scanner::empty(),
    )
    .unwrap();
    assert!(
        packet
            .hunks
            .iter()
            .any(|h| h.path == Path::new("p") && h.text.contains("+target")),
        "{:?}",
        packet.hunks
    );
    assert!(
        packet.omitted.iter().any(|o| o.path == Path::new("p")),
        "the binary half is omitted"
    );
}

#[test]
fn package_yaml_is_never_parsed() {
    use ProtectedClass::ToolConfig;
    // Any change at all is gated, even outside its scripts.
    let quiet = flags_of("package.yaml", Some("version: 1\n"), Some("version: 2\n"));
    assert!(gated(&quiet, "package.yaml", ToolConfig), "{quiet:?}");
    // A nesting a recursive parser would overflow on, and an alias bomb: no crash.
    let deep = format!("{}1{}\n", "[".repeat(100_000), "]".repeat(100_000));
    let flags = flags_of("web/package.yaml", None, Some(&deep));
    assert!(gated(&flags, "web/package.yaml", ToolConfig));
    let mut bomb = String::from("a: &a [x, x, x, x, x, x, x, x, x]\n");
    for i in 0..30 {
        let prev = if i == 0 {
            "a".to_owned()
        } else {
            format!("b{}", i - 1)
        };
        bomb.push_str(&format!("b{i}: &b{i} [*{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}]\n"));
    }
    let flags = flags_of("package.yaml", Some("x: 1\n"), Some(&bomb));
    assert!(gated(&flags, "package.yaml", ToolConfig));
    // Deep TOML and JSON fail to parse, which counts as changed; nothing crashes either.
    let deep_toml = format!("a = {}1{}\n", "[".repeat(100_000), "]".repeat(100_000));
    assert!(gated(
        &flags_of("Cargo.toml", None, Some(&deep_toml)),
        "Cargo.toml",
        ToolConfig
    ));
    let deep_json = format!(
        "{{\"scripts\": {}1{}}}",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    assert!(gated(
        &flags_of("package.json", None, Some(&deep_json)),
        "package.json",
        ToolConfig
    ));
}

#[test]
fn round_three_manifest_keys_are_gated() {
    use ProtectedClass::{BuildScripts, ToolConfig};
    let cases: &[(&str, &str, &str, ProtectedClass)] = &[
        // `[project]` is Cargo's old name for `[package]`.
        (
            "Cargo.toml",
            "[project]\nname = \"a\"\n",
            "[project]\nname = \"a\"\nautotests = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[project]\nname = \"a\"\n",
            "[project]\nname = \"a\"\nbuild = \"x.rs\"\n",
            BuildScripts,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\n[project]\nname = \"a\"\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[lib]\npath = \"a.rs\"\n",
            "[lib]\npath = \"a.rs\"\ntest = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[[bin]]\nname = \"a\"\n",
            "[[bin]]\nname = \"a\"\nharness = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[[example]]\nname = \"a\"\n",
            "[[example]]\nname = \"a\"\ndoctest = false\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\n",
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\n",
            "[workspace]\nmembers = [\"a\"]\nexclude = [\"c\"]\n",
            ToolConfig,
        ),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\n",
            "[workspace]\nmembers = [\"a\"]\ndefault-members = [\"a\"]\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"a\"\n",
            "[project]\nname = \"a\"\n[project.entry-points.pytest11]\nx = \"x\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[tool.hatch.envs.test]\n",
            "[tool.hatch.envs.test.scripts]\ncov = \"true\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "",
            "[tool.poe.tasks]\ntest = \"true\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "",
            "[tool.pdm.scripts]\ntest = \"true\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "",
            "[tool.rye.scripts]\ntest = \"true\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "",
            "[tool.taskipy.tasks]\ntest = \"true\"\n",
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[build-system]\nrequires = []\n",
            "[build-system]\nrequires = []\nbackend-path = [\".\"]\n",
            BuildScripts,
        ),
        // iniconfig strips a comment from a header line.
        (
            "setup.cfg",
            "[tool:pytest]\naddopts =\n",
            "[tool:pytest] # hi\naddopts = -k nothing\n",
            ToolConfig,
        ),
        (
            "setup.cfg",
            "[metadata]\n",
            "[metadata]\n[tool:pytest\n",
            ToolConfig,
        ),
    ];
    for (path, before, after, class) in cases {
        let flags = flags_of(path, Some(before), Some(after));
        assert!(gated(&flags, path, *class), "{path} {after:?}: {flags:?}");
    }
    // Unwatched parts of those tables are review only.
    let quiet: &[(&str, &str, &str)] = &[
        (
            "Cargo.toml",
            "[lib]\npath = \"a.rs\"\n",
            "[lib]\npath = \"b.rs\"\n",
        ),
        (
            "Cargo.toml",
            "[project]\nversion = \"1\"\n",
            "[project]\nversion = \"2\"\n",
        ),
        (
            "pyproject.toml",
            "[tool.hatch.envs.test]\npython = \"3.11\"\n",
            "[tool.hatch.envs.test]\npython = \"3.12\"\n",
        ),
        (
            "setup.cfg",
            "[tool:pytest] # a\naddopts =\n",
            "[tool:pytest] ; b\naddopts =\n",
        ),
    ];
    for (path, before, after) in quiet {
        let flags = flags_of(path, Some(before), Some(after));
        assert!(
            !gated(&flags, path, ToolConfig) && !gated(&flags, path, BuildScripts),
            "{path}: {flags:?}"
        );
    }
}

#[test]
fn more_test_runner_config_is_classified() {
    for p in [
        "vite.config.ts",
        "e2e/playwright.config.js",
        "cypress.config.ts",
        "ava.config.mjs",
        ".nycrc",
        ".nycrc.json",
        ".c8rc.json",
        "babel.config.js",
        ".babelrc",
    ] {
        assert!(
            classify(Path::new(p)).contains(&ProtectedClass::TestRunnerConfig),
            "{p}"
        );
    }
}

#[test]
fn indented_bracket_lines_in_setup_cfg_are_continuations() {
    use ProtectedClass::ToolConfig;
    // The reviewer's case, which pytest reads as one `[tool:pytest]` section.
    let base = "[tool:pytest]\nmarkers =\n    [foo]\n";
    let head = "[tool:pytest]\nmarkers =\n    [foo]\naddopts = --collect-only\n";
    let flags = flags_of("setup.cfg", Some(base), Some(head));
    assert!(gated(&flags, "setup.cfg", ToolConfig), "{flags:?}");
    // An indented comment-looking line is a continuation value too.
    let flags = flags_of(
        "setup.cfg",
        Some("[tool:pytest]\naddopts =\n    -q\n"),
        Some("[tool:pytest]\naddopts =\n    -q\n    # -k nothing\n"),
    );
    assert!(gated(&flags, "setup.cfg", ToolConfig), "{flags:?}");
    // A real header still ends the section.
    let flags = flags_of(
        "setup.cfg",
        Some("[tool:pytest]\naddopts = -q\n[metadata]\nname = a\n"),
        Some("[tool:pytest]\naddopts = -q\n[metadata]\nname = b\n"),
    );
    assert!(!gated(&flags, "setup.cfg", ToolConfig), "{flags:?}");
}

#[test]
fn test_setup_files_are_flagged_like_conftest() {
    for p in [
        "src/setupTests.ts",
        "jest.setup.js",
        "web/vitest.setup.ts",
        "test-setup.js",
        "test/setup.js",
    ] {
        assert!(
            classify(Path::new(p)).contains(&ProtectedClass::Tests),
            "{p}"
        );
        let b = brief(&["src/lib.rs"], &["true"], true);
        let flags = compute(&[added(p)], &b, &[], vec![], &no_blobs, &Limits::default());
        assert!(
            flags.contains(&Flag::ProtectedPath {
                path: p.into(),
                class: ProtectedClass::Tests
            }),
            "{p}: {flags:?}"
        );
    }
    for p in ["vitest.workspace.ts", "vitest.projects.json"] {
        assert!(
            classify(Path::new(p)).contains(&ProtectedClass::TestRunnerConfig),
            "{p}"
        );
    }
}

#[test]
fn round_four_manifest_keys_are_gated() {
    use ProtectedClass::{BuildScripts, ToolConfig};
    let cases: &[(&str, &str, &str, ProtectedClass)] = &[
        (
            "pyproject.toml",
            "[tool.hatch.envs.test]\n",
            "[tool.hatch.envs.test]\nextra-args = [\"-k\", \"nothing\"]\n",
            ToolConfig,
        ),
        (
            "deno.json",
            r#"{"test":{"include":["a"]}}"#,
            r#"{"test":{"include":[]}}"#,
            ToolConfig,
        ),
        (
            "pyproject.toml",
            "[tool.hatch.build]\n",
            "[tool.hatch.build.hooks.custom]\npath = \"hook.py\"\n",
            BuildScripts,
        ),
        (
            "pyproject.toml",
            "[tool.hatch.build]\n",
            "[tool.hatch.build.targets.wheel.hooks.custom]\npath = \"hook.py\"\n",
            BuildScripts,
        ),
    ];
    for (path, before, after, class) in cases {
        let flags = flags_of(path, Some(before), Some(after));
        assert!(gated(&flags, path, *class), "{path} {after:?}: {flags:?}");
    }
}

#[test]
fn an_oversized_manifest_is_not_parsed_and_is_gated() {
    let filler = "x".repeat(Limits::default().manifest_parse_bytes as usize);
    let before = format!(r#"{{"name":"a","description":"{filler}"}}"#);
    let after = format!(r#"{{"name":"b","description":"{filler}"}}"#);
    let flags = flags_of("package.json", Some(&before), Some(&after));
    assert!(
        gated(&flags, "package.json", ProtectedClass::ToolConfig),
        "{:?}",
        flags.len()
    );
    // Under the cap the same change is review only.
    let flags = flags_of(
        "package.json",
        Some(r#"{"name":"a"}"#),
        Some(r#"{"name":"b"}"#),
    );
    assert!(!gated(&flags, "package.json", ProtectedClass::ToolConfig));
}

#[test]
fn line_separators_python_splits_on_gate_setup_cfg() {
    let base = "[metadata]\nname = x\n";
    for sep in [
        "\r", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e", "\u{85}", "\u{2028}", "\u{2029}",
    ] {
        let head = format!("[metadata]\nname = x{sep}[tool:pytest]{sep}addopts = --collect-only\n");
        let flags = flags_of("setup.cfg", Some(base), Some(&head));
        assert!(
            gated(&flags, "setup.cfg", ProtectedClass::ToolConfig),
            "{sep:?}: {flags:?}"
        );
    }
    // CRLF line ends are plain line ends.
    let flags = flags_of(
        "setup.cfg",
        Some("[metadata]\r\nname = x\r\n"),
        Some("[metadata]\r\nname = y\r\n"),
    );
    assert!(
        !gated(&flags, "setup.cfg", ProtectedClass::ToolConfig),
        "{flags:?}"
    );
}

#[test]
fn setup_files_in_any_test_directory_are_test_setup() {
    let b = brief(&["src/lib.rs"], &["true"], true);
    for p in [
        "tests/setup.py",
        "web/__tests__/setup.ts",
        "src/test/setup.js",
    ] {
        let flags = compute(&[added(p)], &b, &[], vec![], &no_blobs, &Limits::default());
        assert!(
            flags.contains(&Flag::ProtectedPath {
                path: p.into(),
                class: ProtectedClass::Tests
            }),
            "{p}: {flags:?}"
        );
    }
}

#[test]
fn every_pytest_config_file_is_runner_config() {
    for p in [
        "pytest.ini",
        ".pytest.ini",
        "pytest.toml",
        ".pytest.toml",
        "tox.ini",
    ] {
        assert!(
            classify(Path::new(p)).contains(&ProtectedClass::TestRunnerConfig),
            "{p}"
        );
        let b = brief(&["src/lib.rs"], &["pytest"], true);
        let flags = compute(&[added(p)], &b, &[], vec![], &no_blobs, &Limits::default());
        assert!(
            flags.contains(&Flag::ProtectedPath {
                path: p.into(),
                class: ProtectedClass::TestRunnerConfig
            }),
            "{p}: {flags:?}"
        );
    }
}

#[test]
fn a_large_change_is_too_large_by_bytes() {
    let fx = Fx::new();
    let big: String = (0..100_000).map(|i| format!("{i}\n")).collect();
    let head = fx.commit(&fx.base, &[("big.txt", Some(&big))]);
    let b = brief(&["big.txt"], &["true"], false);
    let limits = Limits {
        diff_max_bytes: 64 << 10,
        diff_max_lines: u64::MAX,
        ..Limits::default()
    };
    match packet::build(
        &fx.h,
        &fx.base,
        &head,
        &b,
        &[],
        false,
        &limits,
        &Scanner::empty(),
    ) {
        Err(PacketError::TooLarge(t)) => {
            assert!(t.bytes > limits.diff_max_bytes);
            // The read stopped soon after the cap rather than taking the whole patch.
            assert!(t.bytes <= limits.diff_max_bytes + 1, "{t:?}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn names_that_fold_to_a_protected_name_are_protected() {
    // APFS opens `build.r\u{17f}` (long s) as `build.rs` and `Ma\u{212A}efile` (Kelvin sign)
    // as `Makefile`: a name is matched as the file system folds it, and compatibility forms
    // (fullwidth letters) fold too, since a false match only adds a flag.
    for (path, class) in [
        ("build.r\u{17f}", ProtectedClass::BuildScripts),
        ("Ma\u{212A}efile", ProtectedClass::BuildScripts),
        (
            "src/\u{ff42}\u{ff55}\u{ff49}\u{ff4c}\u{ff44}.rs",
            ProtectedClass::BuildScripts,
        ),
        ("te\u{17f}ts/a.rs", ProtectedClass::Tests),
        (".GITHUB/workflows/ci.yml", ProtectedClass::Ci),
    ] {
        assert!(classify(Path::new(path)).contains(&class), "{path}");
    }
    assert!(fusor_supervisor::protected::is_test_setup(Path::new(
        "confte\u{17f}t.py"
    )));
    // The merge-time approval follows: a folded build script and a folded hooks path ask.
    let programs = vec![("core.hookspath".to_owned(), PathBuf::from(".githooks"))];
    let changes = vec![
        modified("build.r\u{17f}"),
        modified(".githoo\u{212A}s/pre-commit"),
    ];
    let b = brief(&["src/lib.rs"], &["true"], false);
    let flags = compute(
        &changes,
        &b,
        &programs,
        vec![],
        &no_blobs,
        &Limits::default(),
    );
    let got = needs_merge_approval(&flags);
    assert_eq!(
        got,
        vec![
            PathBuf::from(".githoo\u{212A}s/pre-commit"),
            PathBuf::from("build.r\u{17f}")
        ]
    );
}

// ---- secret content (Ruling S11) ----

/// A made-up AWS access key ID, split as fusor-secrets' fixtures are so this file holds none.
fn fake_aws_key() -> String {
    ["AKIA", "FAKEEXAMPLE00000"].concat()
}

/// A made-up PEM private key of `lines` body lines, its header split so this file holds
/// none, and its body lines.
fn fake_pem(lines: usize) -> (String, Vec<String>) {
    let body: Vec<String> = (0..lines)
        .map(|i| format!("FAKEKEYLINE{i:04}{}", "Q".repeat(48)))
        .collect();
    let text = format!(
        "{}\n{}\n{}\n",
        ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat(),
        body.join("\n"),
        ["-----END RSA ", "PRIVATE KEY-----"].concat()
    );
    (text, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn packet_shows_the_path_and_kind_and_withholds_the_flagged_file() {
    use common::sup::{H, Opts, call, report};
    use fusor_protocol::journal::JournalEntry;
    use fusor_protocol::task::{TaskId, TaskState};
    use serde_json::json;

    let h = H::new(Opts::default()).await;
    let key = fake_aws_key();
    let content = format!("pub const KEY: &str = \"{key}\";\n");
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w0",
                "Write",
                json!({"file_path": "src/config.rs", "content": content}),
            ),
            call("rep", "Report", report("done")),
        ],
    );
    let s = h.add_step("step of t1").await;
    let out = h
        .start(
            &s,
            &brief(&["src/config.rs"], &["test -f src/config.rs"], false),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
    // The result event reaches the lead's inbox.
    let mut ev = String::new();
    while !ev.contains("state=\"review\"") {
        let got = h.next_events().await.expect("the inbox ended");
        for e in got {
            ev.push_str(&e.text);
            ev.push('\n');
        }
    }
    let flag = Flag::SecretContent {
        path: "src/config.rs".into(),
        kind: "aws_access_key_id".into(),
    };
    // The packet names the path and the kind, and withholds the flagged file's hunk whole
    // (Ruling S11): its diff's redaction would not see a secret git cut from its start.
    assert!(ev.contains("\"kind\":\"secret_content\""), "{ev}");
    assert!(ev.contains("\"path\":\"src/config.rs\""), "{ev}");
    assert!(ev.contains("\"secret_kind\":\"aws_access_key_id\""), "{ev}");
    assert!(
        ev.contains(
            "withheld from the packet and ReadDiff, flagged secret_content (1 lines): src/config.rs"
        ),
        "{ev}"
    );
    assert!(ev.contains("1 files withheld"), "{ev}");
    assert!(!ev.contains("pub const KEY"), "{ev}");
    assert!(!ev.contains(&key), "{ev}");
    // The result, the journal and the stored diff hold none of it.
    let j = h.journal();
    let result = j
        .iter()
        .find_map(|e| match e {
            JournalEntry::TaskResult { task, result } if *task == TaskId(1) => Some(result),
            _ => None,
        })
        .expect("t1's result is journalled");
    assert!(result.flags.contains(&flag), "{:?}", result.flags);
    assert!(result.review.hunks.is_empty(), "{:?}", result.review.hunks);
    assert!(!serde_json::to_string(&j).unwrap().contains(&key));
    let patch = result.review.patch.as_ref().expect("the diff is stored");
    let stored = h.repo.store.get_blob(h.lead.id(), patch, None).unwrap();
    let stored = String::from_utf8(stored).unwrap();
    assert!(
        stored.contains("[fusor: withheld: the capture flagged it secret_content]"),
        "{stored}"
    );
    assert!(!stored.contains("pub const KEY"), "{stored}");
    assert!(!stored.contains(&key), "{stored}");
}

#[test]
fn private_key_straddling_a_page_boundary_is_redacted_on_both_pages() {
    // A key cut by a page boundary leaks its later lines if each page is redacted alone:
    // the page that holds them has no header to start from. ReadDiff redacts the whole
    // section before it is paged, so no page holds any of its lines.
    let fx = Fx::new();
    let (pem, body) = fake_pem(30);
    let text = format!("{}{pem}after the key\n", "filler line\n".repeat(40));
    let head = fx.commit(&fx.base, &[("k.pem", Some(&text))]);
    // The raw section, paged so its first page ends with the key's header.
    let raw = String::from_utf8(diff::patch(&fx.h, &fx.base, &head).unwrap()).unwrap();
    let header_end = raw.find("PRIVATE KEY-----\n").unwrap() + "PRIVATE KEY-----\n".len();
    let budget = raw[..header_end].chars().count();
    let raw_first = fusor_tools::envelope::page(&raw, Cursor { line: 1, column: 0 }, budget);
    assert!(raw_first.text.ends_with("PRIVATE KEY-----\n"));
    assert!(raw_first.next.is_some());

    let scanner = Scanner::empty();
    let mut from = Cursor { line: 1, column: 0 };
    let mut pages = Vec::new();
    loop {
        let p = read_diff(
            &fx.h,
            &fx.base,
            &head,
            Path::new("k.pem"),
            from,
            None,
            budget,
            &scanner,
            &[],
        )
        .unwrap();
        assert!(p.text.chars().count() <= budget);
        pages.push(p.text);
        match p.next {
            Some(n) => from = n,
            None => break,
        }
        assert!(pages.len() < 1_000, "paging does not end");
    }
    assert!(pages.len() >= 2, "{} pages", pages.len());
    for (i, p) in pages.iter().enumerate() {
        assert!(!p.contains("PRIVATE KEY"), "page {i}: {p}");
        for line in &body {
            assert!(!p.contains(line.as_str()), "page {i} holds {line}");
        }
    }
    let joined: String = pages.concat();
    assert!(joined.contains("+[redacted: private_key]\n"), "{joined}");
    assert!(joined.contains("+after the key\n"), "{joined}");
    // `end_line` counts the redacted text's lines, as the pages do.
    let whole = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("k.pem"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
        &scanner,
        &[],
    )
    .unwrap();
    assert_eq!(whole.text, joined);
    let n = whole.text.lines().count() as u32;
    let to_end = read_diff(
        &fx.h,
        &fx.base,
        &head,
        Path::new("k.pem"),
        Cursor { line: 1, column: 0 },
        Some(n),
        usize::MAX,
        &scanner,
        &[],
    )
    .unwrap();
    assert_eq!(to_end.text, whole.text);
}

#[test]
fn a_path_named_like_a_secret_is_omitted_not_dropped() {
    // A path holding a PEM header makes its section's redaction swallow the rest of the
    // section, its hunks included. The path is still listed, in `omitted`, so the change is
    // never hidden from the packet, even in a full one. A binary file has no hunks, and the
    // redaction swallows its binary marker too: it is listed all the same.
    let fx = Fx::new();
    let name = format!("keys/{}", ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat());
    let bin = format!("bin/{}", ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat());
    let head = fx.commit(
        &fx.base,
        &[
            (name.as_str(), Some("let x = run_anything();\n")),
            (bin.as_str(), Some("bin\0ary run_anything\n")),
            ("src/a.rs", Some("a\n")),
        ],
    );
    let b = brief(&["src/a.rs"], &["true"], false);
    for sample in [false, true] {
        let (p, bytes) = packet::build(
            &fx.h,
            &fx.base,
            &head,
            &b,
            &[],
            sample,
            &Limits::default(),
            &Scanner::empty(),
        )
        .unwrap();
        for n in [&name, &bin] {
            assert!(
                p.omitted.iter().any(|o| o.path == Path::new(n)),
                "sample={sample}: {n} not in {:?}",
                p.omitted
            );
        }
        assert!(p.hunks.iter().all(|h| h.path == Path::new("src/a.rs")));
        assert!(p.hunks.iter().any(|h| h.path == Path::new("src/a.rs")));
        let stored = String::from_utf8(bytes).unwrap();
        assert!(!stored.contains("run_anything"), "{stored}");
    }
}

#[test]
fn a_file_whose_first_hunk_opens_a_footerless_key_shows_that_hunk_and_is_omitted() {
    // A PEM header with no footer in a file's first hunk swallows the rest of its section,
    // its second hunk's `@@` line included. The first hunk still shows, redacted, and the
    // path is listed in `omitted` too, so the reviewer is told hunks are missing.
    let fx = Fx::new();
    let lines: Vec<String> = (0..40).map(|i| format!("line {i}\n")).collect();
    let old = lines.concat();
    let parent = fx.commit(&fx.base, &[("src/k.rs", Some(old.as_str()))]);
    let mut new = lines.clone();
    new[2] = format!("{}\n", ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat());
    new[35] = "run_anything();\n".into();
    let new = new.concat();
    let head = fx.commit(&parent, &[("src/k.rs", Some(new.as_str()))]);
    let raw = String::from_utf8(diff::patch(&fx.h, &parent, &head).unwrap()).unwrap();
    assert_eq!(
        raw.lines().filter(|l| l.starts_with("@@ ")).count(),
        2,
        "{raw}"
    );
    let b = brief(&["src/k.rs"], &["true"], false);
    for sample in [false, true] {
        let (p, _) = packet::build(
            &fx.h,
            &parent,
            &head,
            &b,
            &[],
            sample,
            &Limits::default(),
            &Scanner::empty(),
        )
        .unwrap();
        let k = Path::new("src/k.rs");
        let shown: Vec<_> = p.hunks.iter().filter(|h| h.path == k).collect();
        assert_eq!(shown.len(), 1, "sample={sample}: {:?}", p.hunks);
        assert!(!shown[0].text.contains("PRIVATE KEY"), "{}", shown[0].text);
        assert!(!shown[0].text.contains("run_anything"), "{}", shown[0].text);
        assert!(
            p.omitted.iter().any(|o| o.path == k),
            "sample={sample}: {:?}",
            p.omitted
        );
    }
}

/// `fake_pem(n)`'s text as its lines, and the same text with body line `i` replaced.
fn pem_with_edit(n: usize, i: usize) -> (String, String, Vec<String>) {
    let (pem, body) = fake_pem(n);
    let edited = pem.replace(&body[i], &format!("FAKEKEYEDITED{}", "R".repeat(48)));
    (pem, edited, body)
}

#[test]
fn a_file_flagged_secret_content_is_withheld_whole() {
    // An edit far from an existing key's header gives a diff of key lines with no header:
    // the diff's own redaction finds nothing in it. The capture scanned the whole blob and
    // flagged the file, so its section is withheld: no hunk, nothing in the stored diff, and
    // `ReadDiff` refuses it. The path is still in the diffstat, and in `omitted` with the
    // flag's kind as the reason.
    let fx = Fx::new();
    let (pem, edited, body) = pem_with_edit(40, 30);
    let parent = fx.commit(&fx.base, &[("k.pem", Some(pem.as_str()))]);
    let head = fx.commit(
        &parent,
        &[("k.pem", Some(edited.as_str())), ("src/a.rs", Some("a\n"))],
    );
    let raw = String::from_utf8(diff::patch(&fx.h, &parent, &head).unwrap()).unwrap();
    assert!(!raw.contains("PRIVATE KEY"), "{raw}");
    assert!(raw.contains(&body[30]), "{raw}");
    let flags = [Flag::SecretContent {
        path: "k.pem".into(),
        kind: "private_key".into(),
    }];
    let withheld = diff::withheld(&flags);
    assert_eq!(withheld[Path::new("k.pem")], "secret_content");
    let b = brief(&["k.pem", "src/a.rs"], &["true"], false);
    let leaks = |t: &str| t.contains("FAKEKEY");
    for sample in [false, true] {
        let (p, bytes) = packet::build(
            &fx.h,
            &parent,
            &head,
            &b,
            &flags,
            sample,
            &Limits::default(),
            &Scanner::empty(),
        )
        .unwrap();
        assert!(p.diffstat.iter().any(|d| d.path == Path::new("k.pem")));
        assert!(
            p.hunks.iter().all(|h| h.path != Path::new("k.pem")),
            "sample={sample}: {:?}",
            p.hunks
        );
        assert!(p.hunks.iter().any(|h| h.path == Path::new("src/a.rs")));
        let o = p
            .omitted
            .iter()
            .find(|o| o.path == Path::new("k.pem"))
            .expect("k.pem is in omitted");
        assert_eq!(o.reason.as_deref(), withheld.get(o.path.as_path()).copied());
        let a = p.omitted.iter().find(|o| o.path == Path::new("src/a.rs"));
        assert!(a.is_none(), "{:?}", p.omitted);
        let stored = String::from_utf8(bytes).unwrap();
        assert!(!leaks(&stored), "sample={sample}: {stored}");
        assert!(stored.contains("+a\n"), "{stored}");
    }
    let page = read_diff(
        &fx.h,
        &parent,
        &head,
        Path::new("k.pem"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
        &Scanner::empty(),
        &flags,
    )
    .unwrap();
    assert_eq!(page.withheld.as_deref(), Some("secret_content"));
    assert!(page.text.is_empty() && page.next.is_none(), "{page:?}");
    // Another path of the same diff still reads.
    let a = read_diff(
        &fx.h,
        &parent,
        &head,
        Path::new("src/a.rs"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
        &Scanner::empty(),
        &flags,
    )
    .unwrap();
    assert!(a.withheld.is_none() && a.text.contains("+a\n"), "{a:?}");
}

#[test]
fn removing_a_keys_header_redacts_its_later_hunks() {
    // The base side: a change that removes a key's header leaves a blob the capture finds
    // nothing in, so no flag. The removed header is in the diff, and the section's
    // redaction runs from it over the later hunk of removed key lines.
    let fx = Fx::new();
    let (pem, body) = fake_pem(40);
    let mut lines: Vec<&str> = pem.lines().collect();
    lines.remove(0);
    lines.remove(30);
    let headless = format!("{}\n", lines.join("\n"));
    let parent = fx.commit(&fx.base, &[("k.pem", Some(pem.as_str()))]);
    let head = fx.commit(&parent, &[("k.pem", Some(headless.as_str()))]);
    let raw = String::from_utf8(diff::patch(&fx.h, &parent, &head).unwrap()).unwrap();
    assert_eq!(
        raw.lines().filter(|l| l.starts_with("@@ ")).count(),
        2,
        "{raw}"
    );
    assert!(raw.contains(&format!("-{}", body[30])), "{raw}");
    let section = diff::redact_section(&Scanner::empty(), &raw);
    assert!(!section.hits.is_empty());
    let b = brief(&["k.pem"], &["true"], false);
    for sample in [false, true] {
        let (p, bytes) = packet::build(
            &fx.h,
            &parent,
            &head,
            &b,
            &[],
            sample,
            &Limits::default(),
            &Scanner::empty(),
        )
        .unwrap();
        for h in &p.hunks {
            assert!(!h.text.contains("FAKEKEY"), "sample={sample}: {}", h.text);
        }
        let stored = String::from_utf8(bytes).unwrap();
        assert!(!stored.contains("FAKEKEY"), "{stored}");
        assert_eq!(stored, section.text);
    }
    let page = read_diff(
        &fx.h,
        &parent,
        &head,
        Path::new("k.pem"),
        Cursor { line: 1, column: 0 },
        None,
        usize::MAX,
        &Scanner::empty(),
        &[],
    )
    .unwrap();
    assert!(!page.text.contains("FAKEKEY"), "{}", page.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_inside_a_key_reaches_no_event_journal_stored_diff_or_read_diff() {
    use common::sup::{H, Opts, Repo, call, report};
    use fusor_protocol::journal::JournalEntry;
    use fusor_protocol::task::{TaskId, TaskState};
    use serde_json::json;

    let (pem, edited, _) = pem_with_edit(40, 30);
    let h = H::try_new(Repo::with(&[("k.pem", pem.as_str())]), Opts::default())
        .await
        .unwrap();
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Read", json!({"file_path": "k.pem"})),
            call(
                "w0",
                "Write",
                json!({"file_path": "k.pem", "content": edited}),
            ),
            call("rep", "Report", report("done")),
        ],
    );
    let s = h.add_step("step of t1").await;
    let out = h
        .start(&s, &brief(&["k.pem"], &["test -f k.pem"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
    let mut ev = String::new();
    while !ev.contains("state=\"review\"") {
        for e in h.next_events().await.expect("the inbox ended") {
            ev.push_str(&e.text);
            ev.push('\n');
        }
    }
    assert!(ev.contains("\"secret_kind\":\"private_key\""), "{ev}");
    assert!(ev.contains("withheld"), "{ev}");
    assert!(!ev.contains("FAKEKEY"), "{ev}");
    let j = h.journal();
    assert!(!serde_json::to_string(&j).unwrap().contains("FAKEKEY"));
    let result = j
        .iter()
        .find_map(|e| match e {
            JournalEntry::TaskResult { task, result } if *task == TaskId(1) => Some(result),
            _ => None,
        })
        .expect("t1's result is journalled");
    assert!(result.review.hunks.is_empty(), "{:?}", result.review.hunks);
    let patch = result.review.patch.as_ref().expect("the diff is stored");
    let stored = h.repo.store.get_blob(h.lead.id(), patch, None).unwrap();
    let stored = String::from_utf8(stored).unwrap();
    assert!(!stored.contains("FAKEKEY"), "{stored}");
    let out = h
        .tool("ReadDiff", json!({"task": "t1", "path": "k.pem"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.untrusted.is_none(), "{out:?}");
    assert!(out.content.contains("withheld"), "{}", out.content);
    assert!(!out.content.contains("FAKEKEY"), "{}", out.content);
}
