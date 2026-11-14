//! Commands that run without a rule because they only read.

use crate::shell::{Redirect, SimpleCommand, is_dynamic, is_short_cluster};

/// Commands that only read whatever their arguments, apart from the per-command
/// exceptions in `args_read_only`.
const READ_ONLY: &[&str] = &[
    "cat", "head", "tail", "ls", "pwd", "echo", "printf", "wc", "sort", "uniq", "cut", "tr",
    "diff", "cmp", "file", "stat", "du", "df", "which", "type", "date", "uname", "whoami", "id",
    "true", "false", "test", "[", "basename", "dirname", "realpath", "readlink", "tree", "jq",
    "find", "grep", "egrep", "fgrep", "rg", "fd",
];

/// Whether `c` only reads: a command in the M0 read-only set, with only allowlisted short
/// and long options and no more operands than allowed, no argument known only at run
/// time, no output redirect other than to `/dev/null`, and no prefix assignment beyond
/// locale and display settings.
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
    // A value built at run time can name anything, so it is never read-only. The parse
    // already said whether a word is one (`c.non_literal` above): a single-quoted `$` is
    // literal text, as in `grep -c '$' f`. `~+` and `~-` stay run-time words either way.
    if is_dynamic(name)
        || args
            .iter()
            .any(|a| a.starts_with("~+") || a.starts_with("~-"))
        || is_hazardous(&c.argv)
    {
        return false;
    }
    match name.as_str() {
        "env" => args.is_empty(),
        "git" => git_read_only(args),
        n if READ_ONLY.contains(&n) => args_read_only(n, args),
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

/// The options and operands a read-only command may take. Everything not listed is
/// refused: GNU tools accept abbreviated long options and BSD tools add short ones, so
/// only an allowlist holds. Flags that write a file, run a program, or read a file other
/// than the operands (pattern files, name lists, magic files, temporary directories) are
/// left out of every list.
struct Spec {
    /// Short flags without a value.
    flags: &'static str,
    /// Short flags whose value is the rest of the cluster or the next word.
    valued: &'static str,
    /// Short flags with an optional value that can only be attached (`git log -M50%`).
    attached: &'static str,
    /// Long options without a value, or with an attached `=value` only.
    long: &'static [&'static str],
    /// Long options whose value is attached or the next word.
    long_valued: &'static [&'static str],
    /// Long options that take the next two words (`jq --arg NAME VALUE`).
    long_two: &'static [&'static str],
    /// A count written as a flag (`head -5`).
    numeric: bool,
    /// The most operands, counting `-` and every word after `--`.
    max_operands: usize,
}

const ANY: usize = usize::MAX;

const SPEC: Spec = Spec {
    flags: "",
    valued: "",
    attached: "",
    long: &[],
    long_valued: &[],
    long_two: &[],
    numeric: false,
    max_operands: ANY,
};

/// The operands of `args` under `spec`, or `None` if some word is not allowed.
fn operands<'a>(spec: &Spec, args: &'a [String]) -> Option<Vec<&'a String>> {
    let mut operands = Vec::new();
    let mut after_dashes = false;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if after_dashes || a == "-" || !a.starts_with('-') {
            operands.push(a);
            continue;
        }
        if a == "--" {
            after_dashes = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            if spec.long.contains(&name) {
                continue;
            }
            if spec.long_valued.contains(&name) {
                i += usize::from(!attached);
            } else if spec.long_two.contains(&name) && !attached {
                i += 2;
            } else {
                return None;
            }
            if i > args.len() {
                return None;
            }
            continue;
        }
        let body = &a[1..];
        if spec.numeric && body.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        for (k, flag) in body.char_indices() {
            if spec.flags.contains(flag) {
                continue;
            }
            // The rest of the cluster, if any, is its value; the next word never is.
            if spec.attached.contains(flag) {
                break;
            }
            if !spec.valued.contains(flag) {
                return None;
            }
            // The value is the rest of the cluster, or the next word.
            if k + flag.len_utf8() == body.len() {
                i += 1;
                if i > args.len() {
                    return None;
                }
            }
            break;
        }
    }
    (operands.len() <= spec.max_operands).then_some(operands)
}

/// The options each read-only command may use, GNU and BSD forms together.
fn spec(name: &str) -> Option<Spec> {
    Some(match name {
        "cat" => Spec {
            flags: "AbeEnstTuvl",
            long: &[
                "show-all",
                "number-nonblank",
                "show-ends",
                "number",
                "squeeze-blank",
                "show-tabs",
                "show-nonprinting",
            ],
            ..SPEC
        },
        "head" => Spec {
            flags: "qvz",
            valued: "nc",
            long: &["quiet", "silent", "verbose", "zero-terminated"],
            long_valued: &["bytes", "lines"],
            numeric: true,
            ..SPEC
        },
        "tail" => Spec {
            flags: "fFqvzr",
            valued: "ncsb",
            long: &[
                "quiet",
                "silent",
                "verbose",
                "zero-terminated",
                "retry",
                "follow",
            ],
            long_valued: &[
                "bytes",
                "lines",
                "sleep-interval",
                "pid",
                "max-unchanged-stats",
            ],
            numeric: true,
            ..SPEC
        },
        "ls" => Spec {
            flags: "1@aAbBcCdeEfFgGhHiklLmnNopqQrRsStuUvxXZ%,O",
            valued: "wDIT",
            long: &[
                "all",
                "almost-all",
                "author",
                "escape",
                "ignore-backups",
                "directory",
                "classify",
                "file-type",
                "full-time",
                "group-directories-first",
                "no-group",
                "human-readable",
                "si",
                "dereference-command-line",
                "dereference-command-line-symlink-to-dir",
                "dereference",
                "inode",
                "kibibytes",
                "literal",
                "numeric-uid-gid",
                "hide-control-chars",
                "show-control-chars",
                "quote-name",
                "reverse",
                "recursive",
                "size",
                "zero",
                "color",
            ],
            long_valued: &[
                "block-size",
                "format",
                "hide",
                "indicator-style",
                "ignore",
                "quoting-style",
                "sort",
                "time",
                "time-style",
                "tabsize",
                "width",
            ],
            ..SPEC
        },
        "pwd" => Spec {
            flags: "LP",
            long: &["logical", "physical"],
            max_operands: 0,
            ..SPEC
        },
        // Not `--files0-from`, which reads the names from a file.
        "wc" => Spec {
            flags: "clmwL",
            long: &[
                "bytes",
                "chars",
                "lines",
                "max-line-length",
                "words",
                "total",
            ],
            ..SPEC
        },
        // Not `-o`/`--output` (writes), `-T` (temporary files), `--compress-program`
        // (runs), `--random-source` or `--files0-from` (read another file).
        "sort" => Spec {
            flags: "bdfgiMhnRrVcCmsuz",
            valued: "kSt",
            long: &[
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
                "merge",
                "stable",
                "unique",
                "zero-terminated",
                "debug",
                "check",
            ],
            long_valued: &["key", "field-separator", "buffer-size", "parallel", "sort"],
            ..SPEC
        },
        // A second operand is the output file.
        "uniq" => Spec {
            flags: "cdDiuz",
            valued: "fsw",
            long: &[
                "count",
                "repeated",
                "ignore-case",
                "unique",
                "zero-terminated",
                "all-repeated",
                "group",
            ],
            long_valued: &["skip-fields", "skip-chars", "check-chars"],
            max_operands: 1,
            ..SPEC
        },
        "cut" => Spec {
            flags: "nswz",
            valued: "bcdf",
            long: &["complement", "only-delimited", "zero-terminated"],
            long_valued: &[
                "bytes",
                "characters",
                "delimiter",
                "fields",
                "output-delimiter",
            ],
            ..SPEC
        },
        "tr" => Spec {
            flags: "cCdsut",
            long: &["complement", "delete", "squeeze-repeats", "truncate-set1"],
            max_operands: 2,
            ..SPEC
        },
        // Not `-r` (recursive), `-l` (runs `pr`), `-X`/`--exclude-from`, `-S`,
        // `--from-file` or `--to-file`.
        "diff" => Spec {
            flags: "abBcdeEfhHinNpPqsStTuvwyZ",
            valued: "CUWDFIx",
            long: &[
                "brief",
                "report-identical-files",
                "ignore-case",
                "ignore-space-change",
                "ignore-all-space",
                "ignore-blank-lines",
                "ignore-tab-expansion",
                "ignore-trailing-space",
                "text",
                "side-by-side",
                "suppress-common-lines",
                "expand-tabs",
                "initial-tab",
                "minimal",
                "speed-large-files",
                "strip-trailing-cr",
                "normal",
                "show-c-function",
                "ed",
                "rcs",
                "new-file",
                "unidirectional-new-file",
                "left-column",
                "suppress-blank-empty",
                "context",
                "unified",
                "color",
            ],
            long_valued: &[
                "width",
                "label",
                "show-function-line",
                "ifdef",
                "ignore-matching-lines",
                "exclude",
                "tabsize",
                "horizon-lines",
            ],
            max_operands: 2,
            ..SPEC
        },
        "cmp" => Spec {
            flags: "blsvhxz",
            valued: "in",
            long: &["print-bytes", "verbose", "quiet", "silent"],
            long_valued: &["ignore-initial", "bytes"],
            max_operands: 4,
            ..SPEC
        },
        // Not `-C` (compiles a magic file), `-m`/`-M` (another magic file), `-f` (a list
        // of names) or `-p` (resets access times).
        "file" => Spec {
            flags: "bcdEhiIkLlNnrsSvzZ0",
            valued: "eFP",
            long: &[
                "brief",
                "mime",
                "mime-type",
                "mime-encoding",
                "dereference",
                "no-dereference",
                "keep-going",
                "raw",
            ],
            long_valued: &["separator", "exclude"],
            ..SPEC
        },
        "stat" => Spec {
            flags: "LFlnqrsx",
            valued: "cft",
            long: &["dereference", "file-system", "terse"],
            long_valued: &["format", "printf"],
            ..SPEC
        },
        // Not `-X`/`--exclude-from` or `--files0-from`.
        "du" => Spec {
            flags: "aAbcDhHklLmPsSx0g",
            valued: "BdtI",
            long: &[
                "all",
                "apparent-size",
                "bytes",
                "total",
                "dereference-args",
                "human-readable",
                "si",
                "summarize",
                "separate-dirs",
                "count-links",
                "dereference",
                "no-dereference",
                "null",
                "one-file-system",
                "inodes",
                "time",
            ],
            long_valued: &[
                "block-size",
                "max-depth",
                "threshold",
                "exclude",
                "time-style",
            ],
            ..SPEC
        },
        "df" => Spec {
            flags: "aghHiklmnPTY",
            valued: "tBx",
            long: &[
                "all",
                "human-readable",
                "si",
                "inodes",
                "local",
                "portability",
                "print-type",
                "total",
                "sync",
                "no-sync",
                "output",
            ],
            long_valued: &["block-size", "type", "exclude-type"],
            ..SPEC
        },
        "which" => Spec {
            flags: "as",
            long: &["all"],
            ..SPEC
        },
        "type" => Spec {
            flags: "afpPt",
            ..SPEC
        },
        // Not `-s`/`--set` or `-f`/`--file`; operands must be `+FORMAT` (checked below),
        // since any other operand sets the clock.
        "date" => Spec {
            flags: "uRjn",
            valued: "drvIz",
            long: &["utc", "universal", "rfc-email", "debug", "iso-8601"],
            long_valued: &["date", "reference", "rfc-3339"],
            max_operands: 1,
            ..SPEC
        },
        "uname" => Spec {
            flags: "asnrvmpio",
            long: &[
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
            max_operands: 0,
            ..SPEC
        },
        "whoami" => Spec {
            max_operands: 0,
            ..SPEC
        },
        "id" => Spec {
            flags: "AFGMPagnpruz",
            long: &["user", "group", "groups", "name", "real", "zero", "context"],
            max_operands: 1,
            ..SPEC
        },
        "basename" => Spec {
            flags: "az",
            valued: "s",
            long: &["multiple", "zero"],
            long_valued: &["suffix"],
            ..SPEC
        },
        "dirname" => Spec {
            flags: "z",
            long: &["zero"],
            ..SPEC
        },
        "realpath" => Spec {
            flags: "eLmPqsz",
            long: &[
                "canonicalize-existing",
                "canonicalize-missing",
                "logical",
                "physical",
                "quiet",
                "no-symlinks",
                "strip",
                "zero",
            ],
            long_valued: &["relative-to", "relative-base"],
            ..SPEC
        },
        "readlink" => Spec {
            flags: "efmnqsvz",
            long: &[
                "canonicalize",
                "canonicalize-existing",
                "canonicalize-missing",
                "no-newline",
                "quiet",
                "silent",
                "verbose",
                "zero",
            ],
            ..SPEC
        },
        // Not `-o` (writes), `-R` and `-H` (write `00Tree.html` files), `-T` (HTML) or
        // `--fromfile` (reads a listing from a file).
        "tree" => Spec {
            flags: "adlfxipsughDFqNQrtvUcACSnJX",
            valued: "LPI",
            long: &[
                "noreport",
                "dirsfirst",
                "du",
                "prune",
                "matchdirs",
                "ignore-case",
                "gitignore",
            ],
            long_valued: &["filelimit", "charset", "sort"],
            ..SPEC
        },
        // Not `-f`/`--from-file`, `-L` (module search path), `--rawfile` or `--slurpfile`.
        "jq" => Spec {
            flags: "nrjascCMSeRh",
            long: &[
                "raw-output",
                "join-output",
                "compact-output",
                "tab",
                "sort-keys",
                "slurp",
                "null-input",
                "exit-status",
                "ascii-output",
                "color-output",
                "monochrome-output",
                "raw-input",
                "seq",
                "stream",
                "stream-errors",
                "raw-output0",
                "args",
                "jsonargs",
            ],
            long_valued: &["indent"],
            long_two: &["arg", "argjson"],
            ..SPEC
        },
        // Not `-r`/`-R` (recursive), `-f`/`--file` or `--exclude-from`.
        "grep" | "egrep" | "fgrep" => Spec {
            flags: "EFGPiyvwxclLobnHhsqaIUuzZTJ",
            valued: "emABCdD",
            long: &[
                "extended-regexp",
                "fixed-strings",
                "basic-regexp",
                "perl-regexp",
                "ignore-case",
                "no-ignore-case",
                "word-regexp",
                "line-regexp",
                "null-data",
                "no-messages",
                "invert-match",
                "byte-offset",
                "line-number",
                "line-buffered",
                "with-filename",
                "no-filename",
                "only-matching",
                "quiet",
                "silent",
                "text",
                "files-without-match",
                "files-with-matches",
                "count",
                "initial-tab",
                "null",
                "context",
                "color",
                "colour",
            ],
            long_valued: &[
                "regexp",
                "max-count",
                "label",
                "binary-files",
                "before-context",
                "after-context",
                "devices",
                "directories",
            ],
            numeric: true,
            ..SPEC
        },
        // Not `-z`/`--search-zip` (runs decompressors), `-f`/`--file`, `--ignore-file`, or
        // the hazards (`--pre`, globs, `-L`, `-u`, `--hidden`).
        "rg" => Spec {
            flags: "FisSwxvclnNHIqUPbpoa0hV",
            valued: "eABCmMtTrjEd",
            long: &[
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
                "type-list",
                "multiline",
                "multiline-dotall",
                "json",
                "vimgrep",
                "trim",
                "quiet",
                "stats",
                "max-columns-preview",
                "null",
                "pcre2",
                "no-ignore",
                "no-messages",
                "no-config",
                "color",
            ],
            long_valued: &[
                "context",
                "before-context",
                "after-context",
                "max-count",
                "max-depth",
                "type",
                "type-not",
                "regexp",
                "colors",
                "sort",
                "sortr",
                "max-columns",
                "path-separator",
                "replace",
                "engine",
                "threads",
                "encoding",
            ],
            numeric: true,
            ..SPEC
        },
        // Not `-x`/`-X`/`--exec*` (run) or `--ignore-file`.
        "fd" => Spec {
            flags: "HIusigFaLp0lq1h",
            valued: "dteESjoc",
            long: &[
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
            ],
            long_valued: &[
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
            ..SPEC
        },
        _ => return None,
    })
}

/// The `find` primaries and options that only test or print. Not `-exec` and the like,
/// `-delete`, `-fprint*`, `-fls` or `-files0-from`.
const FIND_PRIMARIES: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-wholename",
    "-iwholename",
    "-regex",
    "-iregex",
    "-regextype",
    "-type",
    "-xtype",
    "-maxdepth",
    "-mindepth",
    "-size",
    "-mtime",
    "-mmin",
    "-atime",
    "-amin",
    "-ctime",
    "-cmin",
    "-empty",
    "-print",
    "-print0",
    "-printf",
    "-prune",
    "-not",
    "-and",
    "-or",
    "-a",
    "-o",
    "-ls",
    "-depth",
    "-d",
    "-follow",
    "-perm",
    "-user",
    "-group",
    "-uid",
    "-gid",
    "-links",
    "-inum",
    "-samefile",
    "-readable",
    "-writable",
    "-executable",
    "-true",
    "-false",
    "-quit",
    "-nouser",
    "-nogroup",
    "-xdev",
    "-mount",
    "-noleaf",
    "-lname",
    "-ilname",
    "-used",
    "-fstype",
    "-L",
    "-H",
    "-P",
    "-E",
    "-X",
    "-s",
    "-x",
    "-f",
];

/// Whether every `-` word of a `find` is an allowlisted primary, a `-newer*` test or a
/// signed number (`-mtime -1`, `-perm -644`).
fn find_read_only(args: &[String]) -> bool {
    args.iter()
        .filter(|a| a.starts_with('-') && *a != "-")
        .all(|a| {
            FIND_PRIMARIES.contains(&a.as_str())
                || a.starts_with("-newer")
                || a[1..].bytes().all(|b| b.is_ascii_digit())
        })
}

/// Whether `args` keeps a read-only command read-only: every option allowlisted, no more
/// operands than allowed, and the per-command rules.
fn args_read_only(name: &str, args: &[String]) -> bool {
    let any = |f: &dyn Fn(&str) -> bool| args.iter().any(|a| f(a));
    match name {
        // `printf -v` and `test -v` evaluate an array subscript.
        "printf" | "test" | "[" => !any(&|a| a == "-v"),
        n if NO_OPTIONS.contains(&n) => true,
        "find" => find_read_only(args),
        // Any operand other than `+FORMAT` sets the clock.
        "date" => spec("date")
            .and_then(|s| operands(&s, args))
            .is_some_and(|ops| ops.iter().all(|o| o.starts_with('+'))),
        n => spec(n).is_some_and(|s| operands(&s, args).is_some()),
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
        "grep" | "egrep" | "fgrep" => grep_recurses(args),
        "diff" => any(&|a| (is_short_cluster(a) && a.contains('r')) || a == "--recursive"),
        "fd" | "fdfind" => {
            any(&|a| a.starts_with("--exec") || (is_short_cluster(a) && a.contains(['x', 'X'])))
        }
        // A sed script or awk program that may write a file or run a command (sed `w`,
        // `W`, `e`, `r`, `R` and the `s///w` and `s///e` flags; awk `>` after `print`,
        // `|`, `system`, `getline`, extensions and program-loading options), or an
        // interpreter whose program is not a literal file operand (inline code, standard
        // input, a here-string). The shells M0 re-parses (`sh -c`, `bash -c`) keep that
        // stricter path: their nested commands are judged one by one, and a script read
        // from standard input is Sticky.
        // The shell exemption reads the name narrowly; the hazard counts under the folded
        // name too.
        n => {
            !crate::shell::SHELLS.contains(&crate::shell::basename_narrow(n).as_str())
                && crate::program::hazard(name, args).is_some()
        }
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
    if let Some(long) = git_long_options(sub) {
        // Short flags too: not `-O` (an order file or a pager), `-f` (a pattern file),
        // `-S` in blame (a revisions file), `-X` (an exclude file) or `-L` in log.
        // `-U`, `-M`, `-C` and `-B` take an optional value that must be attached.
        let (flags, valued, attached, numeric) = match sub.as_str() {
            "status" => ("sbvz", "", "u", false),
            "diff" | "log" | "show" => ("pPusRawbzNqmctrW", "nSG", "UMCB", true),
            "rev-parse" => ("q", "", "", false),
            "ls-files" => ("cdmoskutvfz", "x", "", false),
            "blame" => ("bltfnsepwc", "L", "MC", false),
            "grep" => ("iIwvhHlLnczoqEFGPa", "eABCm", "", true),
            _ => ("", "", "", false),
        };
        let spec = Spec {
            flags,
            valued,
            attached,
            long,
            numeric,
            ..SPEC
        };
        if operands(&spec, rest).is_none() {
            return false;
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
pub(crate) const GIT_DIFF_LOG: &[&str] = &[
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
pub(crate) fn git_long_options(sub: &str) -> Option<&'static [&'static str]> {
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

/// Whether grep's arguments make it recurse: `-r`, `-R`, `--recursive`,
/// `--dereference-recursive` or an abbreviation of either, or `-d`/`--directories` (or an
/// abbreviation) with any value other than exactly `read` or `skip`. Values of grep's other
/// valued flags are skipped, so `-e -r` searches for `-r`.
pub(crate) fn grep_recurses(args: &[String]) -> bool {
    let abbrev = |w: &str, full: &str| w.len() > 2 && full.starts_with(w);
    let fine = |v: Option<&str>| matches!(v, Some("read" | "skip"));
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            break;
        }
        if a.starts_with("--") {
            let (word, attached) = match a.split_once('=') {
                Some((w, v)) => (w, Some(v)),
                None => (a.as_str(), None),
            };
            if abbrev(word, "--recursive") || abbrev(word, "--dereference-recursive") {
                return true;
            }
            if abbrev(word, "--directories") {
                let value = attached.or_else(|| {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                });
                if !fine(value) {
                    return true;
                }
            }
        } else if is_short_cluster(a) {
            for (k, flag) in a[1..].char_indices() {
                let rest = &a[1 + k + flag.len_utf8()..];
                let mut value = || {
                    if rest.is_empty() {
                        i += 1;
                        args.get(i - 1).map(String::as_str)
                    } else {
                        Some(rest)
                    }
                };
                match flag {
                    'r' | 'R' => return true,
                    'd' => {
                        if !fine(value()) {
                            return true;
                        }
                        break;
                    }
                    'e' | 'f' | 'm' | 'A' | 'B' | 'C' | 'D' => {
                        value();
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    false
}
