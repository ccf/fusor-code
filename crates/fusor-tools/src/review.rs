//! Local Bash evidence. A record belongs to one invocation. Keep the raw
//! paths out of logs and model input, even when output has been redacted.

use std::collections::BTreeMap;
use std::fs::{FileType, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use fusor_git::{fusorignore::SessionIgnore, secret};
use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate, path_operands};
use fusor_protocol::Decision;
use serde_json::json;

use crate::{ToolCtx, lock};

/// Recorded independently of output. Never infer an outcome from text
/// supplied by a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    Exit(i32),
    Signal(i32),
    TimedOut,
    Interrupted,
}

impl std::fmt::Display for CommandStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exit(code) => write!(f, "exit {code}"),
            Self::Signal(signal) => write!(f, "signal {signal}"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Interrupted => f.write_str("interrupted"),
        }
    }
}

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

struct Operand {
    identity: Identity,
    allowed: bool,
}

/// Literal paths as Bash saw them before it started. Missing or unreadable
/// operands cannot qualify later, even if a file appears at the same path.
pub struct BashInvocation {
    command: String,
    cwd: PathBuf,
    operands: BTreeMap<PathBuf, Operand>,
}

impl BashInvocation {
    /// Capture before executing, with the effective policy for this call.
    /// Never reconstruct an invocation from the filesystem at review time.
    pub fn capture(command: &str, cwd: &Path, policy: &Policy) -> Self {
        let mut run = Self {
            command: command.to_owned(),
            cwd: cwd.to_owned(),
            operands: BTreeMap::new(),
        };
        let checks = PathChecks::new(policy);
        let (Some(root), Some(dir), Ok(paths)) = (
            checks.root(),
            checks.relative(cwd),
            path_operands(command, cwd, &policy.home),
        ) else {
            return run;
        };
        // A policy matcher can be refreshed after this command. Save its
        // decision now and also honor exclusions on disk at the time of use.
        let ignore = SessionIgnore::load(&policy.project_root, &policy.fusor_dir, None, None).ok();
        for op in paths.paths {
            if !op.literal || run.operands.contains_key(&op.path) {
                continue;
            }
            let Some(relative) = checks.relative(&op.path) else {
                continue;
            };
            let Some(identity) = Identity::read(&op.path, &root.join(relative)) else {
                continue;
            };
            let allowed = identity.kind.is_file()
                && !identity.was_link
                && !secret::is_secret_name(relative)
                && ignore.as_ref().is_some_and(|i| {
                    !i.matches_as_written(relative, false) && !i.matches_as_written(relative, true)
                })
                && checks.allows(relative, dir);
            run.operands.insert(op.path, Operand { identity, allowed });
        }
        run
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The caller must independently check the current read and edit policy.
    pub fn matches(&self, command: &str, cwd: &Path, path: &Path) -> bool {
        self.command == command
            && self.cwd == cwd
            && self.operands.get(path).is_some_and(|op| {
                op.allowed
                    && Identity::read(path, &op.identity.canonical).as_ref() == Some(&op.identity)
            })
    }
}

/// Request-local evidence. Never put the invocation in the tool result or log.
pub struct RecordedCommand {
    pub invocation: BashInvocation,
    pub status: CommandStatus,
    pub output: String,
}

pub(crate) struct BashRecording {
    pub(crate) policy: Policy,
    pub(crate) completed: Mutex<Option<RecordedCommand>>,
}

impl ToolCtx {
    /// Arm recording for one Bash call. A new call never inherits evidence
    /// from a previous failed or interrupted invocation.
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
