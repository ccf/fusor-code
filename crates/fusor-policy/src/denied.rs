//! The Denied class: commands no rule or mode approves without a person.

use crate::shell::{SimpleCommand, Strip, basename, is_dynamic, is_short_cluster, strip_wrappers};

const GIT_PUSH: &str = "git push";
const FORCE: &str = "force operation";
const DEPLOY: &str = "deploy tool";

/// The Denied class `c` belongs to, if any: `git push`, a force operation (`git reset
/// --hard`, `git clean -f`, `git checkout -f`, `git branch -D`) or a deploy tool. Wrappers
/// such as `sudo`, `env` and `npx` are seen past.
pub fn denied_class(c: &SimpleCommand) -> Option<&'static str> {
    if let Some(class) = git_config_env(c) {
        return Some(class);
    }
    let argv = strip_wrappers(&c.argv, Strip::All);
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
const GIT_CONFIG: &str = "git config that can alias or redirect a push";
const GIT_EXEC: &str = "git config that sets a program for git to run";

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
    // An alias defined on the command line could name push.
    let alias = g.globals.iter().any(|(flag, value)| {
        matches!(flag.as_str(), "-c" | "--config-env")
            && value
                .as_ref()
                .is_some_and(|v| v.to_lowercase().starts_with("alias."))
    });
    if alias {
        return Some(GIT_PUSH);
    }
    // `-c KEY=VALUE` and `--config-env KEY=ENVVAR` set config for this run.
    let runs = g.globals.iter().any(|(flag, value)| {
        let Some(v) = value else { return false };
        let (key, value) = v.split_once('=').unwrap_or((v, ""));
        match flag.as_str() {
            "-c" => runs_program(key, Some(value)),
            "--config-env" => runs_program(key, None),
            _ => false,
        }
    });
    if runs {
        return Some(GIT_EXEC);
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

/// `git config` writing a key that can define an alias, include another config, or change
/// where a push goes: `alias.*`, `url.*`, `include.*`, `includeIf.*`, `remote.*.url`,
/// `remote.*.pushurl` or a whole `remote.*` section. A write whose key cannot be read
/// (run time, `--edit`) counts too.
fn config_class(rest: &[String]) -> Option<&'static str> {
    const VALUED: &[&str] = &[
        "-f",
        "--file",
        "--blob",
        "--type",
        "--default",
        "--comment",
        "--value",
        "--url",
    ];
    const WRITES: &[&str] = &[
        "--add",
        "--replace-all",
        "--unset",
        "--unset-all",
        "--rename-section",
        "--remove-section",
        "-e",
        "--edit",
    ];
    let mut ops: Vec<&String> = Vec::new();
    let (mut write_flag, mut read_flag) = (false, false);
    let mut i = 0;
    while let Some(a) = rest.get(i) {
        i += 1;
        if VALUED.contains(&a.as_str()) {
            i += 1;
        } else if WRITES.contains(&a.as_str()) {
            write_flag = true;
        } else if a.starts_with("--get") || a == "--list" || a == "-l" {
            read_flag = true;
        } else if !a.starts_with('-') {
            ops.push(a);
        }
    }
    let (write, key) = match ops.first().map(|o| o.as_str()) {
        Some("set" | "unset" | "rename-section" | "remove-section" | "edit") => (true, ops.get(1)),
        Some("get" | "list") => (false, None),
        _ => (write_flag || (!read_flag && ops.len() >= 2), ops.first()),
    };
    if !write {
        return None;
    }
    let Some(key) = key else {
        return Some(GIT_CONFIG);
    };
    // The value follows the key.
    let value = ops
        .iter()
        .position(|o| o == key)
        .and_then(|i| ops.get(i + 1))
        .map(|v| v.as_str());
    if runs_program(key, value) {
        return Some(GIT_EXEC);
    }
    let key = key.to_lowercase();
    let segs: Vec<&str> = key.split('.').collect();
    let hit = is_dynamic(&key)
        || matches!(segs[0], "alias" | "url" | "include" | "includeif")
        || (segs[0] == "remote"
            && (segs.len() <= 2 || matches!(segs[segs.len() - 1], "url" | "pushurl")));
    hit.then_some(GIT_CONFIG)
}

/// Whether setting `key` to `value` makes git run a program: `core.fsmonitor`,
/// `core.sshCommand`, `core.editor`, `core.pager`, `core.hooksPath`, `core.askPass`,
/// `core.gitProxy`, credential helpers, diff, filter and merge drivers, `gpg.program`,
/// `sequence.editor`, `uploadpack.packObjectsHook`, includes, `pager.*`, `sendemail.*`,
/// `remote.*.uploadpack|receivepack`, `web.browser`, `browser|man.*.cmd|path`,
/// `difftool|mergetool.*.cmd`, `ssh.variant`, `protocol.*.allow` set to `always`, and
/// `alias.*` starting with `!`. Keys are
/// matched ignoring case. A key or value known only at run time counts, and so does an
/// alias whose value is unknown (`None`).
pub(crate) fn runs_program(key: &str, value: Option<&str>) -> bool {
    if is_dynamic(key) {
        return true;
    }
    let key = key.to_lowercase();
    let segs: Vec<&str> = key.split('.').collect();
    let (first, last) = (segs[0], segs[segs.len() - 1]);
    let three = segs.len() >= 3;
    match first {
        "core" => matches!(
            last,
            "fsmonitor" | "sshcommand" | "editor" | "pager" | "hookspath" | "askpass" | "gitproxy"
        ),
        "pager" | "sendemail" => true,
        "remote" => three && matches!(last, "uploadpack" | "receivepack"),
        "web" => last == "browser",
        "browser" | "man" => three && matches!(last, "cmd" | "path"),
        "difftool" | "mergetool" => three && last == "cmd",
        "ssh" => last == "variant",
        // `ext::` transports run a command when allowed.
        "protocol" => {
            last == "allow"
                && value.is_none_or(|v| v.eq_ignore_ascii_case("always") || is_dynamic(v))
        }
        "credential" => last == "helper",
        "diff" => last == "external" || (three && matches!(last, "textconv" | "command")),
        "filter" => three && matches!(last, "clean" | "smudge" | "process"),
        "gpg" => last == "program",
        "sequence" => last == "editor",
        "merge" => three && last == "driver",
        "uploadpack" => last == "packobjectshook",
        "include" | "includeif" => last == "path",
        "alias" => value.is_none_or(|v| v.starts_with('!') || is_dynamic(v)),
        _ => false,
    }
}

/// Variables that point git at another config, repository or program.
const GIT_ENV: &[&str] = &[
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_PAGER",
    "GIT_EDITOR",
    "GIT_ASKPASS",
    "GIT_EXTERNAL_DIFF",
    "GIT_PROXY_COMMAND",
    "GIT_TEMPLATE_DIR",
];

const GIT_ENV_CLASS: &str = "a git variable that points at another config, repository or program";

/// The variables in `GIT_ENV`, set on any command (they reach every later git), or
/// config set through the environment for git: `GIT_CONFIG_KEY_N` naming a key that runs
/// a program (or known only at run time), or any `GIT_CONFIG_PARAMETERS`. Prefix, bare and
/// exported assignments count, and so do `env NAME=value` words.
fn git_config_env(c: &SimpleCommand) -> Option<&'static str> {
    let env_args = c
        .argv
        .iter()
        .position(|w| basename(w) == "env")
        .map_or(&[][..], |i| &c.argv[i + 1..]);
    let pairs = c
        .assignments
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .chain(env_args.iter().filter_map(|a| a.split_once('=')));
    for (name, value) in pairs {
        if GIT_ENV.contains(&name) {
            return Some(GIT_ENV_CLASS);
        }
        if name == "GIT_CONFIG_PARAMETERS"
            || (name.starts_with("GIT_CONFIG_KEY_") && runs_program(value, None))
        {
            return Some(GIT_EXEC);
        }
    }
    None
}
