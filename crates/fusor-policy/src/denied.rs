//! The Denied class: commands no rule or mode approves without a person.

use crate::shell::{
    SimpleCommand, Strip, basename, command_candidates, is_dynamic, is_short_cluster,
    overflow_tail, strip_wrappers, wrapper_heads,
};

const GIT_PUSH: &str = "git push";
const FORCE: &str = "force operation";
const DEPLOY: &str = "deploy tool";

/// The Denied class `c` belongs to, if any: `git push`, a force operation (`git reset
/// --hard`, `git clean -f`, `git checkout -f`, `git branch -D`), a deploy tool, a git
/// option or config that runs a command, `sudo`/`doas`, a variable that makes a program
/// run, or keystrokes typed into a terminal (`tmux send-keys`, `screen -X stuff`; Ruling
/// S33). Wrappers such as `sudo`, `env` and `npx` are seen past.
pub fn denied_class(c: &SimpleCommand) -> Option<&'static str> {
    keystrokes(c)
        .or_else(|| tool_class(c))
        .or_else(|| program_env(c))
}

/// Keystrokes typed into a terminal, whose shell runs them (Ruling S33): tmux's
/// `send-keys` and `paste-buffer`, and screen's `-X stuff` and the screen commands that
/// may type. As written and at every candidate command, which hold each wrapper on the
/// way (screen is one).
fn keystrokes(c: &SimpleCommand) -> Option<&'static str> {
    let argv = &c.argv[..];
    std::iter::once(argv)
        .chain(command_candidates(argv))
        .find_map(keystrokes_of)
}

fn keystrokes_of(argv: &[String]) -> Option<&'static str> {
    let (name, args) = argv.split_first()?;
    let types = match basename(name).as_str() {
        "tmux" => crate::tmux::tmux(args).keystrokes,
        "screen" => crate::tmux::screen_keystrokes(args),
        _ => false,
    };
    types.then_some(KEYSTROKES)
}

fn tool_class(c: &SimpleCommand) -> Option<&'static str> {
    // Past wrappers, and every later word too where a wrapper's options are not understood.
    if let Some(class) = command_candidates(&c.argv)
        .into_iter()
        .find_map(tool_class_of)
    {
        return Some(class);
    }
    // Past the candidates read in full, each later word may still be the command (PR #50
    // review, Greptile round 3): a word naming a Denied-class tool, or one run as another
    // user, is judged with the rest of the line, up to a bound past which it counts.
    // A script it may hand to a shell that was not judged may run anything.
    if c.subscript_code {
        return Some(SUBSCRIPT_NAME);
    }
    if c.unjudged {
        return Some(UNJUDGED_SCRIPT);
    }
    let (at, tail) = overflow_tail(&c.argv);
    let mut hits = 0;
    for (k, w) in tail.iter().enumerate() {
        let name = basename(w);
        if matches!(name.as_str(), "sudo" | "doas" | "su" | "runuser" | "pkexec") {
            return Some(AS_ROOT);
        }
        if !is_denied_tool(&name) {
            continue;
        }
        hits += 1;
        if hits > MAX_TAIL_TOOLS {
            return Some(TOO_MANY_TOOLS);
        }
        if let Some(class) =
            tool_class_of(&c.argv[at + k..]).or_else(|| keystrokes_of(&c.argv[at + k..]))
        {
            return Some(class);
        }
    }
    None
}

/// How many later words naming a Denied-class tool are judged before the command counts
/// as one.
const MAX_TAIL_TOOLS: usize = 64;
const TOO_MANY_TOOLS: &str = "a Denied-class tool among more words than are judged";
const UNJUDGED_SCRIPT: &str = "a script that cannot all be judged";

/// [`crate::shell::SimpleCommand::subscript_code`]: Bash evaluates the subscript as code.
const SUBSCRIPT_NAME: &str = "a variable name with a subscript Bash evaluates as code";

fn tool_class_of(argv: &[String]) -> Option<&'static str> {
    let (name, args) = argv.split_first()?;
    let has = |words: &[&str]| args.iter().any(|a| words.contains(&a.as_str()));
    let deploy = |hit: bool| hit.then_some(DEPLOY);
    match basename(name).as_str() {
        "git" => git_class(args),
        n if n.starts_with("git-") => {
            let mut sub_and_args = vec![n["git-".len()..].to_owned()];
            sub_and_args.extend(args.iter().cloned());
            git_subcommand_class(&sub_and_args)
        }
        "npm" | "pnpm" | "yarn" | "cargo" => deploy(has(&["publish"])),
        "twine" => deploy(has(&["upload"])),
        "docker" => deploy(has(&["push"])),
        "kubectl" => deploy(has(&["apply", "delete", "replace"])),
        "helm" => deploy(has(&["install", "upgrade", "uninstall", "delete"])),
        "terraform" => deploy(has(&["apply", "destroy"])),
        "gh" => {
            let release = args.iter().position(|a| a == "release")?;
            deploy(args[release + 1..].iter().any(|a| a == "create"))
        }
        "fly" | "flyctl" | "netlify" => deploy(has(&["deploy"])),
        "vercel" => deploy(has(&["deploy"]) || args.iter().any(|a| a.starts_with("--prod"))),
        "wrangler" => deploy(has(&["deploy", "publish"])),
        _ => None,
    }
}

/// Git's global options, and whether each takes the next word as its value.
const GIT_GLOBAL: &[(&str, bool)] = &[
    ("-C", true),
    ("-c", true),
    ("--config-env", true),
    ("--git-dir", true),
    ("--work-tree", true),
    ("--namespace", true),
    ("--super-prefix", true),
    ("--attr-source", true),
    ("--list-cmds", true),
    ("--exec-path", false),
    ("--html-path", false),
    ("--man-path", false),
    ("--info-path", false),
    ("-p", false),
    ("--paginate", false),
    ("-P", false),
    ("--no-pager", false),
    ("--bare", false),
    ("--no-replace-objects", false),
    ("--no-lazy-fetch", false),
    ("--no-optional-locks", false),
    ("--no-advice", false),
    ("--literal-pathspecs", false),
    ("--glob-pathspecs", false),
    ("--noglob-pathspecs", false),
    ("--icase-pathspecs", false),
    ("--version", false),
    ("--help", false),
];

const GIT_UNKNOWN: &str = "git with a global option the policy does not know";

/// Git's own subcommands. Any other subcommand may be an alias, which can run `push` or
/// a shell command, so it is in the Denied class.
const GIT_KNOWN: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "backfill",
    "bisect",
    "blame",
    "branch",
    "bugreport",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "checkout",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "citool",
    "clean",
    "clone",
    "column",
    "commit",
    "commit-graph",
    "commit-tree",
    "config",
    "count-objects",
    "credential",
    "credential-cache",
    "credential-store",
    "cvsexportcommit",
    "cvsimport",
    "cvsserver",
    "daemon",
    "describe",
    "diagnose",
    "diff",
    "diff-files",
    "diff-index",
    "diff-pairs",
    "diff-tree",
    "difftool",
    "fast-export",
    "fast-import",
    "fetch",
    "fetch-pack",
    "filter-branch",
    "fmt-merge-msg",
    "for-each-ref",
    "for-each-repo",
    "format-patch",
    "fsck",
    "fsck-objects",
    "gc",
    "get-tar-commit-id",
    "grep",
    "gui",
    "hash-object",
    "help",
    "history",
    "hook",
    "http-backend",
    "http-fetch",
    "http-push",
    "imap-send",
    "index-pack",
    "init",
    "init-db",
    "instaweb",
    "interpret-trailers",
    "last-modified",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "mailinfo",
    "mailsplit",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-index",
    "merge-one-file",
    "merge-tree",
    "mergetool",
    "mktag",
    "mktree",
    "multi-pack-index",
    "mv",
    "name-rev",
    "notes",
    "p4",
    "pack-objects",
    "pack-redundant",
    "pack-refs",
    "patch-id",
    "prune",
    "prune-packed",
    "pull",
    "push",
    "quiltimport",
    "range-diff",
    "read-tree",
    "rebase",
    "receive-pack",
    "reflog",
    "refs",
    "remote",
    "repack",
    "replace",
    "replay",
    "repo",
    "request-pull",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "send-email",
    "send-pack",
    "shortlog",
    "show",
    "show-branch",
    "show-index",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "stripspace",
    "submodule",
    "subtree",
    "svn",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-file",
    "unpack-objects",
    "update-index",
    "update-ref",
    "update-server-info",
    "upload-archive",
    "upload-pack",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
];

const GIT_ALIAS: &str = "git subcommand the policy does not know (it may be an alias)";
const GIT_CONFIG: &str =
    "git config that writes a key outside the safe list, opens an editor, or cannot be read";
const GIT_RUNS: &str = "a git option that runs a command";
const PROGRAM_ENV: &str = "a variable that makes a program run an editor, pager or other program";
const AS_ROOT: &str = "a command run as another user";
const KEYSTROKES: &str = "keystrokes typed into a terminal, whose shell runs them";

/// Tools the Denied class covers, so a run-time word in one may name a denied subcommand.
pub(crate) fn is_denied_tool(name: &str) -> bool {
    matches!(
        name,
        "git"
            | "npm"
            | "pnpm"
            | "yarn"
            | "cargo"
            | "twine"
            | "docker"
            | "kubectl"
            | "helm"
            | "terraform"
            | "gh"
            | "fly"
            | "flyctl"
            | "vercel"
            | "netlify"
            | "wrangler"
            | "tmux"
            | "screen"
    ) || name.starts_with("git-")
}

/// Git's global options before the subcommand, and where the subcommand is.
pub(crate) struct GitArgs {
    /// Each global option with its value, if it takes one (`-C dir`, `--work-tree=dir`).
    pub globals: Vec<(String, Option<String>)>,
    /// The index of the subcommand in the arguments, if there is one.
    pub sub: Option<usize>,
    /// A global option the policy does not know hides where the subcommand starts.
    pub unknown: bool,
}

/// Splits git's arguments into global options and the subcommand, skipping each global
/// option's value.
pub(crate) fn git_args(args: &[String]) -> GitArgs {
    let mut globals = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if !a.starts_with('-') {
            return GitArgs {
                globals,
                sub: Some(i),
                unknown: false,
            };
        }
        let (flag, attached) = match a.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (a.as_str(), None),
        };
        let Some(&(_, takes_value)) = GIT_GLOBAL.iter().find(|(name, _)| *name == flag) else {
            return GitArgs {
                globals,
                sub: None,
                unknown: true,
            };
        };
        let value = match attached {
            Some(v) => Some(v),
            None if takes_value => {
                i += 1;
                args.get(i).cloned()
            }
            None => None,
        };
        globals.push((flag.to_owned(), value));
        i += 1;
    }
    GitArgs {
        globals,
        sub: None,
        unknown: false,
    }
}

fn git_class(args: &[String]) -> Option<&'static str> {
    let g = git_args(args);
    // `-c KEY=VALUE` and `--config-env KEY=ENVVAR` set config for this run: only safe
    // keys. A missing value is an error, so nothing runs.
    let unsafe_config = g.globals.iter().any(|(flag, value)| {
        matches!(flag.as_str(), "-c" | "--config-env")
            && value
                .as_ref()
                .is_some_and(|v| !safe_config_key(v.split_once('=').map_or(v.as_str(), |(k, _)| k)))
    });
    if unsafe_config {
        return Some(GIT_CONFIG);
    }
    // `--exec-path=DIR` runs git's helpers from DIR.
    if g.globals.iter().any(|(flag, _)| flag == "--exec-path") {
        return Some(GIT_RUNS);
    }
    if g.unknown {
        // It might take a value and hide the subcommand behind it.
        return Some(GIT_UNKNOWN);
    }
    git_subcommand_class(&args[g.sub?..])
}

/// The class of `git SUB ARGS...` (also reached from `git-SUB` executables).
fn git_subcommand_class(sub_and_args: &[String]) -> Option<&'static str> {
    let (sub, rest) = sub_and_args.split_first()?;
    // Git accepts any unambiguous prefix of a long option: `--ha` is `--hard`.
    let long = |full: &str| {
        rest.iter().any(|a| {
            let flag = a.split('=').next().unwrap_or(a);
            flag.len() >= 3 && flag.starts_with("--") && full.starts_with(flag)
        })
    };
    let short = |c: char| rest.iter().any(|a| is_short_cluster(a) && a.contains(c));
    let hit = match sub.as_str() {
        "push" | "send-pack" | "http-push" => return Some(GIT_PUSH),
        "subtree" | "lfs" if rest.iter().any(|a| a == "push") => return Some(GIT_PUSH),
        "svn" if rest.iter().any(|a| a == "dcommit" || a == "set-tree") => {
            return Some(GIT_PUSH);
        }
        "p4" if rest.iter().any(|a| a == "submit") => return Some(GIT_PUSH),
        "config" => return config_class(rest),
        "rebase" => {
            return (long("--exec") || long("--interactive") || short('x') || short('i'))
                .then_some(GIT_RUNS);
        }
        "bisect" if rest.iter().any(|a| a == "run") => return Some(GIT_RUNS),
        "submodule" if rest.iter().any(|a| a == "foreach") => return Some(GIT_RUNS),
        "difftool" | "mergetool" => {
            return (long("--extcmd") || long("--tool") || short('x') || short('t'))
                .then_some(GIT_RUNS);
        }
        "filter-branch" | "filter-repo" | "send-email" | "instaweb" | "daemon" | "receive-pack"
        | "upload-pack" | "http-backend" | "shell" | "credential" => return Some(GIT_RUNS),
        s if s.starts_with("credential-") => return Some(GIT_RUNS),
        "grep" if short('O') || long("--open-files-in-pager") => return Some(GIT_RUNS),
        "clone" | "fetch" | "pull" | "ls-remote" | "archive" | "remote" => {
            return (long("--upload-pack")
                || long("--exec")
                || long("--config")
                || long("--template")
                || short('u')
                || short('c'))
            .then_some(GIT_RUNS);
        }
        "init" => {
            return (long("--template") || long("--separate-git-dir")).then_some(GIT_RUNS);
        }
        "commit" | "interpret-trailers" if long("--trailer") => return Some(GIT_RUNS),
        s if !GIT_KNOWN.contains(&s) => return Some(GIT_ALIAS),
        "reset" => long("--hard"),
        "clean" | "checkout" => long("--force") || short('f'),
        "branch" => {
            short('D') || ((long("--delete") || short('d')) && (long("--force") || short('f')))
        }
        _ => false,
    };
    hit.then_some(FORCE)
}

/// The options of `git config`, and whether each takes a value.
const CONFIG_OPTIONS: &[(&str, bool)] = &[
    ("--global", false),
    ("--system", false),
    ("--local", false),
    ("--worktree", false),
    ("--file", true),
    ("--blob", true),
    ("--get", false),
    ("--get-all", false),
    ("--get-regexp", false),
    ("--get-urlmatch", false),
    ("--get-color", false),
    ("--get-colorbool", false),
    ("--replace-all", false),
    ("--add", false),
    ("--unset", false),
    ("--unset-all", false),
    ("--rename-section", false),
    ("--remove-section", false),
    ("--list", false),
    ("--fixed-value", false),
    ("--edit", false),
    ("--type", true),
    ("--no-type", false),
    ("--bool", false),
    ("--int", false),
    ("--bool-or-int", false),
    ("--bool-or-str", false),
    ("--path", false),
    ("--expiry-date", false),
    ("--null", false),
    ("--name-only", false),
    ("--includes", false),
    ("--no-includes", false),
    ("--show-origin", false),
    ("--show-scope", false),
    ("--show-names", false),
    ("--no-show-names", false),
    ("--default", true),
    ("--comment", true),
    ("--value", true),
    ("--all", false),
    ("--regexp", false),
    ("--url", true),
    ("--append", false),
];

/// `word` (a `--name` without `=value`) resolved as git's option parser does: an exact
/// match, or else the one option it is a prefix of. `None` when it is unknown or
/// ambiguous.
pub(crate) fn resolve_long<'o>(word: &str, options: &[&'o str]) -> Option<&'o str> {
    if let Some(exact) = options.iter().find(|o| **o == word) {
        return Some(exact);
    }
    let mut hits = options.iter().filter(|o| o.starts_with(word));
    match (hits.next(), hits.next()) {
        (Some(only), None) if word.len() > 2 => Some(only),
        _ => None,
    }
}

/// Config keys an allow rule may write. Anything else may run a program, move the
/// repository or change where pushes go.
pub(crate) fn safe_config_key(key: &str) -> bool {
    if is_dynamic(key) {
        return false;
    }
    let segs: Vec<String> = key.split('.').map(str::to_owned).collect();
    if segs.len() < 2 || segs.iter().any(String::is_empty) {
        return false;
    }
    // Section and variable names ignore case; a subsection does not.
    let first = segs[0].to_lowercase();
    let last = segs[segs.len() - 1].to_lowercase();
    let two = segs.len() == 2;
    match first.as_str() {
        "color" | "advice" | "log" => true,
        "user" => two && matches!(last.as_str(), "name" | "email"),
        "core" => {
            two && matches!(
                last.as_str(),
                "autocrlf" | "eol" | "ignorecase" | "filemode"
            )
        }
        "init" => two && last == "defaultbranch",
        "pull" => two && last == "rebase",
        "push" => two && last == "default",
        "branch" => !two && matches!(last.as_str(), "merge" | "remote" | "rebase"),
        "merge" => two && last == "ff",
        "rebase" => two && last == "autostash",
        "fetch" => two && last == "prune",
        "format" => two && last == "pretty",
        _ => false,
    }
}

/// A section whose every possible key is safe: the destination of a rename or copy.
fn safe_config_section(section: &str) -> bool {
    let first = section.split('.').next().unwrap_or("").to_lowercase();
    !is_dynamic(section) && matches!(first.as_str(), "color" | "advice" | "log")
}

/// `git config` writing a key outside the safe list, opening an editor, or using an
/// option it cannot resolve. Reads are not in the class.
pub(crate) fn config_class(rest: &[String]) -> Option<&'static str> {
    let names: Vec<&str> = CONFIG_OPTIONS.iter().map(|(n, _)| *n).collect();
    let mut ops: Vec<&String> = Vec::new();
    let mut actions: Vec<&str> = Vec::new();
    let mut after_dashes = false;
    let mut i = 0;
    while let Some(a) = rest.get(i) {
        i += 1;
        if after_dashes || a == "-" || !a.starts_with('-') {
            ops.push(a);
        } else if a == "--" {
            after_dashes = true;
        } else if a.starts_with("--") {
            let (word, attached) = match a.split_once('=') {
                Some((w, _)) => (w, true),
                None => (a.as_str(), false),
            };
            let Some(option) = resolve_long(word, &names) else {
                return Some(GIT_CONFIG);
            };
            let valued = CONFIG_OPTIONS.iter().any(|(n, v)| *n == option && *v);
            i += usize::from(valued && !attached);
            actions.push(option);
        } else {
            for (k, flag) in a[1..].char_indices() {
                match flag {
                    'e' => actions.push("--edit"),
                    'l' => actions.push("--list"),
                    'z' => {}
                    'f' => {
                        i += usize::from(k + 1 == a.len() - 1);
                        break;
                    }
                    _ => return Some(GIT_CONFIG),
                }
            }
        }
    }
    let has = |o: &str| actions.contains(&o);
    if has("--edit") {
        return Some(GIT_CONFIG);
    }
    // Keys whose values are written, and sections that receive keys.
    let (keys, sections): (Vec<&String>, Vec<&String>) = match ops.first().map(|o| o.as_str()) {
        Some("edit") => return Some(GIT_CONFIG),
        Some("get" | "list") => return None,
        Some("set" | "unset") => (ops.get(1).into_iter().copied().collect(), vec![]),
        Some("rename-section" | "copy-section") => {
            (vec![], ops.get(2).into_iter().copied().collect())
        }
        Some("remove-section") => (vec![], ops.get(1).into_iter().copied().collect()),
        _ if has("--rename-section") => (vec![], ops.get(1).into_iter().copied().collect()),
        _ if has("--remove-section") => (vec![], ops.first().into_iter().copied().collect()),
        _ if ["--replace-all", "--add", "--unset", "--unset-all"]
            .iter()
            .any(|o| has(o)) =>
        {
            (ops.first().into_iter().copied().collect(), vec![])
        }
        _ if actions
            .iter()
            .any(|o| o.starts_with("--get") || *o == "--list") =>
        {
            return None;
        }
        _ if ops.len() >= 2 => (vec![ops[0]], vec![]),
        _ => return None,
    };
    let write_named = !keys.is_empty() || !sections.is_empty();
    let safe = write_named
        && keys.iter().all(|k| safe_config_key(k))
        && sections.iter().all(|s| safe_config_section(s));
    (!safe).then_some(GIT_CONFIG)
}

/// Whether `name`, set in the environment, makes a program run: an editor or pager
/// (`EDITOR`, `VISUAL`, `PAGER`, `LESSOPEN`, `LESSCLOSE`, `*_EDITOR`, `*_PAGER`), the pager
/// `man` and `git help` run (`MANPAGER`) or the options man-db reads before its own,
/// which may name a pager or browser (`MANOPT`), or any `GIT_*` variable other than the
/// author and committer identity.
fn program_var(name: &str) -> bool {
    matches!(
        name,
        "EDITOR" | "VISUAL" | "PAGER" | "LESSOPEN" | "LESSCLOSE" | "MANPAGER" | "MANOPT"
    ) || name.ends_with("_EDITOR")
        || name.ends_with("_PAGER")
        || (name.starts_with("GIT_")
            && !matches!(
                name,
                "GIT_AUTHOR_NAME"
                    | "GIT_AUTHOR_EMAIL"
                    | "GIT_AUTHOR_DATE"
                    | "GIT_COMMITTER_NAME"
                    | "GIT_COMMITTER_EMAIL"
                    | "GIT_COMMITTER_DATE"
            ))
}

/// The variables a builtin sets or exports without an `=`: `printf -v NAME`, `read NAME...`
/// (and `-a NAME`), `mapfile`/`readarray NAME`, and `export`/`declare`/`typeset`/`local`/
/// `readonly NAME`. Every non-option word counts, so an option's value may be read as a
/// name too.
fn builtin_targets(argv: &[String]) -> Vec<String> {
    let Some((name, args)) = argv.split_first() else {
        return Vec::new();
    };
    match basename(name).as_str() {
        "printf" => {
            let mut out = Vec::new();
            for (i, a) in args.iter().enumerate() {
                if a == "--" {
                    break;
                }
                if a == "-v" {
                    out.extend(args.get(i + 1).cloned());
                } else if let Some(v) = a.strip_prefix("-v") {
                    out.push(v.to_owned());
                }
            }
            out
        }
        "read" | "mapfile" | "readarray" | "export" | "declare" | "typeset" | "local"
        | "readonly" => args
            .iter()
            .filter(|a| !a.starts_with('-') && !a.starts_with('+'))
            .map(|a| a.split_once('=').map_or(a.as_str(), |(n, _)| n).to_owned())
            .collect(),
        _ => Vec::new(),
    }
}

/// A command run through `sudo` or `doas`, or one that sets a program-running variable
/// ([`program_var`]) as a prefix, bare, `export` or `declare -x` assignment or an
/// `env`/`sudo`/`doas` `NAME=value` word. Bare and exported values reach every later
/// command.
fn program_env(c: &SimpleCommand) -> Option<&'static str> {
    let stripped = strip_wrappers(&c.argv, Strip::All);
    let wrappers = &c.argv[..c.argv.len() - stripped.len()];
    // `sudo` and `doas` anywhere among the stripped words, as before; `su`, `runuser` and
    // `pkexec` only where a wrapper or the command stands, never as an option's value
    // (PR #53 review, G3).
    let heads = wrapper_heads(&c.argv);
    if wrappers
        .iter()
        .chain(stripped.first())
        .any(|w| matches!(basename(w).as_str(), "sudo" | "doas"))
        || heads
            .iter()
            .map(|&k| &c.argv[k])
            .chain(stripped.first())
            .any(|w| matches!(basename(w).as_str(), "su" | "runuser" | "pkexec"))
    {
        return Some(AS_ROOT);
    }
    let words = c
        .argv
        .iter()
        .position(|w| matches!(basename(w).as_str(), "env" | "sudo" | "doas"))
        .map_or(&[][..], |i| &c.argv[i + 1..]);
    let set_by_builtin = builtin_targets(stripped);
    let named = c
        .assignments
        .iter()
        .map(|(n, _)| n.as_str())
        .chain(
            words
                .iter()
                .filter_map(|a| a.split_once('=').map(|(n, _)| n)),
        )
        .chain(set_by_builtin.iter().map(String::as_str));
    for name in named {
        if program_var(name) {
            return Some(PROGRAM_ENV);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{CONFIG_OPTIONS, resolve_long};

    #[test]
    fn long_options_resolve_by_unique_prefix() {
        let names: Vec<&str> = CONFIG_OPTIONS.iter().map(|(n, _)| *n).collect();
        assert_eq!(resolve_long("--fil", &names), Some("--file"));
        assert_eq!(resolve_long("--ed", &names), Some("--edit"));
        assert_eq!(resolve_long("--typ", &names), Some("--type"));
        assert_eq!(resolve_long("--comm", &names), Some("--comment"));
        assert_eq!(resolve_long("--get", &names), Some("--get"));
        assert_eq!(resolve_long("--un", &names), None);
        assert_eq!(resolve_long("--nope", &names), None);
    }

    /// No `git config` form is quiet (Task 13b): each of config's options and action
    /// words, alone and in every pair, with and without a key after, is a content reader,
    /// so a quiet `config` form added later fails here whatever words it lists.
    #[test]
    fn no_git_config_form_is_quiet() {
        let mut words: Vec<&str> = CONFIG_OPTIONS.iter().map(|(n, _)| *n).collect();
        words.extend([
            "-l",
            "-f",
            "-z",
            "-e",
            "--no-includes",
            "get",
            "set",
            "unset",
            "list",
            "edit",
            "rename-section",
            "remove-section",
            "user.name",
        ]);
        let reads = |rest: &[&str]| {
            let args: Vec<String> = std::iter::once("config")
                .chain(rest.iter().copied())
                .map(str::to_owned)
                .collect();
            crate::git::reads_content(&args, &[])
        };
        assert!(reads(&[]));
        for a in &words {
            assert!(reads(&[a]), "config {a}");
            assert!(reads(&[a, "user.name"]), "config {a} user.name");
            for b in &words {
                assert!(reads(&[a, b]), "config {a} {b}");
                assert!(reads(&[a, b, "user.name"]), "config {a} {b} user.name");
            }
        }
    }
}
