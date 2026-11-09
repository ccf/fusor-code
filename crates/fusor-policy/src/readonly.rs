//! Commands that run without a rule because they only read.

use crate::shell::{Redirect, SimpleCommand, has_expansion, is_dynamic, is_short_cluster};

/// Commands that only read whatever their arguments, apart from the per-command
/// exceptions in `args_read_only`.
const READ_ONLY: &[&str] = &[
    "cat", "head", "tail", "ls", "pwd", "echo", "printf", "wc", "sort", "uniq", "cut", "tr",
    "diff", "cmp", "file", "stat", "du", "df", "which", "type", "date", "uname", "whoami", "id",
    "true", "false", "test", "[", "basename", "dirname", "realpath", "readlink", "tree", "jq",
    "find", "grep", "egrep", "fgrep", "rg", "fd",
];

/// Whether `c` only reads: a command in the M0 read-only set, with only allowlisted long
/// options, no write flag, no argument known only at run time, no output redirect other
/// than to `/dev/null`, and no prefix assignment beyond locale and display settings.
pub fn is_read_only(c: &SimpleCommand) -> bool {
    // Approval needs literal words and no redirect but to /dev/null or between descriptors.
    if c.non_literal || !c.redirects.iter().all(Redirect::allows_approval) {
        return false;
    }
    let Some((name, args)) = c.argv.split_first() else {
        // A bare assignment of an ordinary variable.
        return !c
            .assignments
            .iter()
            .any(|(n, _)| changes_execution(n) || n == "HOME" || n.starts_with("XDG_"));
    };
    // Prefix assignments are exported to the command: `HOME=x git diff` reads another config.
    if !c.assignments.iter().all(|(n, _)| harmless_prefix(n)) {
        return false;
    }
    // A value built at run time can name anything, so it is never read-only.
    if is_dynamic(name) || args.iter().any(|a| has_expansion(a)) || is_hazardous(&c.argv) {
        return false;
    }
    match name.as_str() {
        "env" => args.is_empty(),
        "git" => git_read_only(args),
        n if READ_ONLY.contains(&n) => long_options_allowed(n, args) && args_read_only(n, args),
        _ => false,
    }
}

/// Prefix assignments a read-only command, or one an allow rule approves, may carry.
pub(crate) fn harmless_prefix(name: &str) -> bool {
    matches!(name, "LANG" | "TZ" | "NO_COLOR" | "TERM" | "COLUMNS") || name.starts_with("LC_")
}

/// Assignments that change which program runs, what it loads, which config it reads
/// (`HOME`, `XDG_*`), where `cd` goes (`CDPATH`), or (`GLOBIGNORE`) which files a glob
/// reaches. A bare assignment of one is never read-only.
pub(crate) fn is_dangerous_assignment(name: &str) -> bool {
    matches!(
        name,
        "PATH"
            | "BASH_ENV"
            | "ENV"
            | "PROMPT_COMMAND"
            | "IFS"
            | "SHELLOPTS"
            | "BASHOPTS"
            | "PS4"
            | "GLOBIGNORE"
            | "CDPATH"
            | "HOME"
    ) || name.starts_with("LD_")
        || name.starts_with("XDG_")
        || name.starts_with("DYLD_")
        || name.starts_with("GIT_")
}

/// Dangerous assignments plus those that make a read-only command run something.
fn changes_execution(name: &str) -> bool {
    is_dangerous_assignment(name) || name.ends_with("PAGER") || name == "RIPGREP_CONFIG_PATH"
}

/// Commands whose arguments are all data, so no word is an option.
const NO_OPTIONS: &[&str] = &["echo", "printf", "true", "false", "test", "["];

/// Whether every `--` word before a lone `--` is an allowlisted long option of `name`,
/// written in full (`--opt` or `--opt=value`). GNU tools accept abbreviations, so a
/// denylist of long options can be dodged; an allowlist cannot.
fn long_options_allowed(name: &str, args: &[String]) -> bool {
    if NO_OPTIONS.contains(&name) {
        return true;
    }
    let allowed = long_options(name);
    for a in args {
        if a == "--" {
            break;
        }
        if let Some(opt) = a.strip_prefix("--") {
            let opt = opt.split('=').next().unwrap_or(opt);
            if !allowed.contains(&opt) {
                return false;
            }
        }
    }
    true
}

/// The long options each read-only command may use. Anything that writes, runs a
/// program, reads a list of files or recurses into hidden files is left out.
fn long_options(name: &str) -> &'static [&'static str] {
    match name {
        "cat" => &[
            "number",
            "number-nonblank",
            "show-all",
            "show-ends",
            "show-nonprinting",
            "show-tabs",
            "squeeze-blank",
        ],
        "head" => &[
            "bytes",
            "lines",
            "quiet",
            "silent",
            "verbose",
            "zero-terminated",
        ],
        "tail" => &[
            "bytes",
            "lines",
            "quiet",
            "silent",
            "verbose",
            "zero-terminated",
            "follow",
            "retry",
            "sleep-interval",
        ],
        "ls" => &[
            "all",
            "almost-all",
            "author",
            "escape",
            "block-size",
            "ignore-backups",
            "color",
            "directory",
            "classify",
            "file-type",
            "format",
            "full-time",
            "group-directories-first",
            "no-group",
            "human-readable",
            "si",
            "dereference-command-line",
            "dereference",
            "hide",
            "indicator-style",
            "inode",
            "ignore",
            "kibibytes",
            "literal",
            "numeric-uid-gid",
            "hide-control-chars",
            "show-control-chars",
            "quote-name",
            "quoting-style",
            "reverse",
            "recursive",
            "size",
            "sort",
            "time",
            "time-style",
            "tabsize",
            "width",
            "zero",
        ],
        "pwd" => &["logical", "physical"],
        "wc" => &[
            "bytes",
            "chars",
            "lines",
            "max-line-length",
            "words",
            "total",
        ],
        "sort" => &[
            "ignore-leading-blanks",
            "dictionary-order",
            "ignore-case",
            "general-numeric-sort",
            "ignore-nonprinting",
            "month-sort",
            "human-numeric-sort",
            "numeric-sort",
            "random-sort",
            "reverse",
            "version-sort",
            "check",
            "merge",
            "key",
            "field-separator",
            "stable",
            "unique",
            "zero-terminated",
            "buffer-size",
            "parallel",
        ],
        "uniq" => &[
            "count",
            "repeated",
            "all-repeated",
            "skip-fields",
            "ignore-case",
            "skip-chars",
            "unique",
            "zero-terminated",
            "check-chars",
            "group",
        ],
        "cut" => &[
            "bytes",
            "characters",
            "delimiter",
            "fields",
            "complement",
            "only-delimited",
            "output-delimiter",
            "zero-terminated",
        ],
        "tr" => &["complement", "delete", "squeeze-repeats", "truncate-set1"],
        "diff" => &[
            "brief",
            "report-identical-files",
            "context",
            "unified",
            "ignore-case",
            "ignore-space-change",
            "ignore-all-space",
            "ignore-blank-lines",
            "ignore-tab-expansion",
            "ignore-trailing-space",
            "text",
            "side-by-side",
            "width",
            "suppress-common-lines",
            "color",
            "label",
            "expand-tabs",
            "initial-tab",
            "minimal",
            "speed-large-files",
            "strip-trailing-cr",
            "normal",
            "show-c-function",
            "show-function-line",
        ],
        "cmp" => &[
            "print-bytes",
            "ignore-initial",
            "verbose",
            "bytes",
            "quiet",
            "silent",
        ],
        "file" => &[
            "brief",
            "mime",
            "mime-type",
            "mime-encoding",
            "dereference",
            "no-dereference",
        ],
        "stat" => &["dereference", "file-system", "format", "printf", "terse"],
        "du" => &[
            "all",
            "apparent-size",
            "block-size",
            "bytes",
            "total",
            "dereference-args",
            "max-depth",
            "human-readable",
            "si",
            "summarize",
            "threshold",
            "time",
            "exclude",
            "one-file-system",
        ],
        "df" => &[
            "all",
            "block-size",
            "human-readable",
            "si",
            "inodes",
            "local",
            "portability",
            "print-type",
            "type",
            "exclude-type",
            "total",
            "output",
        ],
        "which" => &["all"],
        "date" => &[
            "date",
            "iso-8601",
            "rfc-3339",
            "rfc-email",
            "utc",
            "universal",
            "reference",
        ],
        "uname" => &[
            "all",
            "kernel-name",
            "nodename",
            "kernel-release",
            "kernel-version",
            "machine",
            "processor",
            "hardware-platform",
            "operating-system",
        ],
        "id" => &["user", "group", "groups", "name", "real", "zero"],
        "basename" => &["multiple", "suffix", "zero"],
        "dirname" => &["zero"],
        "realpath" => &[
            "canonicalize-existing",
            "canonicalize-missing",
            "logical",
            "physical",
            "quiet",
            "relative-to",
            "relative-base",
            "no-symlinks",
            "strip",
            "zero",
        ],
        "readlink" => &[
            "canonicalize",
            "canonicalize-existing",
            "canonicalize-missing",
            "no-newline",
            "quiet",
            "silent",
            "verbose",
            "zero",
        ],
        "tree" => &[
            "noreport",
            "dirsfirst",
            "filelimit",
            "charset",
            "du",
            "prune",
            "matchdirs",
            "ignore-case",
            "sort",
            "gitignore",
        ],
        "jq" => &[
            "raw-output",
            "join-output",
            "compact-output",
            "tab",
            "indent",
            "sort-keys",
            "slurp",
            "null-input",
            "exit-status",
            "arg",
            "argjson",
            "ascii-output",
            "color-output",
            "monochrome-output",
            "raw-input",
            "seq",
            "stream",
            "raw-output0",
            "args",
            "jsonargs",
        ],
        "grep" | "egrep" | "fgrep" => &[
            "extended-regexp",
            "fixed-strings",
            "basic-regexp",
            "perl-regexp",
            "regexp",
            "ignore-case",
            "no-ignore-case",
            "word-regexp",
            "line-regexp",
            "null-data",
            "no-messages",
            "invert-match",
            "max-count",
            "byte-offset",
            "line-number",
            "line-buffered",
            "with-filename",
            "no-filename",
            "label",
            "only-matching",
            "quiet",
            "silent",
            "binary-files",
            "text",
            "files-without-match",
            "files-with-matches",
            "count",
            "initial-tab",
            "null",
            "before-context",
            "after-context",
            "context",
            "color",
            "colour",
        ],
        "rg" => &[
            "fixed-strings",
            "ignore-case",
            "smart-case",
            "case-sensitive",
            "word-regexp",
            "line-regexp",
            "invert-match",
            "count",
            "count-matches",
            "files",
            "files-with-matches",
            "files-without-match",
            "line-number",
            "no-line-number",
            "column",
            "heading",
            "no-heading",
            "with-filename",
            "no-filename",
            "only-matching",
            "context",
            "before-context",
            "after-context",
            "max-count",
            "max-depth",
            "glob",
            "iglob",
            "type",
            "type-not",
            "type-list",
            "regexp",
            "multiline",
            "multiline-dotall",
            "json",
            "color",
            "colors",
            "vimgrep",
            "sort",
            "sortr",
            "trim",
            "quiet",
            "stats",
            "max-columns",
            "max-columns-preview",
            "null",
            "pcre2",
            "engine",
            "follow",
            "no-ignore",
            "no-messages",
            "replace",
            "path-separator",
            "no-config",
        ],
        "fd" => &[
            "hidden",
            "no-ignore",
            "case-sensitive",
            "ignore-case",
            "glob",
            "regex",
            "fixed-strings",
            "absolute-path",
            "follow",
            "full-path",
            "print0",
            "max-depth",
            "min-depth",
            "exact-depth",
            "type",
            "extension",
            "exclude",
            "size",
            "changed-within",
            "changed-before",
            "owner",
            "max-results",
            "color",
            "base-directory",
        ],
        _ => &[],
    }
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
        // Globs, followed links and hidden-file flags can reach `.env`.
        "rg" => any(&|a| {
            a == "--pre"
                || a.starts_with("--pre=")
                || a.starts_with("--hostname-bin")
                || a.starts_with("--glob")
                || a.starts_with("--iglob")
                || a == "--follow"
                || a.starts_with("--hidden")
                || a.starts_with("--unrestricted")
                || (is_short_cluster(a) && a.contains(['g', 'L', 'u', '.']))
        }),
        // Recursive reads include hidden files such as `.env`.
        "grep" | "egrep" | "fgrep" => any(&|a| {
            (is_short_cluster(a) && a.contains(['r', 'R']))
                || a.starts_with("--recursive")
                || a.starts_with("--dereference-recursive")
                || a.starts_with("--directories=recurse")
                || a == "recurse"
        }),
        "diff" => any(&|a| (is_short_cluster(a) && a.contains('r')) || a == "--recursive"),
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
    // `--no-index` reads paths outside the repository, recursively.
    if rest.iter().any(|a| a == "--no-index") {
        return false;
    }
    let writes_or_runs = rest.iter().any(|a| {
        a.starts_with("--output")
            || a == "--ext-diff"
            || a.starts_with("--open-files-in-pager")
            || (sub == "grep" && a.starts_with("-O"))
    });
    if writes_or_runs {
        return false;
    }
    if let Some(allowed) = git_long_options(sub) {
        for a in rest {
            if a == "--" {
                break;
            }
            if let Some(opt) = a.strip_prefix("--")
                && !allowed.contains(&opt.split('=').next().unwrap_or(opt))
            {
                return false;
            }
        }
    }
    match sub.as_str() {
        "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "blame" | "grep"
        | "describe" => true,
        "branch" => branch_lists_only(rest),
        "remote" => matches!(rest, [v] if v == "-v" || v == "--verbose"),
        _ => false,
    }
}

/// Options shared by `git diff`, `log` and `show` that only shape output.
const GIT_DIFF_LOG: &[&str] = &[
    "stat",
    "numstat",
    "shortstat",
    "name-only",
    "name-status",
    "oneline",
    "graph",
    "decorate",
    "no-decorate",
    "all",
    "cached",
    "staged",
    "patch",
    "no-patch",
    "format",
    "pretty",
    "abbrev-commit",
    "color",
    "no-color",
    "word-diff",
    "unified",
    "since",
    "until",
    "after",
    "before",
    "author",
    "committer",
    "grep",
    "max-count",
    "skip",
    "reverse",
    "first-parent",
    "merges",
    "no-merges",
    "follow",
    "diff-filter",
    "check",
    "summary",
    "raw",
    "full-index",
    "abbrev",
    "relative",
    "ignore-space-change",
    "ignore-all-space",
    "ignore-blank-lines",
    "minimal",
    "patience",
    "histogram",
    "find-renames",
    "no-renames",
    "date",
    "no-textconv",
    "exit-code",
    "quiet",
    "all-match",
    "invert-grep",
    "regexp-ignore-case",
    "source",
    "topo-order",
    "date-order",
    "left-right",
    "cherry-pick",
    "boundary",
    "branches",
    "tags",
    "remotes",
    "dirstat",
    "compact-summary",
    "merge-base",
    "name-rev",
];

/// The long options each read-only git subcommand may use, written in full.
fn git_long_options(sub: &str) -> Option<&'static [&'static str]> {
    Some(match sub {
        "status" => &[
            "short",
            "branch",
            "porcelain",
            "long",
            "verbose",
            "untracked-files",
            "ignored",
            "ignore-submodules",
            "column",
            "no-column",
            "ahead-behind",
            "no-ahead-behind",
            "renames",
            "no-renames",
            "show-stash",
            "null",
        ],
        "diff" | "log" | "show" => GIT_DIFF_LOG,
        "rev-parse" => &[
            "abbrev-ref",
            "short",
            "verify",
            "show-toplevel",
            "git-dir",
            "is-inside-work-tree",
            "symbolic-full-name",
            "show-prefix",
            "show-cdup",
            "absolute-git-dir",
            "quiet",
            "git-common-dir",
            "is-bare-repository",
        ],
        "ls-files" => &[
            "cached",
            "deleted",
            "modified",
            "others",
            "ignored",
            "stage",
            "unmerged",
            "killed",
            "exclude-standard",
            "full-name",
            "error-unmatch",
            "directory",
            "exclude",
        ],
        "blame" => &[
            "porcelain",
            "line-porcelain",
            "show-email",
            "show-name",
            "show-number",
            "date",
            "root",
            "show-stats",
            "reverse",
            "first-parent",
            "incremental",
            "abbrev",
            "ignore-rev",
        ],
        "grep" => &[
            "ignore-case",
            "word-regexp",
            "line-number",
            "count",
            "files-with-matches",
            "name-only",
            "files-without-match",
            "extended-regexp",
            "fixed-strings",
            "perl-regexp",
            "basic-regexp",
            "invert-match",
            "heading",
            "break",
            "show-function",
            "context",
            "after-context",
            "before-context",
            "max-depth",
            "all-match",
            "and",
            "or",
            "not",
            "full-name",
            "cached",
            "null",
            "only-matching",
            "quiet",
            "column",
            "max-count",
            "threads",
            "function-context",
            "text",
            "color",
        ],
        "describe" => &[
            "tags",
            "all",
            "long",
            "abbrev",
            "always",
            "dirty",
            "exact-match",
            "match",
            "exclude",
            "contains",
            "first-parent",
            "candidates",
        ],
        _ => return None,
    })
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
