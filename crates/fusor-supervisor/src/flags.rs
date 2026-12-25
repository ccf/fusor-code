//! The flags the runtime raises on an Edit result for the lead and the user to review
//! (Rulings 21, 23 and 53), and the merge-time approval they call for (Rulings 53 and 70).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fusor_agent::approval::MergeCause;
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, ProtectedClass, TaskBrief};
use sha2::{Digest, Sha256};

use crate::Limits;
use crate::manifest::{gated_classes, is_manifest};
use crate::protected::{classify, is_test_setup};

/// Lockfiles (Ruling 23): flagged `LockfileChanged` and kept out of the packet's hunks.
pub const LOCKFILES: [&str; 12] = [
    "Cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "go.sum",
    "composer.lock",
];

const MODE_SYMLINK: u32 = 0o120000;
const MODE_FILE: u32 = 0o100644;
const MODE_EXEC: u32 = 0o100755;

/// Whether `path` names a lockfile, at any depth.
pub fn is_lockfile(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| LOCKFILES.contains(&n))
}

/// The flags of a result: `capture_flags` (raised by the capture), then those of each
/// change. `program_paths` are repo-relative, as `FileChange` paths are, and each stands for
/// every path under it. `read_blob` returns a blob's bytes by object ID, for the manifest
/// checks; `None` counts as unreadable.
///
/// - A protected path is flagged once per class, except tests and snapshots (other than
///   test setup files such as `conftest.py`) when the brief sets `may_edit_tests`;
///   test-runner config is always flagged. A removed path in the tests class is always `RemovedTest`.
/// - `OutsideBrief` is a path not under any `brief.files` entry or that entry's parent
///   directory. A top-level entry's parent is the repo root, which would cover every path, so
///   it covers only the entry itself.
/// - A path under a program path, compared without regard to ASCII case, is `InTreeProgram`
///   with the setting that names it.
/// - A link whose mode or target changed is `Symlink`, a regular file whose executable bit
///   changed is `ModeChange`, and a changed lockfile is `LockfileChanged`.
/// - A changed manifest is `Manifest`. A change to its embedded runner or build config is
///   also a `ToolConfig` (or, for Cargo's `build`, `BuildScripts`) protected path, which
///   needs approval; see [`crate::manifest`].
///
/// Each flag appears once, in the order first raised.
pub fn compute(
    changes: &[FileChange],
    brief: &TaskBrief,
    program_paths: &[(String, PathBuf)],
    capture_flags: Vec<Flag>,
    read_blob: &dyn Fn(&str) -> Option<Vec<u8>>,
    limits: &Limits,
) -> Vec<Flag> {
    let mut flags = capture_flags;
    let mut raise = |f: Flag| {
        if !flags.contains(&f) {
            flags.push(f);
        }
    };
    for c in changes {
        let path = &c.path;
        let classes = classify(path);
        for &class in &classes {
            // `may_edit_tests` covers test files only: never runner config or test setup files.
            let test_like = matches!(class, ProtectedClass::Tests | ProtectedClass::Snapshots)
                && !is_test_setup(path);
            if !(test_like && brief.may_edit_tests) {
                raise(Flag::ProtectedPath {
                    path: path.clone(),
                    class,
                });
            }
        }
        if classes.contains(&ProtectedClass::Tests) && c.before.is_some() && c.after.is_none() {
            raise(Flag::RemovedTest { path: path.clone() });
        }
        if !in_brief(path, &brief.files) {
            raise(Flag::OutsideBrief { path: path.clone() });
        }
        for (setting, program) in program_paths {
            if starts_with_folded(path, program) {
                raise(Flag::InTreeProgram {
                    path: path.clone(),
                    setting: setting.clone(),
                });
            }
        }
        if c.after.as_ref().is_some_and(|(m, _)| *m == MODE_SYMLINK) && c.before != c.after {
            raise(Flag::Symlink { path: path.clone() });
        }
        let before = c.before.as_ref().map(|(m, _)| *m);
        let after = c.after.as_ref().map(|(m, _)| *m);
        if let (Some(b), Some(a)) = (before, after)
            && b != a
            && [MODE_FILE, MODE_EXEC].contains(&b)
            && [MODE_FILE, MODE_EXEC].contains(&a)
        {
            raise(Flag::ModeChange { path: path.clone() });
        }
        if is_lockfile(path) {
            raise(Flag::LockfileChanged { path: path.clone() });
        }
        if is_manifest(path) {
            raise(Flag::Manifest { path: path.clone() });
            let side = |s: &Option<(u32, String)>| s.as_ref().map(|(_, sha)| read_blob(sha));
            let sides = (side(&c.before), side(&c.after));
            for class in gated_classes(path, sides.0, sides.1, limits.manifest_parse_bytes) {
                raise(Flag::ProtectedPath {
                    path: path.clone(),
                    class,
                });
            }
        }
    }
    flags
}

/// Whether `path` starts with `prefix`, component by component, comparing names folded as
/// the protected paths fold them, in every form ([`crate::protected::same_name`]).
fn starts_with_folded(path: &Path, prefix: &Path) -> bool {
    let mut p = path.components();
    prefix.components().all(|want| {
        p.next().is_some_and(|got| {
            crate::protected::same_name(
                &got.as_os_str().to_string_lossy(),
                &want.as_os_str().to_string_lossy(),
            )
        })
    })
}

/// Whether `path` is one of `files`, under one, or under a non-root parent of one.
pub fn in_brief(path: &Path, files: &[PathBuf]) -> bool {
    files.iter().any(|f| {
        // `./src` names `src`.
        let f: PathBuf = f
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        if f.as_os_str().is_empty() {
            return false;
        }
        path.starts_with(&f)
            || f.parent()
                .is_some_and(|p| !p.as_os_str().is_empty() && path.starts_with(p))
    })
}

/// The paths a flag names.
pub fn paths_of(flag: &Flag) -> Vec<&Path> {
    match flag {
        Flag::ProtectedPath { path, .. }
        | Flag::RemovedTest { path }
        | Flag::OutsideBrief { path }
        | Flag::InTreeProgram { path, .. }
        | Flag::SecretName { path }
        | Flag::SecretContent { path, .. }
        | Flag::Symlink { path }
        | Flag::ModeChange { path }
        | Flag::LockfileChanged { path }
        | Flag::Manifest { path }
        | Flag::CaptureRefused { path, .. }
        | Flag::Oversize { path }
        | Flag::CrossDevice { path }
        | Flag::EmbeddedRepo { path }
        | Flag::Submodule { path }
        | Flag::Filtered { path, .. } => vec![path.as_path()],
        Flag::CaseCollision { paths } => paths.iter().map(PathBuf::as_path).collect(),
        Flag::AcceptancePassesOnBase { .. }
        | Flag::NotesTruncated
        | Flag::SelfReviewed
        | Flag::Ungated
        | Flag::GateOverride
        | Flag::BuiltOnSuperseded { .. } => Vec::new(),
    }
}

/// Use the same predicate for the approval list and its explanation.
pub(crate) fn merge_cause(flag: &Flag) -> Option<(&PathBuf, MergeCause)> {
    match flag {
        Flag::ProtectedPath { path, class } if class.is_executable() => {
            Some((path, MergeCause::Protected(*class)))
        }
        Flag::InTreeProgram { path, setting } => {
            Some((path, MergeCause::InTreeProgram(setting.clone())))
        }
        _ => None,
    }
}

/// The paths whose change needs approval before the merge (Ruling 53): those of every
/// executable-class `ProtectedPath` and every `InTreeProgram` flag, sorted, each once.
pub fn needs_merge_approval(flags: &[Flag]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = flags
        .iter()
        .filter_map(merge_cause)
        .map(|(path, _)| path.clone())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// The merge-time approval key (Ruling 70), including both sides of each listed path.
pub fn exec_key(paths: &[PathBuf], changes: &[FileChange]) -> String {
    ExecFiles::new(paths, changes).key()
}

/// The part of a Git comparison that needs approval. A retained flag can
/// name a path no longer in the diff, distinct from a deletion.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct ExecFiles(BTreeMap<PathBuf, Option<FileChange>>);

impl ExecFiles {
    pub fn new(paths: &[PathBuf], changes: &[FileChange]) -> Self {
        let mut files: BTreeMap<_, _> = paths.iter().map(|p| (p.clone(), None)).collect();
        if !files.is_empty() {
            for change in changes {
                if let Some(entry) = files.get_mut(&change.path) {
                    *entry = Some(change.clone());
                }
            }
        }
        Self(files)
    }

    pub fn changed_since(&self, approved: Option<&Self>) -> Vec<PathBuf> {
        self.0
            .iter()
            .filter(|(path, change)| approved.and_then(|a| a.0.get(*path)) != Some(*change))
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn result(&self, path: &Path) -> Option<&(u32, String)> {
        self.0.get(path)?.as_ref()?.after.as_ref()
    }

    pub fn key(&self) -> String {
        self.digest(true)
    }

    /// An old yes identifies the result but cannot prove the before side.
    pub fn legacy_key(&self) -> String {
        self.digest(false)
    }

    fn digest(&self, both_sides: bool) -> String {
        let mut h = Sha256::new();
        if both_sides {
            h.update(b"fusor merge approval v2\0");
        }
        for (path, change) in &self.0 {
            let bytes = path.as_os_str().as_encoded_bytes();
            h.update((bytes.len() as u64).to_be_bytes());
            h.update(bytes);
            let side = |entry: Option<&(u32, String)>| {
                entry.map_or("-".to_owned(), |(mode, sha)| format!("{mode:o} {sha}"))
            };
            if both_sides {
                h.update(side(change.as_ref().and_then(|c| c.before.as_ref())));
                h.update(b"\n");
            }
            h.update(side(change.as_ref().and_then(|c| c.after.as_ref())));
            h.update(b"\n");
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}
