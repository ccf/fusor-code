//! A command's path operands as `evaluate` reads them (Ruling S42): resolved across `cd`,
//! each with how the command uses it, and the working directories it may run in.

use std::fs;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, PermissionSettings};
use fusor_policy::{Access, Operands, PermissionMode, Policy, ToolCall, evaluate, path_operands};
use fusor_protocol::Decision;
use fusor_protocol::task::Capabilities;
use serde_json::json;
use tempfile::TempDir;

/// A canonical scratch directory holding `home/` and a working directory `cwd/`.
struct Dirs {
    _dir: TempDir,
    base: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
}

fn dirs() -> Dirs {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let home = base.join("home");
    let cwd = base.join("cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    Dirs {
        _dir: dir,
        base,
        home,
        cwd,
    }
}

fn operands(d: &Dirs, command: &str) -> Operands {
    path_operands(command, &d.cwd, &d.home)
        .unwrap_or_else(|e| panic!("`{command}` should parse: {e}"))
}

/// The accesses `ops` lists for `path`, with whether each was literal.
fn uses(ops: &Operands, path: &Path) -> Vec<(Access, bool)> {
    ops.paths
        .iter()
        .filter(|o| o.path == path)
        .map(|o| (o.access, o.literal))
        .collect()
}

#[test]
fn operands_follow_cd() {
    let d = dirs();
    let ops = operands(&d, "cd /x && cat y");
    assert!(
        ops.cwds.contains(&PathBuf::from("/x")),
        "cwds: {:?}",
        ops.cwds
    );
    assert!(
        ops.cwds.contains(&d.cwd),
        "the starting directory stays possible"
    );
    assert_eq!(uses(&ops, Path::new("/x/y")), vec![(Access::Read, true)]);
    // A relative `cd` moves from the starting directory.
    let ops = operands(&d, "cd sub && cat z");
    assert!(
        ops.cwds.contains(&d.cwd.join("sub")),
        "cwds: {:?}",
        ops.cwds
    );
    assert_eq!(uses(&ops, &d.cwd.join("sub/z")), vec![(Access::Read, true)]);
    // `git -C DIR` runs git in DIR, and DIR is a working directory too.
    let ops = operands(&d, "git -C /repo status");
    assert!(
        ops.cwds.contains(&PathBuf::from("/repo")),
        "cwds: {:?}",
        ops.cwds
    );
}

#[test]
fn a_cd_in_a_loop_adds_every_directory_above() {
    let d = dirs();
    // A `cd` in a loop may run any number of times, so every directory above is a possible
    // working directory. No project root is known here, so even a `cd` to a fixed
    // directory under the starting one counts: the directories are never fewer than
    // `evaluate`'s for a project rooted anywhere.
    for command in [
        "while true; do cd ..; done".to_owned(),
        format!("while true; do cd {}/sub; done", d.cwd.display()),
    ] {
        let ops = operands(&d, &command);
        for dir in d.cwd.ancestors() {
            assert!(
                ops.cwds.iter().any(|c| c == dir),
                "`{command}`: cwds lacks {}: {:?}",
                dir.display(),
                ops.cwds
            );
        }
    }
}

#[test]
fn operands_classify_writes_by_position() {
    let d = dirs();
    let ops = operands(&d, "cp a b");
    assert!(
        uses(&ops, &d.cwd.join("b")).contains(&(Access::Write, true)),
        "{ops:?}"
    );
    let ops = operands(&d, "cat a > out");
    assert_eq!(uses(&ops, &d.cwd.join("a")), vec![(Access::Read, true)]);
    assert_eq!(uses(&ops, &d.cwd.join("out")), vec![(Access::Write, true)]);
    let ops = operands(&d, "sort < in");
    assert_eq!(uses(&ops, &d.cwd.join("in")), vec![(Access::Read, true)]);
    let ops = operands(&d, "sed -i s/a/b/ f");
    assert_eq!(uses(&ops, &d.cwd.join("f")), vec![(Access::Write, true)]);
    let ops = operands(&d, "rm -r gone");
    assert_eq!(uses(&ops, &d.cwd.join("gone")), vec![(Access::Write, true)]);
    let ops = operands(&d, "tee log");
    assert_eq!(uses(&ops, &d.cwd.join("log")), vec![(Access::Write, true)]);
    // A reader's operand is read, not written.
    let ops = operands(&d, "cat f");
    assert_eq!(uses(&ops, &d.cwd.join("f")), vec![(Access::Read, true)]);
}

#[test]
fn operands_mark_executed_programs() {
    let d = dirs();
    let ops = operands(&d, "./build.sh");
    assert_eq!(
        uses(&ops, &d.cwd.join("build.sh")),
        vec![(Access::Exec, true)]
    );
    let ops = operands(&d, "bash x.sh");
    assert_eq!(uses(&ops, &d.cwd.join("x.sh")), vec![(Access::Exec, true)]);
    let ops = operands(&d, "python3 t.py data.csv");
    assert_eq!(uses(&ops, &d.cwd.join("t.py")), vec![(Access::Exec, true)]);
    // The program's own arguments are not run.
    assert_eq!(
        uses(&ops, &d.cwd.join("data.csv")),
        vec![(Access::Read, true)]
    );
    // Past a wrapper and a runner, and through `source`.
    let ops = operands(&d, "nohup ./serve");
    assert_eq!(uses(&ops, &d.cwd.join("serve")), vec![(Access::Exec, true)]);
    let ops = operands(&d, "uv run python tool.py");
    assert_eq!(
        uses(&ops, &d.cwd.join("tool.py")),
        vec![(Access::Exec, true)]
    );
    let ops = operands(&d, "source env.sh");
    assert_eq!(
        uses(&ops, &d.cwd.join("env.sh")),
        vec![(Access::Exec, true)]
    );
    // After a `cd`, from where it moved.
    let ops = operands(&d, "cd /x && ./run.sh");
    assert!(uses(&ops, Path::new("/x/run.sh")).contains(&(Access::Exec, true)));
}

#[test]
fn an_option_value_ending_in_a_code_letter_is_not_code() {
    let d = dirs();
    // `-I` takes the rest of its word: the `e` in `include` and the `c` in `-Xc` are its
    // value, not an inline-code option, so the next word is still the script.
    for (command, script) in [
        ("perl -Iinclude t.pl", "t.pl"),
        ("perl -Ilib t.pl", "t.pl"),
        ("ruby -Icore t.rb", "t.rb"),
        ("python3 -Xc t.py", "t.py"),
        ("python3 -Wdefault:ignore:c t.py", "t.py"),
    ] {
        let ops = operands(&d, command);
        // `evaluate` may read more into the cluster (perl's `-i` in `-Iinclude` makes the
        // script a write too); the script must at least be run.
        assert!(
            uses(&ops, &d.cwd.join(script)).contains(&(Access::Exec, true)),
            "`{command}`: {ops:?}"
        );
    }
    // `evaluate` finds no program past lua's options, but the file is still listed.
    let ops = operands(&d, "lua -lmodule t.lua");
    assert!(!uses(&ops, &d.cwd.join("t.lua")).is_empty(), "{ops:?}");
    // A code letter before the value-taking letter is still code.
    let ops = operands(&d, "perl -eIprint f");
    assert!(
        !ops.paths
            .iter()
            .any(|o| o.path.to_string_lossy().contains("Iprint")),
        "{ops:?}"
    );
}

#[test]
fn operands_mark_run_time_words() {
    let d = dirs();
    let ops = operands(&d, "cat $X/y a");
    assert_eq!(
        uses(&ops, &d.cwd.join("$X/y")),
        vec![(Access::Read, false)],
        "{ops:?}"
    );
    assert_eq!(uses(&ops, &d.cwd.join("a")), vec![(Access::Read, true)]);
    let ops = operands(&d, "echo hi > $OUT");
    assert_eq!(
        uses(&ops, &d.cwd.join("$OUT")),
        vec![(Access::Write, false)]
    );
    let ops = operands(&d, "cat *.txt");
    assert_eq!(
        uses(&ops, &d.cwd.join("*.txt")),
        vec![(Access::Read, false)]
    );
    // Where the shell is cannot be known after `cd -`: a relative path is not literal,
    // an absolute one still is.
    let ops = operands(&d, "cd - && cat rel /abs/f");
    assert!(
        ops.paths
            .iter()
            .filter(|o| o.path.ends_with("rel"))
            .all(|o| !o.literal),
        "{ops:?}"
    );
    assert!(uses(&ops, Path::new("/abs/f")).contains(&(Access::Read, true)));
}

#[test]
fn operands_never_read_program_text() {
    let d = dirs();
    let cases = [
        ("sed s/a/b/ f", "s/a/b/"),
        ("sed -e s/x/y/ f", "s/x/y/"),
        ("awk '{print $1}' f", "print"),
        ("python3 -c 'print(1)'", "print"),
        ("python3 -Bc 'print(2)' f", "print"),
        ("python3 -c'print(5)' f", "print"),
        ("perl -e'print' f", "print"),
        ("perl -ne 'print' f", "print"),
        ("ruby -e 'puts 1' f", "puts"),
        ("node -e 'console.log(1)' f", "console"),
        ("php -r 'echo 1;' f", "echo 1"),
        ("lua -e 'print(3)' f", "print"),
        ("uv run python -c 'print(4)' f", "print"),
        ("bash -c 'cat /etc/hosts'", "cat /etc/hosts"),
        ("grep pattern f", "pattern"),
        ("echo some/where", "some/where"),
    ];
    for (command, text) in cases {
        let ops = operands(&d, command);
        assert!(
            !ops.paths
                .iter()
                .any(|o| o.path.to_string_lossy().contains(text)),
            "`{command}` lists its program text {text:?} as a path: {ops:?}"
        );
    }
    // The file operands after program text stay.
    let ops = operands(&d, "perl -ne 'print' f");
    assert!(uses(&ops, &d.cwd.join("f")).contains(&(Access::Read, true)));
    // A script handed to a shell is read as its own commands.
    let ops = operands(&d, "bash -c 'cat /etc/hosts'");
    assert!(uses(&ops, Path::new("/etc/hosts")).contains(&(Access::Read, true)));
}

/// What an outside-path ask names.
#[derive(Debug)]
enum Named {
    /// "`cmd` names PATH, outside the task directory".
    Path(PathBuf),
    /// "`cmd` runs in PATH, outside the task directory".
    Cwd(PathBuf),
    /// "`cmd` runs the program WORD, outside the task's work directory".
    Program(PathBuf),
}

fn outside_path(reason: &str) -> Option<Named> {
    if let Some(rest) = reason.strip_suffix(", outside the task's work directory") {
        let at = rest.rfind("` runs the program ")?;
        return Some(Named::Program(PathBuf::from(
            &rest[at + "` runs the program ".len()..],
        )));
    }
    let rest = reason.strip_suffix(", outside the task directory")?;
    if let Some(at) = rest.rfind("` names ") {
        return Some(Named::Path(PathBuf::from(&rest[at + "` names ".len()..])));
    }
    let at = rest.rfind("` runs in ")?;
    Some(Named::Cwd(PathBuf::from(&rest[at + "` runs in ".len()..])))
}

#[test]
fn operands_match_what_evaluate_checked() {
    let d = dirs();
    let task = d.base.join("state/tasks/s1/t1");
    let work = task.join("work");
    let elsewhere = d.base.join("elsewhere");
    let repo = d.base.join("repo");
    for dir in [
        &work,
        &elsewhere,
        &repo.join(".git"),
        &d.home.join(".fusor"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(work.join("f"), "x").unwrap();
    let paths = ConfigPaths {
        home: d.home.clone(),
        claude_dir: d.home.join(".claude"),
        fusor_dir: d.home.join(".fusor"),
        managed_dir: None,
        cwd: repo.clone(),
        project_root: repo.clone(),
        tasks_dir: d.base.join("state/tasks"),
    };
    let lead = Policy::from_settings(
        &PermissionSettings::default(),
        PermissionMode::Default,
        false,
        &repo,
        &d.home,
        &d.home.join(".fusor"),
    );
    let worker =
        Policy::for_worker(&lead, &task, &work, &paths, &repo, &Capabilities::default()).unwrap();
    let e = elsewhere.display();
    let commands = [
        format!("cat {e}/f"),
        format!("cat <{e}/in"),
        format!("cd {e} && cat g"),
        format!("cd {e}"),
        "cat ../../t2/work/f".to_owned(),
        "ls ../../../..".to_owned(),
        format!("cp f {e}/copy"),
        format!("./run.sh {e}/arg"),
        format!("bash {e}/x.sh"),
        format!("python3 -u {e}/t.py"),
        format!("perl -Iinclude {e}/t.pl"),
        format!("make -C{e}/build"),
        format!("diff --from-file={e}/a f"),
        format!("X={e}/v true"),
        format!("cd src && cat ../{}", "../../elsewhere/h"),
        format!("rg -n pat {e}/dir"),
        format!("tar -cf {e}/out.tar f"),
    ];
    for command in &commands {
        let decision = evaluate(
            &worker,
            &ToolCall {
                tool: "Bash",
                input: &json!({ "command": command }),
                cwd: &work,
            },
        );
        let reason = match &decision {
            Decision::Ask { reason, .. } | Decision::Deny { reason } => reason.clone(),
            Decision::Allow => panic!("`{command}` was allowed"),
        };
        let named = outside_path(&reason)
            .unwrap_or_else(|| panic!("`{command}` gave no outside-path ask: {reason}"));
        let ops = path_operands(command, &work, &d.home)
            .unwrap_or_else(|e| panic!("`{command}` should parse: {e}"));
        match named {
            Named::Cwd(dir) => assert!(
                ops.cwds.contains(&dir),
                "`{command}` runs in {}, which cwds does not list: {:?}",
                dir.display(),
                ops.cwds
            ),
            Named::Path(path) => assert!(
                ops.paths.iter().any(|o| o.path == path),
                "`{command}` names {}, which the operands do not list: {ops:?}",
                path.display()
            ),
            // The program is named as written; these are absolute.
            Named::Program(path) => assert!(
                ops.paths
                    .iter()
                    .any(|o| o.path == path && o.access == Access::Exec),
                "`{command}` runs {}, which the operands do not list as run: {ops:?}",
                path.display()
            ),
        }
    }
}
