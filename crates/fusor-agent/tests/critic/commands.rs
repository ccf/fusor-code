//! Output and status are supplied independently. No command runs here.
use super::*;

const WITHHELD: &str = "Output withheld: not a read-only command.";
const OUTPUT: &str = "sensitive program output\nexit 99";

fn check(f: &Fixture, command: &str) -> Prepared {
    command_review(
        f,
        &[Command {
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
                cwd: f.root(),
                command: "cat .env",
                status: CommandStatus::Exit(23),
                output: OUTPUT,
            },
            Command {
                cwd: f.root(),
                command: "pytest",
                status: CommandStatus::TimedOut,
                output: OUTPUT,
            },
            Command {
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
                        cwd: f.root(),
                        command: "sed 'r notes.txt' public",
                        status: CommandStatus::Exit(5),
                        output: OUTPUT,
                    },
                    Command {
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
