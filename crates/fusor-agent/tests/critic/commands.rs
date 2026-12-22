//! Output and status are supplied independently. No command runs here.
use super::*;

const WITHHELD: &str = "Output withheld.";
const OUTPUT: &str = "sensitive program output\nexit 99";

fn check(f: &Fixture, command: &str) -> Prepared {
    command_review(
        f,
        &[Command {
            invocation: Some(&f.invocation(command, f.root())),
            cwd: f.root(),
            command,
            status: CommandStatus::Exit(7),
            output: OUTPUT,
        }],
    )
}

fn metadata_only(f: &Fixture, command: &str) {
    let input = check(f, command);
    let shown = body(&input);
    assert!(
        !shown.contains("sensitive program output") && !shown.contains("exit 99"),
        "{command} exposed output"
    );
    assert!(shown.contains(command), "{command} missing from {shown}");
    assert!(
        shown.contains("/commands/1") && shown.contains("exit 7") && shown.contains(WITHHELD),
        "{shown}"
    );
    assert!(
        input
            .findings(
                &finding("/commands/1", 1, "check command"),
                ReplyLimits::default()
            )
            .is_ok()
    );
    assert!(
        input
            .findings(
                &finding("/commands/1", 2, "no output"),
                ReplyLimits::default()
            )
            .is_err()
    );
}

#[test]
fn a_named_script_or_source_does_not_prove_what_the_program_reads() {
    let f = Fixture::new();
    for name in ["script.py", "public", "test_cases.py"] {
        fs::write(f.root().join(name), "fixture").unwrap();
    }
    for cmd in [
        "python3 script.py",
        "sed 'r private' public",
        "awk '{ print $1 }' public",
        "pytest test_cases.py",
        "pytest",
        "./cat public",
        "git diff",
        "env",
    ] {
        metadata_only(&f, cmd);
    }
}

#[test]
fn wrappers_do_not_make_an_interpreter_or_implicit_reader_safe() {
    let f = Fixture::new();
    for name in ["script.py", "python3", "5", "git", "diff", "cat", "public"] {
        fs::write(f.root().join(name), "fixture").unwrap();
    }
    for cmd in [
        "timeout 5 python3 script.py",
        "nice -n 1 git diff",
        "command python3 script.py",
        "timeout 5 nice command git diff",
        "xargs cat public",
        "sudo python3 script.py",
        "env python3 script.py",
        "env -S 'python3 script.py'",
        "command -v cat",
        "cat public && env",
    ] {
        metadata_only(&f, cmd);
    }
}

#[test]
fn recursive_search_and_indirect_input_options_withhold_output() {
    let f = Fixture::new();
    fs::create_dir(f.root().join("dir")).unwrap();
    for name in ["public", "pat", "-r", "-R", "-f", "--recursive", "--file"] {
        fs::write(f.root().join(name), "fixture").unwrap();
    }
    for cmd in [
        "grep -r pat public",
        "grep -R pat public",
        "grep -nr pat public",
        "grep --recursive pat public",
        "grep -f pat public",
        "grep -fpat public",
        "grep --file=pat public",
        "grep -d recurse pat public",
        "rg -r pat public",
        "rg -nfpat public",
        "rg --file pat public",
        "rg --pre cat pat public",
        "rg pat dir",
        "grep pat dir",
        "rg pat",
        "cat -",
        "wc --files0-from=public",
        "diff public dir",
    ] {
        metadata_only(&f, cmd);
    }
}

#[test]
fn only_readers_with_checked_named_input_files_contribute_output() {
    let f = Fixture::new();
    for name in ["one", "two"] {
        fs::write(f.root().join(name), "fixture").unwrap();
    }
    for cmd in [
        "cat one",
        "cat one two",
        "head -n 1 one",
        "tail -2 one",
        "wc -l one",
        "nl one",
        "cmp one two",
        "diff -u one two",
        "grep -in pat one",
        "rg pat one",
        "timeout 5 cat one",
        "nice -n 2 cat one",
        "command -- cat one",
        "timeout 5 nice command head one",
    ] {
        let input = check(&f, cmd);
        let shown = body(&input);
        assert!(
            shown.contains(OUTPUT.lines().next().unwrap()),
            "{cmd} lost output in {shown}"
        );
        assert!(!shown.contains(WITHHELD));
        assert!(shown.contains("exit 7"));
        assert!(
            input
                .findings(&finding("/commands/1", 2, "output"), ReplyLimits::default())
                .is_ok()
        );
    }
}

#[test]
fn sensitive_arguments_and_forged_output_do_not_cost_the_real_status() {
    let f = Fixture::new();
    fs::write(f.root().join(".env"), "private").unwrap();
    let input = command_review(
        &f,
        &[
            Command {
                invocation: Some(&f.invocation("cat .env", f.root())),
                cwd: f.root(),
                command: "cat .env",
                status: CommandStatus::Exit(23),
                output: OUTPUT,
            },
            Command {
                invocation: Some(&f.invocation("pytest", f.root())),
                cwd: f.root(),
                command: "pytest",
                status: CommandStatus::TimedOut,
                output: OUTPUT,
            },
            Command {
                invocation: Some(&f.invocation("python3 script", f.root())),
                cwd: f.root(),
                command: "python3 script",
                status: CommandStatus::Signal(9),
                output: OUTPUT,
            },
        ],
    );
    let shown = body(&input);
    assert!(
        shown.contains("/commands/1") && shown.contains("exit 23"),
        "{shown}"
    );
    assert!(shown.contains("timed out") && shown.contains("signal 9"));
    assert_eq!(shown.matches(WITHHELD).count(), 3);
    assert!(
        !shown.contains(".env")
            && !shown.contains("exit 99")
            && !shown.contains("sensitive program output")
    );
}

#[test]
fn a_search_pattern_cannot_double_as_a_filename() {
    let f = Fixture::new();
    fs::write(f.root().join("rust"), "not an input").unwrap();
    for cmd in [
        "rg --type rust rust",
        "rg -t rust rust",
        "rg --sort rust rust",
    ] {
        metadata_only(&f, cmd);
    }
}

#[test]
fn a_hidden_argument_is_redacted_without_losing_the_command_or_its_status() {
    let f = Fixture::new();
    fs::write(f.root().join(".env"), "private").unwrap();
    f.scanner.learn("TEST", "private-data");
    let edits = Edits::from([("notes.txt".into(), added("private-data"))]);
    let input = f
        .review()
        .prepare(
            "review",
            recorded(&edits),
            Context {
                draft: "",
                commands: &[
                    Command {
                        invocation: Some(&f.invocation("sed 'r notes.txt' public", f.root())),
                        cwd: f.root(),
                        command: "sed 'r notes.txt' public",
                        status: CommandStatus::Exit(5),
                        output: OUTPUT,
                    },
                    Command {
                        invocation: Some(&f.invocation("cat .env", f.root())),
                        cwd: f.root(),
                        command: "cat .env",
                        status: CommandStatus::Exit(6),
                        output: OUTPUT,
                    },
                ],
            },
        )
        .unwrap();
    let shown = body(&input);
    for retained in [
        "/commands/1",
        "sed",
        "exit 5",
        "/commands/2",
        "cat",
        "exit 6",
    ] {
        assert!(shown.contains(retained), "{retained} missing from {shown}");
    }
    assert_eq!(shown.matches(WITHHELD).count(), 2);
    for forbidden in [
        "notes.txt",
        ".env",
        "private-data",
        "sensitive program output",
        "exit 99",
    ] {
        assert!(!shown.contains(forbidden), "{forbidden} in {shown}");
    }
}

#[test]
fn missing_invocation_record_withholds_output_but_keeps_the_command() {
    let f = Fixture::new();
    fs::write(f.root().join("public"), "new").unwrap();
    let input = command_review(
        &f,
        &[Command {
            invocation: None,
            cwd: f.root(),
            command: "cat public",
            status: CommandStatus::Exit(0),
            output: "unverified output",
        }],
    );
    assert!(!text(&input).contains("unverified output"));
    assert!(body(&input).contains(WITHHELD));
    assert!(body(&input).contains("cat public"));
    assert!(body(&input).contains("exit 0"));
    assert!(
        input
            .findings(
                &finding("/commands/1", 2, "omitted"),
                ReplyLimits::default()
            )
            .is_err()
    );
}

#[test]
fn replacing_a_link_after_cat_does_not_make_the_saved_output_safe() {
    let mut f = Fixture::new();
    let public = f.root().join("public");
    let private = f.root().join("private");
    fs::write(&private, "denied text").unwrap();
    std::os::unix::fs::symlink("private", &public).unwrap();
    f.policy.deny.push(
        fusor_policy::parse_rule(
            "Read(/private)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
    let invocation = f.invocation("cat public", f.root());
    let output = fs::read_to_string(&public).unwrap();
    fs::remove_file(&public).unwrap();
    fs::write(&public, "safe replacement").unwrap();
    let input = command_review(
        &f,
        &[Command {
            invocation: Some(&invocation),
            cwd: f.root(),
            command: "cat public",
            status: CommandStatus::Exit(0),
            output: &output,
        }],
    );
    assert!(!text(&input).contains("denied text"));
    assert!(body(&input).contains(WITHHELD));
}

fn saved_cat(f: &Fixture, invocation: &BashInvocation) -> Prepared {
    command_review(
        f,
        &[Command {
            cwd: f.root(),
            command: "cat public",
            status: CommandStatus::Exit(0),
            output: "original contents",
            invocation: Some(invocation),
        }],
    )
}

#[test]
fn only_the_same_allowed_regular_file_can_supply_saved_output() {
    let f = Fixture::new();
    let file = f.root().join("public");
    fs::write(&file, "original contents").unwrap();
    let invocation = f.invocation("cat public", f.root());
    let input = saved_cat(&f, &invocation);
    assert!(body(&input).contains("original contents"));
    assert!(!body(&input).contains(WITHHELD));

    // Same name, contents and length, different inode.
    fs::rename(&file, f.root().join("old")).unwrap();
    fs::write(&file, "original contents").unwrap();
    let replaced = saved_cat(&f, &invocation);
    assert!(body(&replaced).contains(WITHHELD));
    assert!(!body(&replaced).contains("original contents"));

    let again = f.invocation("cat public", f.root());
    fs::write(&file, "longer new contents").unwrap();
    assert!(!body(&saved_cat(&f, &again)).contains("original contents"));
}

#[test]
fn both_invocation_and_current_policy_must_allow_the_same_file() {
    let mut f = Fixture::new();
    fs::write(f.root().join("public"), "original contents").unwrap();
    let first = f.invocation("cat public", f.root());
    for rule in ["Read(/public)", "Edit(/public)"] {
        f.policy.deny.push(
            fusor_policy::parse_rule(
                rule,
                fusor_config::RuleOrigin {
                    scope: fusor_config::Scope::Flag,
                    base_dir: f.root().to_owned(),
                },
            )
            .unwrap(),
        );
        let denied = f.invocation("cat public", f.root());
        assert!(!body(&saved_cat(&f, &first)).contains("original contents"));
        f.policy.deny.clear();
        let input = saved_cat(&f, &denied);
        assert!(body(&input).contains(WITHHELD));
        assert!(!body(&input).contains("original contents"));
    }
    let ignore = f.root().join(".fusorignore");
    fs::write(&ignore, "public\n").unwrap();
    let ignored = f.invocation("cat public", f.root());
    fs::remove_file(ignore).unwrap();
    assert!(!body(&saved_cat(&f, &ignored)).contains("original contents"));
}

#[test]
fn a_link_at_run_time_cannot_qualify_even_if_replaced_by_the_same_inode() {
    let f = Fixture::new();
    fs::create_dir(f.root().join("real")).unwrap();
    fs::write(f.root().join("real/item"), "not a public result").unwrap();
    std::os::unix::fs::symlink("real", f.root().join("via")).unwrap();
    let cmd = "cat via/item";
    let invocation = f.invocation(cmd, f.root());
    fs::remove_file(f.root().join("via")).unwrap();
    fs::rename(f.root().join("real"), f.root().join("via")).unwrap();
    let input = command_review(
        &f,
        &[Command {
            cwd: f.root(),
            command: cmd,
            status: CommandStatus::Exit(0),
            output: "not a public result",
            invocation: Some(&invocation),
        }],
    );
    assert!(!body(&input).contains("not a public result"));
    assert!(body(&input).contains(WITHHELD));
}

#[test]
fn one_missing_or_retimed_operand_withholds_the_whole_result() {
    let f = Fixture::new();
    let cmd = "cat first second";
    fs::write(f.root().join("first"), "first").unwrap();
    let missing = f.invocation(cmd, f.root());
    let second = f.root().join("second");
    fs::write(&second, "second").unwrap();
    let unchanged = f.invocation(cmd, f.root());
    let visible = |invocation: &BashInvocation| {
        let input = command_review(
            &f,
            &[Command {
                cwd: f.root(),
                command: cmd,
                status: CommandStatus::Exit(0),
                output: "combined result",
                invocation: Some(invocation),
            }],
        );
        text(&input).contains("combined result")
    };
    assert!(!visible(&missing));
    assert!(visible(&unchanged));
    fs::File::options()
        .write(true)
        .open(second)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    assert!(!visible(&unchanged));
}

#[test]
fn a_gate_can_never_use_reader_output_even_with_a_matching_operand_record() {
    let f = Fixture::new();
    fs::write(f.root().join("input"), OUTPUT).unwrap();
    let command = "cat input";
    let invocation = f.invocation(command, f.root());
    let input = command_review(
        &f,
        &[Command {
            invocation: Some(&invocation),
            cwd: f.root(),
            command,
            status: CommandStatus::Gate(fusor_protocol::task::CheckOutcome::Pass),
            output: OUTPUT,
        }],
    );
    assert!(body(&input).contains(command));
    assert!(body(&input).contains("gate passed") && body(&input).contains("Output withheld"));
    assert!(!body(&input).contains("sensitive program output"));
}

#[test]
fn every_gate_outcome_reaches_the_critic_beside_its_own_command() {
    use fusor_protocol::task::CheckOutcome::*;
    let f = Fixture::new();
    let outcomes = [
        (Pass, "gate passed (exit 0)"),
        (Fail, "gate failed"),
        (Timeout, "gate timed out"),
        (Infra, "gate infrastructure error"),
        (Flaky, "gate flaky"),
    ];
    let commands = outcomes.map(|(outcome, _)| Command {
        invocation: None,
        cwd: f.root(),
        command: "make check",
        status: CommandStatus::Gate(outcome),
        output: OUTPUT,
    });
    let input = command_review(&f, &commands);
    for (i, (_, label)) in outcomes.iter().enumerate() {
        let title = format!("/commands/{}\nOutput withheld.\n{label}\n", i + 1);
        assert!(body(&input).contains(&title), "{}", body(&input));
    }
    assert!(!body(&input).contains("sensitive program output"));
}

/// The lines of one command as the critic sees them, for a request and for a
/// takeover, with the notes of each.
fn shown(f: &Fixture, command: &str) -> [(String, String); 2] {
    let mut source = f.source("names");
    let snapshot = source.take(Caps::default(), |_| true).unwrap();
    let revisions = [
        recorded(&Edits::new()),
        Revision::Task {
            repo: source.repo().unwrap(),
            base: &snapshot.commit,
            head: &snapshot.commit,
            base_flags: &[],
            head_flags: &[],
            policy: &f.policy,
        },
    ]
    .map(|revision| {
        let commands = [Command {
            invocation: Some(&f.invocation(command, f.root())),
            cwd: f.root(),
            command,
            status: CommandStatus::Exit(7),
            output: OUTPUT,
        }];
        let context = Context {
            draft: "",
            commands: &commands,
        };
        let input = f.review().prepare("check", revision, context).unwrap();
        let body = body(&input);
        assert!(!body.contains("sensitive program output"), "{body}");
        assert!(body.contains("exit 7"), "{body}");
        let rows = body.split_once("@@\n").map_or("", |(_, rows)| rows);
        let rows: Vec<_> = (rows.lines())
            .zip(1..=command.lines().count())
            .map(|(row, n)| row.strip_prefix(&format!("{n} ")).unwrap_or(row))
            .collect();
        (rows.join("\n"), input.notes)
    });
    drop(source);
    revisions
}

fn lock(f: &mut Fixture, path: &str) {
    f.policy.deny.push(
        fusor_policy::parse_rule(
            &format!("Edit(/{path})"),
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::Flag,
                base_dir: f.root().to_owned(),
            },
        )
        .unwrap(),
    );
}

#[test]
fn words_that_name_no_withheld_file_are_never_hidden() {
    let mut f = Fixture::new();
    let made = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(f.root())
        .status();
    assert!(made.unwrap().success());
    fs::write(f.root().join(".fusorignore"), "build/\nlocked.toml\n").unwrap();
    for dir in ["build", "sub", "bin"] {
        fs::create_dir(f.root().join(dir)).unwrap();
    }
    for name in [
        "build/out",
        "locked.toml",
        "sub/locked.toml.bak",
        "sub/open",
    ] {
        fs::write(f.root().join(name), "text").unwrap();
    }
    // A tool outside the project, reached by a link as in a virtual environment.
    fs::write(f.paths.home.join("python3"), "tool").unwrap();
    std::os::unix::fs::symlink(f.paths.home.join("python3"), f.root().join("bin/python")).unwrap();
    lock(&mut f, "HEAD");
    lock(&mut f, "head");
    let long = format!("git commit -m \"{}\"", "word ".repeat(80));
    let unbroken = format!("git commit -m \"{}\"", "x".repeat(400));
    for command in [
        "git diff HEAD | head -5",
        "git rev-parse HEAD && cargo test",
        "git push origin HEAD",
        "git --git-dir=.git --work-tree=. diff HEAD",
        "cargo test -p foo head",
        &long,
        &unbroken,
        "git commit -m \"fix: keep HEAD\n\nIt drops head, build and data.\n- one\"",
        "npm run build",
        "ls sub/locked.toml.bak",
        "bin/python -m pytest",
        "diff <(git show HEAD:sub/open) sub/open",
        "cat missing LOCKED",
    ] {
        for (line, notes) in shown(&f, command) {
            assert_eq!(line, command);
            assert!(!notes.contains("Some text in"), "{command}: {notes}");
        }
    }
}

#[test]
fn an_operand_that_names_a_withheld_file_is_hidden() {
    let mut f = Fixture::new();
    for name in ["locked.toml", "Bob's plan.txt", "sub/inner.toml"] {
        lock(&mut f, name);
    }
    fs::write(f.root().join(".fusorignore"), "Secret plan.docx\nkept/\n").unwrap();
    for dir in ["sub", "kept"] {
        fs::create_dir(f.root().join(dir)).unwrap();
    }
    for name in [
        "locked.toml",
        "Bob's plan.txt",
        "Secret plan.docx",
        "sub/inner.toml",
        "kept/plan",
        "open",
        ".env",
    ] {
        fs::write(f.root().join(name), "text").unwrap();
    }
    std::os::unix::fs::symlink("locked.toml", f.root().join("alias")).unwrap();
    fs::create_dir(f.paths.home.join(".ssh")).unwrap();
    fs::write(f.paths.home.join(".ssh/id_rsa"), "key").unwrap();
    let full = format!("cat {}/locked.toml", f.root().display());
    for (command, expected) in [
        ("cat locked.toml", "cat [withheld]"),
        ("cat \"Bob's plan.txt\"", "cat \"[withheld]\""),
        (
            "git add \"Secret plan.docx\" open",
            "git add \"[withheld]\" open",
        ),
        ("echo x > locked.toml", "echo x > [withheld]"),
        ("echo x > alias", "echo x > [withheld]"),
        ("cat kept/plan .env", "cat [withheld] [withheld]"),
        ("cat ~/.ssh/id_rsa", "cat [withheld]"),
        ("cat $HOME/.ssh/id_rsa", "cat [withheld]"),
        ("cat sub/../locked.toml open", "cat [withheld] open"),
        ("cd sub && cat inner.toml", "cd sub && cat [withheld]"),
        (&full, "cat [withheld]"),
        // Every other word that repeats the name, but not a longer word.
        (
            "cat locked.toml && echo locked.toml my-locked.toml locked.toml.bak",
            "cat [withheld] && echo [withheld] my-locked.toml locked.toml.bak",
        ),
    ] {
        for (line, notes) in shown(&f, command) {
            assert_eq!(line, expected);
            assert!(notes.contains("Some text in"), "{command}: {notes}");
        }
    }
    // Quotes or an escape spell the name, so only the program is sent.
    for command in ["cat lock\"ed\".toml", "cat Secret\\ plan.docx"] {
        for (line, _) in shown(&f, command) {
            assert_eq!(line, "", "{command}");
        }
    }
    // The accepted limit: a name that is no operand stays.
    for command in [
        "git commit -m 'Update locked.toml'",
        "git show HEAD:locked.toml",
        "python3 -c \"print(open('locked.toml').read())\"",
        "diff <(cat locked.toml) open",
    ] {
        for (line, _) in shown(&f, command) {
            assert_eq!(line, command);
        }
    }
}

#[test]
fn the_name_of_a_changed_withheld_file_is_hidden_in_any_command_line() {
    let mut f = Fixture::new();
    lock(&mut f, "sub/a.txt");
    // The request removed the file, so no operand finds it.
    let edits = Edits::from([(
        "sub/a.txt".into(),
        RecordedEdit {
            before: Some(Arc::from(&b"text"[..])),
            after: None,
        },
    )]);
    for (command, expected) in [
        ("rm sub/a.txt", "rm [withheld]"),
        (
            "git commit -m 'drop a.txt'",
            "git commit -m 'drop [withheld]'",
        ),
        // These two cannot be parsed.
        (
            "diff <(git show HEAD:sub/a.txt) open",
            "diff <(git show HEAD:[withheld]) open",
        ),
        ("echo ${X:-1}; cat 'a.txt", "echo ${X:-1}; cat '[withheld]"),
        (
            "git commit -m 'Drop a.txt.'",
            "git commit -m 'Drop [withheld].'",
        ),
        ("cat data.txt.bak a.txt.bak", "cat data.txt.bak a.txt.bak"),
        ("cat ba.txt a.txt-old A.TXT", "cat ba.txt a.txt-old A.TXT"),
        ("cd sub/a.txt/ && ls", "cd [withheld] && ls"),
        ("rm sub/a\".txt\"", "rm [arguments withheld]"),
    ] {
        let context = Context {
            draft: "",
            commands: &[Command {
                invocation: None,
                cwd: f.root(),
                command,
                status: CommandStatus::Exit(0),
                output: "",
            }],
        };
        let input = f
            .review()
            .prepare("check", recorded(&edits), context)
            .unwrap();
        let body = body(&input);
        assert!(body.contains(&format!("{expected}\n")), "{command}: {body}");
    }
}
