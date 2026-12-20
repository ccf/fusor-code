//! Git restrictions specific to a live scout. Private tasks already check the
//! version and reject partial clones when opening their repository.

use std::process::{Command, Stdio};

use fusor_git::MIN_GIT_VERSION;
use fusor_policy::Policy;
use fusor_tools::task_env::scout_env;

use crate::supervisor::{Supervisor, blocking};

#[derive(Default)]
pub(crate) enum ScoutGit {
    #[default]
    Unavailable,
    TooOld(String),
    SupportsNoLazyFetch,
    Legacy {
        partial: bool,
    },
}

impl Supervisor {
    /// Probe the same executable and config as a scout, outside the state
    /// lock. Neither --version nor config needs to read any Git objects.
    pub(crate) async fn scout_git(&self, legacy: bool) -> ScoutGit {
        let cwd = self.paths.cwd.clone();
        let root = self.paths.project_root.clone();
        let parent = self.parent_env.clone();
        let keep = self.lead_overlay.keep_remote_credentials();
        blocking(move || {
            let env = scout_env(&parent, &root, keep);
            let git = || {
                let mut cmd = Command::new("git");
                cmd.current_dir(&cwd)
                    .env_clear()
                    .envs(&env)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                cmd
            };
            if !legacy {
                // Git 2.40 predates GIT_NO_LAZY_FETCH. Probe its equivalent
                // command-line switch directly to account for backports.
                if git()
                    .args(["--no-lazy-fetch", "--version"])
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    return ScoutGit::SupportsNoLazyFetch;
                }
                // A live scout can run without private repository discovery.
                // Apply the same Git floor here: by 2.40, 'git branch -l'
                // lists branches and no longer creates one.
                let Some((release, name)) = version(git()) else {
                    return ScoutGit::Unavailable;
                };
                if release < MIN_GIT_VERSION {
                    return ScoutGit::TooOld(name);
                }
            }
            ScoutGit::Legacy {
                partial: partial_clone(git()),
            }
        })
        .await
        .unwrap_or_default()
    }
}

fn version(mut git: Command) -> Option<((u32, u32), String)> {
    let output = git.arg("--version").stdout(Stdio::piped()).output().ok()?;
    output.status.success().then_some(())?;
    let text = std::str::from_utf8(&output.stdout).ok()?;
    // Only carry the numeric release into the policy's refusal, never a
    // vendor string or other arbitrary command output.
    let name = text
        .trim()
        .strip_prefix("git version ")?
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?;
    let mut parts = name.split('.');
    let release = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    Some((release, name.to_owned()))
}

/// Modern clones can have only remote.<name>.promisor. An unreadable
/// configuration or malformed entry must not unlock object reads.
fn partial_clone(mut git: Command) -> bool {
    let Ok(output) = git
        // GIT_CONFIG redirects 'git config' but not the commands it guards.
        .env_remove("GIT_CONFIG")
        .args([
            "config",
            "--null",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ])
        .stdout(Stdio::piped())
        .output()
    else {
        return true;
    };
    if !output.status.success() {
        return output.status.code() != Some(1); // 1 means no matches
    }
    String::from_utf8_lossy(&output.stdout)
        .split_terminator('\0')
        .any(|entry| {
            let Some((key, value)) = entry.split_once('\n') else {
                return true;
            };
            key.eq_ignore_ascii_case("extensions.partialclone")
                || !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "false" | "no" | "off" | "0"
                )
        })
}

impl ScoutGit {
    pub(crate) fn object_reads(&self, policy: &Policy) -> Result<Vec<fusor_policy::Rule>, String> {
        let mut reads = Vec::new();
        if matches!(self, Self::Unavailable | Self::TooOld(_)) {
            reads.push(rule(policy, "Bash(git *)")?);
        } else if matches!(self, Self::Legacy { .. }) {
            // Cover global options like --no-pager, with or without arguments.
            for sub in ["log", "show", "blame", "diff", "grep", "rev-parse"] {
                for pattern in [
                    format!("git {sub} *"),
                    format!("git * {sub}"),
                    format!("git * {sub} *"),
                ] {
                    reads.push(rule(policy, &format!("Bash({pattern})"))?);
                }
            }
        }
        Ok(reads)
    }

    pub(crate) fn restrict(&self, policy: &mut Policy) -> Result<(), String> {
        match self {
            Self::Unavailable | Self::TooOld(_) => {
                let (major, minor) = MIN_GIT_VERSION;
                let reason = if let Self::TooOld(version) = self {
                    format!("this machine has {version}")
                } else {
                    "the installed version could not be determined".into()
                };
                policy.deny.push(rule(
                    policy,
                    &format!("GitObjectRead(Scouts need git {major}.{minor} or newer; {reason}.)"),
                )?);
                policy.deny.extend(self.object_reads(policy)?);
            }
            Self::Legacy { partial: true } => {
                // The policy quotes the rule in its refusal. Name the reason
                // on the additional permission and deny the Bash forms too.
                policy.deny.push(rule(
                    policy,
                    "GitObjectRead(this Git cannot disable lazy fetching in a partial clone)",
                )?);
                policy.deny.extend(self.object_reads(policy)?);
            }
            Self::Legacy { partial: false } => policy.allow.push(rule(policy, "GitObjectRead")?),
            Self::SupportsNoLazyFetch => {}
        }
        Ok(())
    }
}

fn rule(policy: &Policy, text: &str) -> Result<fusor_policy::Rule, String> {
    fusor_policy::parse_rule(
        text,
        fusor_config::RuleOrigin {
            scope: fusor_config::Scope::Flag,
            base_dir: policy.project_root.clone(),
        },
    )
    .map_err(|e| e.to_string())
}
