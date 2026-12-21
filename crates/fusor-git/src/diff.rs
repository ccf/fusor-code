//! Diffs between two trees (or commits) in the harness repo: the patch, its stable patch ID,
//! per-file line counts and the file-level changes a landing applies. Every argv is built here;
//! external diff drivers and textconv never run, and renames are not detected, so a rename is
//! a deletion and an addition everywhere.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{ChangeKind, DiffStat, Flag, GitSha};
use fusor_secrets::{Redacted, Scanner};

use crate::harness::HarnessRepo;
use crate::runner::GitError;

/// Files whose entire diff must be withheld because capture found a secret
/// in the full blob. A hunk alone may lack the header that identifies a key.
/// A review using two captures must check both flag sets.
pub fn withheld(flags: &[Flag]) -> BTreeMap<&Path, &'static str> {
    flags
        .iter()
        .filter_map(|f| match f {
            Flag::SecretContent { path, .. } => Some((path.as_path(), "secret_content")),
            _ => None,
        })
        .collect()
}

/// Redact one complete file section before splitting it into hunks, numbering
/// lines or paging it. An unterminated key consumes only this file's section.
/// This complements full-blob scanning and [`withheld`].
pub fn redact_section(scanner: &Scanner, text: &str) -> Redacted {
    scanner.redact(text)
}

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
    read_diff(h, &args, |stdout| {
        let mut out = Vec::new();
        stdout
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut out)?;
        Ok((out.len() as u64 <= max_bytes).then_some(out))
    })
}

/// Stream the diff so a size limit or a cancelled comparison can stop Git
/// without waiting for the rest of the tree. None means the reader stopped early.
pub(crate) fn read_diff<T>(
    h: &HarnessRepo,
    args: &[&OsStr],
    read: impl FnOnce(std::process::ChildStdout) -> Result<Option<T>, GitError>,
) -> Result<Option<T>, GitError> {
    use std::io::Read;
    let (mut child, argv) = h.git().spawn_reader(args)?;
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let result = match child.stdout.take() {
        Some(stdout) => read(stdout),
        None => Err(std::io::Error::other("missing diff output").into()),
    };
    if !matches!(result, Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr.map(std::thread::JoinHandle::join);
        return result;
    }
    let status = child.wait().map_err(GitError::Io)?;
    let err = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
    if !status.success() {
        return Err(GitError::Failed {
            argv,
            code: status.code(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        });
    }
    result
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
    let mut changes = Vec::new();
    visit_changes(h, from, to, |change| {
        changes.push(change);
        Ok(())
    })?;
    Ok(changes)
}

pub(crate) fn visit_changes(
    h: &HarnessRepo,
    from: &GitSha,
    to: &GitSha,
    mut visit: impl FnMut(FileChange) -> Result<(), GitError>,
) -> Result<(), GitError> {
    h.visit_diff_tree(from, to, |c| {
        visit(FileChange {
            before: (c.status != 'A').then(|| (c.old_mode, c.old_sha.to_string())),
            after: (c.status != 'D').then(|| (c.new_mode, c.new_sha.to_string())),
            path: c.path,
        })
    })
}
