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

fn git_class(args: &[String]) -> Option<&'static str> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if !a.starts_with('-') {
            break;
        }
        match a.as_str() {
            "-c" | "--config-env" => {
                // An alias defined on the command line could name push.
                if args
                    .get(i + 1)
                    .is_some_and(|v| v.to_lowercase().starts_with("alias."))
                {
                    return Some(GIT_PUSH);
                }
                i += 2;
            }
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix" => i += 2,
            _ => i += 1,
        }
    }
    let (sub, rest) = args.get(i..)?.split_first()?;
    let flag = |long: &str, short: char| {
        rest.iter()
            .any(|a| a == long || (is_short_cluster(a) && a.contains(short)))
    };
    let hit = match sub.as_str() {
        "push" => return Some(GIT_PUSH),
        "reset" => rest.iter().any(|a| a == "--hard"),
        "clean" | "checkout" => flag("--force", 'f'),
        "branch" => flag("", 'D') || (flag("--delete", 'd') && flag("--force", 'f')),
        _ => false,
    };
    hit.then_some(FORCE)
}
