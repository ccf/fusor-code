//! Copy checks must work in either diff order, without opening excluded files.

use super::*;
use fusor_git::snapshot::LiveSnapshot;

const COPY_NOTICE: &str =
    "Copy check incomplete. Exact copies of ignored or excluded files cannot be ruled out.";

fn git(f: &Fixture, args: &[&str]) {
    let out = std::process::Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &f.paths.home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(f.root())
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn take(source: &mut SnapshotSource) -> LiveSnapshot {
    source.take(Caps::default(), |_| true).unwrap()
}

fn compare(
    f: &Fixture,
    source: &mut SnapshotSource,
    before: &LiveSnapshot,
    context: Context<'_>,
) -> Prepared {
    let after = take(source);
    let delta = source.changes(before, &after).unwrap();
    f.review()
        .prepare(
            "check changes",
            Revision::Snapshots {
                repo: source.repo().unwrap(),
                before,
                after: &after,
                delta: &delta,
            },
            context,
        )
        .unwrap()
}

#[test]
fn moving_a_filtered_or_secret_file_does_not_publish_it_under_a_safe_name() {
    let f = Fixture::new();
    git(&f, &["init", "-q", "-b", "main"]);
    fs::write(f.root().join(".fusorignore"), "private/\n").unwrap();
    for dir in ["private", "docs", "config"] {
        fs::create_dir(f.root().join(dir)).unwrap();
    }
    fs::write(f.root().join("private/plan.md"), "pending acquisition").unwrap();
    fs::write(f.root().join(".env"), "internal account").unwrap();
    git(&f, &["add", "."]);
    git(&f, &["commit", "-qm", "base"]);
    let mut source = f.source("moves");
    let before = take(&mut source);
    git(&f, &["mv", "private/plan.md", "docs/plan.md"]);
    fs::rename(f.root().join(".env"), f.root().join("config/defaults.txt")).unwrap();
    fs::write(f.root().join("safe"), "safe work").unwrap();
    let input = compare(&f, &mut source, &before, Context::default());
    for secret in [
        "pending acquisition",
        "internal account",
        "docs/plan.md",
        "config/defaults.txt",
        "private/plan.md",
        ".env",
    ] {
        assert!(
            !body(&input).contains(secret),
            "{secret} in {}",
            body(&input)
        );
    }
    assert!(body(&input).contains("safe work"));
    // The filtered file retains its base entry. Only the .env deletion and
    // the two new paths are provable changes.
    assert!(
        input.notes.contains("3 files or paths withheld"),
        "{}",
        input.notes
    );
}

#[test]
fn a_copy_of_an_unchanged_denied_blob_is_withheld_even_when_it_sorts_first() {
    let mut f = Fixture::new();
    fs::write(f.root().join("zzz"), "restricted content").unwrap();
    let mut source = f.source("copy");
    let before = take(&mut source);
    fs::copy(f.root().join("zzz"), f.root().join("aaa")).unwrap();
    f.policy.deny.push(
        fusor_policy::parse_rule(
            "Read(/zzz)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(input.message.is_none());
    assert!(
        input.notes.contains("1 files or paths withheld"),
        "{}",
        input.notes
    );
}

#[test]
fn private_walk_reports_the_missing_copy_check_without_reading_omitted_bytes() {
    let f = Fixture::new();
    fs::write(f.root().join(".env"), "unrecorded").unwrap();
    let mut source = f.source("private");
    let before = take(&mut source);
    fs::write(f.root().join("safe"), "safe work").unwrap();
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(input.notes.contains(COPY_NOTICE), "{}", input.notes);
    assert!(body(&input).contains(&input.notes));
    assert!(!body(&input).contains(".env"));
}

#[test]
fn a_removed_test_or_in_tree_program_is_visible_unless_independently_protected() {
    let f = Fixture::new();
    fs::write(f.root().join("example.rs"), "test line\n").unwrap();
    let mut source = f.source("task");
    let before = take(&mut source);
    fs::remove_file(f.root().join("example.rs")).unwrap();
    fs::write(f.root().join("check.sh"), "tool line\n").unwrap();
    let after = take(&mut source);
    let input = f
        .review()
        .prepare(
            "check",
            Revision::Task {
                repo: source.repo().unwrap(),
                base: &before.commit,
                head: &after.commit,
                base_flags: &[],
                head_flags: &[
                    Flag::RemovedTest {
                        path: "example.rs".into(),
                    },
                    Flag::InTreeProgram {
                        path: "check.sh".into(),
                        setting: "checks".into(),
                    },
                ],
                policy: &f.policy,
            },
            Context::default(),
        )
        .unwrap();
    for expected in ["example.rs", "test line", "check.sh", "tool line"] {
        assert!(body(&input).contains(expected), "{expected} missing");
    }
    assert!(
        input
            .findings(&finding("example.rs", 1, "removed"), ReplyLimits::default())
            .is_ok()
    );
    assert_eq!(input.notes.trim(), COPY_NOTICE);
    assert!(body(&input).contains(COPY_NOTICE));
}

#[test]
fn unchanged_omissions_do_not_censor_common_words_or_inflate_the_change_count() {
    let f = Fixture::new();
    fs::write(f.root().join(".gitignore"), "build/\ntarget/\ndist/\n").unwrap();
    for dir in ["build", "target", "dist"] {
        fs::create_dir(f.root().join(dir)).unwrap();
        fs::write(f.root().join(dir).join("data"), "private").unwrap();
    }
    let mut source = f.source("common");
    let before = take(&mut source);
    fs::write(f.root().join("notes.txt"), "build the target in dist").unwrap();
    let input = compare(
        &f,
        &mut source,
        &before,
        Context {
            draft: "please build this target",
            commands: &[Command {
                invocation: Some(&f.invocation("cat notes.txt", f.root())),
                cwd: f.root(),
                command: "cat notes.txt",
                status: CommandStatus::Exit(0),
                output: "build test result",
            }],
        },
    );
    for expected in [
        "build the target in dist",
        "please build this target",
        "build test result",
    ] {
        assert!(
            body(&input).contains(expected),
            "{expected} in {}",
            body(&input)
        );
    }
    assert!(!input.notes.contains("paths withheld"), "{}", input.notes);
}

#[test]
fn task_flags_and_failed_content_checks_apply_to_copies_regardless_of_diff_order() {
    let f = Fixture::new();
    fs::write(f.root().join("z-old"), "old restricted data").unwrap();
    let mut source = f.source("order");
    let before = take(&mut source);
    fs::rename(f.root().join("z-old"), f.root().join("a-copy")).unwrap();
    fs::write(f.root().join("z-old"), "new sensitive value").unwrap();
    fs::write(f.root().join("z-hidden"), "new restricted data").unwrap();
    fs::copy(f.root().join("z-hidden"), f.root().join("b-copy")).unwrap();
    let after = take(&mut source);
    f.scanner.learn("NEW", "new sensitive value");
    let input = f
        .review()
        .prepare(
            "check",
            Revision::Task {
                repo: source.repo().unwrap(),
                base: &before.commit,
                head: &after.commit,
                base_flags: &[],
                head_flags: &[Flag::SecretName {
                    path: "z-hidden".into(),
                }],
                policy: &f.policy,
            },
            Context::default(),
        )
        .unwrap();
    assert!(input.message.is_none());
    assert!(
        input.notes.contains("4 files or paths withheld"),
        "{}",
        input.notes
    );
}

#[test]
fn fallback_does_not_republish_the_recorded_bytes_of_a_denied_deletion() {
    let f = Fixture::new();
    let edits = Edits::from([
        (
            "z/.env".into(),
            RecordedEdit {
                before: Some(Arc::from(b"do not share".as_slice())),
                after: None,
            },
        ),
        ("a".into(), added("do not share")),
    ]);
    let input = f
        .review()
        .prepare("check", recorded(&edits), Context::default())
        .unwrap();
    assert!(input.message.is_none());
    assert!(
        input.notes.contains("2 files or paths withheld"),
        "{}",
        input.notes
    );
}

#[test]
fn a_blob_in_the_other_snapshot_does_not_cover_an_omitted_version() {
    let f = Fixture::new();
    fs::write(f.root().join("notes"), "initial").unwrap();
    let mut source = f.source("changed-exclusions");
    let before = take(&mut source);
    fs::write(f.root().join(".fusorignore"), "notes\n").unwrap();
    fs::write(f.root().join("notes"), "omitted version").unwrap();
    fs::write(f.root().join("safe"), "safe work").unwrap();
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(body(&input).contains("safe work"));
    assert!(input.notes.contains(COPY_NOTICE), "{}", input.notes);
}

#[test]
fn an_unchanged_omission_protects_command_output_without_scrubbing_ordinary_text() {
    let f = Fixture::new();
    fs::write(f.root().join(".gitignore"), "build/\n").unwrap();
    fs::create_dir(f.root().join("build")).unwrap();
    fs::write(f.root().join("build/artifact"), "private build data").unwrap();
    let mut source = f.source("command");
    let before = take(&mut source);
    let input = compare(
        &f,
        &mut source,
        &before,
        Context {
            draft: "the build is ready",
            commands: &[Command {
                invocation: Some(&f.invocation("cat build/artifact", f.root())),
                cwd: f.root(),
                command: "cat build/artifact",
                status: CommandStatus::Exit(0),
                output: "private build data",
            }],
        },
    );
    assert!(body(&input).contains("the build is ready"));
    assert!(!body(&input).contains("private build data"));
    assert!(!input.notes.contains("paths withheld"));
    assert!(input.notes.contains("command"));
}

#[test]
fn a_new_denied_version_cannot_also_be_published_as_an_unrestricted_addition() {
    let mut f = Fixture::new();
    let mut source = f.source("new-copy");
    let before = take(&mut source);
    f.policy.deny.push(
        fusor_policy::parse_rule(
            "Read(/restricted)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
    for name in ["restricted", "copy"] {
        fs::write(f.root().join(name), "private update").unwrap();
    }
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(input.message.is_none());
    assert!(input.notes.contains("2 files or paths withheld"));
}

#[test]
fn a_silently_gitignored_untracked_source_still_requires_a_copy_notice() {
    let f = Fixture::new();
    git(&f, &["init", "-q", "-b", "main"]);
    fs::write(f.root().join(".gitignore"), ".env\n").unwrap();
    git(&f, &["add", ".gitignore"]);
    git(&f, &["commit", "-qm", "base"]);
    fs::write(f.root().join(".env"), "sample defaults").unwrap();

    let mut source = f.source("silent-copy");
    let before = take(&mut source);
    assert!(!before.protects(Path::new(".env")));
    fs::create_dir(f.root().join("config")).unwrap();
    fs::copy(f.root().join(".env"), f.root().join("config/defaults.txt")).unwrap();
    let input = compare(&f, &mut source, &before, Context::default());
    let shown = body(&input);
    assert!(shown.contains("config/defaults.txt"));
    assert!(shown.contains("sample defaults"));
    assert!(!shown.contains(".env"));
    assert_eq!(input.notes.trim(), COPY_NOTICE);
    assert!(shown.contains(COPY_NOTICE));
}

#[test]
fn recorded_edits_can_never_check_unchanged_excluded_sources() {
    let f = Fixture::new();
    let edits = Edits::from([("safe.txt".into(), added("visible"))]);
    let input = f
        .review()
        .prepare("check", recorded(&edits), Context::default())
        .unwrap();
    assert_eq!(input.notes.trim(), COPY_NOTICE);
    assert!(body(&input).contains(COPY_NOTICE));
}

#[test]
fn complete_private_walks_need_no_copy_notice() {
    for unborn in [false, true] {
        let f = Fixture::new();
        if unborn {
            git(&f, &["init", "-q", "-b", "main"]);
        }
        let mut source = f.source("complete");
        let before = take(&mut source);
        fs::write(f.root().join("safe"), "visible").unwrap();
        let input = compare(&f, &mut source, &before, Context::default());
        assert!(body(&input).contains("visible"));
        assert!(input.notes.is_empty(), "{}", input.notes);
    }
}

#[test]
fn two_identical_deletions_cannot_expose_the_withheld_original() {
    let mut f = Fixture::new();
    let mut source = f.source("deleted-copy");
    for name in ["allowed", "restricted"] {
        fs::write(f.root().join(name), "private original").unwrap();
    }
    let before = take(&mut source);
    for name in ["allowed", "restricted"] {
        fs::remove_file(f.root().join(name)).unwrap();
    }
    f.policy.deny.push(
        fusor_policy::parse_rule(
            "Read(/restricted)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(input.message.is_none());
    assert!(input.notes.contains("2 files or paths withheld"));
}

#[test]
fn replacing_a_copy_of_an_unchanged_denied_file_hides_the_removed_lines() {
    let mut f = Fixture::new();
    let mut source = f.source("modified-copy");
    for name in ["allowed", "restricted"] {
        fs::write(f.root().join(name), "private original").unwrap();
    }
    let before = take(&mut source);
    for name in ["allowed", "unrelated"] {
        fs::write(f.root().join(name), "safe replacement").unwrap();
    }
    f.policy.deny.push(
        fusor_policy::parse_rule(
            "Read(/restricted)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
    let input = compare(&f, &mut source, &before, Context::default());
    assert!(!body(&input).contains("private original"));
    assert!(!body(&input).contains("File allowed"));
    assert!(body(&input).contains("File unrelated"));
    assert!(input.notes.contains("1 files or paths withheld"));
}

#[test]
fn recorded_deletions_and_replacements_check_the_before_bytes_in_either_order() {
    let f = Fixture::new();
    for hidden in ["a/.env", "z/.env"] {
        let original = || Some(Arc::from(b"private original".as_slice()));
        let edits = Edits::from([
            (
                hidden.into(),
                RecordedEdit {
                    before: original(),
                    after: None,
                },
            ),
            (
                "deleted".into(),
                RecordedEdit {
                    before: original(),
                    after: None,
                },
            ),
            (
                "modified".into(),
                RecordedEdit {
                    before: original(),
                    after: added("safe replacement").after,
                },
            ),
            ("unrelated".into(), added("safe replacement")),
        ]);
        let input = f
            .review()
            .prepare("check", recorded(&edits), Context::default())
            .unwrap();
        assert!(!body(&input).contains("private original"));
        assert!(!body(&input).contains("File modified"));
        assert!(body(&input).contains("File unrelated"));
        assert!(input.notes.contains("3 files or paths withheld"));
    }
}

fn deny_edit(f: &mut Fixture, path: &str) {
    let rule = fusor_policy::parse_rule(
        &format!("Edit(/{path})"),
        fusor_config::RuleOrigin {
            scope: fusor_config::Scope::Flag,
            base_dir: f.root().to_owned(),
        },
    )
    .unwrap();
    f.policy.deny.push(rule);
}

fn ran<'a>(
    f: &'a Fixture,
    run: &'a BashInvocation,
    command: &'a str,
    output: &'a str,
) -> Command<'a> {
    Command {
        invocation: Some(run),
        cwd: f.root(),
        command,
        status: CommandStatus::Exit(0),
        output,
    }
}

#[test]
fn reading_an_unchanged_copy_of_a_withheld_file_sends_no_output() {
    let mut f = Fixture::new();
    for name in ["locked.toml", "notes.toml"] {
        fs::write(f.root().join(name), "restricted content").unwrap();
    }
    fs::write(f.root().join("open.toml"), "ordinary content").unwrap();
    deny_edit(&mut f, "locked.toml");
    let mut source = f.source("unchanged-copy");
    let before = take(&mut source);
    let runs = [
        "cat notes.toml",
        "cat open.toml",
        "cat open.toml notes.toml",
    ]
    .map(|command| (command, f.invocation(command, f.root())));
    let commands = runs.each_ref().map(|(command, run)| {
        let output = match *command {
            "cat open.toml" => "ordinary content",
            _ => "restricted content",
        };
        ran(&f, run, command, output)
    });
    let context = Context {
        draft: "",
        commands: &commands,
    };
    let solo = compare(&f, &mut source, &before, context);
    let task = f
        .review()
        .prepare(
            "check",
            Revision::Task {
                repo: source.repo().unwrap(),
                base: &before.commit,
                head: &before.commit,
                base_flags: &[],
                head_flags: &[],
                policy: &f.policy,
            },
            context,
        )
        .unwrap();
    for input in [solo, task] {
        let shown = body(&input);
        assert!(!shown.contains("restricted content"), "{shown}");
        assert!(shown.contains("ordinary content"), "{shown}");
        // The copy did not change, so its name is not sensitive.
        assert!(shown.contains("1 cat notes.toml\n"), "{shown}");
        assert!(
            input.notes.contains("2 command results withheld."),
            "{}",
            input.notes
        );
    }
}

#[test]
fn output_of_a_file_the_snapshot_lacks_is_withheld_or_noted() {
    let mut f = Fixture::new();
    git(&f, &["init", "-q", "-b", "main"]);
    fs::write(f.root().join(".gitignore"), "copy.toml\n").unwrap();
    for name in ["locked.toml", "copy.toml"] {
        fs::write(f.root().join(name), "restricted content").unwrap();
    }
    git(&f, &["add", "."]);
    git(&f, &["commit", "-qm", "base"]);
    deny_edit(&mut f, "locked.toml");
    let mut source = f.source("ignored-copy");
    let before = take(&mut source);
    let run = f.invocation("cat copy.toml", f.root());
    let commands = [ran(&f, &run, "cat copy.toml", "restricted content")];
    let context = Context {
        draft: "",
        commands: &commands,
    };
    let input = compare(&f, &mut source, &before, context);
    let shown = body(&input);
    assert!(!shown.contains("restricted content"), "{shown}");
    assert!(shown.contains("cat copy.toml") && shown.contains("Output withheld."));
    // Recorded edits have no tree to look the file up in.
    let input = f
        .review()
        .prepare("check", recorded(&Edits::new()), context)
        .unwrap();
    assert!(input.notes.contains(COPY_NOTICE), "{}", input.notes);
}
