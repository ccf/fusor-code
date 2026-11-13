//! Diffs between two trees (or commits) in the harness repo: the patch, its stable patch ID,
//! per-file line counts and the file-level changes a landing applies. Every argv is built here;
//! external diff drivers and textconv never run, and renames are not detected, so a rename is
//! a deletion and an addition everywhere.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{ChangeKind, DiffStat, GitSha};

use crate::harness::HarnessRepo;
use crate::runner::GitError;

/// The unified diff from `from` to `to` (`diff-tree -r -p --binary --full-index`), with binary
/// changes as git binary patches.
pub fn patch(h: &HarnessRepo, from: &GitSha, to: &GitSha) -> Result<Vec<u8>, GitError> {
    let args: Vec<&OsStr> = PATCH_ARGS
        .iter()
        .copied()
        .chain([from.as_str(), to.as_str()])
        .map(OsStr::new)
        .collect();
    Ok(h.git().run(&args, None)?.stdout)
}

/// [`patch`], read only up to `max_bytes`: `None` as soon as the patch is longer, with git
/// killed there, so a huge change is never held in memory whole.
pub fn patch_capped(
    h: &HarnessRepo,
    from: &GitSha,
    to: &GitSha,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, GitError> {
    use std::io::Read;
    let args = PATCH_ARGS
        .iter()
        .copied()
        .chain([from.as_str(), to.as_str()])
        .map(OsStr::new)
        .collect::<Vec<_>>();
    let (mut child, argv) = h.git().spawn_reader(&args)?;
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let mut out = Vec::new();
    let read = match child.stdout.take() {
        Some(stdout) => stdout
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut out),
        None => Ok(0),
    };
    if out.len() as u64 > max_bytes {
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr.map(std::thread::JoinHandle::join);
        return Ok(None);
    }
    read.map_err(GitError::Io)?;
    let status = child.wait().map_err(GitError::Io)?;
    let err = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
    if !status.success() {
        return Err(GitError::Failed {
            argv,
            code: status.code(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        });
    }
    Ok(Some(out))
}

/// `diff-tree` arguments for a patch, before the two commits.
const PATCH_ARGS: [&str; 9] = [
    "diff-tree",
    "-r",
    "-p",
    "--no-renames",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--binary",
    "--full-index",
];

/// The stable patch ID of the diff from `from` to `to` (`patch-id --stable`), which is the same
/// for the same change replayed onto another base. An empty diff has the empty ID.
pub fn patch_id(h: &HarnessRepo, from: &GitSha, to: &GitSha) -> Result<String, GitError> {
    patch_id_of(h, &patch(h, from, to)?)
}

/// The stable patch ID of `diff`, a patch [`patch`] or [`patch_capped`] returned.
pub fn patch_id_of(h: &HarnessRepo, diff: &[u8]) -> Result<String, GitError> {
    if diff.is_empty() {
        return Ok(String::new());
    }
    let args = ["patch-id", "--stable"].map(OsStr::new);
    let out = h.git().run(&args, Some(diff))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let id = text.split_whitespace().next().unwrap_or_default();
    if GitSha::parse(id).is_err() {
        return Err(GitError::Output {
            argv: vec!["patch-id".into(), "--stable".into()],
            detail: text.into_owned(),
        });
    }
    Ok(id.to_owned())
}

/// Lines added and removed per changed path (`diff-tree --numstat`), with the kind of change.
/// A binary file counts 0 and 0.
pub fn stat(h: &HarnessRepo, from: &GitSha, to: &GitSha) -> Result<Vec<DiffStat>, GitError> {
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--numstat",
        from.as_str(),
        to.as_str(),
    ]
    .map(OsStr::new);
    let out = h.git().run(&args, None)?;
    let bad = |detail: &[u8]| GitError::Output {
        argv: vec!["diff-tree".into(), "--numstat".into()],
        detail: String::from_utf8_lossy(detail).into_owned(),
    };
    let mut counts = std::collections::BTreeMap::new();
    for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let mut parts = record.splitn(3, |b| *b == b'\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(bad(record));
        };
        let num = |n: &[u8]| -> Result<u32, GitError> {
            if n == b"-" {
                return Ok(0);
            }
            std::str::from_utf8(n)
                .ok()
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| bad(record))
        };
        counts.insert(
            PathBuf::from(OsStr::from_bytes(path)),
            (num(added)?, num(removed)?),
        );
    }
    h.diff_tree(from, to)?
        .into_iter()
        .map(|c| {
            let change = match c.status {
                'A' => ChangeKind::Added,
                'D' => ChangeKind::Deleted,
                'T' => ChangeKind::TypeChanged,
                _ => ChangeKind::Modified,
            };
            let (added, removed) = counts.get(&c.path).copied().unwrap_or((0, 0));
            Ok(DiffStat {
                path: c.path,
                added,
                removed,
                change,
            })
        })
        .collect()
}

/// Every path that differs between `from` and `to`, with each side as `(mode, object ID)` and
/// `None` for absent, in `diff-tree` order (by path).
pub fn changes(h: &HarnessRepo, from: &GitSha, to: &GitSha) -> Result<Vec<FileChange>, GitError> {
    Ok(h.diff_tree(from, to)?
        .into_iter()
        .map(|c| FileChange {
            before: (c.status != 'A').then(|| (c.old_mode, c.old_sha.to_string())),
            after: (c.status != 'D').then(|| (c.new_mode, c.new_sha.to_string())),
            path: c.path,
        })
        .collect())
}
