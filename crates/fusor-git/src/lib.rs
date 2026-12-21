//! Fusor's git layer: the harness repo, the three git runners, hand-built borrower checkouts
//! and the harness's writes under the tasks root.
//!
//! The rules it enforces (Spike 17, `docs/specs/2026-11-11-task-clone-spike.md`):
//!
//! - **No harness git on a task (rule 3).** Harness git runs against the harness repo through
//!   [`HarnessGit`]. The only git run on a task directory is the checkout recipe, through the
//!   crate-private `BorrowerGit` that only a [`FreshBorrower`] holds, before the directory is
//!   handed over as a [`Borrower`], which runs no git.
//! - **The user's repo** is read only through [`UserGit`] plumbing that loads no work tree, and
//!   fed into the harness repo by a fetch that [`HarnessGit`] runs.
//! - **Harness writes under the tasks root** go through [`task_fs`] (Rulings 71 and 76).
//! - **Git is never given a work tree (rule 2).** [`capture`] walks a tree itself and hands
//!   git only a `fast-import` stream.
//!
//! Layout under `fusor_dir`:
//!
//! ```text
//! repos/<hash>.git                     the harness repo for one user repo (Ruling 91)
//! repos/<hash>.land.lock               its landing lock (Ruling 32)
//! repos/.tmp-<hash>-<pid>-<random>     a harness repo being cloned
//! repos/.home                          the empty HOME of the isolated runners
//! folders/<hash>/<session>.git         private history for a folder without a commit
//! folders/<hash>/.home                 empty HOME for that folder's isolated runner
//! ```

mod borrower;
mod capture;
pub mod diff;
pub mod fold;
pub mod fusorignore;
pub mod gitname;
mod harness;
pub mod land;
mod lock;
pub mod merge;
mod runner;
pub mod secret;
pub mod snapshot;
pub mod task_fs;
mod user_repo;
mod walk;

/// The prefix of the harness repo's copies of the user's global `core.attributesFile`, one per
/// work tree as `<prefix>-<worktree-hash>`, since linked work trees share the harness repo but
/// may each set it; its `check-attr` reads the copy for the work tree it answers for as its own
/// `core.attributesFile` (Ruling 48).
pub const GLOBAL_ATTRIBUTES: &str = "fusor-global-attributes";

pub use borrower::{Borrower, BorrowerFactory, CheckoutFactory, FreshBorrower};
#[cfg(any(test, feature = "test-util"))]
pub use capture::capture_with_hook;
pub use capture::{
    Caps, Capture, CaptureError, LINE_OVERHEAD, MAX_FLAGS, NewFileAttrs, capture,
    capture_with_attrs,
};
pub use harness::{HARNESS_IDENT, HarnessRepo, MergeTree, ObjectFormat, TreeChange, TreeEntry};
pub use lock::LandingLock;
pub use runner::{AttrChecker, GitError, HarnessGit, MIN_GIT_VERSION, UserEnv, UserGit};
pub use task_fs::TasksRoot;
pub use user_repo::{ConversionChecker, IgnoreSources, UserRepo};
