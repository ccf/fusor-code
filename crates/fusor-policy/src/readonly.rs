//! Commands that run without a rule because they only read.

use crate::shell::{SimpleCommand, is_dynamic, is_short_cluster};

/// Commands that only read whatever their arguments, apart from the per-command
/// exceptions in `args_read_only`.
const READ_ONLY: &[&str] = &[
    "cat", "head", "tail", "ls", "pwd", "echo", "printf", "wc", "sort", "uniq", "cut", "tr",
    "diff", "cmp", "file", "stat", "du", "df", "which", "type", "date", "uname", "whoami", "id",
    "true", "false", "test", "[", "basename", "dirname", "realpath", "readlink", "tree", "jq",
    "find", "grep", "egrep", "fgrep", "rg", "fd",
];

/// Whether `c` only reads: a command in the M0 read-only set with no write flag, no output
/// redirect other than to `/dev/null` and no assignment that changes what runs.
pub fn is_read_only(c: &SimpleCommand) -> bool {
    if c.assignments
        .iter()
        .any(|(name, _)| changes_execution(name))
    {
        return false;
    }
    if c.redirects
        .iter()
        .any(|r| r.output_file().is_some_and(|t| t != "/dev/null"))
    {
        return false;
    }
    let Some((name, args)) = c.argv.split_first() else {
        // A bare assignment of an ordinary variable.
        return true;
    };
    if is_dynamic(name) || is_hazardous(&c.argv) {
        return false;
    }
    match name.as_str() {
        "env" => args.is_empty(),
        "git" => git_read_only(args),
        n if READ_ONLY.contains(&n) => args_read_only(n, args),
        _ => false,
    }
}

/// Assignments an allow rule never approves: they change which program runs or what it
/// loads.
pub(crate) fn is_dangerous_assignment(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "BASH_ENV" | "ENV" | "PROMPT_COMMAND" | "IFS" | "SHELLOPTS" | "BASHOPTS" | "PS4"
    ) || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("GIT_")
}

/// Dangerous assignments plus those that make a read-only command run something.
fn changes_execution(name: &str) -> bool {
    is_dangerous_assignment(name) || name.ends_with("PAGER") || name == "RIPGREP_CONFIG_PATH"
}

/// Forms a prefix rule cannot approve and that are never read-only: `watch`, `setsid`,
/// `ionice`, `flock`, `find` that runs or deletes or writes, `rg --pre` and `fd -x`/`-X`.
pub(crate) fn is_hazardous(argv: &[String]) -> bool {
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    let any = |f: &dyn Fn(&str) -> bool| args.iter().any(|a| f(a));
    match name.as_str() {
        "watch" | "setsid" | "ionice" | "flock" => true,
        "find" => any(&|a| {
            matches!(
                a,
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fls"
            ) || a.starts_with("-fprint")
        }),
        "rg" => {
            any(&|a| a == "--pre" || a.starts_with("--pre=") || a.starts_with("--hostname-bin"))
        }
        "fd" | "fdfind" => {
            any(&|a| a.starts_with("--exec") || (is_short_cluster(a) && a.contains(['x', 'X'])))
        }
        _ => false,
    }
}

fn args_read_only(name: &str, args: &[String]) -> bool {
    let any = |f: &dyn Fn(&str) -> bool| args.iter().any(|a| f(a));
    match name {
        // `-o FILE` writes; `--compress-program` runs a program.
        "sort" => !any(&|a| {
            (is_short_cluster(a) && a.contains('o'))
                || a.starts_with("--output")
                || a.starts_with("--compress-program")
        }),
        // A second operand is the output file.
        "uniq" => args.iter().filter(|a| !a.starts_with('-')).count() <= 1,
        "tree" => !any(&|a| a.starts_with("-o")),
        "date" => !any(&|a| a.starts_with("-s") || a.starts_with("--set")),
        // `printf -v` and `test -v` evaluate an array subscript.
        "printf" | "test" | "[" => !any(&|a| a == "-v"),
        "file" => !any(&|a| a == "-C" || a == "--compile"),
        // Recursive reads that include hidden files would read `.env` and its like.
        "grep" | "egrep" | "fgrep" => !any(&|a| {
            (is_short_cluster(a) && a.contains(['r', 'R']))
                || a.starts_with("--recursive")
                || a.starts_with("--dereference-recursive")
                || a.starts_with("--directories=recurse")
                || a == "recurse"
        }),
        "rg" => !any(&|a| {
            (is_short_cluster(a) && a.contains(['u', '.']))
                || a.starts_with("--hidden")
                || a.starts_with("--unrestricted")
        }),
        "diff" => !any(&|a| (is_short_cluster(a) && a.contains('r')) || a == "--recursive"),
        _ => true,
    }
}

fn git_read_only(args: &[String]) -> bool {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if !a.starts_with('-') {
            break;
        }
        // `-C`, `-c`, `--git-dir` and the like can load another repository's config,
        // whose hooks and helpers run code.
        if !matches!(
            a.as_str(),
            "--no-pager"
                | "-P"
                | "--no-optional-locks"
                | "--literal-pathspecs"
                | "--no-replace-objects"
        ) {
            return false;
        }
        i += 1;
    }
    let Some(sub) = args.get(i) else { return false };
    let rest = &args[i + 1..];
    let writes_or_runs = rest.iter().any(|a| {
        a.starts_with("--output")
            || a == "--ext-diff"
            || a.starts_with("--open-files-in-pager")
            || (sub == "grep" && a.starts_with("-O"))
    });
    if writes_or_runs {
        return false;
    }
    match sub.as_str() {
        "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "blame" | "grep"
        | "describe" => true,
        "branch" => branch_lists_only(rest),
        "remote" => matches!(rest, [v] if v == "-v" || v == "--verbose"),
        _ => false,
    }
}

/// `git branch` with listing flags only. Operands are patterns only after `--list` or `-l`,
/// or values of the filtering flags.
fn branch_lists_only(args: &[String]) -> bool {
    const FLAGS: &[&str] = &[
        "--all",
        "--remotes",
        "--list",
        "--verbose",
        "--show-current",
        "--no-color",
        "--no-column",
        "--ignore-case",
        "--no-abbrev",
    ];
    const VALUE_FLAGS: &[&str] = &[
        "--contains",
        "--no-contains",
        "--merged",
        "--no-merged",
        "--points-at",
        "--sort",
        "--format",
    ];
    const PREFIX_FLAGS: &[&str] = &[
        "--color",
        "--column",
        "--abbrev=",
        "--contains=",
        "--no-contains=",
        "--merged=",
        "--no-merged=",
        "--points-at=",
        "--sort=",
        "--format=",
    ];
    let list_mode = args
        .iter()
        .any(|a| a == "--list" || (is_short_cluster(a) && a.contains('l')));
    let mut takes_value = false;
    for a in args {
        if std::mem::take(&mut takes_value) && !a.starts_with('-') {
            continue;
        }
        if is_short_cluster(a) {
            if !a[1..]
                .chars()
                .all(|c| matches!(c, 'a' | 'r' | 'l' | 'v' | 'i'))
            {
                return false;
            }
        } else if VALUE_FLAGS.contains(&a.as_str()) {
            takes_value = true;
        } else if a.starts_with("--") {
            if !FLAGS.contains(&a.as_str()) && !PREFIX_FLAGS.iter().any(|p| a.starts_with(p)) {
                return false;
            }
        } else if !list_mode {
            // `git branch NAME` creates a branch.
            return false;
        }
    }
    true
}
