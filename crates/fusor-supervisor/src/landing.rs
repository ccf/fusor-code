//! Landing (Task 18): merged work moves from the integration branch into the user's work
//! tree, one landing at a time, in order.
//!
//! Attended, each `Merged` enqueues a `Merge` landing at once; `-p` enqueues one `Final`
//! landing at the end of the run (Ruling 34; Task 19). Every enqueue journals `LandingQueued`
//! first. A landing runs only at the lead's next safe point or inside its wait, under the
//! landing lock, in these steps:
//!
//! 1. **Holds** (Rulings 28, 53, 68 and 72): a landing whose flags meet the hold set is
//!    `Flagged` with those flags, before anything reads the tree, so every later outcome has
//!    passed it. The flags are the merge's own, with every change to an agent-instruction or
//!    git-metadata name ([`INSTRUCTION_NAMES`]) flagged `ProtectedPath` and every gitlink
//!    flagged `Submodule` here again, from the merged change itself.
//! 2. **Branch**: a branch other than the session's is `BranchChanged` (Ruling 85).
//! 3. **Snapshot**: a `CaptureError` is `SnapshotFailed` (Ruling 85).
//! 4. **Plan**: `land::plan`, a three-way merge onto the snapshot; a conflict is Tree moved.
//!    Recheck the planned paths for flags added by rename detection.
//!    Gitlinks never reach `land::apply`, which refuses them: one the user has not approved
//!    holds the landing, and one the user approved is left out and named.
//! 5. **Write**: `LandingIntent`, `land::apply`, and one terminal record, as Ruling 85 maps it.
//! 6. **Event**: the lead is told, with every path and reason inside an envelope.
//!
//! A landing in any `LandingHeld` state blocks every later one, which waits in order. A
//! stage `land` keeps is journalled and reported with its path and reason, and never removed
//! here.
//!
//! **Per-merge ranges.** A `Merge` landing lands only its own commit's change: the plan's
//! merge base is the commit's parent, so a commit on the integration branch that no landing
//! names (a merge whose task was moved out from under it, Task 17's breach) is never carried
//! into the user's tree by a later landing. A `Final` landing covers a range, so it is refused
//! when the range holds a commit no recorded merge, sync or revert accounts for.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::land::{self, LandError, LandPlan, Settle, StageStatus};
use fusor_git::merge::{self, MergeOutcome};
use fusor_git::snapshot;
use fusor_git::{Caps, HarnessRepo, LandingLock, UserRepo, diff};
use fusor_protocol::BlobRef;
use fusor_protocol::journal::{
    BranchState, FileChange, HoldReason, JournalEntry, LandMode, LandingId, LandingKind, NotLanded,
};
use fusor_protocol::plan::{Plan, PlanEntry, StepStatus};
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, StepId, TaskBrief, TaskId};
use fusor_store::{JournalRecord, LiveLock, SessionId, SessionStore};
use fusor_tools::envelope::{NonceSource, Nonces, OsNonces};
#[cfg(feature = "test-util")]
use tokio::sync::Notify;

use crate::events::{self, BlobSink, Item};
use crate::queue::MergedEntry;
use crate::supervisor::{Supervisor, lock};

/// The names a sidekick may edit in `work/` with no prompt (Task 7: M0 does not protect
/// them), each with its class: a change to any of them holds the landing as `ProtectedPath`.
/// Compared in every form [`crate::protected::same_name`] folds names to, so an APFS or HFS+
/// look-alike counts.
pub const INSTRUCTION_NAMES: [(&str, ProtectedClass); 4] = [
    ("CLAUDE.md", ProtectedClass::Instructions),
    ("AGENTS.md", ProtectedClass::Instructions),
    (".fusorignore", ProtectedClass::Instructions),
    (".gitattributes", ProtectedClass::GitMeta),
];

const MODE_GITLINK: u32 = 0o160000;

/// The most commits a `Final` landing's range check walks.
const MAX_RANGE: usize = 100_000;

/// Tries of a revert's integration-side commit when the integration ref keeps moving.
const REVERT_TRIES: usize = 5;

/// How a held or queued landing is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Steps 2 to 6 against a fresh snapshot.
    Apply,
    /// Ruling 31's revert.
    Revert,
}

/// Who resolves it (Ruling 72).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolver {
    /// The user, through the TUI or `fusor land`: an approval of the recorded flags.
    User,
    /// The lead's `Landing retry`: only a Tree-moved, branch-changed, write-failed or
    /// snapshot-failed landing.
    Lead,
}

/// Where a landing stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingState {
    Queued,
    Held(HoldReason),
    Landed,
    Reverted,
    /// An intent with no terminal record: an ended session that stopped mid-write, which
    /// reconcile settles (Task 19). Nothing resolves it here.
    Interrupted,
}

/// A stage `land` left in the user's tree, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptStage {
    pub path: PathBuf,
    pub reason: String,
}

/// One landing as [`Landings::list`] shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingInfo {
    pub id: LandingId,
    pub kind: LandingKind,
    pub state: LandingState,
    /// The flags recorded for it: the merge's, or a `Final`'s union.
    pub flags: Vec<Flag>,
    /// The paths it has written so far, which a revert restores.
    pub landed: Vec<PathBuf>,
}

/// What a landing run or a resolve ended in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingOutcome {
    Landed {
        landing: LandingId,
        paths: Vec<PathBuf>,
        fallback: Vec<PathBuf>,
        stage_kept: Option<KeptStage>,
        /// Gitlinks the user approved, which a landing cannot write: left out.
        not_landed: Vec<PathBuf>,
    },
    Held {
        landing: LandingId,
        reason: HoldReason,
        stage_kept: Option<KeptStage>,
    },
    Reverted(RevertOutcome),
}

/// What a revert did (Ruling 31).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevertOutcome {
    /// The superseding commit is on the integration branch and every landed file restored.
    /// `stage_kept`: the revert's stage, when it is still in the tree.
    Reverted {
        landing: LandingId,
        superseding: GitSha,
        restored: Vec<PathBuf>,
        stage_kept: Option<KeptStage>,
    },
    /// The superseding commit is on the integration branch, but these landed files changed
    /// since (or the branch did), so nothing more was restored.
    TreeMoved {
        landing: LandingId,
        superseding: GitSha,
        paths: Vec<PathBuf>,
        stage_kept: Option<KeptStage>,
    },
    /// The superseding commit is on the integration branch, but writing the restores failed
    /// with `error`: `unrestored` are the landed files still as landed.
    RestoreFailed {
        landing: LandingId,
        superseding: GitSha,
        error: String,
        restored: Vec<PathBuf>,
        unrestored: Vec<PathBuf>,
        stage_kept: Option<KeptStage>,
    },
    /// The integration-side revert conflicts with later landings: nothing was written.
    RevertFirst {
        landing: LandingId,
        later: Vec<LandingId>,
        paths: Vec<PathBuf>,
    },
}

/// Why a resolve or a revert did nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingError {
    NoLanding(LandingId),
    /// Refused, with why: the text is the runtime's own.
    Refused(String),
    /// Something failed before any effect, or a journal write failed.
    Failed(String),
}

impl fmt::Display for LandingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandingError::NoLanding(id) => write!(f, "there is no landing {id}"),
            LandingError::Refused(s) | LandingError::Failed(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for LandingError {}

/// What landing needs from where it runs: the live supervisor, or an ended session's store.
#[async_trait]
pub(crate) trait Host: BlobSink + Send + Sync {
    /// Journals `e` before its effect.
    fn append(&self, e: &JournalEntry) -> Result<(), String>;
    /// A fresh `refs/fusor/snapshot/<session>/<n>`.
    fn snapshot_ref(&self) -> String;
    fn snapshot_progress(&self) -> Box<dyn FnMut(snapshot::Progress) -> bool + Send> {
        Box::new(|_| true)
    }
    /// Queues an event for the lead; an ended session has none.
    fn event(&self, _text: String) {}
    /// Queues an event of task `task`'s landing right after that task's merged event when it
    /// is still queued, so nothing else sits between them (E3); otherwise as [`Host::event`].
    fn event_after_merge(&self, _task: TaskId, text: String) {
        self.event(text);
    }
    /// Adds the lead-owned step that resolves Tree-moved `landing` (Ruling 54).
    fn tree_moved_step(&self, _landing: LandingId) -> Option<StepId> {
        None
    }
    /// Appends a `Supersede` plan entry for each step that is still active, in order, and
    /// returns the tasks it moved, each as `t<n> (<from> to <to>)`.
    async fn supersede(&self, steps: &[StepId], reason: &str) -> Result<Vec<String>, String>;
    /// The session's journal, to fold records another holder of its lock wrote.
    fn journal(&self) -> Option<Vec<JournalEntry>>;
    /// Why nothing more may run, after a journal failure (Ruling 63).
    fn stopped(&self) -> Option<String> {
        None
    }
    /// Applies to the live plan the `Supersede` entries another holder of the session's lock
    /// journalled (`landing::revert` on a live session), stopping the tasks they cancel.
    async fn follow_plan(&self) {}
    /// Whether this is the live supervisor, the only place a live session enqueues landings.
    fn is_live(&self) -> bool {
        false
    }
    /// The landing wrote every file of `written` into the user's tree: the session's sync
    /// base takes each of those paths as `theirs` (what landed) holds it.
    /// Paths at or under `not_landed`, gitlinks left out, are not taken.
    fn landed(&self, _written: &[FileChange], _theirs: &GitSha, _not_landed: &[PathBuf]) {}
}

/// What every landing of a session runs with.
pub(crate) struct Ctx {
    pub h: Arc<HarnessRepo>,
    pub user: UserRepo,
    pub fusor_dir: PathBuf,
    pub session: String,
    pub tag: String,
    pub integration_ref: String,
    pub branch: BranchState,
    pub caps: Caps,
    pub approve_exec_config: bool,
    pub land: LandMode,
    pub nonces: Arc<Nonces>,
    /// The session's first integration commit, the base of its first `Final`.
    pub base: GitSha,
    /// The most characters one event holds.
    pub cap: usize,
    /// The session's `.fusorignore` matcher, refreshed at each snapshot (Ruling S12).
    pub fusorignore: Arc<SessionIgnore>,
}

/// One landing.
#[derive(Debug, Clone)]
struct Rec {
    id: LandingId,
    kind: LandingKind,
    /// The plan's merge base: a merge's parent, or the commit before a `Final`'s range.
    base: GitSha,
    /// What lands: the merge commit, or the `Final`'s tip.
    theirs: GitSha,
    flags: Vec<Flag>,
    steps: Vec<StepId>,
    state: LandingState,
    /// Every change written so far, by its first intent (`before` the original).
    landed: Vec<FileChange>,
    /// Display only. Keep the comparison separate from the state that
    /// resolve_shown checks and from the journal.
    chat_files: ChatChange,
    /// The files of the last intent, until its terminal record (an ended session's journal).
    open_intent: Vec<FileChange>,
    /// The lead-owned step added for it, once.
    step: Option<StepId>,
    /// Whether it may run: a merge's landing waits until the merge's own event is queued, so
    /// the lead hears of the merge before its landing.
    ready: bool,
    /// Whether the lead was told it could not run.
    told: bool,
    /// The flags the user approved it with, journalled as `LandingApproved` (re-review
    /// N3): step 1 never holds it on these again.
    approved: Vec<Flag>,
    /// Whether the user approved a `--land hold` request for it.
    approved_request: bool,
    /// The fold's state before a revert intent, which a `RevertAbandoned` restores.
    before_revert: Option<LandingState>,
    /// The superseding commit of its revert, once reverted.
    superseding: Option<GitSha>,
    /// Its last intent, until a terminal record follows it: what reconcile settles (Task 19).
    intent: Option<OpenIntent>,
}

/// A `LandingIntent` with no terminal record after it, as the journal holds it.
#[derive(Debug, Clone)]
struct OpenIntent {
    kind: LandingKind,
    files: Vec<FileChange>,
    stage: land::Stage,
    branch: BranchState,
}

/// A `-p` run's `Final` landing that was refused before anything was queued (Task 19): the
/// integration range held a commit no recorded merge, sync or revert explains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedFinal {
    pub tip: GitSha,
    pub tasks: Vec<TaskId>,
    /// The runtime's own text.
    pub reason: String,
}

/// What reconcile made of an interrupted landing or revert (Task 19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledIntent {
    pub landing: LandingId,
    /// Whether the intent was a revert's.
    pub revert: bool,
    /// The landing's state once settled.
    pub state: LandingState,
    /// The paths a revert left unrestored, or a landing left moved.
    pub moved: Vec<PathBuf>,
    pub stage_kept: Option<KeptStage>,
}

impl Rec {
    fn info(&self) -> LandingInfo {
        LandingInfo {
            id: self.id,
            kind: self.kind.clone(),
            state: self.state.clone(),
            flags: self.flags.clone(),
            landed: self.landed.iter().map(|f| f.path.clone()).collect(),
        }
    }

    fn landed_paths(&self) -> Vec<PathBuf> {
        self.landed.iter().map(|f| f.path.clone()).collect()
    }

    fn tasks(&self) -> Vec<TaskId> {
        match &self.kind {
            LandingKind::Merge { task, .. } => vec![*task],
            LandingKind::Final { tasks, .. } => tasks.clone(),
            LandingKind::Revert { .. } => Vec::new(),
        }
    }

    /// `Merge of t1`, `Final` or `Revert`, runtime text.
    fn what(&self) -> String {
        match &self.kind {
            LandingKind::Merge { task, .. } => format!("the merge of {task}"),
            LandingKind::Final { .. } => "the final landing".into(),
            LandingKind::Revert { of, .. } => format!("the revert of {of}"),
        }
    }
}

/// A session's landings, in order (Task 18). The live supervisor owns one;
/// [`Landings::open`] rebuilds one from an ended session's journal for `fusor land`.
pub struct Landings<'a> {
    host: Box<dyn Host + 'a>,
    ctx: std::sync::OnceLock<Ctx>,
    recs: Mutex<Vec<Rec>>,
    /// Commits on the integration branch a `Final` range may hold besides its merges: lead
    /// syncs and revert commits.
    known: Mutex<BTreeSet<GitSha>>,
    /// Every `Final` landing refused before it was queued (Task 19).
    refused: Mutex<Vec<RefusedFinal>>,
    /// Each claimed task's step, for a merge reconcile records (an ended session's only).
    task_steps: BTreeMap<TaskId, StepId>,
    /// An ended session's Merged tasks that no landing covers, with their merged flags.
    uncovered: Vec<MergedEntry>,
    /// Why an ended `-p` session's run did not land what it merged, when its journal says.
    not_landed: Option<NotLanded>,
    /// Run by a revert after its restores and before its `LandingReverted`, for tests.
    #[cfg(feature = "test-util")]
    before_reverted: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Held by the one landing or revert running in this process; the landing lock keeps
    /// other processes out.
    run: tokio::sync::Mutex<()>,
    /// Notified when a landing waits for the landing lock, for tests.
    #[cfg(feature = "test-util")]
    lock_wait: Mutex<Option<Arc<Notify>>>,
    /// Whether the lead was told the journal cannot be read again, since the last good read.
    unreadable_told: std::sync::atomic::AtomicBool,
    /// A fault the next landing writes hit, for tests.
    #[cfg(feature = "test-util")]
    write_fault: Mutex<Option<WriteFault>>,
    /// Run by a revert between its intent and its advance of the ref, for tests.
    #[cfg(feature = "test-util")]
    before_revert_advance: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Run by a revert just after its advance of the ref, for tests.
    #[cfg(feature = "test-util")]
    after_revert_advance: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Run by a merge's enqueue between its `LandingQueued` and its record, for tests.
    #[cfg(feature = "test-util")]
    between_queue_and_push: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Makes the journal re-read fail, for tests.
    #[cfg(feature = "test-util")]
    journal_fault: std::sync::atomic::AtomicBool,
    /// Run by a landing just after its `LandingIntent`, for tests.
    #[cfg(feature = "test-util")]
    after_intent: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Run by a landing just before its `LandingIntent`, for tests.
    #[cfg(feature = "test-util")]
    before_intent: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Taken and run once at the end of a `run_pending`, for tests.
    #[cfg(feature = "test-util")]
    after_run_pending: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Where a test makes a landing's write fail, with `EACCES`, or what else it changes.
#[cfg(feature = "test-util")]
#[derive(Clone)]
pub enum WriteFault {
    /// Run immediately before each destination's final checks and atomic write.
    AtWrite(Arc<dyn Fn(&Path) + Send + Sync>),
    /// Writing the temp of file `i` (its index in the intent), before any rename.
    Temp(usize),
    /// The rename onto this path.
    Rename(PathBuf),
    /// No failure: a file the landing did not write appears in its stage once the temps
    /// are written, so `land` keeps the stage.
    PlantInStage,
    /// No failure: the atomic calls count as unsupported, so every write is the fallback's.
    Fallback,
    /// The process "dies" just before the rename onto this path: the write panics where it
    /// stands, with nothing cleaned up and no terminal record, as a crash leaves it.
    CrashAtRename(PathBuf),
    /// The process dies after a successful apply has cleared its stage, before `Landed`.
    CrashAfterCleanup,
}

/// `land::apply`, or, under a test's fault, `land::apply_with_hooks` failing there.
fn apply(
    user: &UserRepo,
    h: &HarnessRepo,
    lk: &LandingLock,
    files: &[FileChange],
    stage: &land::Stage,
    branch: &BranchState,
    #[cfg(feature = "test-util")] fault: Option<WriteFault>,
) -> Result<land::Landed, LandError> {
    #[cfg(feature = "test-util")]
    if let Some(f) = fault {
        let eacces = || std::io::Error::from_raw_os_error(libc::EACCES);
        let mut hooks = land::LandHooks::default();
        match f {
            WriteFault::AtWrite(run) => {
                hooks.at_write = Some(Box::new(move |path| {
                    run(path);
                    Ok(())
                }));
            }
            WriteFault::Temp(n) => {
                hooks.before_temp = Some(Box::new(
                    move |i: &usize| {
                        if *i == n { Err(eacces()) } else { Ok(()) }
                    },
                ));
            }
            WriteFault::PlantInStage => {
                let at = stage.path.join("planted");
                hooks.after_temps = Some(Box::new(move || std::fs::write(&at, b"x")));
            }
            WriteFault::Fallback => hooks.force_fallback = true,
            WriteFault::CrashAfterCleanup => {
                let result = land::apply(user, h, lk, files, stage, branch)?;
                assert_eq!(result.stage, StageStatus::Removed);
                panic!("test: the process dies after stage cleanup");
            }
            WriteFault::Rename(p) => {
                hooks.before_rename = Some(Box::new(
                    move |t: &Path| {
                        if t == p { Err(eacces()) } else { Ok(()) }
                    },
                ));
            }
            WriteFault::CrashAtRename(p) => {
                hooks.before_rename = Some(Box::new(move |t: &Path| {
                    if t == p {
                        panic!("test: the process dies before renaming {}", t.display());
                    }
                    Ok(())
                }));
            }
        }
        return land::apply_with_hooks(user, h, lk, files, stage, branch, &hooks);
    }
    land::apply(user, h, lk, files, stage, branch)
}

/// Why a run did not get the landing lock.
enum NoLock {
    /// The lock could not be taken.
    Lock(String),
    /// The landing was settled by another holder while this waited.
    Changed,
    /// The journal could not be read again (re-review N4).
    Unreadable(String),
}

/// A journal re-read's failure, as the lead and the caller are told it.
fn unreadable(why: &str) -> String {
    format!("the session's journal cannot be read again ({why}), so no landing runs")
}

/// Marks a landing Interrupted when dropped armed: an exit after its intent with no terminal
/// record, as `Landings::open` will read it (review M1).
struct IntentGuard<'l, 'a> {
    l: &'l Landings<'a>,
    id: LandingId,
    armed: bool,
}

impl Drop for IntentGuard<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            self.l
                .update(self.id, |r| r.state = LandingState::Interrupted);
        }
    }
}

/// The live supervisor's host.
pub(crate) struct LiveHost(pub Weak<Supervisor>);

impl BlobSink for LiveHost {
    fn store(&self, body: &str, source: &str) -> Option<BlobRef> {
        self.0.upgrade()?.store(body, source)
    }
}

#[async_trait]
impl Host for LiveHost {
    fn append(&self, e: &JournalEntry) -> Result<(), String> {
        let sup = self.0.upgrade().ok_or("the supervisor is gone")?;
        sup.journal(e).map_err(|s| s.message())
    }

    fn snapshot_ref(&self) -> String {
        match self.0.upgrade() {
            Some(sup) => sup.next_snapshot_ref(),
            None => String::new(),
        }
    }

    fn snapshot_progress(&self) -> Box<dyn FnMut(snapshot::Progress) -> bool + Send> {
        match self.0.upgrade() {
            Some(sup) => Box::new(sup.snapshot_progress()),
            None => Box::new(|_| false),
        }
    }

    fn event(&self, text: String) {
        if let Some(sup) = self.0.upgrade() {
            let mut st = lock(&sup.state);
            sup.queue(&mut st, fusor_agent::LeadEvent::runtime(text));
        }
    }

    fn event_after_merge(&self, task: TaskId, text: String) {
        if let Some(sup) = self.0.upgrade() {
            let mut st = lock(&sup.state);
            sup.queue_after_merge(&mut st, task, fusor_agent::LeadEvent::runtime(text));
        }
    }

    fn tree_moved_step(&self, landing: LandingId) -> Option<StepId> {
        let sup = self.0.upgrade()?;
        // A `-p` run's Final, at the end of the run: the user settles it (Ruling 86).
        if lock(&sup.state).end.landing_final {
            return None;
        }
        sup.add_lead_step(&format!(
            "Resolve landing {landing}, which the user's tree moved under: bring the tree to a \
             state that contains its change, then call Landing retry with landing {landing}"
        ))
    }

    async fn supersede(&self, steps: &[StepId], reason: &str) -> Result<Vec<String>, String> {
        let sup = self.0.upgrade().ok_or("the supervisor is gone")?;
        sup.supersede_steps(steps, reason).await
    }

    fn journal(&self) -> Option<Vec<JournalEntry>> {
        let sup = self.0.upgrade()?;
        let records = sup.store.read_journal(sup.lead.id()).ok()?;
        Some(records.into_iter().map(|r| r.entry).collect())
    }

    fn is_live(&self) -> bool {
        true
    }

    async fn follow_plan(&self) {
        if let Some(sup) = self.0.upgrade() {
            sup.follow_journal_plan().await;
        }
    }

    fn stopped(&self) -> Option<String> {
        let sup = self.0.upgrade()?;
        let st = lock(&sup.state);
        st.stopped
            .clone()
            .map(|r| crate::supervisor::Stopped(r).message())
    }

    fn landed(&self, written: &[FileChange], theirs: &GitSha, not_landed: &[PathBuf]) {
        if let Some(sup) = self.0.upgrade() {
            sup.landed_sync(written, theirs, not_landed);
        }
    }
}

/// An ended session's host: its store and lock, and its plan from the journal.
struct EndedHost<'a> {
    store: Arc<SessionStore>,
    lock: &'a LiveLock,
    h: Arc<HarnessRepo>,
    session: String,
    plan: Mutex<Vec<PlanEntry>>,
}

impl BlobSink for EndedHost<'_> {
    fn store(&self, _body: &str, _source: &str) -> Option<BlobRef> {
        None
    }
}

#[async_trait]
impl Host for EndedHost<'_> {
    fn append(&self, e: &JournalEntry) -> Result<(), String> {
        // No launch environment here (`fusor land`, reconcile): the format rules only.
        let e = crate::redact::journal_entry(&fusor_secrets::Scanner::empty(), e);
        self.store
            .journal_append(self.lock, &e)
            .map(drop)
            .map_err(|e| format!("writing the journal failed: {e}"))
    }

    fn snapshot_ref(&self) -> String {
        let prefix = format!("refs/fusor/snapshot/{}/", self.session);
        let n = self
            .h
            .for_each_ref(&prefix)
            .unwrap_or_default()
            .iter()
            .filter_map(|(name, _)| name.strip_prefix(&prefix)?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{prefix}{}", n + 1)
    }

    fn journal(&self) -> Option<Vec<JournalEntry>> {
        let records = self.store.read_journal(self.lock.id()).ok()?;
        Some(records.into_iter().map(|r| r.entry).collect())
    }

    async fn supersede(&self, steps: &[StepId], reason: &str) -> Result<Vec<String>, String> {
        for step in steps {
            let active = {
                let plan = lock(&self.plan);
                Plan::fold(&plan)
                    .step(*step)
                    .is_some_and(|s| s.status == StepStatus::Active)
            };
            if !active {
                continue;
            }
            let entry = PlanEntry::Supersede {
                step: *step,
                by: None,
                reason: reason.to_owned(),
            };
            self.append(&JournalEntry::Plan {
                entry: entry.clone(),
            })?;
            lock(&self.plan).push(entry);
        }
        Ok(Vec::new())
    }
}

/// `repos/<hash>.git` or `folders/<hash>/<session>.git` under the private home.
fn fusor_dir_of(h: &HarnessRepo, user: &UserRepo) -> Result<PathBuf, LandingError> {
    h.path()
        .ancestors()
        .nth(if user.is_private() { 3 } else { 2 })
        .map(Path::to_path_buf)
        .ok_or_else(|| LandingError::Refused("cannot locate the session's private home".into()))
}

/// A fresh stage nonce: 128 bits from the OS, in hex.
fn stage_nonce() -> Result<String, LandingError> {
    let b = OsNonces
        .draw()
        .map_err(|e| LandingError::Failed(format!("no stage nonce: {}", e.0)))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

async fn blk<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, LandingError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| LandingError::Failed("the landing task panicked".into()))
}

/// Flags from the merged diff (step 1) or the planned writes (step 4) added to `flags`:
/// a `ProtectedPath` for each change to one of [`INSTRUCTION_NAMES`] at any depth,
/// matched as names fold, and a `Submodule` for each gitlink on either side. Each flag once.
pub fn landing_flags(flags: &[Flag], changes: &[FileChange]) -> Vec<Flag> {
    let mut out = flags.to_vec();
    let mut raise = |f: Flag| {
        if !out.contains(&f) {
            out.push(f);
        }
    };
    for c in changes {
        let name = c.path.file_name().map(|n| n.to_string_lossy());
        if let Some(name) = name {
            for (n, class) in INSTRUCTION_NAMES {
                if crate::protected::same_name(n, &name) {
                    raise(Flag::ProtectedPath {
                        path: c.path.clone(),
                        class,
                    });
                }
            }
        }
        if gitlink(c) {
            raise(Flag::Submodule {
                path: c.path.clone(),
            });
        }
    }
    out
}

/// The last plan may follow a rename or omit a file that already matched.
/// Neither replaces the comparison. Share both across chat polls.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatChange {
    pub comparison: Option<Arc<[FileChange]>>,
    pub plan: Option<Arc<[FileChange]>>,
}

impl From<Vec<FileChange>> for ChatChange {
    fn from(files: Vec<FileChange>) -> Self {
        Self {
            comparison: Some(files.into()),
            plan: None,
        }
    }
}

pub type ChatFiles = BTreeMap<LandingId, ChatChange>;

/// Gitlinks are left out even when approved.
pub fn gitlink(c: &FileChange) -> bool {
    [&c.before, &c.after]
        .iter()
        .any(|s| s.as_ref().is_some_and(|(m, _)| *m == MODE_GITLINK))
}

/// The flags that hold a `-p` `Final` landing (Rulings 53 and 68): an executable-class
/// `ProtectedPath` and `InTreeProgram` (unless `approve_exec_config`), `RemovedTest`,
/// `GateOverride` and `Filtered`, `Submodule`, which no landing can write, and
/// `SecretContent` (Ruling S11), whatever `approve_exec_config` says.
pub fn final_holds(flags: &[Flag], approve_exec_config: bool) -> Vec<Flag> {
    flags
        .iter()
        .filter(|f| match f {
            Flag::ProtectedPath { class, .. } => class.is_executable() && !approve_exec_config,
            Flag::InTreeProgram { .. } => !approve_exec_config,
            Flag::RemovedTest { .. }
            | Flag::GateOverride
            | Flag::Filtered { .. }
            | Flag::Submodule { .. }
            | Flag::SecretContent { .. } => true,
            _ => false,
        })
        .cloned()
        .collect()
}

/// A stage status that means the stage is still in the tree, as a kept stage.
pub fn kept(status: &StageStatus, path: &Path) -> Option<KeptStage> {
    match status {
        StageStatus::Unowned { reason } | StageStatus::NotRemoved { reason } => Some(KeptStage {
            path: path.to_path_buf(),
            reason: reason.clone(),
        }),
        StageStatus::Absent | StageStatus::Removed | StageStatus::RemovedEmpty => None,
    }
}

fn kept_text(k: &Option<KeptStage>) -> Option<String> {
    k.as_ref()
        .map(|k| format!("{}: {}", k.path.display(), k.reason))
}

/// Settlement may find a target changed again or be unable to open the
/// original root. Neither erases a write the writer already confirmed.
fn written_paths(all: &[PathBuf], renamed: &[PathBuf], state: &Settle) -> Vec<PathBuf> {
    let mut written: BTreeSet<_> = at_after(all, state).into_iter().collect();
    written.extend(renamed.iter().cloned());
    all.iter()
        .filter(|p| written.contains(*p))
        .cloned()
        .collect()
}

/// The terminal record for a `land::apply` result (Ruling 85), given the intent's `files`,
/// the paths an earlier hold left landed (`prev`) and the settle to run on a `Partial` or a
/// `BranchChanged`. Returns the record's outcome, the paths written among `files`, and
/// the kept stage, if any.
pub(crate) fn terminal(
    result: Result<land::Landed, LandError>,
    files: &[FileChange],
    prev: &[PathBuf],
    stage: &Path,
    stage_left: bool,
    settle: impl FnOnce(&[PathBuf]) -> land::Settled,
) -> (Terminal, Vec<PathBuf>, Option<KeptStage>) {
    let all: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    let with_prev = |mut v: Vec<PathBuf>| {
        for p in prev {
            if !v.contains(p) {
                v.push(p.clone());
            }
        }
        v
    };
    match result {
        Ok(l) => (
            Terminal::Landed {
                fallback: l.fallback,
            },
            all,
            kept(&l.stage, stage),
        ),
        Err(LandError::Moved { paths, stage: s }) => (
            Terminal::Held(HoldReason::TreeMoved {
                paths,
                landed_paths: with_prev(Vec::new()),
            }),
            Vec::new(),
            kept(&s, stage),
        ),
        Err(LandError::BranchChanged { renamed, stage: s }) => {
            let landed = written_paths(&all, &renamed, &settle(&renamed).state);
            (
                Terminal::Held(HoldReason::BranchChanged {
                    landed_paths: with_prev(landed.clone()),
                }),
                landed,
                kept(&s, stage),
            )
        }
        Err(LandError::Io(e)) => {
            // `land` names a kept stage only in the error's text: a stage still in the tree
            // is reported as kept too, so the lead gets the trusted line (review m2).
            let k = stage_left.then(|| KeptStage {
                path: stage.to_path_buf(),
                reason: format!("it is still in the tree after the error: {e}"),
            });
            let error = if e.kind() == std::io::ErrorKind::ReadOnlyFilesystem {
                format!("This folder is read-only. Your change is ready and held. {e}")
            } else {
                e.to_string()
            };
            (
                Terminal::Held(HoldReason::WriteFailed {
                    error,
                    paths: all,
                    landed_paths: with_prev(Vec::new()),
                }),
                Vec::new(),
                k,
            )
        }
        Err(LandError::Partial { error, renamed }) => {
            let settled = settle(&renamed);
            let k = kept(&settled.stage, stage);
            let landed = written_paths(&all, &renamed, &settled.state);
            match settled.state {
                Settle::AllAfter => (
                    Terminal::Landed {
                        fallback: Vec::new(),
                    },
                    all,
                    k,
                ),
                Settle::Pending(rest) => {
                    let rest: Vec<PathBuf> = rest.into_iter().map(|f| f.path).collect();
                    let mut error = error.to_string();
                    if let Some(t) = kept_text(&k) {
                        error.push_str(&format!("; the landing stage {t} is kept"));
                    }
                    (
                        Terminal::Held(HoldReason::WriteFailed {
                            error,
                            paths: rest,
                            landed_paths: with_prev(landed.clone()),
                        }),
                        landed,
                        k,
                    )
                }
                Settle::Moved { moved, .. } => (
                    Terminal::Held(HoldReason::TreeMoved {
                        paths: moved,
                        landed_paths: with_prev(landed.clone()),
                    }),
                    landed,
                    k,
                ),
            }
        }
    }
}

/// A landing's terminal record, before it is journalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Terminal {
    Landed { fallback: Vec<PathBuf> },
    Held(HoldReason),
}

/// What a revert's restores came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Restored {
    pub restored: Vec<PathBuf>,
    pub unrestored: Vec<PathBuf>,
    /// A write error, which is never Tree moved (review M3).
    pub error: Option<String>,
    /// Whether the tree moved or the branch changed.
    pub moved: bool,
    pub kept: Option<KeptStage>,
}

/// A revert's restores from their `land::apply` result (Ruling 31). A changed
/// branch stops the restores. Only completed writes count in that case.
pub(crate) fn revert_terminal(
    result: Result<land::Landed, LandError>,
    files: &[FileChange],
    stage: &Path,
    stage_left: bool,
    settle: impl FnOnce(&[PathBuf]) -> land::Settled,
) -> Restored {
    let all: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    let none = |moved: bool, error: Option<String>, kept: Option<KeptStage>| Restored {
        restored: Vec::new(),
        unrestored: all.clone(),
        error,
        moved,
        kept,
    };
    match result {
        Ok(l) => Restored {
            restored: all.clone(),
            unrestored: Vec::new(),
            error: None,
            moved: false,
            kept: kept(&l.stage, stage),
        },
        Err(LandError::Moved { stage: s, .. }) => none(true, None, kept(&s, stage)),
        Err(LandError::BranchChanged { renamed, stage: s }) => Restored {
            unrestored: all
                .iter()
                .filter(|p| !renamed.contains(p))
                .cloned()
                .collect(),
            restored: renamed,
            error: None,
            moved: true,
            kept: kept(&s, stage),
        },
        Err(LandError::Io(e)) => {
            let k = stage_left.then(|| KeptStage {
                path: stage.to_path_buf(),
                reason: format!("it is still in the tree after the error: {e}"),
            });
            none(false, Some(e.to_string()), k)
        }
        Err(LandError::Partial { error, renamed }) => {
            let settled = settle(&renamed);
            let k = kept(&settled.stage, stage);
            let at_after = written_paths(&all, &renamed, &settled.state);
            let unrestored: Vec<PathBuf> = all
                .iter()
                .filter(|p| !at_after.contains(p))
                .cloned()
                .collect();
            Restored {
                restored: at_after,
                error: (!unrestored.is_empty()).then(|| error.to_string()),
                moved: matches!(settled.state, Settle::Moved { .. }),
                unrestored,
                kept: k,
            }
        }
    }
}

/// The paths of `all` a settle found at `after`.
fn at_after(all: &[PathBuf], state: &Settle) -> Vec<PathBuf> {
    match state {
        Settle::AllAfter => all.to_vec(),
        Settle::Pending(rest) => {
            let rest: Vec<&PathBuf> = rest.iter().map(|f| &f.path).collect();
            all.iter().filter(|p| !rest.contains(p)).cloned().collect()
        }
        Settle::Moved { landed, .. } => landed.clone(),
    }
}

/// A revert's outcome from its restores.
fn revert_outcome(id: LandingId, superseding: GitSha, res: Restored) -> RevertOutcome {
    match res {
        Restored {
            restored,
            unrestored,
            error: Some(error),
            kept,
            ..
        } => RevertOutcome::RestoreFailed {
            landing: id,
            superseding,
            error,
            restored,
            unrestored,
            stage_kept: kept,
        },
        Restored {
            restored,
            unrestored,
            kept,
            ..
        } if unrestored.is_empty() => RevertOutcome::Reverted {
            landing: id,
            superseding,
            restored,
            stage_kept: kept,
        },
        Restored {
            unrestored, kept, ..
        } => RevertOutcome::TreeMoved {
            landing: id,
            superseding,
            paths: unrestored,
            stage_kept: kept,
        },
    }
}

/// `<user_root>/.fusor-<session_tag>-L<n>-revert.stage`: a revert's stage, apart from its
/// landing's, so a stage the landing kept never blocks the revert (Ruling 61 as amended).
pub fn revert_stage_dir(user_root: &Path, session_tag: &str, landing: LandingId) -> PathBuf {
    user_root.join(format!(".fusor-{session_tag}-{landing}-revert.stage"))
}

/// The reason of the supervisor's `SupervisorStopped` record for an interrupt (Ruling 64).
pub(crate) const INTERRUPTED: &str = "interrupted";

/// Why a run did not land, as the listing words it (PR #54 N2a): one reason for failed final
/// gates, whether they failed twice or the run ended in the lead's fix round after one
/// failure.
pub fn not_landed_text(n: NotLanded) -> &'static str {
    match n {
        NotLanded::FinalGatesFailed => {
            "the final gates failed, and the run ended before they passed"
        }
        NotLanded::FinalRefused => "its Final landing was refused",
        NotLanded::Interrupted => "the run was interrupted",
    }
}

/// Why a run did not land, as the journal writes it.
pub fn not_landed_name(n: NotLanded) -> String {
    serde_json::to_value(n)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A hold reason's name, as the journal writes it.
pub fn reason_name(r: &HoldReason) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s),
            serde_json::Value::Object(m) => m.keys().next().cloned(),
            _ => None,
        })
        .unwrap_or_else(|| "held".into())
}

/// The paths and text a hold reason carries, one per line, for an envelope.
pub fn reason_lines(r: &HoldReason, flags: &[Flag]) -> Vec<String> {
    let mut out = Vec::new();
    let flag_lines = |fl: &[Flag], out: &mut Vec<String>| {
        for f in fl {
            if let Ok(s) = serde_json::to_string(f) {
                out.push(format!("flag {s}"));
            }
        }
    };
    match r {
        HoldReason::Flagged(fl) => flag_lines(fl, &mut out),
        HoldReason::Reconciled {
            flags: fl,
            not_landed,
        } => {
            if let Some(n) = not_landed {
                out.push(format!("not landed by its run: {}", not_landed_text(*n)));
            }
            flag_lines(fl, &mut out)
        }
        HoldReason::GateOverride | HoldReason::Requested => flag_lines(flags, &mut out),
        HoldReason::TreeMoved {
            paths,
            landed_paths,
        } => {
            out.extend(paths.iter().map(|p| format!("moved {}", p.display())));
            out.extend(
                landed_paths
                    .iter()
                    .map(|p| format!("landed {}", p.display())),
            );
        }
        HoldReason::WriteFailed {
            error,
            paths,
            landed_paths,
        } => {
            out.push(format!("error {error}"));
            out.extend(paths.iter().map(|p| format!("not written {}", p.display())));
            out.extend(
                landed_paths
                    .iter()
                    .map(|p| format!("landed {}", p.display())),
            );
        }
        HoldReason::SnapshotFailed { reason } => out.push(format!("reason {reason}")),
        HoldReason::BranchChanged { landed_paths } => {
            out.extend(
                landed_paths
                    .iter()
                    .map(|p| format!("landed {}", p.display())),
            );
        }
    }
    out
}

impl Landings<'static> {
    /// Seed the live set once, before the queue starts. Later refreshes update only
    /// landings the live set already knows about.
    pub(crate) fn restore(&self, journal: &[JournalRecord]) -> Result<(), LandingError> {
        let mut fold = Fold::read_with(journal.iter().map(|r| &r.entry), true)?;
        *lock_recs(&self.recs) = if let Some(ctx) = self.ctx.get() {
            let mut records = fold.records(ctx);
            for r in &mut records {
                if matches!(r.state, LandingState::Held(_) | LandingState::Queued) {
                    r.chat_files.comparison = diff::changes(&ctx.h, &r.base, &r.theirs)
                        .ok()
                        .map(Into::into);
                }
            }
            records
        } else {
            // The journal alone can describe earlier work. Preserve the
            // recorded flags, but never schedule even a queued landing.
            for rec in &mut fold.recs {
                rec.ready = false;
            }
            fold.recs
        };
        *lock(&self.known) = fold.known;
        *lock(&self.refused) = fold.refused;
        Ok(())
    }

    /// The live supervisor's landings.
    pub(crate) fn live(sup: Weak<Supervisor>) -> Landings<'static> {
        Landings::new(Box::new(LiveHost(sup)))
    }

    /// Set once, before a private task can be claimed.
    pub(crate) fn attach(&self, ctx: Ctx) {
        assert!(self.ctx.set(ctx).is_ok());
    }
}

impl<'a> Landings<'a> {
    fn ctx(&self) -> &Ctx {
        self.ctx.get().expect("every landing has a private copy")
    }
    fn new(host: Box<dyn Host + 'a>) -> Landings<'a> {
        Landings {
            host,
            ctx: std::sync::OnceLock::new(),
            recs: Mutex::new(Vec::new()),
            known: Mutex::new(BTreeSet::new()),
            refused: Mutex::new(Vec::new()),
            task_steps: BTreeMap::new(),
            uncovered: Vec::new(),
            not_landed: None,
            #[cfg(feature = "test-util")]
            before_reverted: Mutex::new(None),
            run: tokio::sync::Mutex::new(()),
            #[cfg(feature = "test-util")]
            lock_wait: Mutex::new(None),
            unreadable_told: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-util")]
            write_fault: Mutex::new(None),
            #[cfg(feature = "test-util")]
            before_revert_advance: Mutex::new(None),
            #[cfg(feature = "test-util")]
            after_revert_advance: Mutex::new(None),
            #[cfg(feature = "test-util")]
            between_queue_and_push: Mutex::new(None),
            #[cfg(feature = "test-util")]
            journal_fault: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-util")]
            after_intent: Mutex::new(None),
            #[cfg(feature = "test-util")]
            before_intent: Mutex::new(None),
            #[cfg(feature = "test-util")]
            after_run_pending: Mutex::new(None),
        }
    }

    /// Runs `f` once, at the end of the next `run_pending`, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_after_run_pending_for_tests(&self, f: Option<Box<dyn FnOnce() + Send>>) {
        *lock(&self.after_run_pending) = f;
    }

    /// Runs `f` in each landing just before its `LandingIntent`, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_before_intent_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.before_intent) = f;
    }

    /// Runs `f` in each landing just after its `LandingIntent`, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_after_intent_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.after_intent) = f;
    }

    /// Runs `f` in each revert just after its advance of the ref, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_after_revert_advance_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.after_revert_advance) = f;
    }

    /// Runs `f` in each merge's enqueue between its `LandingQueued` and its record, for
    /// tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_between_queue_and_push_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.between_queue_and_push) = f;
    }

    /// Re-reads the journal as a run does, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn refresh_for_tests(&self) {
        let _ = self.refresh();
    }

    /// Makes every re-read of the journal fail (`true`) or not, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_journal_fault_for_tests(&self, on: bool) {
        self.journal_fault
            .store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Adds a second record for landing `id`, the state the no-progress guard stops on, for
    /// tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn duplicate_for_tests(&self, id: LandingId) {
        let mut recs = lock_recs(&self.recs);
        if let Some(r) = recs.iter().find(|r| r.id == id).cloned() {
            recs.push(r);
        }
    }

    /// Adds `f` to landing `id`'s recorded flags, as if its merged change raised it, for
    /// tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn add_flag_for_tests(&self, id: LandingId, f: Flag) {
        self.update(id, |r| r.flags.push(f));
    }

    /// Runs `f` in each revert between its intent and its advance of the ref, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_before_revert_advance_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.before_revert_advance) = f;
    }

    /// Runs `f` in each revert after its restores and before its `LandingReverted`, for
    /// tests: a panic there leaves every effect done and nothing recorded, as a crash would.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_before_reverted_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.before_reverted) = f;
    }

    /// Makes later landing writes fail at `f`, until cleared, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_write_fault_for_tests(&self, f: Option<WriteFault>) {
        *lock(&self.write_fault) = f;
    }

    #[cfg(feature = "test-util")]
    fn fault(&self) -> Option<WriteFault> {
        lock(&self.write_fault).clone()
    }

    /// Rebuilds the landings of the ended session `session`, whose lock is `lock`, from its
    /// journal, for `fusor land` (Task 22). Each landing's kind comes from its
    /// `LandingQueued`, and its state from the records after it.
    pub fn open(
        store: Arc<SessionStore>,
        lock: &'a LiveLock,
        h: Arc<HarnessRepo>,
        user: UserRepo,
        session: &SessionId,
    ) -> Result<Landings<'a>, LandingError> {
        if lock.id() != session {
            return Err(LandingError::Refused(format!(
                "the lock held is for session {}, not {session}",
                lock.id()
            )));
        }
        let entries: Vec<JournalEntry> = store
            .read_journal(session)
            .map_err(|e| LandingError::Failed(format!("reading the journal failed: {e}")))?
            .into_iter()
            .map(|r| r.entry)
            .collect();
        crate::reconcile::check_identity(&user, &entries).map_err(LandingError::Refused)?;
        let mut fold = Fold::read(&entries)?;
        let fusor_dir = fusor_dir_of(&h, &user)?;
        // The ended session's matcher is gone: the files are read afresh, and one that cannot
        // be read refuses the landings rather than snapshot with fewer patterns (Ruling S12).
        let fusorignore =
            SessionIgnore::load(user.root(), &fusor_dir, None, Some(&session.to_string()))
                .map_err(|e| {
                    LandingError::Refused(format!("{e}; .fusorignore must be fixed first"))
                })?;
        let host = EndedHost {
            store,
            lock,
            h: h.clone(),
            session: session.to_string(),
            plan: Mutex::new(fold.plan.clone()),
        };
        let ctx = Ctx {
            fusor_dir,
            h,
            user,
            session: session.to_string(),
            tag: session.tag(),
            integration_ref: fold.integration_ref.clone(),
            branch: fold.branch.clone(),
            caps: Caps::default(),
            approve_exec_config: fold.approve_exec_config,
            land: fold.land,
            nonces: Arc::new(Nonces::default()),
            base: fold.base.clone(),
            cap: crate::result_cap(),
            fusorignore: Arc::new(fusorignore),
        };
        let recs = fold.records(&ctx);
        // Merged tasks no landing covers: a `-p` session that ended before its Final, or a
        // crash between a merge and its landing record (Task 19 review M1).
        let covered: BTreeSet<TaskId> = recs.iter().flat_map(Rec::tasks).collect();
        let uncovered: Vec<MergedEntry> = fold
            .states
            .iter()
            .filter(|(t, s)| **s == fusor_protocol::task::TaskState::Merged && !covered.contains(t))
            .filter_map(|(t, _)| {
                let (commit, parent) = fold.merges.get(t)?.clone();
                let r = Rec {
                    id: LandingId(0),
                    kind: LandingKind::Merge {
                        task: *t,
                        commit: commit.clone(),
                    },
                    base: parent.clone(),
                    theirs: commit.clone(),
                    flags: fold.task_flags(t),
                    steps: Vec::new(),
                    state: LandingState::Queued,
                    landed: Vec::new(),
                    chat_files: ChatChange::default(),
                    open_intent: Vec::new(),
                    step: None,
                    ready: true,
                    told: false,
                    approved: Vec::new(),
                    approved_request: false,
                    before_revert: None,
                    superseding: None,
                    intent: None,
                };
                let flags = merged_flags(&ctx.h, &ctx.user, &fold, &r);
                Some(MergedEntry {
                    task: *t,
                    holds: crate::queue::holds(&flags),
                    flags,
                    commit,
                    tip_before: parent,
                    patch_id: String::new(),
                })
            })
            .collect();
        // In branch order, as the landings must be numbered (PR #54 G-a and its re-review):
        // a later merge built on an earlier one lands only after it. By each commit's place
        // on the integration branch's first-parent chain, deepest (oldest) first, not by the
        // order `Merged` was journalled, which reconcile itself can get out of branch order.
        let mut uncovered = uncovered;
        // Only when there is an order to choose (PR #54).
        let depth = if uncovered.len() >= 2 {
            ctx.h
                .resolve(&fold.integration_ref)
                .ok()
                .flatten()
                .map(|tip| crate::queue::branch_depths(&ctx.h, &tip, &fold.base))
                .unwrap_or_default()
        } else {
            Default::default()
        };
        let at = |t: &TaskId| fold.merge_order.iter().position(|m| m == t);
        uncovered.sort_by_key(|m| {
            (
                std::cmp::Reverse(depth.get(&m.commit).copied()),
                at(&m.task),
            )
        });
        let mut l = Landings::new(Box::new(host));
        assert!(l.ctx.set(ctx).is_ok());
        l.uncovered = uncovered;
        l.not_landed = fold.not_landed;
        l.task_steps = std::mem::take(&mut fold.steps);
        *lock_recs(&l.recs) = recs;
        *crate::supervisor::lock(&l.known) = fold.known;
        *crate::supervisor::lock(&l.refused) = fold.refused;
        Ok(l)
    }

    /// Every landing, in order.
    pub fn list(&self) -> Vec<LandingInfo> {
        lock_recs(&self.recs).iter().map(Rec::info).collect()
    }

    /// Use a single snapshot for the question and the files behind it.
    pub fn list_for_chat(&self) -> (Vec<LandingInfo>, ChatFiles) {
        let records = lock_recs(&self.recs);
        let files = records
            .iter()
            .filter(|r| matches!(r.state, LandingState::Held(_) | LandingState::Queued))
            .map(|r| (r.id, r.chat_files.clone()))
            .collect();
        (records.iter().map(Rec::info).collect(), files)
    }

    pub(crate) fn private_history(&self) -> bool {
        self.ctx.get().is_some_and(|ctx| ctx.user.is_private())
    }

    /// Notifies `n` each time a landing waits for the landing lock, for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn set_lock_wait_for_tests(&self, n: Option<Arc<Notify>>) {
        *lock(&self.lock_wait) = n;
    }

    /// Records a commit a `Final` range may hold besides its merges.
    pub(crate) fn note_commit(&self, c: GitSha) {
        lock(&self.known).insert(c);
    }

    /// Whether the first unsettled landing is queued, so a run would do something.
    pub fn runnable(&self) -> bool {
        self.first_runnable().is_some()
    }

    /// [`Landings::first_runnable`] after reading the journal again under the run lock, so a
    /// landing settled from outside (`landing::revert` on a live session) no longer stands in
    /// front of the next (PR #51, Greptile round 4). A journal that cannot be read again is
    /// an error, and the lead is told (re-review N4).
    pub async fn next_runnable(&self) -> Result<Option<LandingId>, String> {
        let _run = self.run.lock().await;
        if let Err(e) = self.refresh() {
            self.unreadable_event(&e);
            return Err(e);
        }
        Ok(self.first_runnable())
    }

    /// The first landing that is neither landed nor reverted.
    pub(crate) fn first_unsettled(&self) -> Option<LandingId> {
        lock_recs(&self.recs)
            .iter()
            .find(|r| !matches!(r.state, LandingState::Landed | LandingState::Reverted))
            .map(|r| r.id)
    }

    /// The first unsettled landing, when it is queued and ready: the one a run would run.
    pub fn first_runnable(&self) -> Option<LandingId> {
        lock_recs(&self.recs)
            .iter()
            .find(|r| !matches!(r.state, LandingState::Landed | LandingState::Reverted))
            .filter(|r| r.state == LandingState::Queued && r.ready)
            .map(|r| r.id)
    }

    /// A failed run can leave the queue blocked without journalling a hold.
    pub fn failed_queue_head(&self) -> Option<LandingId> {
        lock_recs(&self.recs)
            .iter()
            .find(|r| !matches!(r.state, LandingState::Landed | LandingState::Reverted))
            .filter(|r| {
                r.told && matches!(r.state, LandingState::Queued | LandingState::Interrupted)
            })
            .map(|r| r.id)
    }

    /// The tasks some landing already covers.
    pub(crate) fn covered(&self) -> BTreeSet<TaskId> {
        lock_recs(&self.recs).iter().flat_map(Rec::tasks).collect()
    }

    fn next_id(&self) -> LandingId {
        LandingId(
            lock_recs(&self.recs)
                .iter()
                .map(|r| r.id.0)
                .max()
                .unwrap_or(0)
                + 1,
        )
    }

    fn rec(&self, id: LandingId) -> Result<Rec, LandingError> {
        lock_recs(&self.recs)
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .ok_or(LandingError::NoLanding(id))
    }

    fn update(&self, id: LandingId, f: impl FnOnce(&mut Rec)) {
        if let Some(r) = lock_recs(&self.recs).iter_mut().find(|r| r.id == id) {
            f(r);
        }
    }

    /// Enqueues a `Merge` landing of `m`, on `step`: journals `LandingQueued` first.
    #[cfg(feature = "test-util")]
    pub(crate) fn enqueue_merge(&self, m: &MergedEntry, step: StepId) -> Result<LandingId, String> {
        let id =
            self.enqueue_merge_with(m, step, ChatChange::default(), |e| self.host.append(e))?;
        self.ready(m.task);
        Ok(id)
    }

    /// The merge of `task` has told the lead: its landing may run.
    pub(crate) fn ready(&self, task: TaskId) {
        for r in lock_recs(&self.recs).iter_mut() {
            if matches!(r.kind, LandingKind::Merge { task: t, .. } if t == task) {
                r.ready = true;
            }
        }
    }

    /// [`Landings::enqueue_merge`], journalling through `append`: the merge queue's, under
    /// the same state lock as its `Merged`, so no safe point falls between the two.
    pub(crate) fn enqueue_merge_with(
        &self,
        m: &MergedEntry,
        step: StepId,
        chat_files: ChatChange,
        append: impl FnOnce(&JournalEntry) -> Result<(), String>,
    ) -> Result<LandingId, String> {
        let id = self.next_id();
        let kind = LandingKind::Merge {
            task: m.task,
            commit: m.commit.clone(),
        };
        append(&JournalEntry::LandingQueued {
            landing: id,
            kind: kind.clone(),
        })?;
        #[cfg(feature = "test-util")]
        if let Some(f) = lock(&self.between_queue_and_push).as_ref() {
            f();
        }
        lock_recs(&self.recs).push(Rec {
            id,
            kind,
            base: m.tip_before.clone(),
            theirs: m.commit.clone(),
            flags: m.flags.clone(),
            steps: vec![step],
            state: LandingState::Queued,
            landed: Vec::new(),
            chat_files,
            open_intent: Vec::new(),
            step: None,
            ready: false,
            told: false,
            approved: Vec::new(),
            approved_request: false,
            before_revert: None,
            superseding: None,
            intent: None,
        });
        Ok(id)
    }

    /// Enqueues one `Final` landing of `tip` over `merged` (each with its step), the merges
    /// since the last landing (Ruling 34). Refused, with nothing journalled, when the range
    /// from the last `Final` (or the session's base) to `tip` holds a commit that is none of
    /// `merged`'s commits, a lead sync or a revert: a merge advanced the ref without its task
    /// being handed to landing (Task 17's breach), and its change must not reach the tree
    /// unheld.
    pub(crate) fn enqueue_final(
        &self,
        merged: &[(MergedEntry, StepId)],
        tip: GitSha,
    ) -> Result<LandingId, String> {
        let base = lock_recs(&self.recs)
            .iter()
            .rev()
            .find_map(|r| match &r.kind {
                LandingKind::Final { tip, .. } => Some(tip.clone()),
                _ => None,
            })
            .unwrap_or_else(|| self.ctx().base.clone());
        let mut allowed: BTreeSet<GitSha> = lock(&self.known).clone();
        allowed.extend(merged.iter().map(|(m, _)| m.commit.clone()));
        self.check_range(&base, &tip, &allowed)?;
        let id = self.next_id();
        let tasks: Vec<TaskId> = merged.iter().map(|(m, _)| m.task).collect();
        let kind = LandingKind::Final {
            tip: tip.clone(),
            tasks,
        };
        let mut flags: Vec<Flag> = Vec::new();
        for f in merged.iter().flat_map(|(m, _)| m.flags.iter()) {
            if !flags.contains(f) {
                flags.push(f.clone());
            }
        }
        let mut steps: Vec<StepId> = merged.iter().map(|(_, s)| *s).collect();
        steps.sort();
        steps.dedup();
        self.host.append(&JournalEntry::LandingQueued {
            landing: id,
            kind: kind.clone(),
        })?;
        lock_recs(&self.recs).push(Rec {
            id,
            kind,
            base,
            theirs: tip,
            flags,
            steps,
            state: LandingState::Queued,
            landed: Vec::new(),
            chat_files: ChatChange::default(),
            open_intent: Vec::new(),
            step: None,
            ready: true,
            told: false,
            approved: Vec::new(),
            approved_request: false,
            before_revert: None,
            superseding: None,
            intent: None,
        });
        Ok(id)
    }

    /// Walks first parents from `tip` back to `base`, refusing a commit not in `allowed`.
    fn check_range(
        &self,
        base: &GitSha,
        tip: &GitSha,
        allowed: &BTreeSet<GitSha>,
    ) -> Result<(), String> {
        let h = &self.ctx().h;
        let mut c = tip.clone();
        for _ in 0..MAX_RANGE {
            if &c == base {
                return Ok(());
            }
            if !allowed.contains(&c) {
                return Err(format!(
                    "the integration branch holds commit {c}, which no recorded merge, sync \
                     or revert accounts for; nothing is landed"
                ));
            }
            c = h
                .resolve(&format!("{c}^"))
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("{base} is not an ancestor of {tip}"))?;
        }
        Err(format!(
            "the range from {base} to {tip} is too long to check"
        ))
    }

    /// Enqueues a `Merge` landing of `m` as a merge would, for tests of what a merge
    /// cannot easily make (a gitlink).
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn enqueue_merge_for_tests(&self, m: &MergedEntry, step: StepId) -> LandingId {
        self.enqueue_merge(m, step).unwrap()
    }

    /// Inserts one held landing flagged on every one of `paths`, with no journal record, for
    /// tests of `Landing show`.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn insert_held_paths_for_tests(&self, paths: Vec<PathBuf>) {
        let id = self.next_id();
        let flags: Vec<Flag> = paths
            .into_iter()
            .map(|path| Flag::ProtectedPath {
                path,
                class: ProtectedClass::Tests,
            })
            .collect();
        lock_recs(&self.recs).push(Rec {
            id,
            kind: LandingKind::Merge {
                task: TaskId(id.0),
                commit: self.ctx().base.clone(),
            },
            base: self.ctx().base.clone(),
            theirs: self.ctx().base.clone(),
            flags: flags.clone(),
            steps: Vec::new(),
            state: LandingState::Held(HoldReason::Flagged(flags)),
            landed: Vec::new(),
            chat_files: ChatChange::default(),
            open_intent: Vec::new(),
            step: None,
            ready: true,
            told: false,
            approved: Vec::new(),
            approved_request: false,
            before_revert: None,
            superseding: None,
            intent: None,
        });
    }

    /// Inserts held landings flagged on `paths` (one each), with no journal record, for tests
    /// of `Landing show`.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn insert_held_for_tests(&self, paths: Vec<PathBuf>) {
        for p in paths {
            let id = self.next_id();
            let flags = vec![Flag::ProtectedPath {
                path: p,
                class: ProtectedClass::Tests,
            }];
            lock_recs(&self.recs).push(Rec {
                id,
                kind: LandingKind::Merge {
                    task: TaskId(id.0),
                    commit: self.ctx().base.clone(),
                },
                base: self.ctx().base.clone(),
                theirs: self.ctx().base.clone(),
                flags: flags.clone(),
                steps: Vec::new(),
                state: LandingState::Held(HoldReason::Flagged(flags)),
                landed: Vec::new(),
                chat_files: ChatChange::default(),
                open_intent: Vec::new(),
                step: None,
                ready: true,
                told: false,
                approved: Vec::new(),
                approved_request: false,
                before_revert: None,
                superseding: None,
                intent: None,
            });
        }
    }

    /// Runs every queued landing in order until one holds or none is left: the lead's safe
    /// point and wait call it.
    pub async fn run_pending(&self) {
        let _run = self.run.lock().await;
        if let Err(e) = self.refresh() {
            self.unreadable_event(&e);
            return;
        }
        self.host.follow_plan().await;
        self.run_queued().await;
        #[cfg(feature = "test-util")]
        if let Some(f) = lock(&self.after_run_pending).take() {
            f();
        }
    }

    /// [`Landings::run_pending`] with the run lock held. A landing that cannot run stays
    /// queued, and the lead hears of it once.
    async fn run_queued(&self) {
        let first_unsettled = || {
            lock_recs(&self.recs)
                .iter()
                .find(|r| !matches!(r.state, LandingState::Landed | LandingState::Reverted))
                .map(|r| (r.id, r.state == LandingState::Queued && r.ready))
        };
        loop {
            let Some((id, true)) = first_unsettled() else {
                return;
            };
            match self.run_one(id, true, false).await {
                // A run that left the same landing first unsettled made no progress: stop
                // rather than run it again (re-review N1).
                Ok(LandingOutcome::Landed { .. })
                    if first_unsettled().is_some_and(|(next, _)| next == id) =>
                {
                    tracing::error!(landing = %id, "a landing ran and is still first; stopping");
                    self.cannot_run_event(
                        id,
                        "it ran and was still first in line afterwards, so the run stopped \
                         rather than run it again",
                    );
                    return;
                }
                Ok(LandingOutcome::Landed { .. }) => {}
                Ok(_) | Err(LandingError::Refused(_)) | Err(LandingError::NoLanding(_)) => return,
                Err(LandingError::Failed(e)) => {
                    tracing::error!(landing = %id, error = %e, "the landing could not run");
                    self.cannot_run_event(id, &e);
                    return;
                }
            }
        }
    }

    /// Re-reads the landing records from the journal, so a record written by anyone holding
    /// the session's lock (`fusor land revert` on a live session) is honoured. Runs under the
    /// run lock, so no landing of this process is part-way. Only the state and the landed
    /// files come from the journal; a landing the journal does not know is left as it is.
    ///
    /// It never adds a landing: one the journal holds and this set does not yet is being
    /// enqueued by this process, which adds its record itself (re-review N1). A journal that
    /// cannot be read or folded is an error, and nothing runs on the state it cannot confirm
    /// (re-review N4).
    fn refresh(&self) -> Result<(), String> {
        if self.ctx.get().is_none() {
            return Ok(());
        }
        #[cfg(feature = "test-util")]
        if self.journal_fault.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(unreadable("test fault"));
        }
        let entries = self
            .host
            .journal()
            .ok_or_else(|| unreadable("reading it failed"))?;
        let fold = Fold::read_lenient(&entries).map_err(|e| unreadable(&e.to_string()))?;
        self.unreadable_told
            .store(false, std::sync::atomic::Ordering::SeqCst);
        lock(&self.known).extend(fold.known);
        let mut recs = lock_recs(&self.recs);
        // A live session's landings are created only through the live set's enqueue paths,
        // which journal `LandingQueued` and then add the record: the one landing the journal
        // may hold ahead of the live set is the next, part-way through its enqueue. Anything
        // else was enqueued from outside, which nothing may do, and is skipped. An ended
        // session's set (`fusor land revert` on a live one) may meet any number of landings
        // the live session enqueued since it opened, so the check is the live set's only
        // (independent check S1).
        let next = recs.iter().map(|r| r.id.0).max().unwrap_or(0) + 1;
        let unknown: Vec<u32> = fold
            .recs
            .iter()
            .map(|f| f.id.0)
            .filter(|id| !recs.iter().any(|r| r.id.0 == *id))
            .collect();
        debug_assert!(
            !self.host.is_live() || unknown.iter().all(|id| *id == next),
            "landings {unknown:?} were enqueued from outside this set (next is L{next})"
        );
        for f in fold.recs {
            if let Some(r) = recs.iter_mut().find(|r| r.id == f.id) {
                r.state = f.state;
                r.landed = f.landed;
                if f.superseding.is_some() {
                    r.superseding = f.superseding;
                }
                for a in f.approved {
                    if !r.approved.contains(&a) {
                        r.approved.push(a);
                    }
                }
                r.approved_request |= f.approved_request;
            }
        }
        Ok(())
    }

    /// Resolves landing `id` (Ruling 72): `Apply` runs steps 2 to 6 against a fresh snapshot,
    /// and step 1 again unless the user approves a landing held for its flags (`Flagged`,
    /// `GateOverride`, `Requested` or `Reconciled`); `Revert` follows Ruling 31. The lead may
    /// apply only a Tree-moved, branch-changed, write-failed or snapshot-failed landing, and
    /// may not revert. A landing that lands, or is reverted, lets the later ones run.
    pub async fn resolve(
        &self,
        id: LandingId,
        r: Resolution,
        by: Resolver,
    ) -> Result<LandingOutcome, LandingError> {
        self.resolve_current(id, r, by, None).await
    }

    /// A live answer belongs to the state on its card. While the
    /// person was deciding, a retry could have written files or met
    /// another hold on the same change.
    pub async fn resolve_shown(
        &self,
        shown: &LandingInfo,
        action: Resolution,
    ) -> Result<LandingOutcome, LandingError> {
        self.resolve_current(shown.id, action, Resolver::User, Some(shown))
            .await
    }

    async fn resolve_current(
        &self,
        id: LandingId,
        r: Resolution,
        by: Resolver,
        shown: Option<&LandingInfo>,
    ) -> Result<LandingOutcome, LandingError> {
        if self.ctx.get().is_none() {
            return Err(LandingError::Refused(format!(
                "reopen this session with its private copy before resolving {id}"
            )));
        }
        let _run = self.run.lock().await;
        if let Err(e) = self.refresh() {
            self.unreadable_event(&e);
            return Err(LandingError::Failed(e));
        }
        self.host.follow_plan().await;
        let rec = self.rec(id)?;
        if shown.is_some_and(|seen| *seen != rec.info()) {
            return Err(LandingError::Refused(format!(
                "{id} changed while you were deciding. Use /land to review it again."
            )));
        }
        let out = match r {
            Resolution::Revert => {
                if by == Resolver::Lead {
                    return Err(LandingError::Refused(
                        "only the user reverts a landing".into(),
                    ));
                }
                LandingOutcome::Reverted(self.revert_one(id).await?)
            }
            Resolution::Apply => {
                if self.refused_range(&rec) {
                    return Err(LandingError::Refused(format!(
                        "{id} could not be verified. Review its saved diff in a fresh session."
                    )));
                }
                let check_holds = match &rec.state {
                    LandingState::Landed => {
                        return Err(LandingError::Refused(format!("{id} has landed already")));
                    }
                    LandingState::Reverted => {
                        return Err(LandingError::Refused(format!("{id} was reverted")));
                    }
                    LandingState::Interrupted => {
                        return Err(LandingError::Refused(format!(
                            "{id} stopped mid-write; reconcile settles it first"
                        )));
                    }
                    LandingState::Queued if by == Resolver::Lead => {
                        return Err(LandingError::Refused(format!(
                            "{id} has not run yet; it lands at your next safe point"
                        )));
                    }
                    LandingState::Queued => true,
                    LandingState::Held(reason) => {
                        let approval = matches!(
                            reason,
                            HoldReason::Flagged(_)
                                | HoldReason::GateOverride
                                | HoldReason::Requested
                                | HoldReason::Reconciled { .. }
                        );
                        if by == Resolver::Lead && approval {
                            return Err(LandingError::Refused(
                                "only the user approves a held landing".into(),
                            ));
                        }
                        // Only the user's approval of a hold for its flags skips step 1:
                        // every other hold is checked again, however it was recorded.
                        !(by == Resolver::User && approval)
                    }
                };
                if let Some(b) = self.blocker(id) {
                    return Err(LandingError::Refused(format!(
                        "{b} comes before {id} and is not settled; landings run in order"
                    )));
                }
                self.run_one(id, check_holds, by == Resolver::User).await?
            }
        };
        if matches!(
            out,
            LandingOutcome::Landed { .. }
                | LandingOutcome::Reverted(
                    RevertOutcome::Reverted { .. }
                        | RevertOutcome::TreeMoved { .. }
                        | RevertOutcome::RestoreFailed { .. }
                )
        ) {
            self.run_queued().await;
        }
        Ok(out)
    }

    /// Journals the user's approval of `rec`'s hold, so a later retry (by the lead, after Tree
    /// moved) does not hold it on the same flags again (re-review N3). A hold that is not for
    /// flags approves nothing.
    fn approve(&self, rec: &Rec, reason: &HoldReason) -> Result<(), LandingError> {
        let (flags, requested) = match reason {
            HoldReason::Flagged(fl) | HoldReason::Reconciled { flags: fl, .. } => {
                (fl.clone(), false)
            }
            HoldReason::GateOverride => (vec![Flag::GateOverride], false),
            HoldReason::Requested => (Vec::new(), true),
            _ => return Ok(()),
        };
        self.host
            .append(&JournalEntry::LandingApproved {
                landing: rec.id,
                flags: flags.clone(),
                requested,
            })
            .map_err(LandingError::Failed)?;
        self.update(rec.id, |r| {
            for f in flags {
                if !r.approved.contains(&f) {
                    r.approved.push(f);
                }
            }
            r.approved_request |= requested;
        });
        Ok(())
    }

    /// The first landing before `id` that is neither landed nor reverted.
    fn blocker(&self, id: LandingId) -> Option<LandingId> {
        lock_recs(&self.recs)
            .iter()
            .take_while(|r| r.id != id)
            .find(|r| !matches!(r.state, LandingState::Landed | LandingState::Reverted))
            .map(|r| r.id)
    }

    async fn acquire(&self) -> Result<LandingLock, String> {
        #[cfg(feature = "test-util")]
        let n = lock(&self.lock_wait).clone();
        LandingLock::acquire(&self.ctx().fusor_dir, &self.ctx().user, move || {
            #[cfg(feature = "test-util")]
            if let Some(n) = n {
                n.notify_one();
            }
        })
        .await
        .and_then(|lock| lock.with_session(&self.ctx().session))
        .map_err(|e| format!("the landing lock cannot be taken: {e}"))
    }

    /// Recheck under the root lock. Recovery can inspect another branch.
    /// A new undo must verify its destination before moving the private ref.
    async fn check_identity(&self, undo: bool) -> Result<(), LandingError> {
        let user = self.ctx().user.clone();
        let entries = self
            .host
            .journal()
            .ok_or_else(|| LandingError::Failed(unreadable("reading it failed")))?;
        let branch = self.ctx().branch.clone();
        blk(move || {
            crate::reconcile::check_identity(&user, &entries)?;
            // Legacy checkouts have no saved identity. Their original
            // branch guard still runs in apply, after the private revert.
            if undo
                && !user.is_private()
                && crate::reconcile::saved_root(entries.iter()).is_some()
                && user.branch().as_ref().ok() != Some(&branch)
            {
                return Err(
                    "Switch back to the session's branch before undoing this landing.".into(),
                );
            }
            Ok(())
        })
        .await?
        .map_err(LandingError::Refused)
    }

    /// Takes the landing lock, then reads the journal again: another holder of the lock may
    /// have settled `id` while this run waited.
    async fn acquire_for(&self, id: LandingId, was: &LandingState) -> Result<LandingLock, NoLock> {
        let lk = self.acquire().await.map_err(NoLock::Lock)?;
        if let Err(e) = self.refresh() {
            self.unreadable_event(&e);
            return Err(NoLock::Unreadable(e));
        }
        match self.rec(id) {
            Ok(r) if r.state == *was => Ok(lk),
            _ => Err(NoLock::Changed),
        }
    }

    /// Tells the lead, once until a re-read succeeds again, that the journal cannot be read
    /// again, so no landing runs (re-review N4).
    fn unreadable_event(&self, e: &str) {
        if self
            .unreadable_told
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        tracing::error!(error = %e, "landings stopped: the journal cannot be read again");
        // The reason is the store's or the fold's own text, which may name a path.
        let header = "<fusor_event kind=\"landing\" state=\"stopped\">\nThe session's journal \
                      cannot be read again, so no landing runs or resolves until it can: that \
                      needs reconcile or a person. The error follows inside an untrusted-data envelope.\n</fusor_event>";
        let items = vec![Item {
            source: "paths",
            field: "error",
            body: format!("{e}\n"),
            limit: events::FIELD_CHARS,
        }];
        let sink: &dyn BlobSink = &*self.host;
        let text = events::build_with(header, &[], items, &self.ctx().nonces, self.ctx().cap, sink);
        self.host.event(text);
    }

    /// Steps 1 (when `check_holds`) to 6 for landing `id`. `approved` is the user's
    /// approval of its flags, which leaves an approved gitlink out instead of holding.
    async fn run_one(
        &self,
        id: LandingId,
        check_holds: bool,
        approved: bool,
    ) -> Result<LandingOutcome, LandingError> {
        // After a journal failure nothing more runs (Ruling 63).
        if let Some(why) = self.host.stopped() {
            return Err(LandingError::Refused(why));
        }
        let mut rec = self.rec(id)?;
        // A crash between LandingQueued and LandingHeld must never make an
        // unchecked final range runnable. FinalRefused precedes both records.
        if self.refused_range(&rec) {
            return self.hold_refused_range(id, rec.flags);
        }
        let prev = rec.landed_paths();
        // Step 1: the hold check, first (Ruling 72), before anything that can fail and hold
        // the landing for another reason: it reads only the harness repo.
        if check_holds {
            let h = self.ctx().h.clone();
            let (b, t) = (rec.base.clone(), rec.theirs.clone());
            let changes = blk(move || diff::changes(&h, &b, &t))
                .await?
                .map_err(|e| LandingError::Failed(format!("reading the merged change: {e}")))?;
            rec.flags = landing_flags(&rec.flags, &changes);
            let holds: Vec<Flag> = match rec.kind {
                LandingKind::Final { .. } => {
                    final_holds(&rec.flags, self.ctx().approve_exec_config)
                }
                _ => crate::queue::holds(&rec.flags),
            }
            .into_iter()
            // The flags the user approved it with hold it no more (re-review N3).
            .filter(|f| !rec.approved.contains(f))
            .collect();
            self.update(id, |r| r.chat_files.comparison = Some(changes.into()));
            if !holds.is_empty() {
                self.update(id, |r| r.flags = rec.flags);
                return self.hold(id, HoldReason::Flagged(holds), None);
            }
            if matches!(rec.kind, LandingKind::Final { .. })
                && self.ctx().land == LandMode::Hold
                && !rec.approved_request
            {
                return self.hold(id, HoldReason::Requested, None);
            }
        }
        // A lock that cannot be taken writes nothing: the landing holds, and a retry checks
        // its holds again (`resolve`).
        let lk = match self.acquire_for(id, &rec.state).await {
            Ok(lk) => lk,
            Err(NoLock::Changed) => {
                return Err(LandingError::Refused(format!(
                    "{id} was settled by another holder of the session while this waited"
                )));
            }
            Err(NoLock::Unreadable(e)) => return Err(LandingError::Failed(e)),
            Err(NoLock::Lock(e)) if !check_holds => return Err(LandingError::Refused(e)),
            Err(NoLock::Lock(e)) => {
                return self.hold(id, HoldReason::SnapshotFailed { reason: e }, None);
            }
        };
        // Step 2: the branch and folder. Record an approval only when the
        // original destination has been verified under the landing lock.
        // Otherwise a later retry could use consent given for another root.
        let user = self.ctx().user.clone();
        let now = blk(move || {
            if !user.is_private() {
                user.check_identity()?;
            }
            user.branch()
        })
        .await?;
        if now.as_ref().ok() != Some(&self.ctx().branch) {
            if !check_holds {
                if now.is_ok() && !self.ctx().user.is_private() {
                    return Err(LandingError::Refused(format!(
                        "Switch back to the session's branch, then run fusor land apply {}/{id}.",
                        self.ctx().tag
                    )));
                }
                return Err(LandingError::Refused(
                    "The folder or Git history changed. Review the saved diff in a fresh session."
                        .into(),
                ));
            }
            return self.hold(id, HoldReason::BranchChanged { landed_paths: prev }, None);
        }
        if approved && let LandingState::Held(reason) = &rec.state {
            self.approve(&rec, reason)?;
        }
        // Step 3: the snapshot.
        let (h, user, caps, to_ref, ignore) = (
            self.ctx().h.clone(),
            self.ctx().user.clone(),
            self.ctx().caps,
            self.host.snapshot_ref(),
            self.ctx().fusorignore.clone(),
        );
        let progress = self.host.snapshot_progress();
        let (snap, lk) = blk(move || {
            let s = snapshot::take_with_progress(&h, &user, &lk, &to_ref, caps, &ignore, progress);
            (s, lk)
        })
        .await?;
        let snap = match snap {
            Ok(s) => s,
            Err(e) => {
                return self.hold(
                    id,
                    HoldReason::SnapshotFailed {
                        reason: e.to_string(),
                    },
                    None,
                );
            }
        };
        // Step 4: the plan.
        let (h, user, s2, b, t) = (
            self.ctx().h.clone(),
            self.ctx().user.clone(),
            snap.clone(),
            rec.base.clone(),
            rec.theirs.clone(),
        );
        let planned = blk(move || land::plan(&h, &user, &s2, &b, &t)).await?;
        let files = match planned {
            Ok(LandPlan::Clean { files }) => files,
            Ok(LandPlan::TreeMoved { paths }) => {
                return self.hold(
                    id,
                    HoldReason::TreeMoved {
                        paths,
                        landed_paths: prev,
                    },
                    None,
                );
            }
            Err(e) => {
                return self.hold(
                    id,
                    HoldReason::WriteFailed {
                        error: format!("planning the landing failed: {e}"),
                        paths: Vec::new(),
                        landed_paths: prev,
                    },
                    None,
                );
            }
        };
        // The person may have renamed a file since the task's base. The merge
        // follows that rename, but approval of the old path does not.
        let unapproved: Vec<Flag> = landing_flags(&[], &files)
            .into_iter()
            .filter(|f| !rec.flags.contains(f) && !rec.approved.contains(f))
            .collect();
        if !unapproved.is_empty() {
            self.update(id, |r| {
                r.chat_files.plan = Some(files.into());
                r.flags.extend(unapproved.iter().cloned());
            });
            return self.hold(id, HoldReason::Flagged(unapproved), None);
        }
        // `land::apply` refuses gitlinks. Leave approved ones out and name them.
        let (links, files): (Vec<FileChange>, Vec<FileChange>) =
            files.into_iter().partition(gitlink);
        let not_landed: Vec<PathBuf> = links.iter().map(|f| f.path.clone()).collect();
        if files.is_empty() {
            return self.landed(id, Vec::new(), Vec::new(), None, not_landed, lk);
        }
        // Step 5: the intent, the write and one terminal record.
        let stage = land::Stage {
            path: land::stage_dir(self.ctx().user.root(), &self.ctx().tag, id),
            nonce: stage_nonce()?,
        };
        let kind = rec.kind.clone();
        #[cfg(feature = "test-util")]
        if let Some(f) = lock(&self.before_intent).as_ref() {
            f();
        }
        self.host
            .append(&JournalEntry::LandingIntent {
                landing: id,
                kind,
                files: files.clone(),
                stage: stage.path.clone(),
                stage_nonce: stage.nonce.clone(),
                branch: self.ctx().branch.clone(),
            })
            .map_err(LandingError::Failed)?;
        // From here every exit journals a terminal record, or the landing is Interrupted.
        let mut guard = IntentGuard {
            l: self,
            id,
            armed: true,
        };
        #[cfg(feature = "test-util")]
        if let Some(f) = lock(&self.after_intent).as_ref() {
            f();
        }
        let (h, user, f2, st2, br) = (
            self.ctx().h.clone(),
            self.ctx().user.clone(),
            files.clone(),
            stage.clone(),
            self.ctx().branch.clone(),
        );
        #[cfg(feature = "test-util")]
        let fault = self.fault();
        let (result, lk, br) = blk(move || {
            let r = apply(
                &user,
                &h,
                &lk,
                &f2,
                &st2,
                &br,
                #[cfg(feature = "test-util")]
                fault,
            );
            (r, lk, br)
        })
        .await?;
        let (h, root, f3, st3) = (
            self.ctx().h.clone(),
            self.ctx().user.root().to_path_buf(),
            files.clone(),
            stage.clone(),
        );
        // `settle` runs off the runtime only when `terminal` asks for it.
        let prev2 = prev.clone();
        let (term, now_after, kept_stage, lk) = blk(move || {
            let left = std::fs::symlink_metadata(&st3.path).is_ok();
            let (t, a, k) = terminal(result, &f3, &prev2, &st3.path, left, |renamed| {
                land::settle_on_branch(&root, &h, &lk, &f3, &st3, &br, renamed)
            });
            (t, a, k, lk)
        })
        .await?;
        let landed_now: Vec<FileChange> = files
            .iter()
            .filter(|f| now_after.contains(&f.path))
            .cloned()
            .collect();
        self.add_landed(id, &landed_now);
        let out = match term {
            Terminal::Landed { fallback } => {
                let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
                self.landed(id, paths, fallback, kept_stage, not_landed, lk)
            }
            Terminal::Held(reason) => {
                // The actual plan may have followed a rename in the folder.
                self.update(id, |r| r.chat_files.plan = Some(files.into()));
                drop(lk);
                self.hold(id, reason, kept_stage)
            }
        };
        guard.armed = out.is_err();
        out
    }

    fn add_landed(&self, id: LandingId, files: &[FileChange]) {
        self.update(id, |r| {
            for f in files {
                if !r.landed.iter().any(|l| l.path == f.path) {
                    r.landed.push(f.clone());
                }
            }
        });
    }

    /// Journals `Landed`, tells the lead, and lets the session's sync know.
    #[allow(clippy::too_many_arguments)]
    fn landed(
        &self,
        id: LandingId,
        paths: Vec<PathBuf>,
        fallback: Vec<PathBuf>,
        stage_kept: Option<KeptStage>,
        not_landed: Vec<PathBuf>,
        lk: LandingLock,
    ) -> Result<LandingOutcome, LandingError> {
        self.host
            .append(&JournalEntry::Landed {
                landing: id,
                fallback: fallback.clone(),
                stage_kept: kept_text(&stage_kept),
                not_landed: not_landed.clone(),
            })
            .map_err(LandingError::Failed)?;
        let rec = self.rec(id)?;
        self.update(id, |r| {
            r.state = LandingState::Landed;
            r.chat_files = ChatChange::default();
        });
        // What it wrote, for the session's next sync (PR #51, Greptile rounds 1 to 3): only
        // those paths, so an edit the user made elsewhere before it still syncs, and a
        // gitlink left out is not recorded as written.
        self.host.landed(&rec.landed, &rec.theirs, &not_landed);
        drop(lk);
        self.landed_event(&rec, &paths, &fallback, &stage_kept, &not_landed);
        Ok(LandingOutcome::Landed {
            landing: id,
            paths,
            fallback,
            stage_kept,
            not_landed,
        })
    }

    /// Journals `LandingHeld`, adds a lead-owned step for Tree moved, and tells the lead.
    fn hold(
        &self,
        id: LandingId,
        reason: HoldReason,
        stage_kept: Option<KeptStage>,
    ) -> Result<LandingOutcome, LandingError> {
        self.host
            .append(&JournalEntry::LandingHeld {
                landing: id,
                reason: reason.clone(),
                stage_kept: kept_text(&stage_kept),
            })
            .map_err(LandingError::Failed)?;
        self.update(id, |r| r.state = LandingState::Held(reason.clone()));
        let mut rec = self.rec(id)?;
        if matches!(reason, HoldReason::TreeMoved { .. }) && rec.step.is_none() {
            let step = self.host.tree_moved_step(id);
            self.update(id, |r| r.step = step);
            rec.step = step;
        }
        self.held_event(&rec, &reason, &stage_kept);
        Ok(LandingOutcome::Held {
            landing: id,
            reason,
            stage_kept,
        })
    }

    fn landed_event(
        &self,
        rec: &Rec,
        paths: &[PathBuf],
        fallback: &[PathBuf],
        kept: &Option<KeptStage>,
        not_landed: &[PathBuf],
    ) {
        let id = rec.id;
        let mut header = format!(
            "<fusor_event kind=\"landing\" landing=\"{id}\" state=\"landed\">\n{} ({id}) landed \
             in the user's tree: {} file(s) changed.",
            rec.what(),
            paths.len()
        );
        let mut body = String::new();
        for p in paths {
            body.push_str(&format!("{}\n", p.display()));
        }
        for p in fallback {
            body.push_str(&format!("written without an atomic call {}\n", p.display()));
        }
        for p in not_landed {
            body.push_str(&format!("gitlink not landed {}\n", p.display()));
        }
        if let Some(t) = kept_text(kept) {
            body.push_str(&format!("stage kept {t}\n"));
            header.push_str(
                " Its landing stage is still in the user's tree; tell the user its path and \
                 reason (below). Fusor does not remove it.",
            );
        }
        if !not_landed.is_empty() {
            header.push_str(" Gitlinks cannot be landed and were left out (below).");
        }
        header.push_str("\nThe paths follow inside an untrusted-data envelope.\n</fusor_event>");
        self.send(id, &header, body);
    }

    fn held_event(&self, rec: &Rec, reason: &HoldReason, kept: &Option<KeptStage>) {
        let id = rec.id;
        let name = reason_name(reason);
        let mut header = format!(
            "<fusor_event kind=\"landing\" landing=\"{id}\" state=\"held\" reason=\"{name}\">\n\
             {} ({id}) is held ({name}). Its address is {}/{id}. Later landings wait until it is resolved.",
            rec.what(),
            self.ctx().tag
        );
        if let HoldReason::Flagged(fl) = reason {
            header.push_str(&format!(" {}.", events::flags_line(fl)));
        }
        header.push_str(match reason {
            _ if self.refused_range(rec) => {
                " The final checks could not run. Review the saved diff in a fresh session."
            }
            HoldReason::TreeMoved { .. } => {
                " The user's tree moved under it: bring the tree to a state that contains the \
                 change, then call Landing retry."
            }
            HoldReason::BranchChanged { .. } if self.ctx().user.is_private() => {
                " The folder or Git history changed. Review the saved diff in a fresh session."
            }
            HoldReason::BranchChanged { .. } => {
                " The user's branch is not the session's: once it is back, call Landing retry."
            }
            HoldReason::WriteFailed { .. } => {
                " Writing it failed: once the cause is fixed, call Landing retry."
            }
            HoldReason::SnapshotFailed { .. } => {
                " The snapshot of the user's tree failed: once the cause is fixed, call \
                 Landing retry."
            }
            _ => " Only the user can approve or revert it.",
        });
        if let Some(step) = rec
            .step
            .filter(|_| matches!(reason, HoldReason::TreeMoved { .. }))
        {
            header.push_str(&format!(" Lead-owned plan step {step} tracks it."));
        }
        let mut body: String = reason_lines(reason, &rec.flags)
            .into_iter()
            .map(|l| format!("{l}\n"))
            .collect();
        if let Some(t) = kept_text(kept) {
            body.push_str(&format!("stage kept {t}\n"));
            header.push_str(
                " Its landing stage is still in the user's tree; tell the user its path and \
                 reason (below). Fusor does not remove it.",
            );
        }
        header.push_str(
            "\nThe paths and reasons follow inside an untrusted-data envelope.\n</fusor_event>",
        );
        self.send(id, &header, body);
    }

    /// Tells the lead, once per landing, that `id` could not run (review m1).
    pub(crate) fn cannot_run_event(&self, id: LandingId, error: &str) {
        let told = {
            let mut recs = lock_recs(&self.recs);
            match recs.iter_mut().find(|r| r.id == id) {
                Some(r) => std::mem::replace(&mut r.told, true),
                None => true,
            }
        };
        let Ok(rec) = self.rec(id) else { return };
        if told {
            return;
        }
        // The landing's real state after the failed run (PR #51 Greptile): one stopped after
        // its intent is Interrupted, which no automatic run takes up again.
        let header = match rec.state {
            LandingState::Interrupted => format!(
                "<fusor_event kind=\"landing\" landing=\"{id}\" state=\"interrupted\">\n{} \
                 ({id}) could not run: it stopped part-way through its write and is \
                 interrupted, which needs reconcile or a person; nothing applies or reverts it \
                 until then, and later landings wait behind it.\nThe error follows inside an \
                 untrusted-data envelope.\n</fusor_event>",
                rec.what()
            ),
            _ => format!(
                "<fusor_event kind=\"landing\" landing=\"{id}\" state=\"queued\">\n{} ({id}) \
                 could not run; it stays queued and is tried again at your next safe point, \
                 and later landings wait behind it.\nThe error follows inside an \
                 untrusted-data envelope.\n</fusor_event>",
                rec.what()
            ),
        };
        self.send(id, &header, format!("error {error}\n"));
    }

    fn send(&self, id: LandingId, header: &str, body: String) {
        let landing = id.to_string();
        let items = vec![Item {
            source: "paths",
            field: "paths",
            body,
            limit: events::PATHS_CHARS,
        }];
        let sink: &dyn BlobSink = &*self.host;
        let text = events::build_with(
            header,
            &[("landing", &landing)],
            items,
            &self.ctx().nonces,
            self.ctx().cap,
            sink,
        );
        match self.rec(id).map(|r| r.kind) {
            Ok(LandingKind::Merge { task, .. }) => self.host.event_after_merge(task, text),
            _ => self.host.event(text),
        }
    }

    // ---- reconcile (Task 19) ----

    /// Every refused `Final`, in order. A range whose contents are accounted
    /// for but cannot be checked also has a held address for inspection.
    pub fn refused(&self) -> Vec<RefusedFinal> {
        lock(&self.refused).clone()
    }

    /// Records a refused `Final` journalled by the live session.
    pub(crate) fn note_refused(&self, r: RefusedFinal) {
        lock(&self.refused).push(r);
    }

    fn refused_range(&self, rec: &Rec) -> bool {
        matches!(&rec.kind, LandingKind::Final { tip, .. }
            if lock(&self.refused).iter().any(|r| r.tip == *tip))
    }

    fn hold_refused_range(
        &self,
        id: LandingId,
        flags: Vec<Flag>,
    ) -> Result<LandingOutcome, LandingError> {
        self.hold(
            id,
            HoldReason::Reconciled {
                flags,
                not_landed: Some(NotLanded::FinalRefused),
            },
            None,
        )
    }

    /// Check the same identity the landing will require before constructing
    /// a final gate checkout. A retired tree must stay out of that checkout.
    pub(crate) async fn can_check_final(&self, tip: &GitSha) -> bool {
        let ctx = self.ctx();
        let (user, branch, h, tip) = (
            ctx.user.clone(),
            ctx.branch.clone(),
            ctx.h.clone(),
            tip.clone(),
        );
        blk(move || {
            user.check_base(&h, &tip).is_ok() && user.branch().as_ref().ok() == Some(&branch)
        })
        .await
        .unwrap_or(false)
    }

    /// Records a merge reconcile finished in an ended session (Ruling 70): `LandingQueued` of
    /// a `Merge` landing, then `LandingHeld { Reconciled { flags } }` with the merge's flags,
    /// so only the user lands it. Refused on a live session's set, whose landings only its
    /// own merges enqueue (Task 19).
    pub fn enqueue_reconciled(&self, m: &MergedEntry) -> Result<LandingId, String> {
        self.enqueue_reconciled_why(m, None)
    }

    /// [`Landings::enqueue_reconciled`], with why the run did not land it.
    fn enqueue_reconciled_why(
        &self,
        m: &MergedEntry,
        not_landed: Option<NotLanded>,
    ) -> Result<LandingId, String> {
        if self.host.is_live() {
            return Err(
                "a live session's landings are enqueued only by its own merges; reconcile \
                 records merges only in ended sessions"
                    .into(),
            );
        }
        let id = self.next_id();
        let kind = LandingKind::Merge {
            task: m.task,
            commit: m.commit.clone(),
        };
        self.host.append(&JournalEntry::LandingQueued {
            landing: id,
            kind: kind.clone(),
        })?;
        lock_recs(&self.recs).push(Rec {
            id,
            kind,
            base: m.tip_before.clone(),
            theirs: m.commit.clone(),
            flags: m.flags.clone(),
            steps: self.task_steps.get(&m.task).copied().into_iter().collect(),
            state: LandingState::Queued,
            landed: Vec::new(),
            chat_files: ChatChange::default(),
            open_intent: Vec::new(),
            step: None,
            ready: true,
            told: false,
            approved: Vec::new(),
            approved_request: false,
            before_revert: None,
            superseding: None,
            intent: None,
        });
        self.hold(
            id,
            HoldReason::Reconciled {
                flags: m.flags.clone(),
                not_landed,
            },
            None,
        )
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Repairs what a crash can leave between a merge and its landing record in an ended
    /// session (Task 19 review M1 and m8): each Merged task that no landing covers is
    /// recorded as a Held `Reconciled` landing, and each `Merge` landing left Queued is held
    /// `Reconciled` with its flags, so only the user lands either. A `-p` run's Merged task
    /// that its run did not land carries why: its final gates failed twice, its Final was
    /// refused, or it was interrupted (re-review N2). Refused on a live set. Returns each
    /// repair with the reason it carries.
    pub fn repair(&self) -> Result<Vec<(TaskId, LandingId, Option<NotLanded>)>, String> {
        if self.host.is_live() {
            return Err("reconcile repairs only an ended session's landings".into());
        }
        let mut out = Vec::new();
        let queued: Vec<(LandingId, TaskId, Vec<Flag>)> = lock_recs(&self.recs)
            .iter()
            .filter(|r| r.state == LandingState::Queued)
            .filter_map(|r| match &r.kind {
                LandingKind::Merge { task, .. } => Some((r.id, *task, r.flags.clone())),
                _ => None,
            })
            .collect();
        for (id, task, flags) in queued {
            self.hold(
                id,
                HoldReason::Reconciled {
                    flags,
                    not_landed: None,
                },
                None,
            )
            .map_err(|e| e.to_string())?;
            out.push((task, id, None));
        }
        let covered = self.covered();
        for m in self.uncovered.iter().filter(|m| !covered.contains(&m.task)) {
            let id = self.enqueue_reconciled_why(m, self.not_landed)?;
            out.push((m.task, id, self.not_landed));
        }
        Ok(out)
    }

    /// Settles every landing an ended session left Interrupted, in order (Rulings 30, 31 and
    /// 38): a landing intent rolls forward through `land::apply`, or takes Tree moved or
    /// Branch changed; a revert intent is abandoned if its commit never reached the
    /// integration branch, and otherwise finishes as Ruling 31 says, and its pin goes.
    /// Refused on a live session's set.
    pub async fn settle_interrupted(&self) -> Vec<Result<SettledIntent, LandingError>> {
        if self.host.is_live() {
            return vec![Err(LandingError::Refused(
                "reconcile settles only an ended session's landings".into(),
            ))];
        }
        let _run = self.run.lock().await;
        let open: Vec<(LandingId, OpenIntent)> = lock_recs(&self.recs)
            .iter()
            .filter(|r| r.state == LandingState::Interrupted)
            .filter_map(|r| Some((r.id, r.intent.clone()?)))
            .collect();
        let mut out = Vec::new();
        for (id, it) in open {
            out.push(match it.kind {
                LandingKind::Revert { .. } => self.settle_revert(id, it).await,
                _ => self.settle_landing(id, it).await,
            });
        }
        out
    }

    /// Clear owned temps and compare the targets before deciding whether
    /// recovery can write. A stage restore has its own branch guard.
    async fn inspect_intent(
        &self,
        lk: LandingLock,
        it: &OpenIntent,
        earlier: Vec<PathBuf>,
    ) -> Result<(land::Settled, LandingLock, BranchState), LandingError> {
        let h = self.ctx().h.clone();
        let (files, stage, branch) = (it.files.clone(), it.stage.clone(), it.branch.clone());
        blk(move || {
            let user = lk.user();
            let settled =
                land::settle_interrupted(user.root(), &h, &lk, &files, &stage, &branch, &earlier);
            let now = user
                .branch()
                .map_err(|e| LandingError::Failed(format!("reading the user's branch: {e}")))?;
            Ok((settled, lk, now))
        })
        .await?
    }

    /// A landing's interrupted intent: `settle` first, so a changed branch still reports what
    /// is at `after`, then the branch check, then a roll-forward of what is left through
    /// `land::apply` under a new intent naming only it (Ruling 30).
    async fn settle_landing(
        &self,
        id: LandingId,
        mut it: OpenIntent,
    ) -> Result<SettledIntent, LandingError> {
        let rec = self.rec(id)?;
        // Every file of the landing's interrupted intents, not only the last: a roll-forward
        // that died names only what was left, and what an earlier write landed must still
        // count as landed (PR #54 G2). The fold keeps their union.
        let mut earlier = Vec::new();
        for f in &rec.open_intent {
            if !it.files.iter().any(|g| g.path == f.path) {
                // The prior recovery verified this deletion before removing
                // its slot and journalling just the remaining work.
                if f.after.is_none() {
                    earlier.push(f.path.clone());
                }
                it.files.push(f.clone());
            }
        }
        let lk = self.acquire().await.map_err(LandingError::Failed)?;
        self.check_identity(false).await?;
        let (settled, lk, now) = self.inspect_intent(lk, &it, earlier).await?;
        let all: Vec<PathBuf> = it.files.iter().map(|f| f.path.clone()).collect();
        let at_after = at_after(&all, &settled.state);
        let landed_now: Vec<FileChange> = it
            .files
            .iter()
            .filter(|f| at_after.contains(&f.path))
            .cloned()
            .collect();
        self.add_landed(id, &landed_now);
        let landed_paths = self.rec(id)?.landed_paths();
        let mut kept0 = kept(&settled.stage, &it.stage.path);
        let settled_as = |out: Result<LandingOutcome, LandingError>,
                          moved: Vec<PathBuf>|
         -> Result<SettledIntent, LandingError> {
            let stage_kept = match &out {
                Ok(LandingOutcome::Landed { stage_kept, .. })
                | Ok(LandingOutcome::Held { stage_kept, .. }) => stage_kept.clone(),
                _ => None,
            };
            out?;
            Ok(SettledIntent {
                landing: id,
                revert: false,
                state: self.rec(id)?.state,
                moved,
                stage_kept,
            })
        };
        if now != it.branch {
            drop(lk);
            let out = self.hold(
                id,
                HoldReason::BranchChanged {
                    landed_paths: landed_paths.clone(),
                },
                kept0,
            );
            return settled_as(out, Vec::new());
        }
        let rest = match settled.state {
            Settle::AllAfter => {
                let out = self.landed(id, all, Vec::new(), kept0, Vec::new(), lk);
                return settled_as(out, Vec::new());
            }
            Settle::Moved { moved, .. } => {
                drop(lk);
                let out = self.hold(
                    id,
                    HoldReason::TreeMoved {
                        paths: moved.clone(),
                        landed_paths,
                    },
                    kept0,
                );
                return settled_as(out, moved);
            }
            Settle::Pending(rest) => rest,
        };
        // A stage still in the tree would make `apply` fail on its `mkdirat`: the landing is
        // held, and the stage reported, never removed (Ruling 61).
        if let Some(k) = kept0.take() {
            drop(lk);
            let out = self.hold(
                id,
                HoldReason::WriteFailed {
                    error: format!(
                        "the landing's stage {} is still in the tree: {}",
                        k.path.display(),
                        k.reason
                    ),
                    paths: rest.iter().map(|f| f.path.clone()).collect(),
                    landed_paths,
                },
                Some(k),
            );
            return settled_as(out, Vec::new());
        }
        let stage = land::Stage {
            path: it.stage.path.clone(),
            nonce: stage_nonce()?,
        };
        self.host
            .append(&JournalEntry::LandingIntent {
                landing: id,
                kind: rec.kind.clone(),
                files: rest.clone(),
                stage: stage.path.clone(),
                stage_nonce: stage.nonce.clone(),
                branch: it.branch.clone(),
            })
            .map_err(LandingError::Failed)?;
        let mut guard = IntentGuard {
            l: self,
            id,
            armed: true,
        };
        let (h, user, f2, st2, br) = (
            self.ctx().h.clone(),
            self.ctx().user.clone(),
            rest.clone(),
            stage.clone(),
            it.branch.clone(),
        );
        #[cfg(feature = "test-util")]
        let fault = self.fault();
        let (result, lk, br) = blk(move || {
            let r = apply(
                &user,
                &h,
                &lk,
                &f2,
                &st2,
                &br,
                #[cfg(feature = "test-util")]
                fault,
            );
            (r, lk, br)
        })
        .await?;
        let (h, root, f3, st3, prev) = (
            self.ctx().h.clone(),
            self.ctx().user.root().to_path_buf(),
            rest.clone(),
            stage.clone(),
            landed_paths.clone(),
        );
        let (term, now_after, kept_stage, lk) = blk(move || {
            let left = std::fs::symlink_metadata(&st3.path).is_ok();
            let (t, a, k) = terminal(result, &f3, &prev, &st3.path, left, |renamed| {
                land::settle_on_branch(&root, &h, &lk, &f3, &st3, &br, renamed)
            });
            (t, a, k, lk)
        })
        .await?;
        let landed_now: Vec<FileChange> = rest
            .iter()
            .filter(|f| now_after.contains(&f.path))
            .cloned()
            .collect();
        self.add_landed(id, &landed_now);
        let (out, moved) = match term {
            Terminal::Landed { fallback } => (
                self.landed(id, all, fallback, kept_stage, Vec::new(), lk),
                Vec::new(),
            ),
            Terminal::Held(reason) => {
                drop(lk);
                let moved = match &reason {
                    HoldReason::TreeMoved { paths, .. } => paths.clone(),
                    _ => Vec::new(),
                };
                (self.hold(id, reason, kept_stage), moved)
            }
        };
        guard.armed = out.is_err();
        settled_as(out, moved)
    }

    /// A revert's interrupted intent (Ruling 31 after a crash). If its superseding commit
    /// never reached the integration branch, nothing else was done: the intent is abandoned
    /// and the landing is as it was. Otherwise the steps are superseded (each once: a step
    /// already superseded is skipped), every restore still due is made after the branch and
    /// content checks, `LandingReverted` records what is left, and the pin goes.
    async fn settle_revert(
        &self,
        id: LandingId,
        it: OpenIntent,
    ) -> Result<SettledIntent, LandingError> {
        let LandingKind::Revert { superseding, .. } = it.kind.clone() else {
            return Err(LandingError::Failed(format!(
                "{id}'s intent is not a revert"
            )));
        };
        let lk = self.acquire().await.map_err(LandingError::Failed)?;
        self.check_identity(false).await?;
        let rec = self.rec(id)?;
        let pin = format!("refs/fusor/revert/{}/{id}", self.ctx().session);
        let h = self.ctx().h.clone();
        let tip = h
            .resolve(&self.ctx().integration_ref)
            .ok()
            .flatten()
            .ok_or_else(|| LandingError::Failed("the integration branch cannot be read".into()))?;
        let advanced = tip == superseding
            || h.is_ancestor(&superseding, &tip).map_err(|e| {
                LandingError::Failed(format!("reading the integration branch: {e}"))
            })?;
        if !advanced {
            self.host
                .append(&JournalEntry::RevertAbandoned {
                    landing: id,
                    reason: "it stopped before its commit reached the integration branch, so \
                             reconcile abandoned it"
                        .into(),
                })
                .map_err(LandingError::Failed)?;
            self.update(id, |r| {
                if let Some(was) = r.before_revert.take() {
                    r.state = was;
                }
                r.intent = None;
            });
            let _ = h.unpin(&pin);
            return Ok(SettledIntent {
                landing: id,
                revert: true,
                state: self.rec(id)?.state,
                moved: Vec::new(),
                stage_kept: None,
            });
        }
        self.note_commit(superseding.clone());
        self.host
            .supersede(&rec.steps, &format!("landing {id} was reverted"))
            .await
            .map_err(LandingError::Failed)?;
        let all: Vec<PathBuf> = it.files.iter().map(|f| f.path.clone()).collect();
        let res = if it.files.is_empty() {
            Restored {
                restored: Vec::new(),
                unrestored: Vec::new(),
                error: None,
                moved: false,
                kept: None,
            }
        } else {
            let (settled, lk, now) = self.inspect_intent(lk, &it, Vec::new()).await?;
            let done = at_after(&all, &settled.state);
            let left = |done: &[PathBuf]| -> Vec<PathBuf> {
                all.iter().filter(|p| !done.contains(p)).cloned().collect()
            };
            let kept0 = kept(&settled.stage, &it.stage.path);
            match settled.state {
                // A changed branch restores nothing more (Ruling 30), nor does a moved tree.
                _ if now != it.branch => Restored {
                    unrestored: left(&done),
                    restored: done,
                    error: None,
                    moved: true,
                    kept: kept0,
                },
                Settle::AllAfter => Restored {
                    restored: done,
                    unrestored: Vec::new(),
                    error: None,
                    moved: false,
                    kept: kept0,
                },
                Settle::Moved { .. } => Restored {
                    unrestored: left(&done),
                    restored: done,
                    error: None,
                    moved: true,
                    kept: kept0,
                },
                Settle::Pending(_) if kept0.is_some() => Restored {
                    unrestored: left(&done),
                    error: kept0.as_ref().map(|k| {
                        format!(
                            "the revert's stage {} is still in the tree: {}",
                            k.path.display(),
                            k.reason
                        )
                    }),
                    restored: done,
                    moved: false,
                    kept: kept0,
                },
                Settle::Pending(rest) => {
                    let stage = land::Stage {
                        path: it.stage.path.clone(),
                        nonce: stage_nonce()?,
                    };
                    self.host
                        .append(&JournalEntry::LandingIntent {
                            landing: id,
                            kind: LandingKind::Revert {
                                of: id,
                                tip_before: superseding.clone(),
                                superseding: superseding.clone(),
                            },
                            files: rest.clone(),
                            stage: stage.path.clone(),
                            stage_nonce: stage.nonce.clone(),
                            branch: it.branch.clone(),
                        })
                        .map_err(LandingError::Failed)?;
                    let (h3, user, f2, st2, br) = (
                        h.clone(),
                        self.ctx().user.clone(),
                        rest.clone(),
                        stage.clone(),
                        it.branch.clone(),
                    );
                    #[cfg(feature = "test-util")]
                    let fault = self.fault();
                    let (result, lk2, br) = blk(move || {
                        let r = apply(
                            &user,
                            &h3,
                            &lk,
                            &f2,
                            &st2,
                            &br,
                            #[cfg(feature = "test-util")]
                            fault,
                        );
                        (r, lk, br)
                    })
                    .await?;
                    let (h4, root, f3, st3) = (
                        h.clone(),
                        self.ctx().user.root().to_path_buf(),
                        rest.clone(),
                        stage.clone(),
                    );
                    let more = blk(move || {
                        let left = std::fs::symlink_metadata(&st3.path).is_ok();
                        let r = revert_terminal(result, &f3, &st3.path, left, |renamed| {
                            land::settle_on_branch(&root, &h4, &lk2, &f3, &st3, &br, renamed)
                        });
                        drop(lk2);
                        r
                    })
                    .await?;
                    let mut restored = done;
                    restored.extend(more.restored);
                    Restored {
                        restored,
                        unrestored: more.unrestored,
                        error: more.error,
                        moved: more.moved,
                        kept: more.kept,
                    }
                }
            }
        };
        self.host
            .append(&JournalEntry::LandingReverted {
                landing: id,
                superseding: superseding.clone(),
                unrestored: res.unrestored.clone(),
                error: res.error.clone(),
                stage_kept: kept_text(&res.kept),
            })
            .map_err(LandingError::Failed)?;
        let _ = h.unpin(&pin);
        let unrestored = res.unrestored.clone();
        let sup2 = superseding.clone();
        self.update(id, |r| {
            r.superseding = Some(sup2);
            r.state = LandingState::Reverted;
            r.intent = None;
            r.before_revert = None;
            r.landed.retain(|f| unrestored.contains(&f.path));
        });
        Ok(SettledIntent {
            landing: id,
            revert: true,
            state: LandingState::Reverted,
            moved: res.unrestored,
            stage_kept: res.kept,
        })
    }

    // ---- revert ----

    /// Ruling 31's revert of landing `id`, in its intent-before-effect order: pin,
    /// `LandingIntent` (kind `Revert`), the ref, the `Supersede` entries, the restores,
    /// `LandingReverted`, unpin. Its restores go through a stage of its own
    /// ([`revert_stage_dir`]), so a stage the landing kept never blocks them (Ruling 61). Any
    /// exit after the intent with no `LandingReverted` leaves the landing Interrupted.
    async fn revert_one(&self, id: LandingId) -> Result<RevertOutcome, LandingError> {
        if let Some(why) = self.host.stopped() {
            return Err(LandingError::Refused(why));
        }
        let rec = self.rec(id)?;
        match rec.state {
            // Ruling 31 (Restart): a later revert restores only what the last one left.
            LandingState::Reverted if !rec.landed.is_empty() => {
                return self.restore_rest(id).await;
            }
            LandingState::Reverted => {
                return Err(LandingError::Refused(format!(
                    "{id} was reverted already, and nothing is left to restore"
                )));
            }
            LandingState::Interrupted => {
                return Err(LandingError::Refused(format!(
                    "{id} stopped mid-write; reconcile settles it first"
                )));
            }
            _ => {}
        }
        let lk = match self.acquire_for(id, &rec.state).await {
            Ok(lk) => lk,
            Err(NoLock::Changed) => {
                return Err(LandingError::Refused(format!(
                    "{id} was settled by another holder of the session while this waited"
                )));
            }
            Err(NoLock::Unreadable(e) | NoLock::Lock(e)) => return Err(LandingError::Failed(e)),
        };
        self.check_identity(true).await?;
        let rec = self.rec(id)?;
        let pin = format!("refs/fusor/revert/{}/{id}", self.ctx().session);
        let restores: Vec<FileChange> = rec
            .landed
            .iter()
            .map(|f| FileChange {
                path: f.path.clone(),
                before: f.after.clone(),
                after: f.before.clone(),
            })
            .collect();
        // Refuse an already excluded restore before the revert intent, ref advance or
        // supersede. Verification and each write also check for changes after this point.
        let h = self.ctx().h.clone();
        let (lk, restores) =
            blk(move || land::check_destinations(&h, &lk, &restores).map(|()| (lk, restores)))
                .await?
                .map_err(|e| LandingError::Refused(format!("cannot revert {id}: {e}")))?;
        let stage = land::Stage {
            path: revert_stage_dir(self.ctx().user.root(), &self.ctx().tag, id),
            nonce: stage_nonce()?,
        };
        let mut guard = IntentGuard {
            l: self,
            id,
            armed: false,
        };
        // Every exit before the ref advanced abandons the intent in the journal, so the
        // landing is as it was (re-review N2); only one after it, or an unknown outcome,
        // leaves it Interrupted.
        let mut last: Option<GitSha> = None;
        let advanced: Result<GitSha, Result<RevertOutcome, LandingError>> = 'tries: {
            for _ in 0..REVERT_TRIES {
                let h = self.ctx().h.clone();
                let Some(tip) = h.resolve(&self.ctx().integration_ref).ok().flatten() else {
                    break 'tries Err(Err(LandingError::Failed(
                        "the integration branch cannot be read".into(),
                    )));
                };
                // The landed merge as base and its parent as the other side.
                let (b, t, o) = (rec.theirs.clone(), tip.clone(), rec.base.clone());
                let h2 = h.clone();
                let merged = match blk(move || merge::three_way(&h2, &b, &t, &o)).await {
                    Ok(Ok(m)) => m,
                    Ok(Err(e)) => {
                        break 'tries Err(Err(LandingError::Failed(format!(
                            "the revert merge failed: {e}"
                        ))));
                    }
                    Err(e) => break 'tries Err(Err(e)),
                };
                let tree = match merged {
                    MergeOutcome::Clean { tree } => tree,
                    MergeOutcome::Conflict { paths } => {
                        break 'tries Err(self.later_touching(id, &paths).map(|later| {
                            RevertOutcome::RevertFirst {
                                landing: id,
                                later,
                                paths,
                            }
                        }));
                    }
                };
                let s = match merge::commit(
                    &h,
                    &tree,
                    std::slice::from_ref(&tip),
                    &format!("fusor: revert {id}\n"),
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        break 'tries Err(Err(LandingError::Failed(format!(
                            "the revert commit failed: {e}"
                        ))));
                    }
                };
                let _ = h.unpin(&pin);
                if let Err(e) = h.pin(&pin, &s) {
                    break 'tries Err(Err(LandingError::Failed(format!(
                        "pinning the revert failed: {e}"
                    ))));
                }
                if let Err(e) = self.host.append(&JournalEntry::LandingIntent {
                    landing: id,
                    kind: LandingKind::Revert {
                        of: id,
                        tip_before: tip.clone(),
                        superseding: s.clone(),
                    },
                    files: restores.clone(),
                    stage: stage.path.clone(),
                    stage_nonce: stage.nonce.clone(),
                    branch: self.ctx().branch.clone(),
                }) {
                    break 'tries Err(Err(LandingError::Failed(e)));
                }
                guard.armed = true;
                last = Some(s.clone());
                #[cfg(feature = "test-util")]
                if let Some(f) = lock(&self.before_revert_advance).as_ref() {
                    f();
                }
                if merge::advance(&h, &self.ctx().integration_ref, &s, &tip).is_ok() {
                    #[cfg(feature = "test-util")]
                    if let Some(f) = lock(&self.after_revert_advance).as_ref() {
                        f();
                    }
                    break 'tries Ok(s);
                }
            }
            Err(Err(LandingError::Failed(
                "the integration branch kept moving; revert again".into(),
            )))
        };
        let superseding = match advanced {
            Ok(s) => s,
            Err(exit) => {
                // The ref read again: at the revert's own commit, the advance happened after
                // all (an error that hid it), so the landing stays Interrupted for reconcile.
                let now = self
                    .ctx()
                    .h
                    .resolve(&self.ctx().integration_ref)
                    .ok()
                    .flatten();
                if last.is_some() && now == last {
                    return exit;
                }
                let _ = self.ctx().h.unpin(&pin);
                if guard.armed {
                    let reason = match &exit {
                        Ok(_) => "the revert conflicts with later landings".to_owned(),
                        Err(e) => e.to_string(),
                    };
                    // If even this cannot be journalled, the landing stays Interrupted.
                    if self
                        .host
                        .append(&JournalEntry::RevertAbandoned {
                            landing: id,
                            reason,
                        })
                        .is_ok()
                    {
                        guard.armed = false;
                    }
                }
                return exit;
            }
        };
        self.note_commit(superseding.clone());
        let moved = self
            .host
            .supersede(&rec.steps, &format!("landing {id} was reverted"))
            .await
            .map_err(LandingError::Failed)?;
        // The restores, after the branch check inside `apply` (Ruling 30).
        let res = if restores.is_empty() {
            drop(lk);
            Restored {
                restored: Vec::new(),
                unrestored: Vec::new(),
                error: None,
                moved: false,
                kept: None,
            }
        } else {
            let (h, user, f2, st2, br) = (
                self.ctx().h.clone(),
                self.ctx().user.clone(),
                restores.clone(),
                stage.clone(),
                self.ctx().branch.clone(),
            );
            #[cfg(feature = "test-util")]
            let fault = self.fault();
            let (result, lk2, br) = blk(move || {
                let r = apply(
                    &user,
                    &h,
                    &lk,
                    &f2,
                    &st2,
                    &br,
                    #[cfg(feature = "test-util")]
                    fault,
                );
                (r, lk, br)
            })
            .await?;
            let (h, root, f3, st3) = (
                self.ctx().h.clone(),
                self.ctx().user.root().to_path_buf(),
                restores.clone(),
                stage.clone(),
            );
            blk(move || {
                let left = std::fs::symlink_metadata(&st3.path).is_ok();
                let r = revert_terminal(result, &f3, &st3.path, left, |renamed| {
                    land::settle_on_branch(&root, &h, &lk2, &f3, &st3, &br, renamed)
                });
                drop(lk2);
                r
            })
            .await?
        };
        #[cfg(feature = "test-util")]
        if let Some(f) = lock(&self.before_reverted).as_ref() {
            f();
        }
        self.host
            .append(&JournalEntry::LandingReverted {
                landing: id,
                superseding: superseding.clone(),
                unrestored: res.unrestored.clone(),
                error: res.error.clone(),
                stage_kept: kept_text(&res.kept),
            })
            .map_err(LandingError::Failed)?;
        guard.armed = false;
        let _ = self.ctx().h.unpin(&pin);
        let unrestored = res.unrestored.clone();
        let sup2 = superseding.clone();
        self.update(id, |r| {
            r.superseding = Some(sup2);
            r.state = LandingState::Reverted;
            r.landed.retain(|f| unrestored.contains(&f.path));
        });
        let out = revert_outcome(id, superseding, res);
        self.revert_event(&rec, &out, &moved);
        Ok(out)
    }

    /// A later revert of reverted landing `id` whose `LandingReverted` left paths unrestored
    /// (Ruling 31, Restart): no new commit, ref move or `Supersede`; only those paths are
    /// restored, under the same branch and content checks, and another `LandingReverted`
    /// journals what remains. Its intent names the first revert's commit as both ends.
    async fn restore_rest(&self, id: LandingId) -> Result<RevertOutcome, LandingError> {
        let rec = self.rec(id)?;
        let lk = match self.acquire_for(id, &rec.state).await {
            Ok(lk) => lk,
            Err(NoLock::Changed) => {
                return Err(LandingError::Refused(format!(
                    "{id} was settled by another holder of the session while this waited"
                )));
            }
            Err(NoLock::Unreadable(e) | NoLock::Lock(e)) => return Err(LandingError::Failed(e)),
        };
        self.check_identity(true).await?;
        let rec = self.rec(id)?;
        let superseding = rec
            .superseding
            .clone()
            .ok_or_else(|| LandingError::Failed(format!("{id}'s revert commit is not recorded")))?;
        let restores: Vec<FileChange> = rec
            .landed
            .iter()
            .map(|f| FileChange {
                path: f.path.clone(),
                before: f.after.clone(),
                after: f.before.clone(),
            })
            .collect();
        let stage = land::Stage {
            path: revert_stage_dir(self.ctx().user.root(), &self.ctx().tag, id),
            nonce: stage_nonce()?,
        };
        self.host
            .append(&JournalEntry::LandingIntent {
                landing: id,
                kind: LandingKind::Revert {
                    of: id,
                    tip_before: superseding.clone(),
                    superseding: superseding.clone(),
                },
                files: restores.clone(),
                stage: stage.path.clone(),
                stage_nonce: stage.nonce.clone(),
                branch: self.ctx().branch.clone(),
            })
            .map_err(LandingError::Failed)?;
        let mut guard = IntentGuard {
            l: self,
            id,
            armed: true,
        };
        let (h, user, f2, st2, br) = (
            self.ctx().h.clone(),
            self.ctx().user.clone(),
            restores.clone(),
            stage.clone(),
            self.ctx().branch.clone(),
        );
        #[cfg(feature = "test-util")]
        let fault = self.fault();
        let (result, lk2, br) = blk(move || {
            let r = apply(
                &user,
                &h,
                &lk,
                &f2,
                &st2,
                &br,
                #[cfg(feature = "test-util")]
                fault,
            );
            (r, lk, br)
        })
        .await?;
        let (h, root, f3, st3) = (
            self.ctx().h.clone(),
            self.ctx().user.root().to_path_buf(),
            restores.clone(),
            stage.clone(),
        );
        let res = blk(move || {
            let left = std::fs::symlink_metadata(&st3.path).is_ok();
            let r = revert_terminal(result, &f3, &st3.path, left, |renamed| {
                land::settle_on_branch(&root, &h, &lk2, &f3, &st3, &br, renamed)
            });
            drop(lk2);
            r
        })
        .await?;
        self.host
            .append(&JournalEntry::LandingReverted {
                landing: id,
                superseding: superseding.clone(),
                unrestored: res.unrestored.clone(),
                error: res.error.clone(),
                stage_kept: kept_text(&res.kept),
            })
            .map_err(LandingError::Failed)?;
        guard.armed = false;
        let unrestored = res.unrestored.clone();
        self.update(id, |r| {
            r.state = LandingState::Reverted;
            r.landed.retain(|f| unrestored.contains(&f.path));
        });
        let out = revert_outcome(id, superseding, res);
        self.revert_event(&rec, &out, &[]);
        Ok(out)
    }

    /// The later landings, not reverted, whose change touches any of `paths`.
    fn later_touching(
        &self,
        id: LandingId,
        paths: &[PathBuf],
    ) -> Result<Vec<LandingId>, LandingError> {
        let later: Vec<Rec> = lock_recs(&self.recs)
            .iter()
            .filter(|r| r.id.0 > id.0 && r.state != LandingState::Reverted)
            .cloned()
            .collect();
        let mut out = Vec::new();
        for r in later {
            let changes = diff::changes(&self.ctx().h, &r.base, &r.theirs)
                .map_err(|e| LandingError::Failed(e.to_string()))?;
            if changes.iter().any(|c| paths.contains(&c.path)) {
                out.push(r.id);
            }
        }
        Ok(out)
    }

    fn revert_event(&self, rec: &Rec, out: &RevertOutcome, moved: &[String]) {
        let id = rec.id;
        let lines = |label: &str, ps: &[PathBuf]| -> String {
            ps.iter()
                .map(|p| format!("{label} {}\n", p.display()))
                .collect()
        };
        let (text, mut body, kept) = match out {
            RevertOutcome::Reverted {
                restored,
                stage_kept,
                ..
            } => (
                format!(
                    "The user reverted {} ({id}); {} file(s) restored.",
                    rec.what(),
                    restored.len()
                ),
                lines("restored", restored),
                stage_kept,
            ),
            RevertOutcome::TreeMoved {
                paths, stage_kept, ..
            } => (
                format!(
                    "The user reverted {} ({id}) on the integration branch, but the user's \
                     tree moved (or its branch changed): the files below were not restored.",
                    rec.what()
                ),
                lines("not restored", paths),
                stage_kept,
            ),
            RevertOutcome::RestoreFailed {
                error,
                restored,
                unrestored,
                stage_kept,
                ..
            } => (
                format!(
                    "The user reverted {} ({id}) on the integration branch, but writing the \
                     restores failed: the files below could not be restored, and the error \
                     follows.",
                    rec.what()
                ),
                format!(
                    "error {error}\n{}{}",
                    lines("restored", restored),
                    lines("not restored", unrestored)
                ),
                stage_kept,
            ),
            RevertOutcome::RevertFirst { .. } => return,
        };
        let mut text = text;
        if let Some(t) = kept_text(kept) {
            body.push_str(&format!("stage kept {t}\n"));
            text.push_str(
                " The revert's stage is still in the user's tree; tell the user its path and \
                 reason (below). Fusor does not remove it.",
            );
        }
        if !moved.is_empty() {
            // Task ids and states are runtime text.
            text.push_str(&format!(
                " Superseding its step moved these tasks: {}.",
                moved.join(", ")
            ));
        }
        let header = format!(
            "<fusor_event kind=\"landing\" landing=\"{id}\" state=\"reverted\">\n{text}\n\
             The paths follow inside an untrusted-data envelope.\n</fusor_event>"
        );
        self.send(id, &header, body);
    }
}

impl Supervisor {
    /// The session's landings.
    pub fn landings(&self) -> &Landings<'static> {
        &self.landings
    }

    pub(crate) fn landed_through(&self) -> Option<fusor_agent::changes::LandingMark> {
        lock_recs(&self.landings.recs)
            .iter()
            .rfind(|r| !r.landed.is_empty())
            .map(|r| (r.id, r.landed.len()))
    }

    /// The same writes as landed_sync, including the part of a held
    /// landing that reached the live folder. Use the journal-backed records
    /// so a resume, retry or revert doesn't turn intent into a write. Each
    /// merge has already passed lead review, even on a critic skip. A Final
    /// runs only after the lead's own review.
    pub(crate) fn reviewed_landings(
        &self,
        after: Option<fusor_agent::changes::LandingMark>,
    ) -> Vec<fusor_agent::changes::ReviewedLanding> {
        lock_recs(&self.landings.recs)
            .iter()
            .filter(|r| {
                matches!(r.kind, LandingKind::Merge { .. })
                    && !r.landed.is_empty()
                    && matches!(r.state, LandingState::Landed | LandingState::Held(_))
                    && after.is_none_or(|mark| (r.id, r.landed.len()) > mark)
            })
            .map(|r| {
                let start = after.filter(|(id, _)| *id == r.id).map_or(0, |(_, n)| n);
                fusor_agent::changes::ReviewedLanding {
                    base: r.base.clone(),
                    head: r.theirs.clone(),
                    written: r.landed[start..].to_vec(),
                }
            })
            .collect()
    }

    /// Enqueues the `-p` run's one `Final` landing of the integration tip, over every merge
    /// no landing covers yet (Ruling 34; Task 19 calls it once nothing is runnable). It runs
    /// at the lead's next safe point or wait, or through [`Landings::run_pending`].
    pub fn land_final(&self) -> Result<LandingId, String> {
        self.land_final_at(self.tip()?)
    }

    pub(crate) fn land_final_at(&self, tip: GitSha) -> Result<LandingId, String> {
        if self.tip()? != tip {
            return Err("the integration tip changed after the final checks".into());
        }
        let covered = self.landings.covered();
        let merged: Vec<(MergedEntry, StepId)> = {
            let st = lock(&self.state);
            st.queue
                .for_landing
                .iter()
                .filter(|m| !covered.contains(&m.task))
                .filter_map(|m| Some((m.clone(), st.tasks.get(&m.task)?.step)))
                .collect()
        };
        self.landings.enqueue_final(&merged, tip)
    }

    /// Give a refused range an address for inspection. Neither automatic
    /// landing nor a person's approval can substitute for missing checks.
    pub(crate) fn hold_unchecked_final(&self, tip: GitSha) -> Result<(), String> {
        let id = self.land_final_at(tip)?;
        let flags = self.landings.rec(id).map_err(|e| e.to_string())?.flags;
        self.landings
            .hold_refused_range(id, flags)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The next `refs/fusor/snapshot/<session>/<n>`.
    pub(crate) fn next_snapshot_ref(&self) -> String {
        let n = {
            let mut st = lock(&self.state);
            let n = st.next_snapshot;
            st.next_snapshot += 1;
            n
        };
        format!("refs/fusor/snapshot/{}/{n}", self.session)
    }

    /// Adds a lead-owned plan step with runtime `text` (Ruling 54).
    pub(crate) fn add_lead_step(&self, text: &str) -> Option<StepId> {
        let mut st = lock(&self.state);
        let step = StepId(st.next_step);
        let entry = PlanEntry::Add {
            step,
            text: text.to_owned(),
            security_sensitive: false,
            lead_owned: true,
        };
        self.append(
            &mut st,
            &JournalEntry::Plan {
                entry: entry.clone(),
            },
        )
        .ok()?;
        st.next_step += 1;
        st.plan.push(entry);
        Some(step)
    }

    /// A `Supersede` entry for each of `steps` still active, in order, as `Plan supersede`
    /// makes one; the tasks it cancels are stopped.
    pub(crate) async fn supersede_steps(
        &self,
        steps: &[StepId],
        reason: &str,
    ) -> Result<Vec<String>, String> {
        let mut stop = Vec::new();
        let mut moved = Vec::new();
        {
            let mut st = lock(&self.state);
            for step in steps {
                let active = Plan::fold(&st.plan)
                    .step(*step)
                    .is_some_and(|s| s.status == StepStatus::Active);
                if !active {
                    continue;
                }
                let entry = PlanEntry::Supersede {
                    step: *step,
                    by: None,
                    reason: reason.to_owned(),
                };
                self.append(
                    &mut st,
                    &JournalEntry::Plan {
                        entry: entry.clone(),
                    },
                )
                .map_err(|s| s.message())?;
                st.plan.push(entry);
                let at = st.plan.len() - 1;
                let before: Vec<(TaskId, fusor_protocol::task::TaskState)> = st
                    .tasks
                    .values()
                    .filter(|t| t.step == *step)
                    .map(|t| (t.id, t.state))
                    .collect();
                stop.extend(self.supersede_locked(&mut st, *step, at, false).0);
                for (t, from) in before {
                    let to = st.tasks.get(&t).map(|x| x.state);
                    if let Some(to) = to.filter(|to| *to != from) {
                        moved.push(format!(
                            "{t} ({} to {})",
                            events::state_name(from),
                            events::state_name(to)
                        ));
                    }
                }
            }
        }
        for t in stop {
            self.stop_processes(t).await;
        }
        Ok(moved)
    }

    /// Applies to the live plan every `Supersede` the journal holds for a step the live plan
    /// still has active: one another holder of the session's lock wrote (`landing::revert`
    /// on a live session, PR #51 G1). Each is pushed as journalled, not journalled again, and
    /// moves the step's tasks as `Plan supersede` does; the lead is told. Runs at the lead's
    /// safe points, before each landing run and resolve, and before each merge's intent.
    pub(crate) async fn follow_journal_plan(&self) {
        let Ok(records) = self.store.read_journal(self.lead.id()) else {
            // The landings refuse to run on an unreadable journal (re-review N4); the queue's
            // own plan checks stand.
            return;
        };
        let journalled: Vec<PlanEntry> = records
            .into_iter()
            .filter_map(|r| match r.entry {
                JournalEntry::Plan { entry } => Some(entry),
                _ => None,
            })
            .collect();
        let from_journal = Plan::fold(&journalled);
        let mut stop = Vec::new();
        {
            let mut st = lock(&self.state);
            let live = Plan::fold(&st.plan);
            for js in from_journal.steps() {
                let active = live
                    .step(js.step)
                    .is_some_and(|s| s.status == StepStatus::Active);
                if js.status != StepStatus::Superseded || !active {
                    continue;
                }
                let Some(entry) = journalled
                    .iter()
                    .rev()
                    .find(|e| matches!(e, PlanEntry::Supersede { step, .. } if *step == js.step))
                    .cloned()
                else {
                    continue;
                };
                st.plan.push(entry);
                let at = st.plan.len() - 1;
                let (s, _) = self.supersede_locked(&mut st, js.step, at, false);
                stop.extend(s);
                let text = format!(
                    "<fusor_event kind=\"plan\" step=\"{}\">\nstep {} was superseded outside \
                     this session's tools (a landing revert); its tasks moved as for Plan \
                     supersede\n</fusor_event>",
                    js.step, js.step
                );
                self.queue(&mut st, fusor_agent::LeadEvent::runtime(text));
            }
        }
        for t in stop {
            self.stop_processes(t).await;
        }
    }

    /// A landing wrote `written` into the user's tree, and `theirs`, what it landed, is on
    /// the integration branch: the sync base becomes the last synced tree with each written
    /// path as `theirs` holds it (absent there, deleted). Not its `after`: where the plan
    /// merged a user edit into a landed file, `after` holds that edit too, and a base at
    /// `after` would hide it from the next sync (scoped check of dd748ba, F1; Ruling 33).
    /// Every other path keeps its synced state, so an edit the user made elsewhere before
    /// the landing is still a difference the next sync carries (PR #51, Greptile round 3).
    /// A gitlink left out (`not_landed`) is never in `written`, and no written path at or
    /// under one is taken either: the base keeps the gitlink, as the next snapshot, which
    /// never enters a gitlink, still sees it, so the sync leaves the tip's files there alone
    /// (independent check of 1578c01, G1). Called under the landing lock, which every sync
    /// takes too. If any step fails, the base stays as it was.
    pub(crate) fn landed_sync(
        &self,
        written: &[FileChange],
        theirs: &GitSha,
        not_landed: &[PathBuf],
    ) {
        let h = &self.private().harness;
        let Ok(entries) = h.ls_tree(theirs) else {
            return;
        };
        let edits: Vec<merge::Edit> = written
            .iter()
            .filter(|f| !not_landed.iter().any(|g| f.path.starts_with(g)))
            .map(|f| merge::Edit {
                path: f.path.clone(),
                entry: entries
                    .iter()
                    .find(|e| e.path == f.path)
                    .map(|e| (e.mode, e.sha.clone())),
            })
            .collect();
        if edits.is_empty() {
            return;
        }
        let Some((base, _)) = lock(&self.state).synced.clone() else {
            return;
        };
        let to_ref = self.next_snapshot_ref();
        let Ok(c) =
            merge::commit_edits(h, &base, &edits, &to_ref, "fusor: synced after a landing\n")
        else {
            return;
        };
        let Ok(Some(tree)) = h.resolve(&format!("{c}^{{tree}}")) else {
            return;
        };
        let mut st = lock(&self.state);
        if st
            .synced
            .as_ref()
            .is_some_and(|(commit, _)| commit == &base)
            && self
                .append(
                    &mut st,
                    &JournalEntry::Snapshot {
                        commit: c.clone(),
                        synced_tree: tree.clone(),
                        ungated_commit: None,
                    },
                )
                .is_ok()
        {
            st.synced = Some((c, tree));
        }
    }
}

fn lock_recs(m: &Mutex<Vec<Rec>>) -> std::sync::MutexGuard<'_, Vec<Rec>> {
    lock(m)
}

/// A session's landings as its journal records them, read without its lock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalLandings {
    pub landings: Vec<LandingInfo>,
    /// A changed folder or unborn branch requires a fresh review.
    pub private_history: bool,
    /// Whether reconcile has something to settle here: a landing [`reconcile_settles`], or a
    /// merged task no landing covers, which reconcile records as a Held landing. In a session
    /// still running, a queued merge may only be waiting its turn.
    pub needs_reconcile: bool,
    /// The merged tasks no landing covers, in the order they merged: a `-p` run that ended
    /// without its Final, or a crash between a merge and its landing record. They have no
    /// address until reconcile records each as a Held landing (final review M1).
    pub pending: Vec<PendingMerge>,
    /// Every `Final` landing refused before it was queued, in order: no landing record
    /// exists for them (final review m1).
    pub refused: Vec<RefusedFinal>,
}

/// A merged task no landing covers yet, as [`JournalLandings::pending`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMerge {
    pub task: TaskId,
    /// Why its run did not land it, when the journal says: what reconcile's Held landing
    /// will carry.
    pub not_landed: Option<NotLanded>,
    /// The task's flags as the journal records them; reconcile recomputes them over the
    /// merged diff when it records the landing.
    pub flags: Vec<Flag>,
}

/// Whether reconcile changes this landing of an ended session: a landing or revert intent
/// with no terminal record (a revert intent followed by `RevertAbandoned` is settled), which
/// it settles, or a `Merge` left Queued, which its repair holds `Reconciled`.
pub fn reconcile_settles(l: &LandingInfo) -> bool {
    match l.state {
        LandingState::Interrupted => true,
        LandingState::Queued => matches!(l.kind, LandingKind::Merge { .. }),
        _ => false,
    }
}

/// A missing SessionInit is valid only before the first private task. Never
/// hide pending changes by treating an incomplete journal as a scout session.
pub(crate) fn needs_private_copy(entry: &JournalEntry) -> bool {
    use fusor_protocol::journal::JournalEntry as J;
    use fusor_protocol::task::{TaskKind, TaskState};

    match entry {
        J::TaskClaimed {
            envelope, brief, ..
        } => envelope.base_sha.is_some() || brief.kind == TaskKind::Edit,
        J::TaskResult { result, .. } => result.base_sha.is_some() || result.head_sha.is_some(),
        J::TaskMoved {
            to: TaskState::Merged | TaskState::MergeQueue,
            ..
        }
        | J::SessionInit { .. }
        | J::Snapshot { .. }
        | J::GateOverride { .. }
        | J::GateRun { .. }
        | J::MergeIntent { .. }
        | J::Merged { .. }
        | J::FinalGates { .. }
        | J::FinalRefused { .. }
        | J::LandingQueued { .. }
        | J::LandingIntent { .. }
        | J::Landed { .. }
        | J::LandingHeld { .. }
        | J::LandingReverted { .. }
        | J::RevertAbandoned { .. }
        | J::LandingApproved { .. } => true,
        _ => false,
    }
}

/// Applying across a changed identity or skipping the final checks is
/// unavailable. Give the person an address they can inspect.
pub fn inspection_note(tag: &str, info: &LandingInfo, private_history: bool) -> Option<String> {
    let reason = match &info.state {
        LandingState::Held(HoldReason::BranchChanged { .. }) if private_history => {
            "the folder or Git history changed"
        }
        LandingState::Held(HoldReason::Reconciled {
            not_landed: Some(NotLanded::FinalRefused),
            ..
        }) if matches!(info.kind, LandingKind::Final { .. }) => {
            "Fusor could not verify the final change"
        }
        _ => return None,
    };
    let id = info.id;
    let mut note = format!("Holding {id} because {reason}.");
    if let n @ 1.. = info.landed.len() {
        let unit = if n == 1 { "file" } else { "files" };
        note.push_str(&format!(" Fusor already wrote {n} {unit}."));
    }
    note.push_str(&format!(
        " Inspect it with fusor land diff {tag}/{id} and review it in a fresh session."
    ));
    Some(note)
}

/// The immutable range a landing proposed. Inspection works even when the
/// saved root can no longer be opened for writes.
pub fn saved_range(
    entries: &[JournalEntry],
    id: LandingId,
) -> Result<(GitSha, GitSha), LandingError> {
    Fold::read(entries)?
        .recs
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| (r.base, r.theirs))
        .ok_or(LandingError::NoLanding(id))
}

/// Folds a session's journal into its landings, for `fusor land list` (Task 22): it takes no
/// lock and reads no repo, so it runs no reconcile and writes nothing, and a live session
/// lists too. Each landing's flags are the journal's (its tasks' result flags, gate
/// overrides and a hold's own), not recomputed over the merged diffs as [`Landings::open`]
/// recomputes them.
pub fn journal_landings(entries: &[JournalEntry]) -> Result<JournalLandings, LandingError> {
    if entries
        .iter()
        .any(|e| matches!(e, JournalEntry::ScoutInit { .. }))
        && !entries.iter().any(needs_private_copy)
    {
        return Ok(JournalLandings::default());
    }
    let fold = Fold::read(entries)?;
    let covered: BTreeSet<TaskId> = fold.recs.iter().flat_map(Rec::tasks).collect();
    // The same merges [`Landings::open`] hands to reconcile's repair.
    let uncovered = |t: &TaskId| {
        fold.states.get(t) == Some(&fusor_protocol::task::TaskState::Merged)
            && !covered.contains(t)
            && fold.merges.contains_key(t)
    };
    let mut order: Vec<TaskId> = fold.merge_order.clone();
    let rest: Vec<TaskId> = fold
        .states
        .keys()
        .filter(|t| !order.contains(t))
        .copied()
        .collect();
    order.extend(rest);
    let pending: Vec<PendingMerge> = order
        .iter()
        .filter(|t| uncovered(t))
        .map(|t| PendingMerge {
            task: *t,
            not_landed: fold.not_landed,
            flags: fold.task_flags(t),
        })
        .collect();
    let landings: Vec<LandingInfo> = fold.recs.iter().map(Rec::info).collect();
    let needs_reconcile = !pending.is_empty() || landings.iter().any(reconcile_settles);
    Ok(JournalLandings {
        landings,
        private_history: matches!(fold.branch, BranchState::Folder { .. }),
        needs_reconcile,
        pending,
        refused: fold.refused,
    })
}

/// An ended session's journal, as [`Landings::open`] needs it.
struct Fold {
    integration_ref: String,
    branch: BranchState,
    base: GitSha,
    approve_exec_config: bool,
    land: LandMode,
    plan: Vec<PlanEntry>,
    recs: Vec<Rec>,
    known: BTreeSet<GitSha>,
    /// Each task's brief, for the merged flags of a reopened landing (review m4).
    briefs: BTreeMap<TaskId, TaskBrief>,
    /// Each merged task's commit and the tip it merged onto.
    merges: BTreeMap<TaskId, (GitSha, GitSha)>,
    /// Every `Final` landing refused before it was queued (Task 19).
    refused: Vec<RefusedFinal>,
    /// Each claimed task's step.
    steps: BTreeMap<TaskId, StepId>,
    /// Each claimed task's state, as its last move left it.
    states: BTreeMap<TaskId, fusor_protocol::task::TaskState>,
    /// Each task's result flags, with `GateOverride` when its gates were overridden.
    result_flags: BTreeMap<TaskId, Vec<Flag>>,
    /// Why a `-p` run ended without landing: the last of a failed `FinalGates` (cleared by a
    /// later pass), a `FinalRefused` and an interrupt, in journal order.
    not_landed: Option<NotLanded>,
    /// The merged tasks in the order their `Merged` was journalled: their order on the
    /// integration branch.
    merge_order: Vec<TaskId>,
}

impl Fold {
    fn task_flags(&self, t: &TaskId) -> Vec<Flag> {
        self.result_flags.get(t).cloned().unwrap_or_default()
    }
}

impl Fold {
    fn read(entries: &[JournalEntry]) -> Result<Fold, LandingError> {
        Fold::read_with(entries, true)
    }

    /// [`Fold::read`] that leaves out, rather than refuses, a landing it cannot place: the
    /// live session's re-read, whose own state stands for those.
    fn read_lenient(entries: &[JournalEntry]) -> Result<Fold, LandingError> {
        Fold::read_with(entries, false)
    }

    // Merged records have no flags. Recompute them over each merged diff as
    // reconcile does, both for an ended session and a resumed one.
    fn records(&mut self, ctx: &Ctx) -> Vec<Rec> {
        let mut recs = std::mem::take(&mut self.recs);
        for r in &mut recs {
            r.flags = merged_flags(&ctx.h, &ctx.user, self, r);
        }
        recs
    }

    fn read_with<'a>(
        entries: impl IntoIterator<Item = &'a JournalEntry>,
        strict: bool,
    ) -> Result<Fold, LandingError> {
        let mut init = None;
        let mut steps: BTreeMap<TaskId, StepId> = BTreeMap::new();
        let mut parents: BTreeMap<GitSha, GitSha> = BTreeMap::new();
        let mut flags: BTreeMap<TaskId, Vec<Flag>> = BTreeMap::new();
        let mut plan = Vec::new();
        let mut recs: Vec<Rec> = Vec::new();
        let mut known = BTreeSet::new();
        let mut overridden: BTreeSet<TaskId> = BTreeSet::new();
        let mut briefs: BTreeMap<TaskId, TaskBrief> = BTreeMap::new();
        let mut merges: BTreeMap<TaskId, (GitSha, GitSha)> = BTreeMap::new();
        let mut refused = Vec::new();
        let mut states = BTreeMap::new();
        let mut not_landed: Option<NotLanded> = None;
        let mut merge_order: Vec<TaskId> = Vec::new();
        let mut unattended = false;
        for e in entries {
            match e {
                JournalEntry::SessionInit {
                    integration_ref,
                    base,
                    branch,
                    land,
                    approve_exec_config,
                    attended,
                    ..
                } => {
                    unattended = !*attended;
                    init = Some((
                        integration_ref.clone(),
                        branch.clone(),
                        base.clone(),
                        *approve_exec_config,
                        *land,
                    ));
                }
                JournalEntry::Plan { entry } => plan.push(entry.clone()),
                JournalEntry::TaskClaimed {
                    task,
                    envelope,
                    brief,
                    ..
                } => {
                    steps.insert(*task, envelope.plan_ref.step);
                    briefs.insert(*task, brief.clone());
                }
                JournalEntry::Merged { task, commit } => {
                    if let Some(p) = parents.get(commit) {
                        merges.insert(*task, (commit.clone(), p.clone()));
                    }
                    if !merge_order.contains(task) {
                        merge_order.push(*task);
                    }
                }
                JournalEntry::TaskResult { task, result } => {
                    flags.insert(*task, result.flags.clone());
                }
                // The merge queue adds it to the merged flags; the result never had it.
                JournalEntry::GateOverride { task, .. } => {
                    overridden.insert(*task);
                }
                JournalEntry::MergeIntent {
                    tip_before, commit, ..
                } => {
                    parents.insert(commit.clone(), tip_before.clone());
                }
                JournalEntry::Snapshot {
                    ungated_commit: Some(c),
                    ..
                } => {
                    known.insert(c.clone());
                }
                JournalEntry::LandingQueued { landing, kind } => {
                    let base0 = init.as_ref().map(|i| i.2.clone());
                    let flags_of = |t: &TaskId| {
                        let mut f = flags.get(t).cloned().unwrap_or_default();
                        if overridden.contains(t) && !f.contains(&Flag::GateOverride) {
                            f.push(Flag::GateOverride);
                        }
                        f
                    };
                    let (base, theirs, fl, st) = match kind {
                        LandingKind::Merge { commit, .. }
                            if !strict && !parents.contains_key(commit) =>
                        {
                            continue;
                        }
                        LandingKind::Merge { task, commit } => (
                            parents.get(commit).cloned().ok_or_else(|| {
                                LandingError::Failed(format!(
                                    "{landing}'s merge {commit} has no merge intent"
                                ))
                            })?,
                            commit.clone(),
                            flags_of(task),
                            steps.get(task).copied().into_iter().collect::<Vec<_>>(),
                        ),
                        LandingKind::Final { tip, tasks } => {
                            let base = recs
                                .iter()
                                .rev()
                                .find_map(|r| match &r.kind {
                                    LandingKind::Final { tip, .. } => Some(tip.clone()),
                                    _ => None,
                                })
                                .or(base0)
                                .ok_or_else(|| {
                                    LandingError::Failed("the journal has no session start".into())
                                })?;
                            let mut fl: Vec<Flag> = Vec::new();
                            for f in tasks.iter().flat_map(flags_of) {
                                if !fl.contains(&f) {
                                    fl.push(f);
                                }
                            }
                            let mut st: Vec<StepId> =
                                tasks.iter().filter_map(|t| steps.get(t).copied()).collect();
                            st.sort();
                            st.dedup();
                            (base, tip.clone(), fl, st)
                        }
                        LandingKind::Revert { .. } => continue,
                    };
                    recs.push(Rec {
                        id: *landing,
                        kind: kind.clone(),
                        base,
                        theirs,
                        flags: fl,
                        steps: st,
                        state: LandingState::Queued,
                        landed: Vec::new(),
                        chat_files: ChatChange::default(),
                        open_intent: Vec::new(),
                        step: None,
                        ready: true,
                        told: false,
                        approved: Vec::new(),
                        approved_request: false,
                        before_revert: None,
                        superseding: None,
                        intent: None,
                    });
                }
                JournalEntry::LandingIntent {
                    landing,
                    kind,
                    files,
                    stage,
                    stage_nonce,
                    branch,
                } => {
                    // A reverted landing is settled for good: nothing after it counts but a
                    // revert's own restore-only retry (Ruling 31, Restart).
                    let revert = matches!(kind, LandingKind::Revert { .. });
                    if let Some(r) = recs
                        .iter_mut()
                        .find(|r| r.id == *landing && (revert || r.state != LandingState::Reverted))
                    {
                        if let LandingKind::Revert { superseding, .. } = kind {
                            known.insert(superseding.clone());
                            // A later try's intent keeps the state from before the first.
                            r.before_revert.get_or_insert(r.state.clone());
                        } else if r.state == LandingState::Interrupted {
                            // Reconcile's roll-forward of an interrupted intent names only
                            // what was left: what the first wrote stays part of it (Task 19).
                            for f in files {
                                if !r.open_intent.iter().any(|o| o.path == f.path) {
                                    r.open_intent.push(f.clone());
                                }
                            }
                        } else {
                            r.open_intent = files.clone();
                        }
                        r.intent = Some(OpenIntent {
                            kind: kind.clone(),
                            files: files.clone(),
                            stage: land::Stage {
                                path: stage.clone(),
                                nonce: stage_nonce.clone(),
                            },
                            branch: branch.clone(),
                        });
                        // Interrupted until its terminal record: a revert's too (review M1).
                        r.state = LandingState::Interrupted;
                    }
                }
                JournalEntry::Landed { landing, .. } => {
                    if let Some(r) = recs
                        .iter_mut()
                        .find(|r| r.id == *landing && r.state != LandingState::Reverted)
                    {
                        let files = std::mem::take(&mut r.open_intent);
                        push_landed(&mut r.landed, &files, None);
                        r.intent = None;
                        r.state = LandingState::Landed;
                    }
                }
                JournalEntry::LandingHeld {
                    landing, reason, ..
                } => {
                    if let Some(r) = recs
                        .iter_mut()
                        .find(|r| r.id == *landing && r.state != LandingState::Reverted)
                    {
                        let files = std::mem::take(&mut r.open_intent);
                        let at_after: Vec<PathBuf> = match reason {
                            HoldReason::TreeMoved { landed_paths, .. }
                            | HoldReason::WriteFailed { landed_paths, .. }
                            | HoldReason::BranchChanged { landed_paths } => landed_paths.clone(),
                            _ => Vec::new(),
                        };
                        push_landed(&mut r.landed, &files, Some(&at_after));
                        // A planned write may have followed a folder rename.
                        // Preserve the actual destinations for a resumed view.
                        if !files.is_empty() {
                            r.chat_files.plan = Some(files.into());
                        }
                        if let HoldReason::Flagged(fl) = reason {
                            for f in fl {
                                if !r.flags.contains(f) {
                                    r.flags.push(f.clone());
                                }
                            }
                        }
                        r.intent = None;
                        r.state = LandingState::Held(reason.clone());
                    }
                }
                JournalEntry::TaskMoved { task, to, .. } => {
                    states.insert(*task, *to);
                }
                JournalEntry::FinalGates { passed, .. } => {
                    not_landed = (!passed).then_some(NotLanded::FinalGatesFailed);
                }
                // Only the supervisor's own stop record, never a task's cancel, whose reason is
                // the lead's free text (PR #54 N2b).
                JournalEntry::SupervisorStopped { reason } if reason == INTERRUPTED => {
                    not_landed = Some(NotLanded::Interrupted);
                }
                JournalEntry::FinalRefused { tip, tasks, reason } => {
                    not_landed = Some(NotLanded::FinalRefused);
                    refused.push(RefusedFinal {
                        tip: tip.clone(),
                        tasks: tasks.clone(),
                        reason: reason.clone(),
                    })
                }
                JournalEntry::LandingApproved {
                    landing,
                    flags: fl,
                    requested,
                } => {
                    if let Some(r) = recs.iter_mut().find(|r| r.id == *landing) {
                        for f in fl {
                            if !r.approved.contains(f) {
                                r.approved.push(f.clone());
                            }
                        }
                        r.approved_request |= *requested;
                    }
                }
                // The revert stopped before it advanced the ref: the landing is as it was.
                JournalEntry::RevertAbandoned { landing, .. } => {
                    if let Some(r) = recs.iter_mut().find(|r| r.id == *landing)
                        && let Some(was) = r.before_revert.take()
                    {
                        r.intent = None;
                        r.state = was;
                    }
                }
                JournalEntry::LandingReverted {
                    landing,
                    superseding,
                    unrestored,
                    ..
                } => {
                    if let Some(r) = recs.iter_mut().find(|r| r.id == *landing) {
                        r.landed.retain(|f| unrestored.contains(&f.path));
                        r.open_intent.clear();
                        r.intent = None;
                        r.before_revert = None;
                        r.superseding = Some(superseding.clone());
                        r.state = LandingState::Reverted;
                    }
                }
                _ => {}
            }
        }
        let (integration_ref, branch, base, approve_exec_config, land) =
            init.ok_or_else(|| LandingError::Failed("the journal has no session start".into()))?;
        Ok(Fold {
            integration_ref,
            branch,
            base,
            approve_exec_config,
            land,
            plan,
            recs,
            known,
            briefs,
            merges,
            refused,
            steps,
            states,
            not_landed: not_landed.filter(|_| unattended),
            merge_order,
            result_flags: {
                let mut out = flags;
                for t in overridden {
                    let f = out.entry(t).or_default();
                    if !f.contains(&Flag::GateOverride) {
                        f.push(Flag::GateOverride);
                    }
                }
                out
            },
        })
    }
}

/// A brief with nothing in it, for a task the journal holds no claim of: it flags every
/// path as outside it and every protected path, which only adds flags.
fn empty_brief() -> TaskBrief {
    TaskBrief {
        kind: fusor_protocol::task::TaskKind::Edit,
        goal: String::new(),
        files: Vec::new(),
        constraints: Vec::new(),
        acceptance: Vec::new(),
        may_edit_tests: false,
        skip_critic: false,
        capabilities: Default::default(),
        budget: fusor_protocol::task::Budget {
            usd_cents: 0,
            wall_clock_s: 0,
        },
        hints: Vec::new(),
        skills: vec![],
    }
}

/// A reopened landing's flags over its merged diff, seeded with those the journal gives
/// (its tasks' results and gate overrides); the seed alone when they cannot be computed.
fn merged_flags(h: &HarnessRepo, user: &UserRepo, fold: &Fold, r: &Rec) -> Vec<Flag> {
    let limits = crate::Limits::default();
    let one = |task: &TaskId, from: &GitSha, to: &GitSha, seed: Vec<Flag>| {
        let brief = fold.briefs.get(task).cloned().unwrap_or_else(empty_brief);
        crate::queue::flags_between(h, user, from, to, &brief, seed.clone(), &limits)
            .map(|(flags, _)| flags)
            .unwrap_or(seed)
    };
    match &r.kind {
        LandingKind::Merge { task, .. } => one(task, &r.base, &r.theirs, r.flags.clone()),
        LandingKind::Final { tasks, .. } => {
            let mut out = r.flags.clone();
            for t in tasks {
                if let Some((commit, parent)) = fold.merges.get(t) {
                    for f in one(t, parent, commit, Vec::new()) {
                        if !out.contains(&f) {
                            out.push(f);
                        }
                    }
                }
            }
            out
        }
        LandingKind::Revert { .. } => r.flags.clone(),
    }
}

/// Adds `files` to `landed` (each path once, by its first change), only those in `only` when
/// given.
fn push_landed(landed: &mut Vec<FileChange>, files: &[FileChange], only: Option<&[PathBuf]>) {
    for f in files {
        if only.is_some_and(|o| !o.contains(&f.path)) {
            continue;
        }
        if !landed.iter().any(|l| l.path == f.path) {
            landed.push(f.clone());
        }
    }
}

/// Reverts landing `landing` of a live or an ended session (Ruling 31), from its journal:
/// `lock` is the session's live lock. A live session's [`Landings`] read the journal again
/// under their run lock before each run and resolve, and after taking the landing lock, so
/// they honour what this writes (review M2).
pub async fn revert(
    store: Arc<SessionStore>,
    lock: &LiveLock,
    h: Arc<HarnessRepo>,
    user: UserRepo,
    landing: LandingId,
) -> Result<RevertOutcome, LandingError> {
    let session = *lock.id();
    let l = Landings::open(store, lock, h, user, &session)?;
    match l
        .resolve(landing, Resolution::Revert, Resolver::User)
        .await?
    {
        LandingOutcome::Reverted(r) => Ok(r),
        other => Err(LandingError::Failed(format!("a revert ended as {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, before: Option<u32>, after: Option<u32>) -> FileChange {
        let id = "0".repeat(40);
        FileChange {
            path: path.into(),
            before: before.map(|m| (m, id.clone())),
            after: after.map(|m| (m, id.clone())),
        }
    }

    #[test]
    fn instruction_names_are_flagged_protected_whatever_the_merge_flags_say() {
        // The merge's own flags are empty: step 1 still flags each name, at any depth, and an
        // APFS look-alike (a long s for the s of AGENTS.md).
        let changes = vec![
            change("CLAUDE.md", Some(0o100644), Some(0o100644)),
            change("sub/AGENT\u{17f}.md", None, Some(0o100644)),
            change(".fusorignore", None, Some(0o100644)),
            change("a/.gitattributes", Some(0o100644), None),
            change("src/main.rs", Some(0o100644), Some(0o100644)),
        ];
        let flags = landing_flags(&[], &changes);
        let protected: Vec<(String, ProtectedClass)> = flags
            .iter()
            .filter_map(|f| match f {
                Flag::ProtectedPath { path, class } => {
                    Some((path.to_string_lossy().into_owned(), *class))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            protected,
            vec![
                ("CLAUDE.md".into(), ProtectedClass::Instructions),
                ("sub/AGENT\u{17f}.md".into(), ProtectedClass::Instructions),
                (".fusorignore".into(), ProtectedClass::Instructions),
                ("a/.gitattributes".into(), ProtectedClass::GitMeta),
            ]
        );
        assert_eq!(crate::queue::holds(&flags).len(), 4);
    }

    #[test]
    fn a_reopened_merge_landing_keeps_its_gate_override() {
        // The merge queue adds `GateOverride` to the merged flags; the task's result never
        // had it, so an ended session's fold takes it from the journal's `GateOverride`.
        let sha = |c: char| GitSha::parse(&c.to_string().repeat(40)).unwrap();
        let entries = vec![
            JournalEntry::SessionInit {
                repo: "/r".into(),
                harness_repo: "/h".into(),
                integration_ref: "refs/fusor/integration/s".into(),
                base: sha('a'),
                branch: BranchState::Branch("refs/heads/main".into()),
                attended: true,
                land: LandMode::Attended,
                approve_exec_config: false,
                policy_hashes: Default::default(),
            },
            JournalEntry::GateOverride {
                task: TaskId(1),
                reason: "flaky".into(),
                checks: Default::default(),
            },
            JournalEntry::MergeIntent {
                task: TaskId(1),
                tip_before: sha('a'),
                commit: sha('b'),
                patch_id: "p".into(),
            },
            JournalEntry::LandingQueued {
                landing: LandingId(1),
                kind: LandingKind::Merge {
                    task: TaskId(1),
                    commit: sha('b'),
                },
            },
        ];
        let fold = Fold::read(&entries).unwrap();
        assert_eq!(fold.recs[0].flags, vec![Flag::GateOverride]);
        assert_eq!(fold.recs[0].base, sha('a'));
        assert_eq!(
            crate::queue::holds(&fold.recs[0].flags),
            vec![Flag::GateOverride]
        );
    }

    #[test]
    fn a_scout_journal_has_no_landings_and_cannot_hide_missing_copy_history() {
        let mut entries = vec![JournalEntry::ScoutInit {
            root: "/work".into(),
            identity: None,
            branch: None,
            policy_hashes: Default::default(),
        }];
        assert_eq!(
            journal_landings(&entries).unwrap(),
            JournalLandings::default()
        );
        entries.push(JournalEntry::Merged {
            task: TaskId(1),
            commit: GitSha::parse(&"a".repeat(40)).unwrap(),
        });
        assert!(journal_landings(&entries).is_err());
    }

    #[test]
    fn a_resumed_partial_write_keeps_the_planned_names_for_chat() {
        let sha = |c: char| GitSha::parse(&c.to_string().repeat(40)).unwrap();
        let branch = BranchState::Branch("refs/heads/main".into());
        let kind = LandingKind::Final {
            tip: sha('b'),
            tasks: vec![TaskId(1)],
        };
        let landing = LandingId(1);
        let files = vec![
            change("moved/build.rs", None, Some(0o100644)),
            change("done.txt", None, Some(0o100644)),
        ];
        let entries = [
            JournalEntry::SessionInit {
                repo: "/r".into(),
                harness_repo: "/h".into(),
                integration_ref: "refs/fusor/integration/s".into(),
                base: sha('a'),
                branch: branch.clone(),
                attended: false,
                land: LandMode::Hold,
                approve_exec_config: false,
                policy_hashes: Default::default(),
            },
            JournalEntry::LandingQueued {
                landing,
                kind: kind.clone(),
            },
            JournalEntry::LandingIntent {
                landing,
                kind,
                files: files.clone(),
                stage: "/r/.stage".into(),
                stage_nonce: "n".into(),
                branch,
            },
            JournalEntry::LandingHeld {
                landing,
                reason: HoldReason::WriteFailed {
                    error: "disk full".into(),
                    paths: vec!["moved/build.rs".into()],
                    landed_paths: vec!["done.txt".into()],
                },
                stage_kept: None,
            },
        ];
        let fold = Fold::read(&entries).unwrap();
        assert_eq!(
            fold.recs[0].chat_files.plan.as_deref(),
            Some(files.as_slice())
        );
        assert_eq!(fold.recs[0].landed_paths(), [PathBuf::from("done.txt")]);
    }

    #[test]
    fn journal_landings_needs_reconcile_only_for_an_open_intent() {
        let sha = |c: char| GitSha::parse(&c.to_string().repeat(40)).unwrap();
        let mut entries = vec![
            JournalEntry::SessionInit {
                repo: "/r".into(),
                harness_repo: "/h".into(),
                integration_ref: "refs/fusor/integration/s".into(),
                base: sha('a'),
                branch: BranchState::Branch("refs/heads/main".into()),
                attended: false,
                land: LandMode::Hold,
                approve_exec_config: false,
                policy_hashes: Default::default(),
            },
            JournalEntry::LandingQueued {
                landing: LandingId(1),
                kind: LandingKind::Final {
                    tip: sha('b'),
                    tasks: vec![],
                },
            },
            JournalEntry::LandingHeld {
                landing: LandingId(1),
                reason: HoldReason::Requested,
                stage_kept: None,
            },
        ];
        let held = journal_landings(&entries).unwrap();
        assert!(!held.needs_reconcile);
        assert_eq!(
            held.landings[0].state,
            LandingState::Held(HoldReason::Requested)
        );
        // A revert's intent with no record after it is open...
        entries.push(JournalEntry::LandingIntent {
            landing: LandingId(1),
            kind: LandingKind::Revert {
                of: LandingId(1),
                tip_before: sha('b'),
                superseding: sha('c'),
            },
            files: vec![],
            stage: "/r/.stage".into(),
            stage_nonce: "n".into(),
            branch: BranchState::Branch("refs/heads/main".into()),
        });
        let open = journal_landings(&entries).unwrap();
        assert!(open.needs_reconcile);
        assert_eq!(open.landings[0].state, LandingState::Interrupted);
        // ...and settled by its `RevertAbandoned`, which leaves the landing as it was.
        entries.push(JournalEntry::RevertAbandoned {
            landing: LandingId(1),
            reason: "stopped".into(),
        });
        let abandoned = journal_landings(&entries).unwrap();
        assert!(!abandoned.needs_reconcile);
        assert_eq!(abandoned.landings, held.landings);
        assert!(abandoned.refused.is_empty());
        // A refused Final has no landing record, and is carried for the listing (final
        // review m1).
        entries.push(JournalEntry::FinalRefused {
            tip: sha('d'),
            tasks: vec![TaskId(1)],
            reason: "unexplained".into(),
        });
        let refused = journal_landings(&entries).unwrap();
        assert_eq!(
            refused.refused,
            vec![RefusedFinal {
                tip: sha('d'),
                tasks: vec![TaskId(1)],
                reason: "unexplained".into(),
            }]
        );
        assert_eq!(refused.landings, held.landings);
    }

    #[test]
    fn reconcile_settles_a_queued_merge_and_an_open_intent_but_not_a_queued_final() {
        // PR #59: repair holds only a Queued `Merge`; a Queued `Final` is left for `fusor
        // land apply`, so flagging it would refuse that apply forever.
        let sha = GitSha::parse(&"b".repeat(40)).unwrap();
        let info = |kind: LandingKind, state: LandingState| LandingInfo {
            id: LandingId(1),
            kind,
            state,
            flags: vec![],
            landed: vec![],
        };
        let merge = || LandingKind::Merge {
            task: TaskId(1),
            commit: sha.clone(),
        };
        let fin = || LandingKind::Final {
            tip: sha.clone(),
            tasks: vec![TaskId(1)],
        };
        assert!(reconcile_settles(&info(merge(), LandingState::Queued)));
        assert!(!reconcile_settles(&info(fin(), LandingState::Queued)));
        assert!(reconcile_settles(&info(fin(), LandingState::Interrupted)));
        assert!(reconcile_settles(&info(merge(), LandingState::Interrupted)));
        assert!(!reconcile_settles(&info(merge(), LandingState::Landed)));
        assert!(!reconcile_settles(&info(
            fin(),
            LandingState::Held(HoldReason::Requested)
        )));
    }

    #[test]
    fn gitlinks_on_either_side_are_flagged_and_hold() {
        let changes = vec![
            change("vendor/lib", None, Some(MODE_GITLINK)),
            change("old", Some(MODE_GITLINK), None),
        ];
        let flags = landing_flags(&[], &changes);
        assert_eq!(
            flags,
            vec![
                Flag::Submodule {
                    path: "vendor/lib".into()
                },
                Flag::Submodule { path: "old".into() },
            ]
        );
        assert_eq!(crate::queue::holds(&flags), flags);
        assert_eq!(final_holds(&flags, true), flags);
    }

    #[test]
    fn cross_device_holds_an_attended_landing() {
        let f = vec![Flag::CrossDevice {
            path: "mnt/x".into(),
        }];
        assert_eq!(crate::queue::holds(&f), f);
    }

    #[test]
    fn final_holds_follow_rulings_53_and_68() {
        let flags = vec![
            Flag::ProtectedPath {
                path: "build.rs".into(),
                class: ProtectedClass::BuildScripts,
            },
            Flag::ProtectedPath {
                path: "CLAUDE.md".into(),
                class: ProtectedClass::Instructions,
            },
            Flag::InTreeProgram {
                path: "hooks/x".into(),
                setting: "core.hooksPath".into(),
            },
            Flag::RemovedTest {
                path: "tests/a.rs".into(),
            },
            Flag::Symlink { path: "l".into() },
            Flag::SecretContent {
                path: "src/config.rs".into(),
                kind: "aws_access_key_id".into(),
            },
        ];
        assert_eq!(final_holds(&flags, false).len(), 4);
        assert_eq!(
            final_holds(&flags, true),
            vec![
                Flag::RemovedTest {
                    path: "tests/a.rs".into()
                },
                Flag::SecretContent {
                    path: "src/config.rs".into(),
                    kind: "aws_access_key_id".into(),
                },
            ]
        );
    }

    fn files3() -> Vec<FileChange> {
        ["a", "b", "c"]
            .iter()
            .map(|p| change(p, None, Some(0o100644)))
            .collect()
    }

    fn settled(state: Settle, stage: StageStatus) -> land::Settled {
        land::Settled { state, stage }
    }

    fn kept_status() -> StageStatus {
        StageStatus::NotRemoved {
            reason: "slot 1 holds user content".into(),
        }
    }

    #[test]
    fn a_kept_stage_after_landed_is_reported() {
        let r = Ok(land::Landed {
            fallback: vec!["b".into()],
            stage: kept_status(),
        });
        let (t, after, k) = terminal(r, &files3(), &[], Path::new("/u/.s"), false, |_| {
            unreachable!("no settle on success")
        });
        assert_eq!(
            t,
            Terminal::Landed {
                fallback: vec!["b".into()]
            }
        );
        assert_eq!(after.len(), 3);
        assert_eq!(k.unwrap().reason, "slot 1 holds user content");
        // Removed, Absent and RemovedEmpty are not kept.
        for s in [
            StageStatus::Removed,
            StageStatus::Absent,
            StageStatus::RemovedEmpty,
        ] {
            assert!(kept(&s, Path::new("/u/.s")).is_none());
        }
    }

    #[test]
    fn a_kept_stage_after_moved_and_branch_changed_is_reported() {
        let r = Err(LandError::Moved {
            paths: vec!["b".into()],
            stage: kept_status(),
        });
        let (t, _, k) = terminal(
            r,
            &files3(),
            &["z".into()],
            Path::new("/u/.s"),
            false,
            |_| unreachable!(),
        );
        assert_eq!(
            t,
            Terminal::Held(HoldReason::TreeMoved {
                paths: vec!["b".into()],
                landed_paths: vec!["z".into()],
            })
        );
        assert!(k.is_some());
        let r = Err(LandError::BranchChanged {
            renamed: vec![],
            stage: kept_status(),
        });
        let (t, _, k) = terminal(r, &files3(), &[], Path::new("/u/.s"), false, |_| {
            settled(Settle::Pending(files3()[1..].to_vec()), StageStatus::Absent)
        });
        assert_eq!(
            t,
            Terminal::Held(HoldReason::BranchChanged {
                landed_paths: vec!["a".into()],
            })
        );
        assert!(k.is_some());
    }

    #[test]
    fn a_partial_write_survives_settlement_even_if_its_target_changed_again() {
        let r = Err(LandError::Partial {
            renamed: vec!["a".into()],
            error: std::io::Error::other("stopped"),
        });
        let (t, after, _) = terminal(
            r,
            &files3(),
            &["z".into()],
            Path::new("/u/.s"),
            false,
            |_| {
                settled(
                    Settle::Moved {
                        moved: vec!["a".into()],
                        landed: vec!["b".into()],
                    },
                    StageStatus::Removed,
                )
            },
        );
        assert_eq!(after, [PathBuf::from("a"), "b".into()]);
        assert_eq!(
            t,
            Terminal::Held(HoldReason::TreeMoved {
                paths: vec!["a".into()],
                landed_paths: vec!["a".into(), "b".into(), "z".into()],
            })
        );
    }

    #[test]
    fn a_kept_stage_after_io_and_partial_is_reported() {
        // `Io`: the kept stage is in the error's message, from `land`.
        let r = Err(LandError::Io(std::io::Error::other(
            "boom; the landing stage /u/.s is kept: why",
        )));
        let (t, after, _) = terminal(
            r,
            &files3(),
            &[],
            Path::new("/u/.s"),
            false,
            |_| unreachable!(),
        );
        match t {
            Terminal::Held(HoldReason::WriteFailed {
                error,
                paths,
                landed_paths,
            }) => {
                assert!(error.contains("is kept: why"), "{error}");
                assert_eq!(paths.len(), 3);
                assert!(landed_paths.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert!(after.is_empty());
        // `Partial`: settled at once; the kept stage from settle is named.
        let r = Err(LandError::Partial {
            renamed: vec!["a".into()],
            error: std::io::Error::other("EACCES"),
        });
        let (t, after, k) = terminal(r, &files3(), &[], Path::new("/u/.s"), false, |_| {
            settled(Settle::Pending(files3()[1..].to_vec()), kept_status())
        });
        match t {
            Terminal::Held(HoldReason::WriteFailed {
                error,
                paths,
                landed_paths,
            }) => {
                assert!(error.contains("slot 1 holds user content"), "{error}");
                assert_eq!(paths, vec![PathBuf::from("b"), "c".into()]);
                assert_eq!(landed_paths, vec![PathBuf::from("a")]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(after, vec![PathBuf::from("a")]);
        assert!(k.is_some());
        // `Partial` that settles all at `after` is Landed, its kept stage still reported.
        let r = Err(LandError::Partial {
            renamed: vec!["a".into()],
            error: std::io::Error::other("x"),
        });
        let (t, _, k) = terminal(r, &files3(), &[], Path::new("/u/.s"), false, |_| {
            settled(Settle::AllAfter, kept_status())
        });
        assert_eq!(t, Terminal::Landed { fallback: vec![] });
        assert!(k.is_some());
        // `Partial` that settles Moved is Tree moved with the landed paths.
        let r = Err(LandError::Partial {
            renamed: vec!["a".into()],
            error: std::io::Error::other("x"),
        });
        let (t, _, _) = terminal(r, &files3(), &[], Path::new("/u/.s"), false, |_| {
            settled(
                Settle::Moved {
                    moved: vec!["b".into()],
                    landed: vec!["a".into()],
                },
                StageStatus::Removed,
            )
        });
        assert_eq!(
            t,
            Terminal::Held(HoldReason::TreeMoved {
                paths: vec!["b".into()],
                landed_paths: vec!["a".into()],
            })
        );
    }

    #[test]
    fn a_revert_on_a_changed_branch_restores_nothing() {
        // Review m6: nothing was written, so nothing counts as restored, whatever a settle
        // would find; no settle runs at all.
        let r = Err(LandError::BranchChanged {
            renamed: vec![],
            stage: StageStatus::Absent,
        });
        let res = revert_terminal(r, &files3(), Path::new("/u/.s"), false, |_| {
            unreachable!("no settle on a changed branch")
        });
        assert!(res.restored.is_empty());
        assert_eq!(res.unrestored.len(), 3);
        assert!(res.moved && res.error.is_none());
    }

    #[test]
    fn a_revert_write_error_is_carried_and_never_tree_moved() {
        let r = Err(LandError::Io(std::io::Error::other("EACCES")));
        let res = revert_terminal(r, &files3(), Path::new("/u/.s"), true, |_| unreachable!());
        assert_eq!(res.error.as_deref(), Some("EACCES"));
        assert!(!res.moved);
        assert_eq!(res.unrestored.len(), 3);
        assert!(res.kept.is_some(), "a stage left in the tree is reported");
        let r = Err(LandError::Partial {
            renamed: vec!["a".into()],
            error: std::io::Error::other("EACCES"),
        });
        let res = revert_terminal(r, &files3(), Path::new("/u/.s"), false, |_| {
            settled(
                Settle::Pending(files3()[1..].to_vec()),
                StageStatus::Removed,
            )
        });
        assert_eq!(res.restored, vec![PathBuf::from("a")]);
        assert_eq!(res.unrestored, vec![PathBuf::from("b"), "c".into()]);
        assert_eq!(res.error.as_deref(), Some("EACCES"));
        assert!(!res.moved);
    }

    #[test]
    fn an_io_error_with_its_stage_left_reports_it_kept() {
        let r = Err(LandError::Io(std::io::Error::other("File exists")));
        let (_, _, k) = terminal(
            r,
            &files3(),
            &[],
            Path::new("/u/.s"),
            true,
            |_| unreachable!(),
        );
        assert_eq!(k.unwrap().path, PathBuf::from("/u/.s"));
    }

    #[test]
    fn a_revert_stage_is_apart_from_its_landing_stage() {
        let root = Path::new("/u");
        let a = land::stage_dir(root, "abc", LandingId(1));
        let b = revert_stage_dir(root, "abc", LandingId(1));
        assert_ne!(a, b);
        let name = b.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with(".fusor-") && name.ends_with(".stage"),
            "{name}"
        );
    }
}
