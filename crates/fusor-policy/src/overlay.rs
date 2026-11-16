//! What a session adds to its policy while it runs: exact-command grants (Ruling 13) and
//! takeover write roots (Ruling 42), plus the policy-file hashes that tell when the files a
//! policy was built from have changed.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use fusor_config::{ConfigPaths, PROJECT_SETTINGS_FILES, RuleOrigin, Scope};
use fusor_protocol::task::TaskId;
use sha2::{Digest, Sha256};

use crate::evaluate::{IgnoredPaths, Policy};
use crate::lexer::lex;
use crate::readonly::harmless_prefix;
use crate::rule::{Rule, parse_rule};
use crate::shell::{
    Redirect, SHELLS, SimpleCommand, Strip, basename, nested_scripts, split_commands,
    strip_wrappers, tail_scripts,
};

/// Who a grant applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantScope {
    /// One task's sidekick.
    Task(TaskId),
    /// The lead and every task of the session.
    Session,
}

/// Why a command cannot become an exact grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantError {
    pub command: String,
    pub reason: String,
}

impl fmt::Display for GrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot grant {:?}: {}", self.command, self.reason)
    }
}

impl std::error::Error for GrantError {}

/// A session's runtime additions to its policy, held in memory and never written to a
/// settings file. Sessions call [`PolicyOverlay::apply`] for every tool call, so a change
/// takes effect on the next call.
#[derive(Debug, Default)]
pub struct PolicyOverlay {
    grants: Mutex<Vec<(Rule, GrantScope)>>,
    write_roots: RwLock<Vec<PathBuf>>,
    tasks_dir: RwLock<Option<PathBuf>>,
    keep_remote: std::sync::atomic::AtomicBool,
    /// A policy rebuilt from changed policy files, which takes the place of the session's
    /// own from the next call (Ruling 87, amended 2026-11-13).
    base: RwLock<Option<Policy>>,
    /// The session's `.fusorignore` matcher, kept apart from `base` so a rebuilt base keeps
    /// it (Ruling 87: what plan 2 adds to the policy goes through the overlay).
    ignored: RwLock<Option<Arc<dyn IgnoredPaths>>>,
    /// The lead's overlay, for a sidekick's: its session grants apply here too, so a grant
    /// for the session reaches every task, those already running included.
    parent: RwLock<Option<Arc<PolicyOverlay>>>,
}

impl PolicyOverlay {
    pub fn new() -> Self {
        Self::default()
    }

    /// `base`, or the rebuilt policy set with [`PolicyOverlay::set_base`] in its place, with
    /// the grants for `task` (and the session's) appended to `allow`, the write roots added
    /// to `extra_write_roots`, the supervisor's tasks root, when set, as `tasks_dir`, and the
    /// session's `.fusorignore` matcher, when set, as `ignored`.
    pub fn apply(&self, base: &Policy, task: Option<TaskId>) -> Policy {
        let mut p = self
            .base
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| base.clone());
        // Copied over whatever the base holds: a rebuilt base never drops it.
        if let Some(m) = self.ignored() {
            p.ignored = Some(m);
        }
        if let Some(parent) = self
            .parent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            p.allow.extend(
                parent
                    .grants()
                    .into_iter()
                    .filter(|(_, scope)| *scope == GrantScope::Session)
                    .map(|(rule, _)| rule),
            );
        }
        let grants = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        p.allow.extend(
            grants
                .iter()
                .filter(|(_, scope)| match scope {
                    GrantScope::Session => true,
                    GrantScope::Task(t) => task == Some(*t),
                })
                .map(|(rule, _)| rule.clone()),
        );
        let roots = self.write_roots.read().unwrap_or_else(|e| e.into_inner());
        p.extra_write_roots.extend(roots.iter().cloned());
        // The supervisor owns the tasks root, so its path wins over the base policy's
        // (review m7).
        if let Some(t) = self
            .tasks_dir
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            p.tasks_dir = Some(t);
        }
        p
    }

    /// Grants exactly `command`: one exact `Bash(...)` rule per sub-command, as an allow
    /// rule matches it (safe wrappers removed). Refuses, adding nothing, a command that does
    /// not parse fully (both tree-sitter and the strict lexer must read it, the same way),
    /// any shell, `eval`, `source` or `exec`, a nested script, a word known only at run
    /// time, a loop or function body, a redirect to a file, an assignment other than a
    /// locale or display setting, and a word holding `*` or a blank, which an exact rule
    /// could not keep exact. Returns the rules added.
    pub fn add_exact(&self, command: &str, scope: GrantScope) -> Result<Vec<Rule>, GrantError> {
        let err = |reason: &str| GrantError {
            command: command.to_owned(),
            reason: reason.to_owned(),
        };
        let parsed =
            split_commands(command).map_err(|e| err(&format!("it cannot be parsed: {e}")))?;
        let lexed = lex(command).map_err(|e| {
            err(&format!(
                "it is outside the narrow grammar automatic approval reads: {e}"
            ))
        })?;
        let argvs = |cmds: &[SimpleCommand]| -> Vec<Vec<String>> {
            cmds.iter().map(|c| c.argv.clone()).collect()
        };
        if argvs(&parsed) != argvs(&lexed) {
            return Err(err("its two readings disagree"));
        }
        if parsed.is_empty() {
            return Err(err("it holds no command"));
        }
        let mut rules = Vec::new();
        for c in &parsed {
            rules.push(exact_rule(c).map_err(|reason| err(&reason))?);
        }
        let mut grants = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        for rule in &rules {
            if !grants.iter().any(|(r, s)| r == rule && *s == scope) {
                grants.push((rule.clone(), scope));
            }
        }
        Ok(rules)
    }

    /// Replaces the extra write roots (Ruling 42): a task's `work/` during a takeover, none
    /// after it.
    pub fn set_write_roots(&self, roots: Vec<PathBuf>) {
        *self.write_roots.write().unwrap_or_else(|e| e.into_inner()) = roots;
    }

    /// Sets the tasks root a lead's policy gets, over any its own policy holds, so the lead's
    /// git in a task directory needs a person, write root or not (Ruling 79). The supervisor
    /// that owns the tasks root sets it.
    pub fn set_tasks_dir(&self, dir: Option<PathBuf>) {
        *self.tasks_dir.write().unwrap_or_else(|e| e.into_inner()) = dir;
    }

    /// Sets `sidekick.keepRemoteCredentials` for the lead's commands in the tasks root, whose
    /// environment is stripped as a sidekick's is (review D2).
    pub fn set_keep_remote_credentials(&self, keep: bool) {
        self.keep_remote
            .store(keep, std::sync::atomic::Ordering::Relaxed);
    }

    /// `sidekick.keepRemoteCredentials` for the lead's commands in the tasks root.
    pub fn keep_remote_credentials(&self) -> bool {
        self.keep_remote.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sets the policy that takes the place of the session's own from the next call: one
    /// rebuilt from changed policy files (Ruling 87, amended 2026-11-13). `None` restores the
    /// session's own.
    pub fn set_base(&self, base: Option<Policy>) {
        *self.base.write().unwrap_or_else(|e| e.into_inner()) = base;
    }

    /// Sets the session's `.fusorignore` matcher, which [`PolicyOverlay::apply`] puts in every
    /// policy it gives, a rebuilt base's included. The session's ignore set only grows
    /// (Ruling S12), so `None` leaves a matcher already set in place.
    pub fn set_ignored(&self, matcher: Option<Arc<dyn IgnoredPaths>>) {
        if let Some(m) = matcher {
            *self.ignored.write().unwrap_or_else(|e| e.into_inner()) = Some(m);
        }
    }

    /// The session's `.fusorignore` matcher, if one is set.
    pub fn ignored(&self) -> Option<Arc<dyn IgnoredPaths>> {
        self.ignored
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The current extra write roots.
    pub fn write_roots(&self) -> Vec<PathBuf> {
        self.write_roots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Takes the session grants of `parent`, the lead's overlay, as this one's own from the
    /// next call on.
    pub fn set_parent(&self, parent: Option<Arc<PolicyOverlay>>) {
        *self.parent.write().unwrap_or_else(|e| e.into_inner()) = parent;
    }

    /// Every grant so far, in order.
    pub fn grants(&self) -> Vec<(Rule, GrantScope)> {
        self.grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// The exact rule for one simple command, or why it cannot have one.
fn exact_rule(c: &SimpleCommand) -> Result<Rule, String> {
    if c.non_literal {
        return Err("it has a word known only at run time".into());
    }
    if c.repeats {
        return Err("it runs in a loop or function body".into());
    }
    if c.assignments.iter().any(|(n, _)| !harmless_prefix(n)) {
        return Err("it sets a variable".into());
    }
    if !c.redirects.iter().all(Redirect::allows_approval) {
        return Err("it redirects to a file".into());
    }
    let name = strip_wrappers(&c.argv, Strip::All)
        .first()
        .map(|n| basename(n))
        .ok_or("it runs no program")?;
    if SHELLS.contains(&name.as_str())
        || matches!(name.as_str(), "eval" | "source" | "." | "exec")
        || {
            let (scripts, unread) = nested_scripts(&c.argv);
            unread || !scripts.is_empty()
        }
        || {
            let (tail, unjudged) = tail_scripts(&c.argv);
            unjudged || !tail.is_empty()
        }
    {
        return Err(format!("`{name}` runs any command it is given"));
    }
    let argv = strip_wrappers(&c.argv, Strip::Safe);
    if argv.is_empty() {
        return Err("it runs no program".into());
    }
    if let Some(w) = argv
        .iter()
        .find(|w| w.is_empty() || w.contains('*') || w.chars().any(char::is_whitespace))
    {
        return Err(format!("the word {w:?} cannot be kept exact in a rule"));
    }
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: PathBuf::from("/"),
    };
    parse_rule(&format!("Bash({})", argv.join(" ")), origin).map_err(|e| e.to_string())
}

/// The SHA-256 (lowercase hex) of every file a policy is built from: the managed settings
/// file and its drop-ins, the `--settings` flag file (relative to `paths.cwd`, as the loader
/// reads it), the project's settings files under `project_root`, Fusor's and Claude's user
/// settings, and the trust file. A missing file maps to `absent` and one that
/// cannot be read to `unreadable: <error>`, so creating, changing or deleting any of them
/// changes the map.
pub fn hash_policy_files(
    paths: &ConfigPaths,
    project_root: &Path,
    flag_file: Option<&Path>,
) -> BTreeMap<PathBuf, String> {
    let mut files = Vec::new();
    if let Some(dir) = &paths.managed_dir {
        files.push(dir.join("managed-settings.json"));
        if let Ok(entries) = std::fs::read_dir(dir.join("managed-settings.d")) {
            files.extend(entries.flatten().map(|e| e.path()).filter(|p| {
                p.extension().is_some_and(|e| e == "json")
                    && p.file_name()
                        .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
            }));
        }
    }
    if let Some(flag) = flag_file {
        files.push(paths.cwd.join(flag));
    }
    files.extend(
        PROJECT_SETTINGS_FILES
            .iter()
            .map(|(_, rel)| project_root.join(rel)),
    );
    files.push(paths.fusor_dir.join("settings.json"));
    files.push(paths.claude_dir.join("settings.json"));
    files.push(paths.fusor_dir.join("trust.json"));
    files
        .into_iter()
        .map(|f| {
            let hash = match std::fs::read(&f) {
                Ok(bytes) => hex(&Sha256::digest(&bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => "absent".to_owned(),
                Err(e) => format!("unreadable: {e}"),
            };
            (f, hash)
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0xf) as usize] as char);
    }
    s
}
