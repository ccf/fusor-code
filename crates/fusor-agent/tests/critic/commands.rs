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
