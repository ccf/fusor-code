//! The Denied class: commands no rule or mode approves without a person.

use crate::shell::{SimpleCommand, Strip, basename, is_short_cluster, strip_wrappers};

const GIT_PUSH: &str = "git push";
const FORCE: &str = "force operation";
const DEPLOY: &str = "deploy tool";

/// The Denied class `c` belongs to, if any: `git push`, a force operation (`git reset
/// --hard`, `git clean -f`, `git checkout -f`, `git branch -D`) or a deploy tool. Wrappers
/// such as `sudo`, `env` and `npx` are seen past.
pub fn denied_class(c: &SimpleCommand) -> Option<&'static str> {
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
        "push" | "send-pack" => return Some(GIT_PUSH),
        "subtree" | "lfs" if rest.iter().any(|a| a == "push") => return Some(GIT_PUSH),
        "reset" => long("--hard"),
        "clean" | "checkout" => long("--force") || short('f'),
        "branch" => {
            short('D') || ((long("--delete") || short('d')) && (long("--force") || short('f')))
        }
        _ => false,
    };
    hit.then_some(FORCE)
}
