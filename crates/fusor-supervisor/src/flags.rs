//! The flags the runtime raises on an Edit result for the lead and the user to review
//! (Rulings 21, 23 and 53), and the merge-time approval they call for (Rulings 53 and 70).

use std::path::{Path, PathBuf};

use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, ProtectedClass, TaskBrief};
use sha2::{Digest, Sha256};

use crate::protected::classify;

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
/// every path under it.
///
/// - A protected path is flagged with its class, except tests and snapshots when the brief
///   sets `may_edit_tests`. A removed test is always flagged `RemovedTest`.
/// - `OutsideBrief` is a path not under any `brief.files` entry or that entry's parent
///   directory. A top-level entry's parent is the repo root, which would cover every path, so
///   it covers only the entry itself.
/// - A path under a program path is `InTreeProgram`, with the setting that names it.
/// - A new or changed link is `Symlink`, a regular file whose executable bit changed is
///   `ModeChange`, and a changed lockfile is `LockfileChanged`.
///
/// Each flag appears once, in the order first raised.
pub fn compute(
    changes: &[FileChange],
    brief: &TaskBrief,
    program_paths: &[(String, PathBuf)],
    capture_flags: Vec<Flag>,
) -> Vec<Flag> {
    let mut flags = capture_flags;
    let mut raise = |f: Flag| {
        if !flags.contains(&f) {
            flags.push(f);
        }
    };
    for c in changes {
        let path = &c.path;
        if let Some(class) = classify(path) {
            let test_like = matches!(class, ProtectedClass::Tests | ProtectedClass::Snapshots);
            if !(test_like && brief.may_edit_tests) {
                raise(Flag::ProtectedPath {
                    path: path.clone(),
                    class,
                });
            }
            if class == ProtectedClass::Tests && c.before.is_some() && c.after.is_none() {
                raise(Flag::RemovedTest { path: path.clone() });
            }
        }
        if !in_brief(path, &brief.files) {
            raise(Flag::OutsideBrief { path: path.clone() });
        }
        for (setting, program) in program_paths {
            if path.starts_with(program) {
                raise(Flag::InTreeProgram {
                    path: path.clone(),
                    setting: setting.clone(),
                });
            }
        }
        let before = c.before.as_ref().map(|(m, _)| *m);
        let after = c.after.as_ref().map(|(m, _)| *m);
        if after == Some(MODE_SYMLINK) && before != after {
            raise(Flag::Symlink { path: path.clone() });
        }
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
    }
    flags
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
        | Flag::Symlink { path }
        | Flag::ModeChange { path }
        | Flag::LockfileChanged { path }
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

/// The paths whose change needs approval before the merge (Ruling 53): those of every
/// executable-class `ProtectedPath` and every `InTreeProgram` flag, sorted, each once.
pub fn needs_merge_approval(flags: &[Flag]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = flags
        .iter()
        .filter_map(|f| match f {
            Flag::ProtectedPath { path, class } if class.is_executable() => Some(path.clone()),
            Flag::InTreeProgram { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// The merge-time approval key (Ruling 70): the SHA-256, in hex, of `paths` sorted, each
/// with the object ID it has after the change (`-` when deleted or not among `changes`).
/// Adding a path or changing one of their blobs changes the key.
pub fn exec_key(paths: &[PathBuf], changes: &[FileChange]) -> String {
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut h = Sha256::new();
    for p in sorted {
        let after = changes
            .iter()
            .find(|c| &c.path == p)
            .and_then(|c| c.after.as_ref())
            .map_or("-", |(_, sha)| sha.as_str());
        // The length prefix keeps any path bytes from running into the object ID.
        let bytes = p.as_os_str().as_encoded_bytes();
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
        h.update(after.as_bytes());
        h.update(b"\n");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
