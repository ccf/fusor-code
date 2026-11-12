//! Snapshots of the user's work tree (Rulings 26, 33 and 48): the capture walk over the user's
//! tree, committed in the harness repo on top of the user's `HEAD`. The user's index is never
//! read or written, and git is never given the work tree.

use std::path::PathBuf;

use fusor_protocol::task::{Flag, GitSha};

use crate::capture::{Caps, CaptureError, capture_with_attrs};
use crate::harness::HarnessRepo;
use crate::lock::LandingLock;
use crate::runner::GitError;
use crate::user_repo::UserRepo;

/// The landing stages at the top of the user's tree (Ruling 61), which no snapshot holds.
/// Anchored at the root, where [`crate::land::stage_dir`] puts them.
pub const STAGE_PATTERN: &str = "/.fusor-*.stage/";

/// A snapshot commit: its parent is the user's `HEAD` as fed just before the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub commit: GitSha,
    pub tree: GitSha,
    pub flags: Vec<Flag>,
}

/// Snapshots the user's work tree to `to_ref` (`refs/fusor/snapshot/<session>/<n>`, Ruling 2),
/// under the landing lock, which must be this repo's:
///
/// 1. `feed` (Ruling 33), so a commit the user made mid-session is in the harness repo. The
///    base is the `HEAD` that feed fetched, so a commit landing between the feed and the walk
///    cannot name a base the harness repo lacks.
/// 2. The conversion attributes of the base's paths, read at the base commit itself
///    (`check-attr --source=<base>`, Ruling 48): those paths keep the base's entry and are
///    flagged `Filtered`.
/// 3. The capture walk over the work tree under `caps` (Ruling 17), with the user's ignore
///    sources plus [`STAGE_PATTERN`] (Ruling 26). Each new file (not in the base) is checked
///    against the base's attributes before it is read, through one `check-attr --stdin`; one
///    git would convert is left out, flagged `Filtered`, and never streamed. Rules that are not
///    committed are read by the walk itself: a directory whose `.gitattributes` is new or
///    changed, and may convert content (or cannot be read), fails closed for its subtree: no
///    new file there is read, and no changed tracked file is streamed; each is flagged.
///
/// A [`CaptureError`] is returned to the caller (Ruling 85).
pub fn take(
    h: &HarnessRepo,
    user: &UserRepo,
    lock: &LandingLock,
    to_ref: &str,
    caps: Caps,
) -> Result<Snapshot, CaptureError> {
    lock.check(h, Some(user)).map_err(CaptureError::Io)?;
    h.feed(user, lock)?;
    let head_ref = format!("refs/fusor/user/head/{}", user.worktree_hash());
    let base = h
        .resolve(&format!("{head_ref}^{{commit}}"))?
        .ok_or_else(|| GitError::Refused(format!("the user's HEAD was not fed to {head_ref}")))?;
    let paths: Vec<PathBuf> = h.ls_tree(&base)?.into_iter().map(|e| e.path).collect();
    let keep_base = user.conversion_attrs(&paths, &base)?;
    let mut src = user.ignore_sources()?;
    src.extra.push(STAGE_PATTERN.to_owned());
    // New files are asked about too, before they are read: one under a filter rule (an
    // untracked file in a git-crypt directory) is left out and flagged, never streamed.
    let mut attrs = user.conversion_checker(&base)?;
    let c = capture_with_attrs(
        h,
        user.root(),
        &base,
        to_ref,
        &src,
        &keep_base,
        caps,
        "fusor: snapshot of the user's tree\n",
        &mut |p| attrs.check(p),
    )?;
    Ok(Snapshot {
        commit: c.commit,
        tree: c.tree,
        flags: c.flags,
    })
}
