//! Merges in the bare harness repo: a three-way merge of trees, a commit of the result and a
//! compare-and-swap advance of a harness ref. No work tree is involved at any point.
//!
//! Every commit here is written as [`HARNESS_IDENT`](crate::HARNESS_IDENT), with
//! `user.useConfigOnly`, so integration and landing commits read the same on every machine and
//! never borrow an identity from the host or the user's config.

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
/// (`merge-tree --write-tree --merge-base`). It writes objects but no ref.
pub fn three_way(
    h: &HarnessRepo,
    base: &GitSha,
    ours: &GitSha,
    theirs: &GitSha,
) -> Result<MergeOutcome, GitError> {
    let m = h.merge_tree(base, ours, theirs)?;
    if m.conflicts.is_empty() {
        Ok(MergeOutcome::Clean { tree: m.tree })
    } else {
        let mut paths = m.conflicts;
        paths.sort();
        paths.dedup();
        Ok(MergeOutcome::Conflict { paths })
    }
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
