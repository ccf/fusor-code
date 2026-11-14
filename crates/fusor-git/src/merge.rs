//! Merges in the bare harness repo: a three-way merge of trees, a commit of the result and a
//! compare-and-swap advance of a harness ref. No work tree is involved at any point.
//!
//! Every commit here is written as [`HARNESS_IDENT`](crate::HARNESS_IDENT), with
//! `user.useConfigOnly`, so integration and landing commits read the same on every machine and
//! never borrow an identity from the host or the user's config.

use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use fusor_protocol::task::GitSha;

use crate::harness::HarnessRepo;
use crate::runner::GitError;

/// The result of [`three_way`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The merged tree.
    Clean { tree: GitSha },
    /// The paths that conflicted. The conflicted tree is never returned, so no caller can
    /// commit or land a tree holding conflict markers.
    Conflict { paths: Vec<PathBuf> },
}

/// Merges `ours` and `theirs` (commits) with `base` as the merge base
/// (`merge-tree --write-tree --merge-base`). It writes objects but no ref. git's exit status
/// decides: a merge git does not call clean is a conflict even when no file holds markers.
pub fn three_way(
    h: &HarnessRepo,
    base: &GitSha,
    ours: &GitSha,
    theirs: &GitSha,
) -> Result<MergeOutcome, GitError> {
    let m = h.merge_tree(base, ours, theirs)?;
    if m.clean {
        return Ok(MergeOutcome::Clean { tree: m.tree });
    }
    if !m.conflicts.is_empty() {
        return Ok(MergeOutcome::Conflict { paths: m.conflicts });
    }
    // git called it a conflict but named no path: the paths both sides changed, or failing
    // that every path either side changed.
    let changed = |to: &GitSha| -> Result<BTreeSet<PathBuf>, GitError> {
        Ok(h.diff_tree(base, to)?.into_iter().map(|c| c.path).collect())
    };
    let (a, b) = (changed(ours)?, changed(theirs)?);
    let both: Vec<PathBuf> = a.intersection(&b).cloned().collect();
    let paths = if both.is_empty() {
        a.union(&b).cloned().collect()
    } else {
        both
    };
    Ok(MergeOutcome::Conflict { paths })
}

/// Commits `tree` with `parents` and `msg` (`commit-tree`), unsigned, as the harness identity.
pub fn commit(
    h: &HarnessRepo,
    tree: &GitSha,
    parents: &[GitSha],
    msg: &str,
) -> Result<GitSha, GitError> {
    h.commit_tree(tree, parents, msg)
}

/// Moves the harness ref `r#ref` (under `refs/fusor/`) from `old` to `new` (`update-ref` with
/// the old value). An `Err` means the ref was not at `old`, or is not a harness ref, and nothing
/// changed.
pub fn advance(h: &HarnessRepo, r#ref: &str, new: &GitSha, old: &GitSha) -> Result<(), GitError> {
    h.update_ref(r#ref, new, Some(old))
}

/// One path of [`commit_edits`]: set to `entry`, `(mode, object ID)`, or deleted when `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub path: PathBuf,
    pub entry: Option<(u32, GitSha)>,
}

/// The modes [`commit_edits`] writes: a file, an executable, a symlink or a gitlink.
const EDIT_MODES: [u32; 4] = [0o100644, 0o100755, 0o120000, 0o160000];

/// Commits `base`'s tree with `edits` applied, as the harness identity, to `to_ref` (under
/// `refs/fusor/`), and returns the commit. Each edit names an object already in the repo (or
/// a gitlink's commit), so no content is streamed; each path is C-quoted as the capture
/// quotes it, and must be a plain relative path with no `.git` name. Nothing touches a work
/// tree. Landing uses it to record the tree it actually wrote (PR #51).
pub fn commit_edits(
    h: &HarnessRepo,
    base: &GitSha,
    edits: &[Edit],
    to_ref: &str,
    msg: &str,
) -> Result<GitSha, GitError> {
    // The same check `update_ref` makes (Task 19).
    crate::harness::check_ref_name(to_ref)?;
    let mut lines = Vec::new();
    for e in edits {
        // The raw bytes, split on `/`: `Path::components` would fold `a//b`, `a/./b` and a
        // trailing `/` into a plain path (Task 19).
        let raw = e.path.as_os_str().as_bytes();
        let ok = !raw.is_empty()
            && raw.split(|b| *b == b'/').all(|n| {
                !n.is_empty()
                    && n != b"."
                    && n != b".."
                    && !n.contains(&0)
                    && !matches!(
                        crate::gitname::classify(n),
                        crate::gitname::GitName::Exact | crate::gitname::GitName::Variant
                    )
            });
        if !ok {
            return Err(GitError::Refused(format!(
                "{} is not a plain relative path",
                e.path.display()
            )));
        }
        match &e.entry {
            Some((mode, sha)) => {
                if !EDIT_MODES.contains(mode) {
                    return Err(GitError::Refused(format!(
                        "mode {mode:o} is not a file entry"
                    )));
                }
                lines.extend_from_slice(format!("M {mode:o} {sha} ").as_bytes());
            }
            None => lines.extend_from_slice(b"D "),
        }
        crate::capture::quote(e.path.as_os_str().as_bytes(), &mut lines);
        lines.push(b'\n');
    }
    let (name, email) = crate::HARNESS_IDENT;
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut stream = format!(
        "commit {to_ref}\ncommitter {name} <{email}> {when} +0000\ndata {}\n{msg}\nfrom {base}\n",
        msg.len()
    )
    .into_bytes();
    stream.extend_from_slice(&lines);
    h.fast_import(&stream)?;
    h.resolve(to_ref)?
        .ok_or_else(|| GitError::Refused(format!("{to_ref} was not written")))
}
