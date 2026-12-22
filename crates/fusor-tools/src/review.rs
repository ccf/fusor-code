//! Local Bash evidence. A record belongs to one invocation. Keep the raw
//! paths out of logs and model input, even when output has been redacted.

use std::collections::BTreeMap;
use std::fs::{FileType, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use fusor_git::{fusorignore::SessionIgnore, secret};
use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate, path_operands};
use fusor_protocol::Decision;
pub use fusor_protocol::critic::CommandStatus;
use serde_json::json;

pub use crate::bash::normalize;
use crate::{ToolCtx, lock};

/// Shared policy checks at invocation and review. Absence is permitted
/// here for diffs of deleted files. Command inputs also require an identity.
pub struct PathChecks<'a> {
    read: &'a Policy,
    edit: Policy,
    root: Option<PathBuf>,
}

impl<'a> PathChecks<'a> {
    pub fn new(read: &'a Policy) -> Self {
        // Retain all rules, including worker limits, on the dry edit. A
        // bypass or a person's past approval must not admit a protected path.
        let mut edit = read.clone();
        edit.mode = PermissionMode::AcceptEdits;
        edit.unattended = true;
        Self {
            read,
            edit,
            root: read.project_root.canonicalize().ok(),
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn home(&self) -> &Path {
        &self.read.home
    }

    pub fn relative<'p>(&self, path: &'p Path) -> Option<&'p Path> {
        path.strip_prefix(&self.read.project_root)
            .ok()
            .or_else(|| path.strip_prefix(self.root.as_ref()?).ok())
    }

    pub fn allows(&self, path: &Path, dir: &Path) -> bool {
        let Some(root) = self.root.as_ref() else {
            return false;
        };
        let mut current = root.clone();
        for part in path {
            current.push(part);
            match current.symlink_metadata() {
                Ok(meta) if meta.is_dir() || meta.is_file() => {}
                // Deletions and task additions may have no live counterpart.
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                _ => return false,
            }
        }
        let written = &self.read.project_root;
        // Retain the root check, and also honor cwd-relative rules such as
        // Read(./local) in the directory where the command actually ran.
        let allowed = |base: &Path| {
            let full = base.join(path);
            self.allowed_at(base, &full)
                && (dir.as_os_str().is_empty() || self.allowed_at(&base.join(dir), &full))
        };
        allowed(written) && (written == root || allowed(root))
    }

    /// Whether a path lies in the private checkouts of tasks.
    pub fn in_tasks(&self, path: &Path) -> bool {
        self.read
            .tasks_dir
            .as_ref()
            .is_some_and(|dir| path.starts_with(dir))
    }

    fn allowed_at(&self, cwd: &Path, full: &Path) -> bool {
        let Some(name) = full.to_str() else {
            return false;
        };
        let input = json!({"file_path": name});
        let allowed = |tool, policy: &Policy| {
            let call = ToolCall {
                tool,
                input: &input,
                cwd,
            };
            matches!(evaluate(policy, &call), Decision::Allow)
        };
        allowed("Read", self.read) && allowed("Edit", &self.edit)
    }
}

#[derive(PartialEq, Eq)]
struct Identity {
    canonical: PathBuf,
    device: u64,
    inode: u64,
    size: u64,
    modified: SystemTime,
    kind: FileType,
    was_link: bool,
}

impl Identity {
    // Metadata only. An alias for the project root is expected on macOS,
    // but any redirection below it disqualifies the input.
    fn read(path: &Path, expected: &Path) -> Option<Self> {
        Self::resolved(path, expected, &path.symlink_metadata().ok()?)
    }

    fn resolved(path: &Path, expected: &Path, written: &Metadata) -> Option<Self> {
        let canonical = path.canonicalize().ok()?;
        let meta = canonical.symlink_metadata().ok()?;
        // Fail closed if resolving a non-link saw two different files.
        // A link is recorded as such and can never authorize output.
        if !written.is_symlink()
            && (written.dev() != meta.dev()
                || written.ino() != meta.ino()
                || written.len() != meta.len()
                || written.modified().ok()? != meta.modified().ok()?
                || written.file_type() != meta.file_type())
        {
            return None;
        }
        Some(Self {
            was_link: written.is_symlink() || canonical != expected,
            canonical,
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            modified: meta.modified().ok()?,
            kind: meta.file_type(),
        })
    }
}

/// Literal paths as Bash saw them before it started. Missing, unreadable or
/// withheld operands cannot qualify later, even if a file appears at the
/// same path or a rule changes.
#[derive(Default)]
pub struct BashInvocation {
    command: String,
    cwd: PathBuf,
    operands: BTreeMap<PathBuf, Identity>,
    takeover_root: Option<PathBuf>,
    unmatched: Vec<PathBuf>,
    predates_edits: AtomicBool,
    writes_files: bool,
    output_cut: bool,
    cut_after: Option<u32>,
}

impl BashInvocation {
    /// Only the command itself can be recovered. Never resample a file's
    /// identity after the original process has already run.
    pub fn recovered(command: String, cwd: PathBuf) -> Self {
        Self {
            command,
            cwd,
            ..Self::default()
        }
    }

    /// Capture before executing, with the effective policy for this call.
    /// Never reconstruct an invocation from the filesystem at review time.
    pub fn capture(command: &str, cwd: &Path, policy: &Policy) -> Self {
        let mut run = Self::recovered(command.to_owned(), cwd.to_owned());
        let active = || {
            policy.extra_write_roots.iter().filter(|root| {
                policy
                    .tasks_dir
                    .as_ref()
                    .is_none_or(|d| root.starts_with(d))
            })
        };
        let Ok(paths) = path_operands(command, cwd, &policy.home) else {
            // The words cannot be read, but where the shell stands is known.
            run.takeover_root = active()
                .find(|root| {
                    cwd.starts_with(root)
                        || root.canonicalize().is_ok_and(|root| cwd.starts_with(root))
                })
                .cloned();
            if run.takeover_root.is_none() {
                run.unmatched = active().cloned().collect();
            }
            return run;
        };
        // A lead normally starts Bash in the project and names its takeover
        // by an absolute operand or a cd. Never guess a task from the time
        // of the call or from text a program printed.
        let mut roots: Vec<_> = active()
            .filter(|root| {
                paths
                    .cwds
                    .iter()
                    .chain(paths.paths.iter().map(|op| &op.path))
                    .any(|p| p.starts_with(root))
            })
            .cloned()
            .collect();
        if roots.len() > 1 {
            run.unmatched = roots;
            return run;
        }
        run.takeover_root = roots.pop();
        let lead = PathChecks::new(policy);
        let takeover = run.takeover_root.as_ref().map(|work| Policy {
            project_root: work.clone(),
            ..policy.clone()
        });
        let task = takeover.as_ref().map(PathChecks::new);
        let checks = task.as_ref().unwrap_or(&lead);
        let (Some(root), Some(dir)) = (
            checks.root(),
            checks.relative(cwd).or_else(|| lead.relative(cwd)),
        ) else {
            return run;
        };
        // A policy matcher can be refreshed after this command. Save its
        // decision now and also honor exclusions on disk at the time of use.
        let ignore = SessionIgnore::load(&policy.project_root, &policy.fusor_dir, None, None).ok();
        for op in paths.paths {
            // Redirects such as 2>/dev/null, and writes outside this
            // checkout, cannot date checks of the reviewed files.
            if !op.literal || checks.relative(&normalize(&op.path)).is_none() {
                continue;
            }
            run.writes_files |= op.access == fusor_policy::Access::Write;
            let Some(relative) = checks.relative(&op.path) else {
                continue;
            };
            let allowed = !secret::is_secret_name(relative)
                && ignore.as_ref().is_some_and(|i| {
                    !i.matches_as_written(relative, false) && !i.matches_as_written(relative, true)
                })
                && checks.allows(relative, dir)
                && (task.is_none()
                    || (lead.allows(relative, dir) && lead.allowed_at(cwd, &op.path)));
            if allowed
                && let Some(identity) = Identity::read(&op.path, &root.join(relative))
                && identity.kind.is_file()
                && !identity.was_link
            {
                run.operands.entry(op.path).or_insert(identity);
            }
        }
        run
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Active checkouts this command may belong to, when it cannot be given
    /// to just one. Their reviews must say that a command is missing.
    pub fn unmatched(&self) -> &[PathBuf] {
        &self.unmatched
    }

    /// The unique active checkout this invocation named, if any.
    pub fn takeover_root(&self) -> Option<&Path> {
        self.takeover_root.as_deref()
    }

    /// Whether the policy identified a write operand. A program can still
    /// make other changes that only a snapshot will see.
    pub fn writes_files(&self) -> bool {
        self.writes_files
    }

    pub fn mark_predates_edits(&self) {
        self.predates_edits.store(true, Ordering::Relaxed);
    }

    pub fn predates_edits(&self) -> bool {
        self.predates_edits.load(Ordering::Relaxed)
    }

    /// The lead was shown only part of the output.
    pub fn output_cut(&self) -> bool {
        self.output_cut
    }

    /// For a retained tail, the number of output rows before the tool's
    /// truncation notice. The following row is a non-citable blank in the
    /// recording so later numbers agree with the lead's copy.
    pub fn cut_after(&self) -> Option<u32> {
        self.cut_after
    }

    /// The caller must independently check the current read and edit policy.
    pub fn matches(&self, command: &str, cwd: &Path, path: &Path) -> bool {
        self.command == command
            && self.cwd == cwd
            && self
                .operands
                .get(path)
                .is_some_and(|id| Identity::read(path, &id.canonical).as_ref() == Some(id))
    }
}

/// Request-local evidence. Never put the invocation in the tool result or log.
pub struct RecordedCommand {
    pub invocation: BashInvocation,
    pub status: CommandStatus,
    pub output: String,
}

impl RecordedCommand {
    /// Record the same excerpt the lead receives at the point where its
    /// boundaries are known. Never parse tool markers out of program text.
    pub(crate) fn excerpt(&mut self, head: &str, tail: &str, cut: bool) {
        self.output.push_str(head);
        self.invocation.output_cut = cut;
        if !tail.is_empty() {
            self.invocation.cut_after = Some(head.split('\n').count() as u32);
            self.output.push_str("\n\n");
            self.output.push_str(tail);
        }
    }
}

pub(crate) struct BashRecording {
    pub(crate) policy: Policy,
    pub(crate) completed: Mutex<Option<RecordedCommand>>,
}

impl ToolCtx {
    /// Arm recording for one Bash call. A new call never inherits evidence
    /// from a previous failed or interrupted invocation. A call dropped after
    /// its command started leaves an interrupted record without output.
    pub fn record_bash(&mut self, policy: Policy) {
        self.bash_recording = Some(Box::new(BashRecording {
            policy,
            completed: Mutex::new(None),
        }));
    }

    pub fn take_bash(&mut self) -> Option<RecordedCommand> {
        let recording = self.bash_recording.take()?;
        lock(&recording.completed).take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_operand_replaced_while_resolving_its_name_is_not_a_stable_sample() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("input");
        std::fs::write(&path, "old").unwrap();
        let first = path.symlink_metadata().unwrap();
        std::fs::rename(&path, root.join("original")).unwrap();
        std::fs::write(&path, "new").unwrap();
        assert!(Identity::resolved(&path, &path, &first).is_none());
    }
}
