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

/// `path` is listed, as a path the command runs.
fn runs(ops: &Operands, path: &Path) -> bool {
    uses(ops, path).iter().any(|(a, _)| *a == Access::Exec)
}

#[test]
fn an_uncertain_option_lists_every_later_word_as_run() {
    let d = dirs();
    // Where an option may take a value, the program file cannot be told, so nothing after
    // it is read as program text and every word that may be the file is listed as run.
    // Each row is checked against the real interpreter where one is installed.
    for (command, script) in [
        // A value letter that ends its word takes the next word (`-c`, `-e`) as its value.
        ("python3 -X -c t.py", "t.py"),
        ("python3 -W -c t.py", "t.py"),
        // Where `evaluate` finds no program file to back the reading up.
        ("python3 -vX -c t.py", "t.py"),
        ("python3 -vW -c t.py", "t.py"),
        ("lua -l -e t.lua", "t.lua"),
        // `-I` takes the rest of its word or the next: `e` is its value, not `-e`.
        ("perl -Iinclude t.pl", "t.pl"),
        ("perl -I include t.pl", "t.pl"),
        ("perl -wIe t.pl", "t.pl"),
        ("ruby -wIe t.rb", "t.rb"),
        ("perl -i t.pl f", "t.pl"),
        // A digit may be a value (perl `-0`, `-l0`).
        ("perl -0e t.pl", "t.pl"),
        // ruby's `-E` names an encoding.
        ("ruby -E utf-8 t.rb", "t.rb"),
        // node takes no clusters, and an option it does not know may take a value.
        ("node -ie t.js", "t.js"),
        ("node --inspect t.js", "t.js"),
        // With `-i`, node runs the file after the `-e` code (found by the harness).
        ("node -i -e 1 t.js", "t.js"),
        ("node -e 1 -i t.js", "t.js"),
        // A runner whose options come first.
        ("uvx --with x python t.py", "t.py"),
        ("uv --quiet run python t.py", "t.py"),
        // A runner's command may be a file it runs (`uv run t.py`, `pipx run t.py`).
        ("uv run t.py", "t.py"),
        ("pipx run t.py", "t.py"),
        ("bun run t.ts", "t.ts"),
        ("deno run -A t.ts", "t.ts"),
        // A shell option that may take a value (ksh `-R FILE`, mksh `-T TTY`).
        ("ksh -R db t.sh", "t.sh"),
        ("bash -o errexit t.sh", "t.sh"),
        // Every interpreter `evaluate` knows, not only those with inline code.
        ("tclsh -encoding utf-8 t.tcl", "t.tcl"),
        ("tclsh8.6 t.tcl", "t.tcl"),
        // A file named inside the doubted option's own word, after `=` or glued on, runs
        // too (found against real node and ruby).
        ("node --require=./v t.js", "v"),
        ("node --import=./v t.js", "v"),
        ("ruby -r./v.rb t.rb", "v.rb"),
        // node's `-p`/`--print` before an option word takes no code, and node then runs
        // the file; `--print=CODE` runs it too (found by the round-3 harness).
        ("node -p -- t.js", "t.js"),
        ("node -p --no-warnings t.js", "t.js"),
        ("node --print --enable-source-maps t.js", "t.js"),
        ("node --print -i t.js", "t.js"),
        ("node --print=1 -- t.js", "t.js"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(script)), "`{command}`: {ops:?}");
    }
}

#[test]
fn a_certain_option_finds_the_program_file() {
    let d = dirs();
    // Options known to take no value: the first other word is the program file, even
    // where `evaluate` stops reading at an option it does not allow.
    for (command, script) in [
        ("perl -l t.pl", "t.pl"),
        ("perl -wnl t.pl", "t.pl"),
        ("ruby -d t.rb", "t.rb"),
        ("python3 -v t.py", "t.py"),
        ("bash -e x.sh", "x.sh"),
        ("python3 -- t.py", "t.py"),
        // `--` ends the options, and the next word is the program file (real perl runs it).
        ("perl -l -- t.pl", "t.pl"),
        // lua and expect run their file after the inline code.
        ("lua -e x=1 t.lua", "t.lua"),
        ("expect -c x t.exp", "t.exp"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(script)), "`{command}`: {ops:?}");
    }
    // The program's arguments are not run.
    let ops = operands(&d, "perl -l t.pl data");
    assert_eq!(uses(&ops, &d.cwd.join("data")), vec![(Access::Read, true)]);
    // After inline code, `--` ends the options but the next word is an argument.
    let ops = operands(&d, "perl -e 1 -- f");
    assert_eq!(uses(&ops, &d.cwd.join("f")), vec![(Access::Read, true)]);
}

#[test]
fn uncertain_inline_code_is_listed() {
    let d = dirs();
    // The text after a doubtful option is listed, as a word that may be run: a missed
    // program file would let a cached approval outlive a change to it (Ruling S7).
    for (command, text) in [
        ("perl -0ne 'print' f", "print"),
        ("perl -de 0", "0"),
        ("node -ie 'x' f", "x"),
        ("python3 -X -c 'y'", "y"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(text)), "`{command}`: {ops:?}");
    }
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
        ("perl -lne 'print' f", "print"),
        ("perl -lane 'print $F[0]' f", "print $F[0]"),
        ("perl -le 'print 1'", "print 1"),
        ("perl -lpe 's/a/b/' f", "s/a/b"),
        ("perl -wle'print 2' f", "print 2"),
        ("perl -E 'say 3' f", "say 3"),
        ("ruby -We 'puts 1' f", "puts 1"),
        ("ruby -lne 'puts 2' f", "puts 2"),
        ("python3 -Ec 'print(6)' f", "print(6)"),
        ("node -p 'x.y' f", "x.y"),
        ("node --eval='z.w' f", "z.w"),
        ("expect -c 'send hi' f", "send hi"),
        ("osascript -e 'beep 1'", "beep 1"),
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
        format!("python3 -X -c {e}/t.py"),
        format!("python3 -W -c {e}/t.py"),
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

#[test]
fn in_doubt_every_operand_is_run() {
    let d = dirs();
    // Where an interpreter's or runner's options are in doubt, no attempt is made to tell
    // which words run: every operand of that command is listed as run, a value glued
    // inside an option word or after `=` included, and the line's files are unresolved.
    for (command, listed) in [
        ("node --require=./v t.js data", &["v", "t.js", "data"][..]),
        ("node --import=./v t.js", &["v", "t.js"]),
        ("ruby -r./v.rb t.rb", &["v.rb", "t.rb"]),
        ("node -r ./v t.js data < in", &["v", "t.js", "data", "in"]),
        ("bash -o pipefail t.sh data", &["t.sh", "data"]),
        ("perl -0ne 'print' f", &["print", "f"]),
        ("uv --quiet run python t.py data", &["t.py", "data"]),
        ("deno run -A t.ts data", &["t.ts", "data"]),
    ] {
        let ops = operands(&d, command);
        for word in listed {
            assert!(
                runs(&ops, &d.cwd.join(word)),
                "`{command}`: {word}: {ops:?}"
            );
        }
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
    // A write target stays a write.
    let ops = operands(&d, "node -r ./v t.js > out");
    assert!(uses(&ops, &d.cwd.join("out")).contains(&(Access::Write, true)));
}

#[test]
fn a_file_the_parse_cannot_place_is_unresolved() {
    let d = dirs();
    // Each may run code from a file no operand names: a module or package found by name,
    // a script found on PATH, a program read from standard input, a lone `-`, an
    // environment the line changes, or a program word known only at run time.
    for command in [
        "python3 -m t",
        "python3 -I -m t",
        "perl -I. -Mv t.pl",
        "perl -mv t.pl",
        "ruby -rv t.rb",
        "node -r v t.js",
        "node --import=v t.js",
        "perl -S t.pl",
        "ruby -S t.rb",
        "source env.sh",
        ". env.sh",
        "uvx ruff",
        "uv tool run ruff",
        "pipx run black",
        "hatch run test",
        "uv run pytest",
        "bun run dev",
        "npx eslint .",
        "bunx tsc",
        "pnpx vitest",
        // A package manager's form of npx, as the policy's wrapper reading takes it.
        "npm exec eslint .",
        "npm exec -- eslint .",
        "npm exec --package=eslint -- eslint .",
        "npm x eslint .",
        "pnpm exec eslint .",
        "pnpm dlx eslint .",
        "pnpm x eslint .",
        "yarn exec eslint .",
        "yarn dlx eslint .",
        "bun x eslint .",
        "sudo npm exec eslint .",
        // With the package manager's own options or a workspace before the verb.
        "npm --prefix x exec eslint .",
        "pnpm --filter a exec eslint .",
        "pnpm -C a dlx eslint",
        "yarn workspace a exec eslint",
        // A package manager under any verb may run a project or package file no word
        // names (a package's command, a script, a lifecycle hook).
        "npm init foo",
        "npm create vite",
        "npm init @scope",
        "pnpm create foo",
        "yarn create foo",
        "yarn node t.js",
        "npm explore foo -- ./t.sh",
        "corepack pnpm dlx eslint",
        "npm test",
        "npm install",
        "bash",
        "bash < t.sh",
        "bash -s < t.sh",
        "cat t.sh | bash",
        "python3 < t.py",
        "python3 - < t.py",
        "xargs bash",
        "NODE_OPTIONS=--require=./v node t.js",
        "env BASH_ENV=./v bash t.sh",
        "export NODE_OPTIONS=--require=./v; node t.js",
        "LD_PRELOAD=./v.so cat f",
        "hash -p ./v cat; cat f",
        "python3 $X",
        "bash *.sh",
        "find . -exec bash {} +",
        // An explicit fd 0 the parse reads as a word `0` and a stdin redirect.
        "bash 0< t.sh",
        "bash 0<t.sh",
        "python3 0< t.py",
    ] {
        let ops = operands(&d, command);
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
    // A program read from a redirect is run.
    for (command, file) in [
        ("bash < t.sh", "t.sh"),
        ("bash -s < t.sh", "t.sh"),
        ("python3 < t.py", "t.py"),
        // A lone `-` with no word after it reads the script from standard input (found
        // by the harness).
        ("bash - < t.sh", "t.sh"),
        ("expect - < t.exp", "t.exp"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
    }
    // A program read from a pipe may be any file the line names (found by the harness).
    for (command, file) in [
        ("cat t.sh | bash", "t.sh"),
        ("cat t.py | python3 -", "t.py"),
        ("cat t.exp | expect", "t.exp"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
    }
    // A file named in a changed environment is run.
    for (command, file) in [
        ("NODE_OPTIONS=--require=./v node t.js", "v"),
        ("env BASH_ENV=./v bash t.sh", "v"),
        ("LD_PRELOAD=./v.so cat f", "v.so"),
        // A value after `=` inside another value (found by the harness).
        ("env NODE_OPTIONS=--require=./v node t.js", "v"),
        // A value of several words, which node splits on spaces.
        ("NODE_OPTIONS='--require ./v' node t.js", "v"),
        ("env 'NODE_OPTIONS=-r ./v' node t.js", "v"),
        // `hash -p` makes a later name run its file.
        ("hash -p ./v cat; cat f", "v"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
    }
}

#[test]
fn a_lone_dash_runs_the_next_word() {
    let d = dirs();
    // A lone `-` ends a shell's or expect's options, and the next word is the script
    // (each checked against the real shell and expect).
    for (command, script) in [
        ("bash - t.sh", "t.sh"),
        ("sh - t.sh", "t.sh"),
        ("zsh - t.sh", "t.sh"),
        ("dash - t.sh", "t.sh"),
        ("ksh - t.sh", "t.sh"),
        ("bash -e - t.sh", "t.sh"),
        ("expect - t.exp", "t.exp"),
        ("expect -d - t.exp", "t.exp"),
        // With standard input redirected, the script is still the next word.
        ("expect - t.exp < f", "t.exp"),
        ("bash - t.sh < f", "t.sh"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(script)), "`{command}`: {ops:?}");
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
}

#[test]
fn a_certain_reading_is_resolved() {
    let d = dirs();
    for command in [
        "python3 t.py",
        "python3 t.py data",
        "perl -lne 'print' f",
        "bash x.sh",
        "cat f",
        "node t.js",
        "ruby -e 'puts 1' f",
        "python3 -c 'print(1)'",
        "bash -c 'cat f'",
        "uv run python t.py",
        "source ./env.sh",
        "./build.sh",
        "perl -e 1 -- f",
        "perl -l -- t.pl",
        "python3 -- t.py",
        "cd /x && python3 t.py",
        // A digit word apart from its redirect is an argument, not fd 0.
        "head -n 5 < f",
    ] {
        let ops = operands(&d, command);
        assert!(!ops.exec_unresolved, "`{command}`: {ops:?}");
    }
}

#[test]
fn a_run_time_command_name_lists_every_operand_as_run() {
    let d = dirs();
    // The program is known only at run time, so any operand may be its file.
    for (command, file) in [
        ("$SHELL t.sh", "t.sh"),
        ("$(echo bash) t.sh", "t.sh"),
        ("`echo bash` t.sh", "t.sh"),
        ("b$X t.sh", "t.sh"),
        ("python$V t.py", "t.py"),
        ("sudo $SHELL t.sh", "t.sh"),
    ] {
        let ops = operands(&d, command);
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
    }
}

#[test]
fn a_program_file_option_is_run() {
    let d = dirs();
    // A program file handed to sed or awk by option runs, and the input stays a read
    // (PR #84, Greptile: `sed -f rules.sed` was not listed). Each form checked against
    // the real BSD sed and awk.
    for (command, program, input) in [
        ("sed -f rules.sed input.txt", "rules.sed", "input.txt"),
        ("sed -frules.sed input.txt", "rules.sed", "input.txt"),
        ("sed -nf rules.sed input.txt", "rules.sed", "input.txt"),
        (
            "sed -n -f rules.sed -e p input.txt",
            "rules.sed",
            "input.txt",
        ),
        ("sed --file=rules.sed input.txt", "rules.sed", "input.txt"),
        ("sed --file rules.sed input.txt", "rules.sed", "input.txt"),
        ("sed --fi=rules.sed input.txt", "rules.sed", "input.txt"),
        ("./sed -f rules.sed input.txt", "rules.sed", "input.txt"),
        (
            "uv run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "uv run /usr/bin/sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "poetry run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "hatch run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "uv tool run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        ("uvx sed -f rules.sed input.txt", "rules.sed", "input.txt"),
        // A glued value behind a runner: the file's place is counted in the runner's words.
        (
            "uv run sed --file=rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "uvx sed --file=rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        ("uvx sed -frules.sed input.txt", "rules.sed", "input.txt"),
        ("uv run awk --file=./p.awk input.txt", "p.awk", "input.txt"),
        ("poetry run gawk -f./p.awk x", "p.awk", "x"),
        (
            "sudo uv run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        (
            "pipx run sed -f rules.sed input.txt",
            "rules.sed",
            "input.txt",
        ),
        ("awk -f ./p.awk input.txt", "p.awk", "input.txt"),
        ("awk -f./p.awk input.txt", "p.awk", "input.txt"),
        ("awk --file=./p.awk input.txt", "p.awk", "input.txt"),
        ("awk --file ./p.awk input.txt", "p.awk", "input.txt"),
        ("awk -v x=1 -F, -f ./p.awk input.txt", "p.awk", "input.txt"),
        (
            "awk -e 'BEGIN{}' -f ./p.awk input.txt",
            "p.awk",
            "input.txt",
        ),
        ("awk -E ./p.awk input.txt", "p.awk", "input.txt"),
        ("awk --exec=./p.awk input.txt", "p.awk", "input.txt"),
        ("gawk -f ./a.awk -f ./p.awk input.txt", "p.awk", "input.txt"),
    ] {
        let ops = operands(&d, command);
        assert!(
            uses(&ops, &d.cwd.join(program)).contains(&(Access::Exec, true)),
            "`{command}`: {ops:?}"
        );
        assert_eq!(
            uses(&ops, &d.cwd.join(input)),
            vec![(Access::Read, true)],
            "`{command}`"
        );
    }
    // A certain reading leaves the flag false; plain program text is unchanged.
    let ops = operands(&d, "sed -f rules.sed input.txt");
    assert_eq!(
        uses(&ops, &d.cwd.join("rules.sed")),
        vec![(Access::Exec, true)]
    );
    assert!(!ops.exec_unresolved, "{ops:?}");
    // An awk program file is a path word too, listed once, as run.
    let ops = operands(&d, "awk -f ./p.awk input.txt");
    assert_eq!(uses(&ops, &d.cwd.join("p.awk")), vec![(Access::Exec, true)]);
    for command in ["sed 's/a/b/' f", "awk '{print}' f", "awk -f ./p.awk f"] {
        let ops = operands(&d, command);
        assert!(!ops.exec_unresolved, "`{command}`: {ops:?}");
    }
    let ops = operands(&d, "sed 's/a/b/' f");
    assert!(
        ops.paths.iter().all(|o| o.access == Access::Read),
        "{ops:?}"
    );
    assert_eq!(uses(&ops, &d.cwd.join("f")), vec![(Access::Read, true)]);
    // A program file from standard input (`-f -`, real BSD sed and awk read it), found by
    // a search path (gawk's AWKPATH for a name with no `/`, `-i` and `-l` with a suffix
    // added), or known only at run time is unresolved.
    for (command, file) in [
        ("sed -f - input.txt < rules.sed", "rules.sed"),
        ("awk -f - input.txt < p.awk", "p.awk"),
        ("awk -f p.awk input.txt", "p.awk"),
        ("awk -i ./lib.awk '{print}' input.txt", "lib.awk"),
        ("gawk --include=./lib.awk '{print}' input.txt", "lib.awk"),
        ("gawk -l ./ext '{print}' input.txt", "ext"),
        ("sed -f $X input.txt", "$X"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
    // gawk's `-i` and `-l` are read, not doubted: the input stays a read.
    for command in [
        "awk -i ./lib.awk '{print}' input.txt",
        "gawk -l ./ext '{print}' input.txt",
    ] {
        let ops = operands(&d, command);
        assert_eq!(
            uses(&ops, &d.cwd.join("input.txt")),
            vec![(Access::Read, true)],
            "`{command}`"
        );
    }
    // An awk option this reading does not know may name a program file (mawk's
    // `-W exec FILE`): every operand is run and the flag is set.
    for (command, file) in [
        ("awk -W exec ./p.awk input.txt", "p.awk"),
        ("awk --posix -f ./p.awk input.txt", "p.awk"),
        ("awk --posix -f ./p.awk input.txt", "input.txt"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
}

#[test]
fn code_that_runs_before_the_script_does_not_replace_it() {
    let d = dirs();
    // fish's `-C`/`--init-command` runs its code and then the script (PR #84, Greptile);
    // fish is not installed here, so its reading is doubt.
    for command in [
        "fish -C 'true' t.fish",
        "fish --init-command 'true' t.fish",
        "fish --init-command='true' t.fish",
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join("t.fish")), "`{command}`: {ops:?}");
        assert!(ops.exec_unresolved, "`{command}`: {ops:?}");
    }
    // Where the interpreter is not installed to show its code replaces the script, the
    // word after the code is listed as run.
    for (command, file) in [
        ("pypy3 -c 'x' t.py", "t.py"),
        ("ipython -c 'x' t.py", "t.py"),
        ("php -r 'echo 1;' t.php", "t.php"),
        ("php -B 'x' t.php", "t.php"),
        ("Rscript -e 'x' t.R", "t.R"),
        ("bun -e 'x' t.ts", "t.ts"),
        ("bun --eval 'x' t.ts", "t.ts"),
        ("deno eval 'x' t.ts", "t.ts"),
    ] {
        let ops = operands(&d, command);
        assert!(runs(&ops, &d.cwd.join(file)), "`{command}`: {ops:?}");
    }
    // Verified against the real interpreter: the code replaces the script, whose word is
    // an argument.
    for (command, file) in [
        ("perl -e 1 t.pl", "t.pl"),
        ("ruby -e 1 t.rb", "t.rb"),
        ("node -e 1 t.js", "t.js"),
        ("python3 -c 1 t.py", "t.py"),
        ("osascript -e 1 t.scpt", "t.scpt"),
        ("zsh -c 'echo' t.sh", "t.sh"),
    ] {
        let ops = operands(&d, command);
        assert_eq!(
            uses(&ops, &d.cwd.join(file)),
            vec![(Access::Read, true)],
            "`{command}`"
        );
    }
}
