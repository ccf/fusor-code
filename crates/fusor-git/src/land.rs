//! File-level landing (Rulings 30, 61, 74 and 90): the only code in Fusor that writes into the
//! user's real work tree. It never runs git there, and it never overwrites what it has not
//! checked: every target must still hold the content the plan recorded for it, or the landing
//! is Tree moved and nothing is written.
//!
//! [`apply`] works in fixed phases:
//!
//! 1. **Stage.** `mkdirat` of `.fusor-<session-tag>-L<n>.stage/` at the top of the tree (mode
//!    0700, failing if it exists), its `.owner` marker holding the intent's nonce, then every
//!    `after` written there in its file's slot, named by [`slot_name`] from the path, so a slot
//!    means the same file whatever list a roll-forward or settle is given.
//! 2. **Verify.** Each target's parent is opened from the root with `openat` and `O_NOFOLLOW`,
//!    and each target is checked against `before`: absent, or the same mode and blob ID. The
//!    plan's own deletions count (Ruling 90): an added path is absent when all that is there is
//!    a path the plan deletes, still at `before`, and a directory only when every entry under it
//!    is one. Each target's nearest existing ancestor must be on the stage's filesystem.
//!    Check exclusions for the whole plan before changing any target.
//! 3. **Identity.** The root, repository and branch must still match the intent, including
//!    the absence of a repository or of the first commit.
//! 4. **Write.** Deletions, then `rmdir` of the directories they emptied (except those an add
//!    goes into), then `mkdirat` of missing parents and each addition and modification, each
//!    target re-checked just before its write (Ruling 74). Each write is one atomic call: a
//!    deletion moves the target into its stage slot and checks it there. Cleanup
//!    records the verified deletions in the session before removing the originals.
//!    An addition is a no-replace rename. A modification exchanges the temp with
//!    the target and checks the original it swapped out. A mismatch puts the original back.
//!    Every directory touched is synced once at the end.
//!
//! Names are matched byte for byte: on a case-insensitive filesystem an entry answering to
//! another spelling is not the path a plan names.
//!
//! Only an owned stage is ever cleared: through its descriptor, after its marker matched. A
//! slot goes only when it holds the plan's own content (`after`, or `before` with the path at
//! `after`); [`settle`] puts back anything else a write took from the tree, and keeps what it
//! cannot. Nothing here deletes recursively, and a directory goes only by `rmdir`, so no content
//! the plan did not check is ever removed.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};

use fusor_protocol::journal::{BranchState, FileChange, LandingId};
use fusor_protocol::task::GitSha;

use crate::capture::Hasher;
use crate::capture::private::CheckedRules;
use crate::diff;
use crate::fold;
use crate::gitname::{self, GitName};
use crate::harness::{HarnessRepo, ObjectFormat};
use crate::lock::LandingLock;
use crate::merge::{self, MergeOutcome};
use crate::runner::GitError;
use crate::snapshot::Snapshot;
use crate::user_repo::UserRepo;
use crate::walk::{Dir, Kind, Stat};

mod deletions;
use deletions::DeletionProof;

/// How the fallback write is named to the `wrote` hook.
const FALLBACK: &str = "restat-rename";

const MODE_FILE: u32 = 0o100644;
const MODE_EXEC: u32 = 0o100755;
const MODE_LINK: u32 = 0o120000;

/// The stage's ownership marker.
const MARKER: &[u8] = b".owner";
/// The most bytes of a marker that are read.
const MAX_MARKER: usize = 4096;
/// The deepest directory a target check descends into, and the most entries it lists in one.
const MAX_DEPTH: usize = 128;
const MAX_ENTRIES: usize = 100_000;
const CHUNK: usize = 1 << 20;

/// A landing's stage directory and its owner nonce, both from the `LandingIntent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub path: PathBuf,
    pub nonce: String,
}

/// Why [`apply`] wrote nothing, or stopped part-way.
#[derive(Debug)]
pub enum LandError {
    /// A target no longer holds `before`, or sits under a symlinked or non-directory parent.
    /// Nothing was renamed or deleted. `stage` is what became of the stage: anything but
    /// `Removed` or `Absent` means it is still in the tree, and the caller reports it.
    Moved {
        paths: Vec<PathBuf>,
        stage: StageStatus,
    },
    /// An error after at least one path was written (renamed into place or deleted), with
    /// those paths in plan order. The caller settles at once (Ruling 74).
    Partial {
        renamed: Vec<PathBuf>,
        error: io::Error,
    },
    /// The folder or Git history changed. As with `Partial`, keep any writes
    /// that finished before the change, even if the old root is now gone.
    BranchChanged {
        renamed: Vec<PathBuf>,
        stage: StageStatus,
    },
    /// An error before anything was written to the tree, such as a stage that already exists or
    /// a target on another filesystem.
    Io(io::Error),
}

impl fmt::Display for LandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandError::Moved { paths, stage } => {
                write!(f, "the tree moved under the landing: ")?;
                write_paths(f, paths)?;
                write_kept(f, stage)
            }
            LandError::Partial { renamed, error } => write!(
                f,
                "the landing stopped after writing {} path(s): {error}",
                renamed.len()
            ),
            LandError::BranchChanged { stage, renamed } => {
                f.write_str("the folder or Git history changed since the session started")?;
                if !renamed.is_empty() {
                    write!(f, " after writing {} path(s)", renamed.len())?;
                }
                write_kept(f, stage)
            }
            LandError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for LandError {}

fn write_kept(f: &mut fmt::Formatter<'_>, stage: &StageStatus) -> fmt::Result {
    match stage {
        StageStatus::Unowned { reason } | StageStatus::NotRemoved { reason } => {
            write!(f, "; the landing stage is kept: {reason}")
        }
        _ => Ok(()),
    }
}

fn write_paths(f: &mut fmt::Formatter<'_>, paths: &[PathBuf]) -> fmt::Result {
    for (i, p) in paths.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{}", p.display())?;
    }
    Ok(())
}

/// A landing that wrote every file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    /// The paths written by the fallback, without an atomic call (the filesystem or kernel
    /// lacks `renameat2` or `renameatx_np`): checked by a stat-bracketed re-read just before a
    /// plain rename. Empty when every write was atomic. Callers journal it.
    pub fallback: Vec<PathBuf>,
    /// What became of the stage: `Removed` normally. Anything else (an entry the landing did
    /// not write, or an error removing the marker or the stage) means the stage is still in
    /// the tree, and the caller reports it; it never removes the stage itself.
    pub stage: StageStatus,
}

/// What a landing would write into the user's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandPlan {
    /// The changes from the user's snapshot to the merged tree.
    Clean { files: Vec<FileChange> },
    /// The merge conflicted on these paths; nothing may be written.
    TreeMoved { paths: Vec<PathBuf> },
}

/// Where a landing's files stand, from [`settle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settle {
    /// Every path is at `after`.
    AllAfter,
    /// Every path is at `before` or `after`; these are the ones still at `before`.
    Pending(Vec<FileChange>),
    /// A path is at neither side or its deletion cannot be attributed to Fusor.
    /// `landed` lists the other paths at `after`.
    Moved {
        moved: Vec<PathBuf>,
        landed: Vec<PathBuf>,
    },
}

/// What [`settle`] did with the landing's stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageStatus {
    /// There was no stage.
    Absent,
    /// The stage held this landing's marker, and it and its temps are gone.
    Removed,
    /// The stage held nothing, or only a marker holding a prefix of this landing's nonce: a
    /// crash between its `mkdirat` and the end of the marker's write. It was removed with
    /// `rmdir` (and the marker with `unlinkat`).
    RemovedEmpty,
    /// The stage has no marker, or another nonce, or is not a directory: it was left as it is.
    Unowned { reason: String },
    /// The stage is this landing's but could not be removed, for the reason given.
    NotRemoved { reason: String },
}

/// [`settle`]'s report: where the files stand, and what became of the stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub state: Settle,
    pub stage: StageStatus,
}

/// The name of `path`'s slot in a landing stage: the first 32 hex characters of the SHA-256
/// of the path's bytes. A slot names its file whatever list `apply` or `settle` is given, so a
/// roll-forward over part of a plan and a settle over all of it agree on every slot.
pub fn slot_name(path: &Path) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(path.as_os_str().as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// `<user_root>/.fusor-<session_tag>-L<n>.stage` (Rulings 61 and 75).
pub fn stage_dir(user_root: &Path, session_tag: &str, landing: LandingId) -> PathBuf {
    user_root.join(format!(".fusor-{session_tag}-{landing}.stage"))
}

/// Plans a landing of `theirs` onto the user's tree as snapshotted in `ours`: a three-way
/// merge with `merge_base` as base. A clean merge lands the changes from the snapshot's tree
/// to the merged tree; a conflict is Tree moved with the conflicted paths (Ruling 30). `user`
/// is the folder the landing writes to. A private snapshot can omit an
/// occupied path, so check the proposed changes before Git can mistake a
/// withheld original for a deletion that has already landed.
pub fn plan(
    h: &HarnessRepo,
    user: &UserRepo,
    ours: &Snapshot,
    merge_base: &GitSha,
    theirs: &GitSha,
) -> Result<LandPlan, GitError> {
    if user.is_private() {
        let changes = diff::changes(h, merge_base, theirs)?;
        if !changes.is_empty()
            && user
                .source()?
                .check_paths(h, changes.into_iter().map(|change| change.path), true)?
                .is_none()
        {
            return Err(GitError::Refused(
                "a destination overlaps an excluded path".into(),
            ));
        }
    }
    match merge::three_way(h, merge_base, &ours.commit, theirs)? {
        MergeOutcome::Conflict { paths } => Ok(LandPlan::TreeMoved { paths }),
        MergeOutcome::Clean { tree } => Ok(LandPlan::Clean {
            files: diff::changes(h, &ours.tree, &tree)?,
        }),
    }
}

/// Check the whole plan against live exclusions. Undo runs this before advancing the ref,
/// so encountering a new rule must not itself retire the path in the saved history.
/// Each write still checks the rules again for changes since verification.
pub fn check_destinations(
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
) -> Result<(), GitError> {
    lock.check(h, None)?;
    if files.is_empty() {
        return Ok(());
    }
    lock.check_writes(h, files.iter().map(|f| f.path.as_path()), false)
        .map(drop)
}

/// Writes `files` into `user`'s work tree through `stage`, as the module docs describe, after
/// checking the branch is still `branch`, under `lock`, which must be this repo's landing lock.
/// On success it returns the paths written by the fallback and what became of the stage
/// (see [`Landed`]).
///
/// On success and on any error, the owned stage is cleared by content (see [`settle`]): what is
/// left of the plan's own temps and originals goes, then the marker and the stage. Anything
/// else in it (a slot holding what a write took from the tree and could not put back, or an
/// entry the landing did not write) is kept, and so is the stage: on success
/// [`Landed::stage`] says so, and an `Io` or `Partial` error's message names it. The caller
/// must report it. A stage that already existed is never touched.
pub fn apply(
    user: &UserRepo,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: &BranchState,
) -> Result<Landed, LandError> {
    run(user, h, lock, files, stage, branch, &NoHooks)
}

/// Test hooks for [`apply_with_hooks`]. A hook that returns an error fails the landing at that
/// point, as the same error from the filesystem would; a hook that panics stops it where it
/// stands, as a killed process would, with nothing cleaned up.
#[cfg(any(test, feature = "test-util"))]
#[derive(Default)]
#[allow(clippy::type_complexity)]
pub struct LandHooks<'a> {
    /// Before file `i`'s temp is written (`i` its index in the list given).
    pub before_temp: Option<Box<dyn Fn(&usize) -> io::Result<()> + 'a>>,
    /// After every temp is written, before the targets are verified.
    pub after_temps: Option<Box<dyn Fn() -> io::Result<()> + 'a>>,
    /// Before the deletion of a target.
    pub before_unlink: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
    /// Before the rename onto a target.
    pub before_rename: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
    /// The `st_dev` read for a target's nearest existing ancestor (a path relative to the
    /// root, empty for the root): returns the device to use in its place.
    pub st_dev: Option<Box<dyn Fn(&Path, u64) -> u64 + 'a>>,
    /// Just before the call that writes a target (the exchange, the no-replace rename, the
    /// move into the stage, or the fallback's rename), after every check.
    pub at_write: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
    /// Just after a target's original entered the stage (a modify's exchange or a delete's
    /// move), before it is checked there.
    pub after_swap: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
    /// Right after the call that changed a target (any kind), before anything else.
    pub after_change: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
    /// Treat the atomic calls (exchange and no-replace rename) as unsupported.
    pub force_fallback: bool,
    /// After each target is written, with how: `exchange`, `no-replace`, `stage-then-unlink`
    /// or `restat-rename` (the fallback without the atomic calls).
    pub wrote: Option<Box<dyn Fn(&Path, &str) + 'a>>,
    /// Before each directory the write phase touched is synced, with its path relative to the
    /// root (empty for the root).
    pub fsync: Option<Box<dyn Fn(&Path) -> io::Result<()> + 'a>>,
}

/// [`apply`] with test hooks.
#[cfg(any(test, feature = "test-util"))]
pub fn apply_with_hooks(
    user: &UserRepo,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: &BranchState,
    hooks: &LandHooks,
) -> Result<Landed, LandError> {
    run(user, h, lock, files, stage, branch, hooks)
}

/// The points [`run`] calls out at; all no-ops outside tests.
trait Hooks {
    fn before_temp(&self, _i: usize) -> io::Result<()> {
        Ok(())
    }
    fn after_temps(&self) -> io::Result<()> {
        Ok(())
    }
    fn before_unlink(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
    fn before_rename(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
    fn st_dev(&self, _dir: &Path, dev: u64) -> u64 {
        dev
    }
    fn at_write(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
    fn after_swap(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
    fn after_change(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
    fn atomic_calls(&self) -> bool {
        true
    }
    fn wrote(&self, _path: &Path, _how: &str) {}
    fn fsync(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }
}

struct NoHooks;

impl Hooks for NoHooks {}

#[cfg(any(test, feature = "test-util"))]
impl Hooks for LandHooks<'_> {
    fn before_temp(&self, i: usize) -> io::Result<()> {
        self.before_temp.as_ref().map_or(Ok(()), |f| f(&i))
    }
    fn after_temps(&self) -> io::Result<()> {
        self.after_temps.as_ref().map_or(Ok(()), |f| f())
    }
    fn before_unlink(&self, path: &Path) -> io::Result<()> {
        self.before_unlink.as_ref().map_or(Ok(()), |f| f(path))
    }
    fn before_rename(&self, path: &Path) -> io::Result<()> {
        self.before_rename.as_ref().map_or(Ok(()), |f| f(path))
    }
    fn st_dev(&self, dir: &Path, dev: u64) -> u64 {
        self.st_dev.as_ref().map_or(dev, |f| f(dir, dev))
    }
    fn at_write(&self, path: &Path) -> io::Result<()> {
        self.at_write.as_ref().map_or(Ok(()), |f| f(path))
    }
    fn after_swap(&self, path: &Path) -> io::Result<()> {
        self.after_swap.as_ref().map_or(Ok(()), |f| f(path))
    }
    fn after_change(&self, path: &Path) -> io::Result<()> {
        self.after_change.as_ref().map_or(Ok(()), |f| f(path))
    }
    fn atomic_calls(&self) -> bool {
        !self.force_fallback
    }
    fn wrote(&self, path: &Path, how: &str) {
        if let Some(f) = &self.wrote {
            f(path, how);
        }
    }
    fn fsync(&self, dir: &Path) -> io::Result<()> {
        self.fsync.as_ref().map_or(Ok(()), |f| f(dir))
    }
}

/// Compares a landing's targets with the plan under `lock`. For the journal,
/// use [`settle_on_branch`] after a write error or [`settle_interrupted`] after a crash.
///
/// First the stage, and only if its marker holds `stage.nonce` (or it is empty, or holds only
/// a marker with a prefix of the nonce, [`StageStatus::RemovedEmpty`]). Each slot is mapped to
/// its file by [`slot_name`]:
///
/// - A slot holding the plan's own content is removed: an unused temp (`after`), or an original
///   (`before`) whose path holds `after`.
/// - A slot holding anything else is content a write took from the tree in a race, and settle
///   restores it to the file its name maps to, and only that file: exchanged back when the path
///   holds `after`, renamed back (no-replace) when the path is absent.
/// - A slot it cannot map to any path in `files`, or cannot put back, is kept with the stage
///   ([`StageStatus::NotRemoved`], naming it).
///
/// Then it reads every target. Those restores are the only writes it makes, and they never
/// overwrite anything. Matching contents never licenses a landing write: rolling forward goes
/// through [`apply`] again.
pub fn settle(
    user_root: &Path,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
) -> Settled {
    let branch = lock.user().branch().ok();
    settle_inner(user_root, h, lock, files, stage, branch.as_ref(), None)
}

/// Settle a write error with the writer's `renamed` list. Even a partial
/// write clears its stage, so its absence cannot override that list.
pub fn settle_on_branch(
    user_root: &Path,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: &BranchState,
    renamed: &[PathBuf],
) -> Settled {
    settle_inner(
        user_root,
        h,
        lock,
        files,
        stage,
        Some(branch),
        Some(renamed),
    )
}

/// Recover an interrupted intent, including deletions already confirmed
/// before a prior roll-forward. Only the original branch may receive a
/// racing edit back from a stage slot.
pub fn settle_interrupted(
    user_root: &Path,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: &BranchState,
    earlier: &[PathBuf],
) -> Settled {
    settle_on_branch(user_root, h, lock, files, stage, branch, earlier)
}

fn settle_inner(
    user_root: &Path,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: Option<&BranchState>,
    renamed: Option<&[PathBuf]>,
) -> Settled {
    let root = match lock.check(h, None).and_then(|()| {
        let user = lock.user();
        if user.root() != user_root {
            return Err(io::Error::other("the landing lock is for another folder"));
        }
        let root = Dir::open_root(user_root)?;
        user.check_identity().map_err(git_io)?;
        Ok(root)
    }) {
        Ok(r) => r,
        Err(e) => {
            return Settled {
                state: Settle::Moved {
                    moved: files.iter().map(|f| f.path.clone()).collect(),
                    landed: Vec::new(),
                },
                stage: StageStatus::NotRemoved {
                    reason: format!("{}: {e}", user_root.display()),
                },
            };
        }
    };
    let format = h.hash_object_format();
    let mut proof = DeletionProof::new(lock, stage);
    if files.iter().any(|f| f.after.is_none()) {
        proof.load();
    }
    let renamed = renamed.map(|paths| paths.iter().collect::<HashSet<_>>());
    // First the stage: what it holds is put back or removed, so the paths read below are
    // where they will stay.
    let stage_status = match stage_name(user_root, stage) {
        Ok(name) => clear_stage(
            &root,
            &name,
            &stage.nonce,
            files,
            format,
            branch.map(|b| (lock, h, b)),
            &mut proof,
        ),
        Err(e) => StageStatus::Unowned {
            reason: e.to_string(),
        },
    };
    // A missing stage can also mean that we never reached mkdir. Require
    // evidence for each deletion even when cleanup has already run.
    let _names = NameCache::begin();
    let (mut pending, mut moved, mut landed) = (Vec::new(), Vec::new(), Vec::new());
    for f in files {
        let now = components(&f.path)
            .ok()
            .and_then(|c| current(&root, &c, format));
        match now {
            Some(now)
                if now == f.after
                    && (now.is_some()
                        || renamed.as_ref().is_none_or(|paths| paths.contains(&f.path))
                        || proof.contains(&f.path)) =>
            {
                landed.push(f.path.clone())
            }
            Some(now) if now == f.before => pending.push(f.clone()),
            _ => moved.push(f.path.clone()),
        }
    }
    let state = if !moved.is_empty() {
        Settle::Moved { moved, landed }
    } else if pending.is_empty() {
        Settle::AllAfter
    } else {
        Settle::Pending(pending)
    };
    Settled {
        state,
        stage: stage_status,
    }
}

// ---------------------------------------------------------------------------------------------
// apply

fn run(
    user: &UserRepo,
    h: &HarnessRepo,
    lock: &LandingLock,
    files: &[FileChange],
    stage: &Stage,
    branch: &BranchState,
    hooks: &dyn Hooks,
) -> Result<Landed, LandError> {
    lock.check(h, Some(user)).map_err(LandError::Io)?;
    let name = stage_name(user.root(), stage).map_err(LandError::Io)?;
    let targets = check_files(files, &name).map_err(LandError::Io)?;
    let root = Dir::open_root(user.root()).map_err(LandError::Io)?;
    // Never create a stage in a replacement folder, even if its tree happens
    // to be byte-for-byte identical to the one recorded in the intent.
    if user.check_identity().is_err() || user.branch().as_ref().ok() != Some(branch) {
        return Err(LandError::BranchChanged {
            renamed: Vec::new(),
            stage: StageStatus::Absent,
        });
    }
    // Respect a read-only folder even under an account that can override
    // mode bits. This check precedes the first write of any kind.
    if rustix::fs::fstat(root.fd())
        .map_err(|e| LandError::Io(e.into()))?
        .st_mode
        & 0o222
        == 0
    {
        return Err(LandError::Io(io::ErrorKind::ReadOnlyFilesystem.into()));
    }
    writable(&root).map_err(LandError::Io)?;
    let sd = create_stage(&root, &name, stage).map_err(LandError::Io)?;
    let landing = Landing {
        user,
        lock,
        branch,
        h,
        files,
        targets: &targets,
        root: &root,
        stage: &sd,
        stage_path: &stage.path,
        hooks,
    };
    let result = match landing.run() {
        Err(LandError::Partial { renamed, .. })
            if user.is_private() && user.check_identity().is_err() =>
        {
            Err(LandError::BranchChanged {
                renamed,
                stage: StageStatus::Absent,
            })
        }
        result => result,
    };
    drop(sd);
    // On success and on every error alike. A crash never gets here, and `settle` clears it.
    let status = clear_stage(
        &root,
        &name,
        &stage.nonce,
        files,
        h.hash_object_format(),
        None,
        &mut DeletionProof::new(lock, stage),
    );
    match result {
        Ok(fallback) => Ok(Landed {
            fallback,
            stage: status,
        }),
        Err(e) => Err(with_kept_stage(e, &status, &stage.path)),
    }
}

/// Records what became of the stage on an error, so the caller's record names a kept stage
/// (Ruling 85): in `Moved` and `BranchChanged` as their `stage`, and added to an `Io` or
/// `Partial` error's message, whose kind stays.
fn with_kept_stage(e: LandError, status: &StageStatus, stage: &Path) -> LandError {
    let e = match e {
        LandError::Moved { paths, .. } => {
            return LandError::Moved {
                paths,
                stage: status.clone(),
            };
        }
        LandError::BranchChanged { renamed, .. } => {
            return LandError::BranchChanged {
                renamed,
                stage: status.clone(),
            };
        }
        other => other,
    };
    let reason = match status {
        StageStatus::Absent | StageStatus::Removed | StageStatus::RemovedEmpty => return e,
        StageStatus::Unowned { reason } | StageStatus::NotRemoved { reason } => reason,
    };
    let add = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!(
                "{e}; the landing stage {} is kept: {reason}",
                stage.display()
            ),
        )
    };
    match e {
        LandError::Io(e) => LandError::Io(add(e)),
        LandError::Partial { renamed, error } => LandError::Partial {
            renamed,
            error: add(error),
        },
        other => other,
    }
}

/// The name of the stage under the root, refusing anything but a direct child of `root`
/// named `.fusor-*.stage`, or an empty nonce.
fn stage_name(root: &Path, stage: &Stage) -> io::Result<Vec<u8>> {
    let refuse = |why: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a landing stage: {why}", stage.path.display()),
        )
    };
    if stage.path.parent() != Some(root) {
        return Err(refuse("it is not at the top of the tree"));
    }
    let name = stage
        .path
        .file_name()
        .map(|n| n.as_bytes().to_vec())
        .unwrap_or_default();
    // Exactly as `stage_dir` spells it, so the snapshot's exclude pattern always matches.
    if !is_stage_name(&name) || !name.starts_with(b".fusor-") || !name.ends_with(b".stage") {
        return Err(refuse("its name is not .fusor-*.stage"));
    }
    if stage.nonce.is_empty() || stage.nonce.as_bytes().contains(&0) {
        return Err(refuse("its nonce is empty"));
    }
    Ok(name)
}

/// Whether `name` is a landing stage's name, `.fusor-*.stage`, once folded
/// ([`fold::fold_bytes`]): a case-insensitive filesystem resolves `.FUSOR-…STAGE` to the same
/// directory, and APFS, which folds case fully, resolves `.fu\u{17f}or-….\u{17f}tage` (the long
/// s) and `.fusor-….\u{fb06}age` (the `st` ligature) too.
///
/// Only the name's ends are read folded. The `/` guard reads the raw bytes: NFKC makes U+FF0F
/// a `/`, and the fold may only widen what is a stage, never narrow it.
fn is_stage_name(name: &[u8]) -> bool {
    let n = fold::fold_bytes(name);
    n.len() > ".fusor-.stage".len()
        && n.starts_with(".fusor-")
        && n.ends_with(".stage")
        && !name.contains(&b'/')
}

/// Each file's path as components, refusing an absolute or non-normal path, a `.git` name, a
/// path inside a landing stage, a repeated path and a mode a landing cannot write (a gitlink).
fn check_files(files: &[FileChange], stage: &[u8]) -> io::Result<Vec<Vec<Vec<u8>>>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut slots = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let comps = components(&f.path)?;
        let refuse = |why: &str| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot land {}: {why}", f.path.display()),
            )
        };
        if fold::same_name(&comps[0], stage) || is_stage_name(&comps[0]) {
            return Err(refuse("it is inside a landing stage"));
        }
        if !seen.insert(f.path.clone()) || !slots.insert(slot_name(&f.path)) {
            return Err(refuse(
                "the plan names it twice, or another path has its stage slot",
            ));
        }
        if f.before.is_none() && f.after.is_none() {
            return Err(refuse("the plan changes nothing there"));
        }
        for (mode, id) in f.before.iter().chain(&f.after) {
            if ![MODE_FILE, MODE_EXEC, MODE_LINK].contains(mode) {
                return Err(refuse(&format!("mode {mode:o} is not a file or a symlink")));
            }
            GitSha::parse(id).map_err(|_| refuse(&format!("{id:?} is not an object ID")))?;
        }
        out.push(comps);
    }
    Ok(out)
}

/// `path`'s components, refusing anything but a relative path of plain names, and `.git`
/// names in any form git refuses.
fn components(path: &Path) -> io::Result<Vec<Vec<u8>>> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a plain relative path", path.display()),
        )
    };
    let mut comps = Vec::new();
    for c in path.components() {
        let Component::Normal(name) = c else {
            return Err(bad());
        };
        let name = name.as_bytes();
        if name.contains(&0) || matches!(gitname::classify(name), GitName::Exact | GitName::Variant)
        {
            return Err(bad());
        }
        comps.push(name.to_vec());
    }
    if comps.is_empty() {
        return Err(bad());
    }
    Ok(comps)
}

fn rel(comps: &[Vec<u8>]) -> PathBuf {
    let mut p = PathBuf::new();
    for c in comps {
        p.push(std::ffi::OsStr::from_bytes(c));
    }
    p
}

/// Makes the stage (mode 0700, failing if anything is there) and writes its marker.
fn create_stage(root: &Dir, name: &[u8], stage: &Stage) -> io::Result<Dir> {
    match mkdirat(root, name, 0o700) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "the landing stage {} already exists and is not this landing's; it is left \
                     as it is",
                    stage.path.display()
                ),
            ));
        }
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("{}: {e}", stage.path.display()),
            ));
        }
    }
    let made = root.open_dir(name).and_then(|sd| {
        let mut marker = create_excl(&sd, MARKER, 0o600)?;
        let written = marker
            .write_all(stage.nonce.as_bytes())
            .and_then(|()| marker.sync_all());
        if let Err(e) = written {
            let _ = unlinkat(&sd, MARKER, false);
            return Err(e);
        }
        Ok(sd)
    });
    if made.is_err() {
        // Only an empty directory goes, so this can remove nothing but what was just made.
        let _ = unlinkat(root, name, true);
    }
    made
}

/// Clears the stage `name` under `root` if its marker holds `nonce`. Each entry is mapped to a
/// file of `files` by [`slot_name`]; an entry no file maps to is kept, with the stage. A file's
/// slot holds its temp (its `after`) or, once a modify's exchange or a delete's move has run,
/// its original. A slot is removed only when it holds the plan's own content:
///
/// - `after`: an unused temp;
/// - `before`, with the path at `after`: an original whose replacement or deletion is done.
///
/// With `restore`, a slot holding anything else is content a write took from the tree in a
/// race, and is put back: exchanged with the path when the path holds `after`, or renamed
/// (no-replace) onto it when it is absent. Anything that cannot be removed or put back is kept,
/// and so is the stage. Then the marker goes, then `rmdir` of the stage.
fn clear_stage(
    root: &Dir,
    name: &[u8],
    nonce: &str,
    files: &[FileChange],
    format: ObjectFormat,
    restore: Option<(&LandingLock, &HarnessRepo, &BranchState)>,
    proof: &mut DeletionProof<'_>,
) -> StageStatus {
    let sd = match root.open_dir(name) {
        Ok(d) => d,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return StageStatus::Absent,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return StageStatus::Unowned {
                reason: "the stage is not a directory".into(),
            };
        }
        Err(e) => {
            return StageStatus::NotRemoved {
                reason: e.to_string(),
            };
        }
    };
    match read_marker(&sd) {
        Ok(Some(m)) if m == nonce.as_bytes() => {}
        Ok(Some(m)) if nonce.as_bytes().starts_with(&m) => {
            return clear_unmarked(root, &sd, name, true);
        }
        Ok(Some(_)) => {
            return StageStatus::Unowned {
                reason: "the stage's marker holds another nonce".into(),
            };
        }
        Ok(None) => return clear_unmarked(root, &sd, name, false),
        Err(e) => {
            return StageStatus::Unowned {
                reason: format!("the stage's marker cannot be read: {e}"),
            };
        }
    }
    // Every entry is mapped to its file by its name; one no file in `files` maps to is kept,
    // since what it holds and where it belongs cannot be known from this list.
    let by_slot: HashMap<String, &FileChange> =
        files.iter().map(|f| (slot_name(&f.path), f)).collect();
    let names = match sd.names(MAX_ENTRIES) {
        Ok(n) if n.len() <= MAX_ENTRIES => n,
        Ok(_) => {
            return StageStatus::NotRemoved {
                reason: "the stage holds too many entries to check".into(),
            };
        }
        Err(e) => {
            return StageStatus::NotRemoved {
                reason: e.to_string(),
            };
        }
    };
    let mut kept = Vec::new();
    for slot in names.iter().filter(|n| n.as_slice() != MARKER) {
        let shown = String::from_utf8_lossy(slot);
        let Some(f) = std::str::from_utf8(slot).ok().and_then(|s| by_slot.get(s)) else {
            kept.push(format!(
                "{shown}: no path in this landing's list maps to it"
            ));
            continue;
        };
        if let Err(e) = clear_slot(root, &sd, slot, f, format, restore, proof) {
            kept.push(format!("{shown} ({}): {e}", f.path.display()));
        }
    }
    if let Err(e) = proof.finish(&sd, format) {
        kept.push(format!("cannot clear deleted originals: {e}"));
    }
    if !kept.is_empty() {
        return StageStatus::NotRemoved {
            reason: format!(
                "it holds what may be the user's content, kept: {}",
                kept.join("; ")
            ),
        };
    }
    if let Err(e) = unlinkat(&sd, MARKER, false) {
        return StageStatus::NotRemoved {
            reason: format!("the marker: {e}"),
        };
    }
    drop(sd);
    match unlinkat(root, name, true) {
        Ok(()) => StageStatus::Removed,
        Err(e) => StageStatus::NotRemoved {
            reason: format!("the stage holds files this landing did not write: {e}"),
        },
    }
}

/// A stage with no marker, or (`marker`) one whose marker holds a prefix of this landing's
/// nonce: removed only if nothing else is in it, since then it holds nothing of anyone's.
fn clear_unmarked(root: &Dir, sd: &Dir, name: &[u8], marker: bool) -> StageStatus {
    let names = match sd.names(2) {
        Ok(n) => n,
        Err(e) => {
            return StageStatus::NotRemoved {
                reason: e.to_string(),
            };
        }
    };
    let expect: &[&[u8]] = if marker { &[MARKER] } else { &[] };
    if names.len() != expect.len() || names.iter().zip(expect).any(|(a, b)| a != b) {
        return StageStatus::Unowned {
            reason: if marker {
                "the stage holds files but no complete marker".into()
            } else {
                "the stage has no owner marker".into()
            },
        };
    }
    if marker && let Err(e) = unlinkat(sd, MARKER, false) {
        return StageStatus::NotRemoved {
            reason: format!("the marker: {e}"),
        };
    }
    match unlinkat(root, name, true) {
        Ok(()) => StageStatus::RemovedEmpty,
        Err(e) => StageStatus::NotRemoved {
            reason: e.to_string(),
        },
    }
}

/// Removes or puts back slot `slot` of file `f`, as [`clear_stage`] says; an error keeps it.
fn clear_slot(
    root: &Dir,
    sd: &Dir,
    slot: &[u8],
    f: &FileChange,
    format: ObjectFormat,
    restore: Option<(&LandingLock, &HarnessRepo, &BranchState)>,
    proof: &mut DeletionProof<'_>,
) -> io::Result<()> {
    let held = match entry(sd, slot, format)? {
        Found::Absent => return Ok(()),
        Found::Entry { mode, id, .. } if is_side(mode, &id, &f.after) => {
            return unlinkat(sd, slot, false);
        }
        Found::Entry { mode, id, stat } if is_side(mode, &id, &f.before) => Some((mode, id, stat)),
        _ => None,
    };
    let comps = components(&f.path)?;
    let now = current(root, &comps, format);
    if let Some((mode, id, stat)) = held {
        if now == Some(f.after.clone()) {
            if f.after.is_none() {
                return proof.confirm(slot, stat, mode, id);
            }
            return unlinkat(sd, slot, false);
        }
        return Err(io::Error::other(
            "the plan's original, and the path no longer holds what replaced it",
        ));
    }
    // Neither side: what a write took from the tree in a race.
    let Some((lock, h, branch)) = restore.filter(|_| f.before.is_some()) else {
        return Err(io::Error::other("content that is not the plan's"));
    };
    lock.check_write(&f.path, h).map_err(git_io)?;
    if lock.user().branch().map_err(git_io)? != *branch {
        return Err(io::Error::other("cannot restore a file on another branch"));
    }
    let (parent, last) = comps.split_at(comps.len() - 1);
    let Parent::Open(dir) = open_parent(root, parent)? else {
        return Err(io::Error::other("its directory is gone"));
    };
    if f.after.is_some() && now == Some(f.after.clone()) {
        if exchange(sd, slot, &dir, &last[0], true)? != Atomic::Done {
            return Err(io::Error::other("cannot exchange it back atomically here"));
        }
        // The slot now holds `after`, which goes; the path holds what was taken.
        return match entry(sd, slot, format)? {
            Found::Entry { mode, id, .. } if is_side(mode, &id, &f.after) => {
                unlinkat(sd, slot, false)
            }
            _ => Err(io::Error::other("the path changed while it was put back")),
        };
    }
    match look(&dir, &last[0])? {
        Look::Missing => match rename_noreplace(sd, slot, &dir, &last[0], true)? {
            Atomic::Done => Ok(()),
            // A plain rename could land on a file made since the name was seen free: a
            // restore never overwrites, so without the no-replace call the slot is kept.
            Atomic::Unsupported => Err(io::Error::other(
                "no no-replace rename here to put it back without overwriting",
            )),
        },
        _ => Err(io::Error::other("its path holds something else now")),
    }
}

/// The marker's bytes, or `None` if there is no marker. A marker that is not a regular file
/// reads as an error.
fn read_marker(sd: &Dir) -> io::Result<Option<Vec<u8>>> {
    let st = match sd.lstat(MARKER) {
        Ok(st) => st,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(e) => return Err(e),
    };
    if st.kind != Kind::File {
        return Err(io::Error::other("the marker is not a regular file"));
    }
    let f = sd.open_file(MARKER)?;
    if !crate::walk::fstat(&f)?.same_file(&st) {
        return Err(io::Error::other("the marker changed while it was read"));
    }
    let mut buf = vec![0u8; MAX_MARKER];
    let n = f.read_at(&mut buf, 0)?;
    buf.truncate(n);
    Ok(Some(buf))
}

/// One landing in progress.
struct Landing<'a> {
    user: &'a UserRepo,
    lock: &'a LandingLock,
    branch: &'a BranchState,
    h: &'a HarnessRepo,
    files: &'a [FileChange],
    targets: &'a [Vec<Vec<u8>>],
    root: &'a Dir,
    stage: &'a Dir,
    stage_path: &'a Path,
    hooks: &'a dyn Hooks,
}

/// What stopped the write phase.
enum Stop {
    Moved(PathBuf),
    Io(io::Error),
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Stop::Io(e)
    }
}

impl Landing<'_> {
    /// The landing's phases; on success, the paths the fallback wrote.
    fn run(&self) -> Result<Vec<PathBuf>, LandError> {
        for (i, f) in self.files.iter().enumerate() {
            let Some((mode, id)) = &f.after else {
                continue;
            };
            self.hooks.before_temp(i).map_err(LandError::Io)?;
            self.write_temp(&f.path, *mode, id).map_err(LandError::Io)?;
        }
        fsync(self.stage).map_err(LandError::Io)?;
        self.hooks.after_temps().map_err(LandError::Io)?;

        let mut checks = self.verify()?;

        let now = self.user.branch().map_err(|e| LandError::Io(git_io(e)))?;
        if now != *self.branch {
            return Err(LandError::BranchChanged {
                renamed: Vec::new(),
                stage: StageStatus::Absent,
            });
        }

        let mut done = Vec::new();
        let mut fallback = Vec::new();
        self.write(&mut checks, &mut done, &mut fallback)
            .map(|()| fallback)
            .map_err(|stop| match (done.is_empty(), stop) {
                (true, Stop::Moved(p)) => LandError::Moved {
                    paths: vec![p],
                    stage: StageStatus::Absent,
                },
                (true, Stop::Io(e)) => LandError::Io(e),
                (false, Stop::Moved(p)) => LandError::Partial {
                    renamed: done.clone(),
                    error: io::Error::other(format!("{} changed before its write", p.display())),
                },
                (false, Stop::Io(error)) => LandError::Partial {
                    renamed: done.clone(),
                    error,
                },
            })
    }

    /// Writes `after` for `path` to its slot in the stage, synced. A file is created `0666` or
    /// `0777` under the process umask, as git checks files out.
    fn write_temp(&self, path: &Path, mode: u32, id: &str) -> io::Result<()> {
        let sha = GitSha::parse(id)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let bytes = self.h.read_blob(&sha).map_err(git_io)?;
        let name = slot_name(path);
        if mode == MODE_LINK {
            return symlinkat(&bytes, self.stage, name.as_bytes());
        }
        let perm = if mode == MODE_EXEC { 0o777 } else { 0o666 };
        let mut f = create_excl(self.stage, name.as_bytes(), perm)?;
        f.write_all(&bytes)?;
        f.sync_all()
    }

    /// Checks every target against `before`, taking the plan's deletions into account, and
    /// every target's nearest existing ancestor against the stage's device.
    fn verify(&self) -> Result<CheckedRules, LandError> {
        let _names = NameCache::begin();
        let format = self.h.hash_object_format();
        let io = LandError::Io;
        let stage_dev = self.stage.stat().map_err(io)?.dev;
        let mut moved: Vec<PathBuf> = Vec::new();
        let mut exdev: Option<io::Error> = None;
        let mut denied: Option<io::Error> = None;
        // Every parent a write goes through: writable, and on the stage's filesystem.
        let mut check_dev = |dir: &Dir, at: &[Vec<u8>], path: &Path| -> Result<(), LandError> {
            if let Err(e) = writable(dir)
                && denied.is_none()
            {
                denied = Some(io::Error::new(
                    e.kind(),
                    format!("cannot write the directory of {}: {e}", path.display()),
                ));
            }
            let dev = self
                .hooks
                .st_dev(&rel(at), dir.stat().map_err(LandError::Io)?.dev);
            if dev != stage_dev && exdev.is_none() {
                exdev = Some(io::Error::new(
                    io::ErrorKind::CrossesDevices,
                    format!(
                        "{} is on another filesystem than the landing stage {}, so it cannot \
                         be renamed into place",
                        path.display(),
                        self.stage_path.display()
                    ),
                ));
            }
            Ok(())
        };
        // The deletions found at `before`, by identity, with their paths.
        let mut deleted: HashMap<(u64, u64), PathBuf> = HashMap::new();

        for (f, comps) in self.files.iter().zip(self.targets) {
            let Some(before) = &f.before else { continue };
            let (parent, last) = comps.split_at(comps.len() - 1);
            match open_parent(self.root, parent).map_err(io)? {
                Parent::Open(dir) => {
                    check_dev(&dir, parent, &f.path)?;
                    match entry(&dir, &last[0], format).map_err(io)? {
                        Found::Entry { mode, id, stat }
                            if (mode, id.as_str()) == (before.0, before.1.as_str()) =>
                        {
                            if f.after.is_none() {
                                deleted.insert((stat.dev, stat.ino), f.path.clone());
                            }
                        }
                        _ => moved.push(f.path.clone()),
                    }
                }
                Parent::Short { .. } => moved.push(f.path.clone()),
            }
        }

        // An entry counts as one of the plan's deletions if it is the same file: at the same
        // path, or, for a file with one link, at a path that names it another way (a case-only
        // rename on a case-insensitive filesystem).
        let is_deleted = |st: &Stat, path: &Path| {
            deleted
                .get(&(st.dev, st.ino))
                .is_some_and(|p| p == path || st.nlink == 1)
        };
        for (f, comps) in self.files.iter().zip(self.targets) {
            if f.before.is_some() {
                continue;
            }
            let (parent, last) = comps.split_at(comps.len() - 1);
            match open_parent(self.root, parent).map_err(io)? {
                Parent::Short {
                    at,
                    deepest,
                    blocker,
                } => {
                    check_dev(&deepest, &parent[..at], &f.path)?;
                    let absent = match blocker {
                        Blocker::Missing => true,
                        // Another spelling answers to a directory the add needs (a case-only
                        // directory rename): absent only if everything under it is a checked
                        // deletion or an empty directory, so the rmdir pass removes it and
                        // the exact name can be made.
                        Blocker::Folded(st) if st.kind == Kind::Dir => {
                            let sub = deepest.open_dir(&parent[at]).map_err(io)?;
                            sub.stat().map_err(io)?.same_file(&st)
                                && only_deletions(&sub, &rel(&parent[..=at]), &is_deleted, 0)
                                    .map_err(io)?
                        }
                        Blocker::Folded(st) | Blocker::Entry(st) => {
                            is_deleted(&st, &rel(&parent[..=at]))
                        }
                    };
                    if !absent {
                        moved.push(f.path.clone());
                    }
                }
                Parent::Open(dir) => {
                    check_dev(&dir, parent, &f.path)?;
                    // An entry under another spelling must be one of the plan's deletions (a
                    // case-only rename), as an entry under this one must.
                    let st = match look(&dir, &last[0]).map_err(io)? {
                        Look::Missing => continue,
                        Look::Folded(st) | Look::Exact(st) => st,
                    };
                    let absent = if st.kind == Kind::Dir {
                        let sub = dir.open_dir(&last[0]).map_err(io)?;
                        sub.stat().map_err(io)?.same_file(&st)
                            && only_deletions(&sub, &f.path, &is_deleted, 0).map_err(io)?
                    } else {
                        is_deleted(&st, &f.path)
                    };
                    if !absent {
                        moved.push(f.path.clone());
                    }
                }
            }
        }

        if !moved.is_empty() {
            moved.dedup();
            return Err(LandError::Moved {
                paths: moved,
                stage: StageStatus::Absent,
            });
        }
        if let Some(e) = denied.or(exdev) {
            return Err(LandError::Io(e));
        }
        self.lock
            .check_writes(self.h, self.files.iter().map(|f| f.path.as_path()), false)
            .map_err(|e| io(git_io(e)))
    }

    /// Reopen the exact parents before each atomic operation. Reuse the
    /// verified decision unless a relevant input changed during the write.
    fn check_write(
        &self,
        checks: &mut CheckedRules,
        done: &[PathBuf],
        path: &Path,
        parent: &[Vec<u8>],
        dir: &Dir,
    ) -> Result<(), Stop> {
        let unchanged = |checks: &CheckedRules| -> Result<bool, Stop> {
            self.user.check_directories().map_err(git_io)?;
            let mut valid = checks.unchanged()?;
            let check = |d: &Dir, parts: &[Vec<u8>]| {
                valid &= checks.parent_unchanged(d, &rel(parts))?;
                Ok(())
            };
            let Parent::Open(now) = open_parent_checked(self.root, parent, check)? else {
                return Err(Stop::Moved(path.to_owned()));
            };
            if !now.stat()?.same_file(&dir.stat()?) {
                return Err(Stop::Moved(path.to_owned()));
            }
            Ok(valid)
        };
        if !unchanged(checks)? {
            let written: HashSet<_> = done.iter().collect();
            let remaining = self
                .files
                .iter()
                .filter(|f| f.path == path || !written.contains(&f.path))
                .map(|f| f.path.as_path());
            *checks = self
                .lock
                .check_writes(self.h, remaining, true)
                .map_err(git_io)?;
            if !self.user.is_private() && self.user.branch().map_err(git_io)? != *self.branch {
                return Err(
                    io::Error::other("the checked-out branch changed during landing").into(),
                );
            }
            if !unchanged(checks)? {
                return Err(
                    io::Error::other("the destination changed again during verification").into(),
                );
            }
        }
        Ok(())
    }

    /// The write phase: deletions, `rmdir` of the directories they emptied, then additions and
    /// modifications with their missing parents made. Each path written is pushed to `done`.
    ///
    /// Every write is a single atomic call where the filesystem has one, so nothing that
    /// appears after the last check is ever overwritten or deleted:
    ///
    /// - a deletion moves the target into its stage slot (no-replace), checks it there
    ///   (identity and content) and only then unlinks it, or moves it back;
    /// - an addition is a no-replace rename;
    /// - a modification exchanges the temp with the target, checks the original it swapped
    ///   out, and only then unlinks it, or exchanges back.
    ///
    /// Without those calls (`EINVAL`, `ENOTSUP` or `ENOSYS`), each target is re-read with its
    /// stat checked around the hash just before a plain `renameat` (`restat-rename`): the
    /// window is then the time between that last `lstat` and the rename.
    fn write(
        &self,
        checks: &mut CheckedRules,
        done: &mut Vec<PathBuf>,
        fallback: &mut Vec<PathBuf>,
    ) -> Result<(), Stop> {
        let format = self.h.hash_object_format();
        let atomic = self.hooks.atomic_calls();
        let stage_rel = PathBuf::from(self.stage_path.file_name().unwrap_or_default());
        let mut touched = Touched::default();
        for (f, comps) in self.files.iter().zip(self.targets) {
            if f.after.is_some() {
                continue;
            }
            self.hooks.before_unlink(&f.path)?;
            let (parent, last) = comps.split_at(comps.len() - 1);
            let Parent::Open(dir) = open_parent(self.root, parent)? else {
                return Err(Stop::Moved(f.path.clone()));
            };
            let pre = match entry(&dir, &last[0], format)? {
                Found::Entry { mode, id, stat } if is_side(mode, &id, &f.before) => stat,
                _ => return Err(Stop::Moved(f.path.clone())),
            };
            let slot = slot_name(&f.path);
            self.hooks.at_write(&f.path)?;
            self.check_write(checks, done, &f.path, parent, &dir)?;
            let moved_in =
                match rename_noreplace(&dir, &last[0], self.stage, slot.as_bytes(), atomic) {
                    Ok(Atomic::Done) => Ok("stage-then-unlink"),
                    Ok(Atomic::Unsupported) => {
                        // The narrowed check: re-read, and it must be the file checked above,
                        // unchanged; then a plain rename into its slot, which is this landing's own.
                        match entry(&dir, &last[0], format)? {
                            Found::Entry { mode, id, stat }
                                if is_side(mode, &id, &f.before) && stat.unchanged(&pre) => {}
                            _ => return Err(Stop::Moved(f.path.clone())),
                        }
                        if !matches!(look(self.stage, slot.as_bytes())?, Look::Missing) {
                            return Err(Stop::Io(io::Error::other(format!(
                                "the stage slot for {} is already in use",
                                f.path.display()
                            ))));
                        }
                        renameat(&dir, &last[0], self.stage, slot.as_bytes()).map(|()| FALLBACK)
                    }
                    Err(e) => Err(e),
                };
            let how = match moved_in {
                Ok(how) => how,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                    return Err(Stop::Moved(f.path.clone()));
                }
                Err(e) => return Err(e.into()),
            };
            // The target has changed: recorded before any step that can fail, so an error
            // from here on is Partial and settles.
            done.push(f.path.clone());
            checks.wrote(&dir, &rel(parent), &last[0])?;
            self.hooks.after_change(&f.path)?;
            touched.add(rel(parent), &dir)?;
            touched.add(stage_rel.clone(), self.stage)?;
            self.hooks.after_swap(&f.path)?;
            if !self.slot_holds(&slot, &pre, &f.before) {
                return Err(self.put_back_recorded(&dir, &last[0], &slot, &f.path, false, done));
            }
            // Keep the checked original until stage cleanup. If we die
            // during a later write it proves whose deletion this was.
            self.hooks.wrote(&f.path, how);
            if how == FALLBACK {
                fallback.push(f.path.clone());
            }
        }
        // Directories an add goes into keep their inode and mode: never removed and remade.
        let needed: std::collections::BTreeSet<&[Vec<u8>]> = self
            .files
            .iter()
            .zip(self.targets)
            .filter(|(f, _)| f.after.is_some())
            .flat_map(|(_, comps)| (1..comps.len()).map(move |k| &comps[..k]))
            .collect();
        for (f, comps) in self
            .files
            .iter()
            .zip(self.targets)
            .filter(|(f, _)| f.after.is_none())
        {
            // From the deepest parent up, stopping at the first that is not empty or is needed.
            for k in (1..comps.len()).rev() {
                if needed.contains(&comps[..k]) {
                    break;
                }
                let (parent, last) = comps[..k].split_at(k - 1);
                let Ok(Parent::Open(dir)) = open_parent(self.root, parent) else {
                    break;
                };
                self.check_write(checks, done, &f.path, parent, &dir)?;
                if unlinkat(&dir, &last[0], true).is_err() {
                    break;
                }
                checks.wrote(&dir, &rel(parent), &last[0])?;
                touched.add(rel(parent), &dir)?;
            }
        }

        for (f, comps) in self.files.iter().zip(self.targets) {
            if f.after.is_none() {
                continue;
            }
            self.hooks.before_rename(&f.path)?;
            let (parent, last) = comps.split_at(comps.len() - 1);
            let dir = match open_parent(self.root, parent)? {
                Parent::Open(dir) => dir,
                // Only an addition may create parents. Check the branch, rules and
                // nearest existing directory before changing the tree.
                Parent::Short { at, deepest, .. } if f.before.is_none() => {
                    self.check_write(checks, done, &f.path, &parent[..at], &deepest)?;
                    make_parents(self.root, parent, &mut touched, checks)?
                        .ok_or_else(|| Stop::Moved(f.path.clone()))?
                }
                Parent::Short { .. } => return Err(Stop::Moved(f.path.clone())),
            };
            let mut found = look(&dir, &last[0])?;
            if f.before.is_none()
                && let Look::Exact(st) = &found
                && st.kind == Kind::Dir
            {
                // Verified to hold only empty directories and deletions, which are done.
                self.check_write(checks, done, &f.path, parent, &dir)?;
                if rmdir_tree(&dir, &last[0], 0).is_err() {
                    return Err(Stop::Moved(f.path.clone()));
                }
                checks.wrote(&dir, &rel(parent), &last[0])?;
                found = look(&dir, &last[0])?;
            }
            let slot = slot_name(&f.path);
            let how = match (&f.before, found) {
                (None, Look::Missing) => {
                    self.hooks.at_write(&f.path)?;
                    self.check_write(checks, done, &f.path, parent, &dir)?;
                    match rename_noreplace(self.stage, slot.as_bytes(), &dir, &last[0], atomic) {
                        Ok(Atomic::Done) => {
                            done.push(f.path.clone());
                            "no-replace"
                        }
                        Ok(Atomic::Unsupported) => {
                            if !matches!(look(&dir, &last[0])?, Look::Missing) {
                                return Err(Stop::Moved(f.path.clone()));
                            }
                            renameat(self.stage, slot.as_bytes(), &dir, &last[0])?;
                            done.push(f.path.clone());
                            FALLBACK
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(Stop::Moved(f.path.clone()));
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                (Some(_), Look::Exact(_)) => {
                    let pre = match entry(&dir, &last[0], format)? {
                        Found::Entry { mode, id, stat } if is_side(mode, &id, &f.before) => stat,
                        _ => return Err(Stop::Moved(f.path.clone())),
                    };
                    self.hooks.at_write(&f.path)?;
                    self.check_write(checks, done, &f.path, parent, &dir)?;
                    match exchange(self.stage, slot.as_bytes(), &dir, &last[0], atomic) {
                        Ok(Atomic::Done) => {
                            done.push(f.path.clone());
                            checks.wrote(&dir, &rel(parent), &last[0])?;
                            self.hooks.after_change(&f.path)?;
                            self.hooks.after_swap(&f.path)?;
                            if !self.slot_holds(&slot, &pre, &f.before) {
                                return Err(self.put_back_recorded(
                                    &dir, &last[0], &slot, &f.path, true, done,
                                ));
                            }
                            unlinkat(self.stage, slot.as_bytes(), false)?;
                            "exchange"
                        }
                        Ok(Atomic::Unsupported) => {
                            // The narrowed check: the hash is bracketed by stats, and the
                            // file must still be the one checked above.
                            match entry(&dir, &last[0], format)? {
                                Found::Entry { mode, id, stat }
                                    if is_side(mode, &id, &f.before) && stat.unchanged(&pre) => {}
                                _ => return Err(Stop::Moved(f.path.clone())),
                            }
                            renameat(self.stage, slot.as_bytes(), &dir, &last[0])?;
                            done.push(f.path.clone());
                            FALLBACK
                        }
                        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                            return Err(Stop::Moved(f.path.clone()));
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                _ => return Err(Stop::Moved(f.path.clone())),
            };
            if how != "exchange" {
                checks.wrote(&dir, &rel(parent), &last[0])?;
                self.hooks.after_change(&f.path)?;
            }
            touched.add(rel(parent), &dir)?;
            touched.add(stage_rel.clone(), self.stage)?;
            self.hooks.wrote(&f.path, how);
            if how == FALLBACK {
                fallback.push(f.path.clone());
            }
        }
        // Each directory whose entries changed, once: without this a power loss could undo a
        // rename the journal goes on to record.
        for (path, dir) in &touched.dirs {
            self.hooks.fsync(path)?;
            fsync(dir)?;
        }
        Ok(())
    }

    /// Whether stage slot `slot` holds the file `pre` was (same identity) with content `side`.
    fn slot_holds(&self, slot: &str, pre: &Stat, side: &Option<(u32, String)>) -> bool {
        match entry(self.stage, slot.as_bytes(), self.h.hash_object_format()) {
            Ok(Found::Entry { mode, id, stat }) => stat.same_file(pre) && Some((mode, id)) == *side,
            _ => false,
        }
    }

    /// [`Self::put_back`] for a path already recorded in `done`: if it is back, it is taken off
    /// again, since the tree holds what it held before.
    fn put_back_recorded(
        &self,
        dir: &Dir,
        name: &[u8],
        slot: &str,
        path: &Path,
        exchanged: bool,
        done: &mut Vec<PathBuf>,
    ) -> Stop {
        let stop = self.put_back(dir, name, slot, path, exchanged);
        if matches!(stop, Stop::Moved(_)) && done.last().map(PathBuf::as_path) == Some(path) {
            done.pop();
        }
        stop
    }

    /// Puts back what a write took into slot `slot` from `name` in `dir`: by exchanging it
    /// back (`exchanged`) or by a no-replace rename. Returns the error to stop with: Moved when
    /// it is back, or an error naming the slot that keeps it.
    fn put_back(&self, dir: &Dir, name: &[u8], slot: &str, path: &Path, exchanged: bool) -> Stop {
        // A restore never overwrites: without the atomic call it stays in its slot.
        let atomic = self.hooks.atomic_calls();
        let back = if exchanged {
            exchange(self.stage, slot.as_bytes(), dir, name, atomic)
        } else {
            rename_noreplace(self.stage, slot.as_bytes(), dir, name, atomic)
        };
        match back {
            Ok(Atomic::Done) => Stop::Moved(path.to_path_buf()),
            Ok(Atomic::Unsupported) => Stop::Io(io::Error::other(format!(
                "{} changed as it was written, and could not be put back without the atomic \
                 call that never overwrites; its content is kept in {}/{slot}",
                path.display(),
                self.stage_path.display()
            ))),
            Err(e) => Stop::Io(io::Error::new(
                e.kind(),
                format!(
                    "{} changed as it was written, and could not be put back ({e}); its content \
                     is kept in {}/{slot}",
                    path.display(),
                    self.stage_path.display()
                ),
            )),
        }
    }
}

/// The directories whose entries a landing changed, each once, to sync at the end.
#[derive(Default)]
struct Touched {
    seen: std::collections::HashSet<(u64, u64)>,
    dirs: Vec<(PathBuf, Dir)>,
}

impl Touched {
    fn add(&mut self, path: PathBuf, dir: &Dir) -> io::Result<()> {
        let st = dir.stat()?;
        if self.seen.insert((st.dev, st.ino)) {
            self.dirs.push((path, dir.open_dir(b".")?));
        }
        Ok(())
    }
}

/// Whether every entry under `dir`, at any depth, is an empty directory or one of the plan's
/// deletions: then the directory holds nothing the plan did not check, and once the deletions
/// are done it goes by `rmdir` alone (Ruling 90).
fn only_deletions(
    dir: &Dir,
    path: &Path,
    is_deleted: &dyn Fn(&Stat, &Path) -> bool,
    depth: usize,
) -> io::Result<bool> {
    if depth > MAX_DEPTH {
        return Ok(false);
    }
    let names = dir.names(MAX_ENTRIES)?;
    if names.len() > MAX_ENTRIES {
        return Ok(false);
    }
    for name in names {
        let p = path.join(std::ffi::OsStr::from_bytes(&name));
        let st = dir.lstat(&name)?;
        let ok = if st.kind == Kind::Dir {
            !matches!(gitname::classify(&name), GitName::Exact | GitName::Variant) && {
                let sub = dir.open_dir(&name)?;
                sub.stat()?.same_file(&st) && only_deletions(&sub, &p, is_deleted, depth + 1)?
            }
        } else {
            is_deleted(&st, &p)
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes the directory `name` in `dir` and the directories under it, by `rmdir` alone: it
/// fails at the first entry that is not a directory, and so never removes content.
fn rmdir_tree(dir: &Dir, name: &[u8], depth: usize) -> io::Result<()> {
    if depth > MAX_DEPTH || matches!(gitname::classify(name), GitName::Exact | GitName::Variant) {
        return Err(io::Error::other("cannot remove this directory"));
    }
    let sub = dir.open_dir(name)?;
    for n in sub.names(MAX_ENTRIES)? {
        if sub.lstat(&n)?.kind != Kind::Dir {
            return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
        }
        rmdir_tree(&sub, &n, depth + 1)?;
    }
    drop(sub);
    unlinkat(dir, name, true)
}

// ---------------------------------------------------------------------------------------------
// Reading the tree

/// Where a target's parent stands.
enum Parent {
    /// Every component is a real directory, and this is the parent.
    Open(Dir),
    /// Component `at` is not a real directory of that exact name; `deepest` is the last
    /// directory reached.
    Short {
        at: usize,
        deepest: Dir,
        blocker: Blocker,
    },
}

/// What stops a parent walk.
enum Blocker {
    /// Nothing has the name.
    Missing,
    /// Only an entry whose name differs in case (or Unicode form) answers to the name: a
    /// case-insensitive filesystem's match, which is not the path asked for.
    Folded(Stat),
    /// A non-directory has the exact name.
    Entry(Stat),
}

/// What answers to a name in a directory.
enum Look {
    Missing,
    /// An entry whose on-disk name is not byte for byte the name asked for.
    Folded(Stat),
    Exact(Stat),
}

/// Directory listings by directory identity `(st_dev, st_ino)`.
type Listings = HashMap<(u64, u64), std::rc::Rc<Vec<Vec<u8>>>>;

thread_local! {
    /// The directory listings of the current read-only phase.
    static NAMES: std::cell::RefCell<Option<Listings>> = const { std::cell::RefCell::new(None) };
    /// Which directories fold case, as probed in the current read-only phase.
    static FOLDS: std::cell::RefCell<Option<HashMap<(u64, u64), bool>>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static LISTINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// While held, [`look`] lists each directory once. Only for a phase that writes nothing
/// (verify, and settle's reading of the targets), since a write would make a listing stale.
struct NameCache;

impl NameCache {
    fn begin() -> NameCache {
        NAMES.with(|c| *c.borrow_mut() = Some(HashMap::new()));
        FOLDS.with(|c| *c.borrow_mut() = Some(HashMap::new()));
        NameCache
    }
}

impl Drop for NameCache {
    fn drop(&mut self) {
        NAMES.with(|c| *c.borrow_mut() = None);
        FOLDS.with(|c| *c.borrow_mut() = None);
    }
}

/// Whether a lookup of `name` (found, with `st`) must list `dir` to learn the on-disk
/// spelling, decided per directory:
///
/// - a name with non-ASCII bytes always lists: Unicode case folding (ext4 and f2fs casefold)
///   and normalisation (APFS, even case-sensitive) cannot be probed with ASCII;
/// - on macOS, a volume that says it is not case-sensitive lists;
/// - otherwise the directory is probed ([`folds`]): case folding on Linux comes per directory
///   (ext4 and f2fs casefold) or per mount (vfat, exfat, ntfs3, CIFS, WSL drvfs).
fn needs_listing(dir: &Dir, name: &[u8], st: &Stat) -> io::Result<bool> {
    if !name.is_ascii() || !case_sensitive(dir) {
        return Ok(true);
    }
    folds(dir, name, st)
}

/// Whether `dir` folds case: `name` with its ASCII letters' case flipped answers with the same
/// file `st`. The answer is kept for the [`NameCache`] phase. A name without letters has no
/// other spelling, so it needs no answer.
fn folds(dir: &Dir, name: &[u8], st: &Stat) -> io::Result<bool> {
    let id = dir.stat()?;
    let key = (id.dev, id.ino);
    if let Some(known) = FOLDS.with(|c| c.borrow().as_ref().and_then(|m| m.get(&key).copied())) {
        return Ok(known);
    }
    let flipped: Vec<u8> = name
        .iter()
        .map(|b| {
            if b.is_ascii_lowercase() {
                b.to_ascii_uppercase()
            } else {
                b.to_ascii_lowercase()
            }
        })
        .collect();
    if flipped == name {
        return Ok(false);
    }
    let folded = match dir.lstat(&flipped) {
        Ok(other) => other.dev == st.dev && other.ino == st.ino,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => false,
        // An answer the probe cannot give counts as folding, which only costs a listing.
        Err(_) => true,
    };
    FOLDS.with(|c| {
        if let Some(m) = c.borrow_mut().as_mut() {
            m.insert(key, folded);
        }
    });
    Ok(folded)
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    pub(crate) static DISCOVERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static CHECKERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static RULE_DIRECTORIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Take this thread's Git discoveries, destination checkers and directory rule loads.
#[cfg(any(test, feature = "test-util"))]
pub fn take_destination_counts_for_tests() -> (usize, usize, usize) {
    (DISCOVERIES.take(), CHECKERS.take(), RULE_DIRECTORIES.take())
}

/// How the filesystem helpers behave in a test, on the calling thread only.
#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TestFs {
    /// Ignore macOS's `_PC_CASE_SENSITIVE`, as on Linux, so only the per-directory probe can
    /// find that a directory folds case.
    pub probe_only: bool,
    /// Treat the atomic calls (exchange and no-replace rename) as unsupported everywhere,
    /// `settle`'s restores included.
    pub no_atomic_calls: bool,
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    static TEST_FS: std::cell::Cell<TestFs> = const {
        std::cell::Cell::new(TestFs { probe_only: false, no_atomic_calls: false })
    };
}

/// Runs `f` with the filesystem helpers behaving as `fs` says, on this thread.
#[cfg(any(test, feature = "test-util"))]
pub fn with_test_fs<R>(fs: TestFs, f: impl FnOnce() -> R) -> R {
    struct Reset(TestFs);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_FS.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(TEST_FS.with(|c| c.replace(fs)));
    f()
}

fn test_fs() -> (bool, bool) {
    #[cfg(any(test, feature = "test-util"))]
    {
        let fs = TEST_FS.with(|c| c.get());
        (fs.probe_only, fs.no_atomic_calls)
    }
    #[cfg(not(any(test, feature = "test-util")))]
    {
        (false, false)
    }
}

/// Whether `dir`'s filesystem tells names apart by case (`_PC_CASE_SENSITIVE` on macOS; an
/// answer it cannot give counts as folding, which only costs a listing).
fn case_sensitive(dir: &Dir) -> bool {
    if test_fs().0 {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the descriptor is open.
        unsafe { libc::fpathconf(dir.as_raw_fd(), libc::_PC_CASE_SENSITIVE) == 1 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        true
    }
}

/// `lstat` of `name` in `dir`, and whether the entry's on-disk name is exactly `name`. A
/// case-insensitive (or normalising) filesystem answers to other spellings; only the exact
/// one is the path a plan names. The directory is listed only where spellings can differ
/// ([`needs_listing`]), once per [`NameCache`] phase, and a directory of more than
/// `MAX_ENTRIES` entries is an error rather than a guess.
fn look(dir: &Dir, name: &[u8]) -> io::Result<Look> {
    look_capped(dir, name, MAX_ENTRIES)
}

fn look_capped(dir: &Dir, name: &[u8], cap: usize) -> io::Result<Look> {
    let st = match dir.lstat(name) {
        Ok(st) => st,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(Look::Missing),
        Err(e) => return Err(e),
    };
    if !needs_listing(dir, name, &st)? {
        return Ok(Look::Exact(st));
    }
    let id = dir.stat()?;
    let key = (id.dev, id.ino);
    let cached = NAMES.with(|c| c.borrow().as_ref().and_then(|m| m.get(&key).cloned()));
    let names = match cached {
        Some(n) => n,
        None => {
            #[cfg(test)]
            LISTINGS.with(|c| c.set(c.get() + 1));
            let n = dir.names(cap)?;
            if n.len() > cap {
                return Err(io::Error::other(format!(
                    "a directory holds more than {cap} entries, too many to check a name's \
                     spelling against"
                )));
            }
            let n = std::rc::Rc::new(n);
            NAMES.with(|c| {
                if let Some(m) = c.borrow_mut().as_mut() {
                    m.insert(key, n.clone());
                }
            });
            n
        }
    };
    if names.binary_search_by(|n| n.as_slice().cmp(name)).is_ok() {
        Ok(Look::Exact(st))
    } else {
        Ok(Look::Folded(st))
    }
}

/// Opens `comps` from `root`, one component at a time, with `O_NOFOLLOW`, each by its exact
/// name.
fn open_parent(root: &Dir, comps: &[Vec<u8>]) -> io::Result<Parent> {
    open_parent_checked(root, comps, |_, _| Ok(()))
}

fn open_parent_checked(
    root: &Dir,
    comps: &[Vec<u8>],
    mut check: impl FnMut(&Dir, &[Vec<u8>]) -> io::Result<()>,
) -> io::Result<Parent> {
    let mut cur = root.open_dir(b".")?;
    check(&cur, &[])?;
    for (at, c) in comps.iter().enumerate() {
        let blocker = match look(&cur, c)? {
            Look::Missing => Some(Blocker::Missing),
            Look::Folded(st) => Some(Blocker::Folded(st)),
            Look::Exact(st) if st.kind != Kind::Dir => Some(Blocker::Entry(st)),
            Look::Exact(_) => None,
        };
        if let Some(blocker) = blocker {
            return Ok(Parent::Short {
                at,
                deepest: cur,
                blocker,
            });
        }
        let st = cur.lstat(c)?;
        if cur.crosses_mount(c, cur.stat()?.dev, &st)? {
            return Err(io::Error::other("a destination crosses a mount"));
        }
        let next = cur.open_dir(c)?;
        if !next.stat()?.same_file(&st) {
            return Err(io::Error::other("a directory changed while it was opened"));
        }
        cur = next;
        check(&cur, &comps[..=at])?;
    }
    Ok(Parent::Open(cur))
}

/// Opens `comps` from `root`, making each missing directory (`0777` under the umask). `None`
/// if a component is not a directory of exactly that name.
fn make_parents(
    root: &Dir,
    comps: &[Vec<u8>],
    touched: &mut Touched,
    checks: &mut CheckedRules,
) -> io::Result<Option<Dir>> {
    let mut cur = root.open_dir(b".")?;
    for (k, c) in comps.iter().enumerate() {
        let mut found = look(&cur, c)?;
        if let Look::Folded(st) = &found
            && st.kind == Kind::Dir
        {
            // A parent present only under another spelling, which verify found to hold
            // nothing but checked deletions and empty directories: with the deletions done (in
            // this landing, or in one a crash stopped before its rmdir pass) it goes by rmdir
            // alone, so the exact name can be made. Anything else in it stops the landing.
            if rmdir_tree(&cur, c, 0).is_err() {
                return Ok(None);
            }
            touched.add(rel(&comps[..k]), &cur)?;
            found = look(&cur, c)?;
        }
        let mut created = false;
        let st = match found {
            Look::Exact(st) => st,
            Look::Folded(_) => return Ok(None),
            Look::Missing => {
                match mkdirat(&cur, c, 0o777) {
                    Ok(()) => {
                        created = true;
                        checks.wrote(&cur, &rel(&comps[..k]), c)?;
                        touched.add(rel(&comps[..k]), &cur)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                match look(&cur, c)? {
                    Look::Exact(st) => st,
                    _ => return Ok(None),
                }
            }
        };
        if st.kind != Kind::Dir {
            return Ok(None);
        }
        let next = cur.open_dir(c)?;
        if !next.stat()?.same_file(&st) {
            return Ok(None);
        }
        if created {
            checks.created(&next, rel(&comps[..=k]))?;
        }
        cur = next;
    }
    Ok(Some(cur))
}

/// What is at a name.
enum Found {
    Absent,
    Dir,
    /// A regular file or symlink, as its git mode and blob ID in the harness repo's format.
    Entry {
        mode: u32,
        id: String,
        stat: Stat,
    },
    /// A FIFO, socket or device, or a file that changed while it was read.
    Other,
}

/// Reads `name` in `dir` without following a link: a file is opened `O_NOFOLLOW` and hashed
/// through its descriptor, a link's target is hashed as its content. An entry whose on-disk
/// name is not exactly `name` is not this path: `Absent`. The entry is `lstat`ed again after
/// the read; any change to its identity, size, mtime or ctime in between makes it `Other`.
fn entry(dir: &Dir, name: &[u8], format: ObjectFormat) -> io::Result<Found> {
    entry_hooked(dir, name, format, &|| {})
}

/// [`entry`] with `after_read` called between the read and the second `lstat`.
fn entry_hooked(
    dir: &Dir,
    name: &[u8],
    format: ObjectFormat,
    after_read: &dyn Fn(),
) -> io::Result<Found> {
    let st = match look(dir, name)? {
        Look::Exact(st) => st,
        Look::Missing | Look::Folded(_) => return Ok(Found::Absent),
    };
    let mut link = None;
    let (mode, id, stat) = match st.kind {
        Kind::Dir => return Ok(Found::Dir),
        Kind::Other => return Ok(Found::Other),
        Kind::Symlink => {
            let target = dir.readlink(name)?;
            let mut h = Hasher::blob(format, target.len() as u64);
            h.update(&target);
            let id = h.finish();
            link = Some(target);
            (MODE_LINK, id, st)
        }
        Kind::File => {
            let f = dir.open_file(name)?;
            let now = crate::walk::fstat(&f)?;
            if !now.same_file(&st) {
                return Ok(Found::Other);
            }
            let Some(id) = hash_file(&f, now.size, format)? else {
                return Ok(Found::Other);
            };
            let mode = if now.owner_exec { MODE_EXEC } else { MODE_FILE };
            (mode, id, now)
        }
    };
    after_read();
    match dir.lstat(name) {
        Ok(again) if again.unchanged(&stat) => {
            // A link replaced by one of the same length can get the same inode number and,
            // within one tick of the filesystem's clock, the same times. Its stat is then
            // unchanged, so compare where it points as well.
            if let Some(target) = link {
                match dir.readlink(name) {
                    Ok(now) if now == target => {}
                    Ok(_) => return Ok(Found::Other),
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(Found::Other),
                    Err(e) if e.raw_os_error() == Some(libc::EINVAL) => return Ok(Found::Other),
                    Err(e) => return Err(e),
                }
            }
            Ok(Found::Entry { mode, id, stat })
        }
        Ok(_) => Ok(Found::Other),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(Found::Other),
        Err(e) => Err(e),
    }
}

/// The blob ID of `f`'s `len` bytes, or `None` if it does not hold exactly `len` bytes (it
/// changed while being read).
fn hash_file(f: &File, len: u64, format: ObjectFormat) -> io::Result<Option<String>> {
    let mut h = Hasher::blob(format, len);
    let mut buf = vec![0u8; CHUNK.min(usize::try_from(len).unwrap_or(CHUNK)).max(1)];
    let mut off = 0u64;
    while off < len {
        let want = usize::try_from(len - off)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = match f.read_at(&mut buf[..want], off) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Ok(None);
        }
        h.update(&buf[..n]);
        off += n as u64;
    }
    let mut one = [0u8; 1];
    if f.read_at(&mut one, len)? != 0 {
        return Ok(None);
    }
    Ok(Some(h.finish()))
}

/// The path's current side for [`settle`]: `Some(None)` when no file or link is there (missing,
/// a directory, or under a non-directory), `Some(Some(..))` for a file or link, and `None` when
/// it cannot be read or is something else, which matches neither side.
fn current(root: &Dir, comps: &[Vec<u8>], format: ObjectFormat) -> Option<Option<(u32, String)>> {
    let (parent, last) = comps.split_at(comps.len() - 1);
    match open_parent(root, parent).ok()? {
        Parent::Short { .. } => Some(None),
        Parent::Open(dir) => match entry(&dir, &last[0], format).ok()? {
            Found::Absent | Found::Dir => Some(None),
            Found::Entry { mode, id, .. } => Some(Some((mode, id))),
            Found::Other => None,
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Descriptor-relative writes

fn cstr(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))
}

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn mkdirat(dir: &Dir, name: &[u8], mode: libc::mode_t) -> io::Result<()> {
    let c = cstr(name)?;
    // SAFETY: `c` is NUL-terminated and the descriptor is open.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), mode) })?;
    Ok(())
}

/// Creates `name` in `dir` for writing: never an existing entry, never through a link.
fn create_excl(dir: &Dir, name: &[u8], mode: libc::c_uint) -> io::Result<File> {
    let c = cstr(name)?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c` is NUL-terminated and the descriptor is open.
    let fd = check(unsafe { libc::openat(dir.as_raw_fd(), c.as_ptr(), flags, mode) })?;
    // SAFETY: `fd` was just returned by `openat` and is owned by nothing else.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn symlinkat(target: &[u8], dir: &Dir, name: &[u8]) -> io::Result<()> {
    let (t, c) = (cstr(target)?, cstr(name)?);
    // SAFETY: both strings are NUL-terminated and the descriptor is open.
    check(unsafe { libc::symlinkat(t.as_ptr(), dir.as_raw_fd(), c.as_ptr()) })?;
    Ok(())
}

/// `unlinkat`, or with `rmdir` an `unlinkat(AT_REMOVEDIR)`, which removes only an empty
/// directory.
fn unlinkat(dir: &Dir, name: &[u8], rmdir: bool) -> io::Result<()> {
    let c = cstr(name)?;
    let flags = if rmdir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `c` is NUL-terminated and the descriptor is open.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), c.as_ptr(), flags) })?;
    Ok(())
}

fn renameat(from: &Dir, from_name: &[u8], to: &Dir, to_name: &[u8]) -> io::Result<()> {
    let (f, t) = (cstr(from_name)?, cstr(to_name)?);
    // SAFETY: both strings are NUL-terminated and both descriptors are open.
    check(unsafe { libc::renameat(from.as_raw_fd(), f.as_ptr(), to.as_raw_fd(), t.as_ptr()) })?;
    Ok(())
}

/// Whether `(mode, id)` is `side`.
fn is_side(mode: u32, id: &str, side: &Option<(u32, String)>) -> bool {
    side.as_ref().is_some_and(|(m, i)| *m == mode && i == id)
}

/// Whether an atomic call ran, or the filesystem (or kernel) does not have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Atomic {
    Done,
    Unsupported,
}

/// Whether `e` says the call itself is not available here, rather than that it failed.
fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
    ) || e.raw_os_error() == Some(libc::EOPNOTSUPP)
}

/// Renames `from_name` to `to_name`, failing with `EEXIST` if anything is there: `renameat2
/// (RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS. `Unsupported` when the
/// call is not available (or `atomic` is false), with nothing done.
fn rename_noreplace(
    from: &Dir,
    from_name: &[u8],
    to: &Dir,
    to_name: &[u8],
    atomic: bool,
) -> io::Result<Atomic> {
    rename_flags(from, from_name, to, to_name, atomic, RenameKind::NoReplace)
}

/// Exchanges `a_name` and `b_name` atomically, both of which must exist: `renameat2
/// (RENAME_EXCHANGE)` on Linux, `renameatx_np(RENAME_SWAP)` on macOS.
fn exchange(a: &Dir, a_name: &[u8], b: &Dir, b_name: &[u8], atomic: bool) -> io::Result<Atomic> {
    rename_flags(a, a_name, b, b_name, atomic, RenameKind::Exchange)
}

#[derive(Clone, Copy)]
enum RenameKind {
    NoReplace,
    Exchange,
}

#[allow(unused_variables)]
fn rename_flags(
    from: &Dir,
    from_name: &[u8],
    to: &Dir,
    to_name: &[u8],
    atomic: bool,
    kind: RenameKind,
) -> io::Result<Atomic> {
    if !atomic || test_fs().1 {
        return Ok(Atomic::Unsupported);
    }
    let (f, t) = (cstr(from_name)?, cstr(to_name)?);
    #[cfg(target_os = "macos")]
    let ret = {
        let flags = match kind {
            RenameKind::NoReplace => libc::RENAME_EXCL,
            RenameKind::Exchange => libc::RENAME_SWAP,
        };
        // SAFETY: both strings are NUL-terminated and both descriptors are open.
        unsafe {
            libc::renameatx_np(
                from.as_raw_fd(),
                f.as_ptr(),
                to.as_raw_fd(),
                t.as_ptr(),
                flags,
            )
        }
    };
    #[cfg(target_os = "linux")]
    let ret = {
        let flags = match kind {
            RenameKind::NoReplace => libc::RENAME_NOREPLACE,
            RenameKind::Exchange => libc::RENAME_EXCHANGE,
        };
        // SAFETY: both strings are NUL-terminated and both descriptors are open; the raw
        // syscall avoids depending on the C library's wrapper.
        unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from.as_raw_fd(),
                f.as_ptr(),
                to.as_raw_fd(),
                t.as_ptr(),
                flags,
            ) as libc::c_int
        }
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let ret: libc::c_int = {
        return Ok(Atomic::Unsupported);
    };
    match check(ret) {
        Ok(_) => Ok(Atomic::Done),
        Err(e) if unsupported(&e) => Ok(Atomic::Unsupported),
        Err(e) => Err(e),
    }
}

/// Whether this process may create and remove entries in `dir` (`faccessat(W_OK)` with the
/// effective IDs).
fn writable(dir: &Dir) -> io::Result<()> {
    // SAFETY: the path is a NUL-terminated literal and the descriptor is open.
    check(unsafe {
        libc::faccessat(dir.as_raw_fd(), c".".as_ptr(), libc::W_OK, libc::AT_EACCESS)
    })?;
    Ok(())
}

/// Syncs a directory: `F_FULLFSYNC` on macOS, where `fsync` does not reach the disk (falling
/// back to `fsync` on a filesystem without it), `fsync` elsewhere.
fn fsync(dir: &Dir) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the descriptor is open.
        match check(unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_FULLFSYNC) }) {
            Ok(_) => return Ok(()),
            Err(e) if unsupported(&e) || e.raw_os_error() == Some(libc::ENOTTY) => {}
            Err(e) => return Err(e),
        }
    }
    // SAFETY: the descriptor is open.
    check(unsafe { libc::fsync(dir.as_raw_fd()) })?;
    Ok(())
}

fn git_io(e: GitError) -> io::Error {
    match e {
        GitError::Io(e) => e,
        other => io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Found, entry_hooked};
    use crate::harness::ObjectFormat;
    use crate::walk::Dir;

    use super::{Look, NameCache, look, look_capped, needs_listing};

    fn listings() -> usize {
        super::LISTINGS.with(|c| c.get())
    }

    /// Whether `dir`'s filesystem folds case.
    fn folds_dir(dir: &std::path::Path) -> bool {
        std::fs::write(dir.join("Probe"), b"").unwrap();
        let folded = dir.join("probe").exists();
        std::fs::remove_file(dir.join("Probe")).unwrap();
        folded
    }

    #[test]
    fn a_folding_directory_is_listed_once_per_phase() {
        let tmp = tempfile::tempdir().unwrap();
        if !folds_dir(tmp.path()) {
            eprintln!("skipped: the temp filesystem does not fold case");
            return;
        }
        for n in ["a", "b", "c"] {
            std::fs::write(tmp.path().join(n), b"").unwrap();
        }
        let d = Dir::open_root(tmp.path()).unwrap();
        let start = listings();
        for n in [&b"a"[..], b"b", b"c"] {
            assert!(matches!(look(&d, n).unwrap(), Look::Exact(_)));
        }
        assert_eq!(listings() - start, 3, "uncached, each lookup lists");
        let start = listings();
        {
            let _phase = NameCache::begin();
            for n in [&b"a"[..], b"b", b"c", b"A"] {
                look(&d, n).unwrap();
            }
            assert!(matches!(look(&d, b"A").unwrap(), Look::Folded(_)));
        }
        assert_eq!(listings() - start, 1, "a phase lists a directory once");
    }

    #[test]
    fn a_listing_past_the_cap_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        if !folds_dir(tmp.path()) {
            eprintln!("skipped: the temp filesystem does not fold case");
            return;
        }
        for i in 0..6 {
            std::fs::write(tmp.path().join(format!("f{i}")), b"").unwrap();
        }
        let d = Dir::open_root(tmp.path()).unwrap();
        assert!(look_capped(&d, b"f1", 6).is_ok());
        assert!(look_capped(&d, b"f1", 5).is_err());
    }

    #[test]
    fn the_fold_probe_decides_per_directory() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("plain.rs"), b"").unwrap();
        std::fs::write(tmp.path().join("caf\u{e9}.rs"), b"").unwrap();
        std::fs::write(tmp.path().join("123"), b"").unwrap();
        let d = Dir::open_root(tmp.path()).unwrap();
        let folding = folds_dir(tmp.path());
        super::with_test_fs(
            super::TestFs {
                probe_only: true,
                ..Default::default()
            },
            || {
                let lists = |n: &[u8]| {
                    let st = d.lstat(n).unwrap();
                    needs_listing(&d, n, &st).unwrap()
                };
                assert_eq!(lists(b"plain.rs"), folding);
                assert!(lists("caf\u{e9}.rs".as_bytes()), "non-ASCII always lists");
                assert!(!lists(b"123"), "no letters, no other spelling");
            },
        );
        // A case-sensitive directory holding both spellings is not folding.
        if !folding {
            std::fs::write(tmp.path().join("PLAIN.RS"), b"").unwrap();
            let st = d.lstat(b"plain.rs").unwrap();
            assert!(!needs_listing(&d, b"plain.rs", &st).unwrap());
        }
    }

    fn is_entry(f: &Found) -> bool {
        matches!(f, Found::Entry { .. })
    }

    #[test]
    fn a_change_while_a_target_is_read_makes_it_unreadable_as_either_side() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("a"), b"same\n").unwrap();
        let d = Dir::open_root(dir).unwrap();
        let read = |hook: &dyn Fn()| entry_hooked(&d, b"a", ObjectFormat::Sha1, hook).unwrap();
        assert!(is_entry(&read(&|| {})));
        // A rename-save with the same bytes, after the hash and before the second lstat.
        let saved = read(&|| {
            std::fs::write(dir.join("a.tmp"), b"same\n").unwrap();
            std::fs::rename(dir.join("a.tmp"), dir.join("a")).unwrap();
        });
        assert!(matches!(saved, Found::Other));
        // An in-place write of the same size changes mtime and ctime.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let edited = read(&|| std::fs::write(dir.join("a"), b"SAME\n").unwrap());
        assert!(matches!(edited, Found::Other));
        // A link re-pointed in between.
        std::os::unix::fs::symlink("x", dir.join("l")).unwrap();
        let relinked = entry_hooked(&d, b"l", ObjectFormat::Sha1, &|| {
            std::fs::remove_file(dir.join("l")).unwrap();
            std::os::unix::fs::symlink("y", dir.join("l")).unwrap();
        })
        .unwrap();
        assert!(matches!(relinked, Found::Other));
    }
}
