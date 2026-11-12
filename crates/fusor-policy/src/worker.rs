//! A sidekick's path limits with the sandbox off (Ruling 15) and the harness's own tools
//! (Ruling 46).
//!
//! A worker policy is the lead's policy with `project_root` moved to the task's `work/`, so
//! M0's outside-project rules escalate everything else and its protected names apply
//! relative to `work/`. [`WorkerLimits`] adds what M0 has no notion of:
//!
//! - a hard Deny on any write, by a file tool or a parsed command, under `~/.fusor`,
//!   `~/.claude`, the user repo and its `.git`, and the tasks root except the worker's own
//!   task directory, in every mode;
//! - no prompt for reads anywhere in the task directory, or for file-tool edits inside
//!   `work/` that M0 does not protect, in every mode but `plan`;
//! - reads under the toolchain directories, except secret paths;
//! - an Ask for anything else outside the task directory: no allow rule, read-only command
//!   or file-tool read approves a working directory or a path outside it.
//!
//! Bash writes inside `work/` get no exception: a redirect to a file asks as M0's lexer gate
//! says. This guards against accidents, not a hostile agent.

use std::path::{Path, PathBuf};

use fusor_config::{RuleOrigin, Scope};
use fusor_protocol::task::Capabilities;

use crate::evaluate::Policy;
use crate::paths::{fold, forms, has_broken_link, has_unresolved_link, secret_file_name};
use crate::rule::parse_rule;

/// The lead's harness tools: Allow for a lead unless a deny or ask rule names them, Deny
/// for a sidekick (Ruling 46).
pub const LEAD_TOOLS: [&str; 5] = ["Plan", "Delegate", "TaskReview", "ReadDiff", "Landing"];

/// The sidekick's harness tool: Allow for a worker unless a deny or ask rule names it.
pub const WORKER_TOOLS: [&str; 1] = ["Report"];

/// Directories a sidekick may read without a prompt, secret paths aside (Ruling 15). `~/`
/// is the policy's home. These are cache subdirectories, never `~/.cache` whole, because
/// tools keep credentials there.
pub const TOOLCHAIN_DIRS: &[&str] = &[
    "/usr",
    "/opt",
    "/Library/Developer",
    "/nix/store",
    "~/.rustup",
    "~/.cargo/registry",
    "~/.cargo/git",
    "~/.npm",
    "~/.cache/pip",
    "~/.cache/uv",
    "~/.cache/go-build",
];

/// [`TOOLCHAIN_DIRS`] with `~/` resolved against `home`.
pub fn toolchain_dirs(home: &Path) -> Vec<PathBuf> {
    TOOLCHAIN_DIRS
        .iter()
        .map(|d| match d.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(d),
        })
        .collect()
}

/// A sidekick's path limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLimits {
    /// The task directory: reads anywhere in it need no prompt.
    pub task_dir: PathBuf,
    /// Writes under any of these are denied. The entry equal to the policy's `tasks_dir`
    /// does not cover `task_dir`.
    pub never_write: Vec<PathBuf>,
    /// Reads under these need no prompt unless the path is secret.
    pub toolchain_dirs: Vec<PathBuf>,
}

impl Policy {
    /// A sidekick's policy built from the lead's `base`: `project_root` is `work_dir`, the
    /// never-write list is Ruling 15's (`fusor_dir`, `~/.claude`, the user repo and its
    /// `.git`, and `tasks_dir`, which does not cover `task_dir`), the capability deny rules
    /// are added to the base's rules, and the mode and `unattended` are the base's. A
    /// capability rule that does not parse goes to `invalid_rules`, as M0 does with
    /// settings.
    pub fn for_worker(
        base: &Policy,
        task_dir: &Path,
        work_dir: &Path,
        tasks_dir: &Path,
        user_repo: &Path,
        caps: &Capabilities,
    ) -> Policy {
        let mut p = base.clone();
        p.project_root = work_dir.to_path_buf();
        p.extra_write_roots = Vec::new();
        p.tasks_dir = Some(tasks_dir.to_path_buf());
        let origin = RuleOrigin {
            scope: Scope::Flag,
            base_dir: work_dir.to_path_buf(),
        };
        for text in &caps.deny {
            match parse_rule(text, origin.clone()) {
                Ok(rule) => p.deny.push(rule),
                Err(e) => p.invalid_rules.push(e),
            }
        }
        p.worker = Some(WorkerLimits {
            task_dir: task_dir.to_path_buf(),
            never_write: vec![
                base.fusor_dir.clone(),
                base.home.join(".claude"),
                user_repo.to_path_buf(),
                user_repo.join(".git"),
                tasks_dir.to_path_buf(),
            ],
            toolchain_dirs: toolchain_dirs(&base.home),
        });
        p
    }
}

/// Whether a path under a toolchain directory is secret: M0's secret file names, Spike
/// 17's secret-name rule, any file named `token` (which covers `*/huggingface/token`).
pub fn is_toolchain_secret(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(fold(&n.to_string_lossy())),
            _ => None,
        })
        .collect();
    let Some((name, dirs)) = parts.split_last() else {
        return false;
    };
    name == "token"
        || secret_file_name(name)
        || spike17_secret_name(name)
        || dirs
            .iter()
            .any(|d| SPIKE17_SECRET_DIRS.contains(&d.as_str()))
}

/// Spike 17's secret-name rule, as `fusor_git::secret` keeps it (a test pins the two
/// together). Names arrive case-folded.
const SPIKE17_SECRET_EXTENSIONS: [&str; 8] = [
    "pem", "key", "p12", "pfx", "jks", "keystore", "ppk", "tfvars",
];
const SPIKE17_SECRET_NAMES: [&str; 8] = [
    ".env",
    ".envrc",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "credentials",
    "credentials.json",
];
const SPIKE17_SSH_KEYS: [&str; 4] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
const SPIKE17_SECRET_DIRS: [&str; 4] = [".ssh", ".gnupg", ".aws", ".docker"];

fn spike17_secret_name(name: &str) -> bool {
    SPIKE17_SECRET_NAMES.contains(&name)
        || name.starts_with(".env.")
        // `.pub` halves count too: refusing more is the safe side.
        || SPIKE17_SSH_KEYS.iter().any(|k| name.starts_with(k))
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| SPIKE17_SECRET_EXTENSIONS.contains(&ext))
}

/// A worker's limits with every anchor in its written and link-resolved forms, built once
/// per call.
pub(crate) struct WorkerCx {
    task: Vec<PathBuf>,
    work: Vec<PathBuf>,
    /// Each never-write entry's forms, and whether it is the tasks root (which does not
    /// cover the task directory).
    never: Vec<(PathBuf, Vec<PathBuf>, bool)>,
    toolchain: Vec<PathBuf>,
}

impl WorkerCx {
    pub(crate) fn new(p: &Policy) -> Option<Self> {
        let w = p.worker.as_ref()?;
        let tasks_forms = p.tasks_dir.as_deref().map(forms).unwrap_or_default();
        Some(Self {
            task: forms(&w.task_dir),
            work: forms(&p.project_root),
            never: w
                .never_write
                .iter()
                .map(|e| {
                    let f = forms(e);
                    let is_tasks = f.iter().any(|x| tasks_forms.contains(x));
                    (e.clone(), f, is_tasks)
                })
                .collect(),
            toolchain: w.toolchain_dirs.iter().flat_map(|d| forms(d)).collect(),
        })
    }

    /// The never-write entry a write to `path` (joined, not normalized) falls under, if
    /// any. A path through a link loop or an unreadable link may lead anywhere, so it
    /// counts as under the first entry. Names are compared case-folded, the exemption for
    /// the task directory exactly, so folding can only deny more.
    pub(crate) fn never_write(&self, path: &Path) -> Option<&Path> {
        if has_broken_link(path) {
            return self.never.first().map(|(e, _, _)| e.as_path());
        }
        let path_forms = forms(path);
        self.never
            .iter()
            .find(|(_, entry_forms, is_tasks)| {
                path_forms.iter().any(|f| {
                    let ff = folded(f);
                    entry_forms.iter().any(|e| ff.starts_with(folded(e)))
                        && !(*is_tasks && self.task.iter().any(|t| f.starts_with(t)))
                })
            })
            .map(|(e, _, _)| e.as_path())
    }

    /// Whether some never-write entry lies under `path`, so writing all of `path` (`rm -rf`)
    /// writes it. Compared case-folded, as M0 compares protected names.
    pub(crate) fn holds_never_write(&self, path: &Path) -> bool {
        let path_forms: Vec<PathBuf> = forms(path).iter().map(|f| folded(f)).collect();
        self.never.iter().any(|(_, entry_forms, _)| {
            entry_forms
                .iter()
                .any(|e| path_forms.iter().any(|f| folded(e).starts_with(f)))
        })
    }

    /// Whether `path` lies in the task directory, as written and with its links resolved.
    pub(crate) fn inside_task(&self, path: &Path) -> bool {
        within(path, &self.task)
    }

    /// Whether `path` lies in `work/`, as written and with its links resolved.
    pub(crate) fn inside_work(&self, path: &Path) -> bool {
        within(path, &self.work)
    }

    /// Whether `path` lies under a toolchain directory and is not secret there.
    pub(crate) fn toolchain_read(&self, path: &Path) -> bool {
        within(path, &self.toolchain) && !forms(path).iter().any(|f| is_toolchain_secret(f))
    }
}

fn within(path: &Path, anchors: &[PathBuf]) -> bool {
    !has_unresolved_link(path)
        && forms(path)
            .iter()
            .all(|f| anchors.iter().any(|a| f.starts_with(a)))
}

fn folded(p: &Path) -> PathBuf {
    PathBuf::from(fold(&p.to_string_lossy()))
}
