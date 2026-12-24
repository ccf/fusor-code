//! The supervisor's journal: one record per line, written before the effect it describes.
//!
//! Journals are read back by later versions: a field added to any variant needs
//! `#[serde(default)]` so old journals still parse.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::plan::PlanEntry;
use crate::task::{
    CheckOutcome, Flag, GitSha, ParseIdError, StepId, TaskBrief, TaskEnvelope, TaskId, TaskResult,
    TaskState, short_id,
};
use crate::{ErrorClass, ModelRef};

short_id!(
    /// A landing in the user's tree, sequential per session, shown as `L<n>`.
    LandingId,
    "L"
);

/// A landing addressed from outside its session: `<session-tag>/L<n>`, or a bare `L<n>`.
/// The tag is the last 12 hex characters of the session ID (`SessionId::tag()`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LandingAddr {
    pub session_tag: Option<String>,
    pub id: LandingId,
}

impl fmt::Display for LandingAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.session_tag {
            Some(tag) => write!(f, "{tag}/{}", self.id),
            None => write!(f, "{}", self.id),
        }
    }
}

/// A landing address that did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseAddrError(pub String);

impl fmt::Display for ParseAddrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a landing address (L<n> or <12-hex session tag>/L<n>)",
            self.0
        )
    }
}

impl std::error::Error for ParseAddrError {}

impl From<ParseIdError> for ParseAddrError {
    fn from(e: ParseIdError) -> Self {
        ParseAddrError(e.input)
    }
}

impl FromStr for LandingAddr {
    type Err = ParseAddrError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseAddrError(s.to_owned());
        match s.split_once('/') {
            None => Ok(LandingAddr {
                session_tag: None,
                id: s.parse().map_err(|_| err())?,
            }),
            Some((tag, id)) => {
                let is_tag = tag.len() == 12
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                if !is_tag {
                    return Err(err());
                }
                Ok(LandingAddr {
                    session_tag: Some(tag.to_owned()),
                    id: id.parse().map_err(|_| err())?,
                })
            }
        }
    }
}

impl TryFrom<String> for LandingAddr {
    type Error = ParseAddrError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<LandingAddr> for String {
    fn from(addr: LandingAddr) -> String {
        addr.to_string()
    }
}

/// The user's checkout as read at session start: a branch's symbolic ref, or a detached
/// `HEAD`'s commit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchState {
    Branch(String),
    Detached(GitSha),
    /// Private history. The identity records the root and any Git directories.
    /// An absent branch means the root had no repository.
    Folder {
        identity: String,
        unborn: Option<String>,
    },
}

/// How merged work lands in the user's tree (`--land`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandMode {
    Attended,
    InPlace,
    Hold,
}

/// What a landing writes into the user's tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingKind {
    /// One task's merge.
    Merge { task: TaskId, commit: GitSha },
    /// A `-p` run's end-of-run landing of the integration tip.
    Final { tip: GitSha, tasks: Vec<TaskId> },
    /// Undoes landing `of`. Its intent carries `landing: of`, and its files are the
    /// restores: `before` the landed `after`, `after` the original `before`.
    Revert {
        of: LandingId,
        tip_before: GitSha,
        superseding: GitSha,
    },
}

/// One file a landing changes. Each side is `(mode, object ID)`; `None` is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: PathBuf,
    pub before: Option<(u32, String)>,
    pub after: Option<(u32, String)>,
}

/// Why a landing is held. `landed_paths` are the paths already at `after`, which a later
/// revert restores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldReason {
    Flagged(Vec<Flag>),
    GateOverride,
    TreeMoved {
        paths: Vec<PathBuf>,
        #[serde(default)]
        landed_paths: Vec<PathBuf>,
    },
    WriteFailed {
        error: String,
        paths: Vec<PathBuf>,
        landed_paths: Vec<PathBuf>,
    },
    SnapshotFailed {
        reason: String,
    },
    BranchChanged {
        #[serde(default)]
        landed_paths: Vec<PathBuf>,
    },
    Requested,
    /// A merge reconcile finished or repaired, with its flags. `not_landed`: why the run
    /// that merged it did not land it, when the journal says (Task 19 re-review N2); absent
    /// in journals written before.
    Reconciled {
        flags: Vec<Flag>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_landed: Option<NotLanded>,
    },
}

/// Why a `-p` run ended without landing what it merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotLanded {
    /// The final gates failed twice (Ruling 54).
    FinalGatesFailed,
    /// The `Final` landing was refused before it was queued.
    FinalRefused,
    /// The run was interrupted (Ruling 64).
    Interrupted,
}

/// A journalled answer to an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub answer: RecordedAnswer,
    pub source: AnswerSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedAnswer {
    Yes,
    /// Yes, and a rule that answers the same prompt within `scope`.
    YesRule {
        scope: RecordedScope,
    },
    No {
        comment: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedScope {
    Task(TaskId),
    Session,
}

/// Who answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerSource {
    User,
    Reviewer,
    /// `--approve-exec-config`.
    UpFront,
    /// Nobody could answer: no one holds the approval channel, or the session has nobody to
    /// ask. Its `No` is not a refusal by anyone, so it never counts as a keyed denial.
    Unavailable,
}

/// Why a ChatGPT plan request stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanCause {
    SignInEnded,
    PlanLimit,
}

impl PlanCause {
    pub fn of(class: &ErrorClass) -> Option<Self> {
        match class {
            ErrorClass::SignInEnded => Some(Self::SignInEnded),
            ErrorClass::PlanLimit => Some(Self::PlanLimit),
            _ => None,
        }
    }
}

/// The person's answer when plan access stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAnswer {
    NotNow,
    TryAgain,
    UseKey,
}

/// The subagent file a task took as its role when it was claimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedRole {
    pub name: String,
    pub source: PathBuf,
    /// Covers the file's header and body. An attempt runs only on the same version.
    pub version: String,
    /// The model the role chose, resolved once. `None` for the sidekick in use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
}

/// One journal record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JournalEntry {
    /// A trusted session before it needs a private copy. SessionInit can follow later.
    ScoutInit {
        root: PathBuf,
        /// Captured before the first private request. Absent in old journals.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<BranchState>,
        policy_hashes: BTreeMap<PathBuf, String>,
    },
    /// Public details of a check. The redacted evidence itself belongs to the child session.
    ScoutChecked {
        task: TaskId,
        sources: Vec<crate::evidence::Observation>,
        dropped: usize,
        withdrawn: bool,
    },
    /// Counts only. A filename in a live folder can itself be sensitive.
    SnapshotProgress {
        entries: u64,
        bytes_read: u64,
    },
    /// A private operation failed its deferred checks. Scouting is unaffected.
    CopyUnavailable {
        reason: String,
    },
    SessionInit {
        repo: PathBuf,
        harness_repo: PathBuf,
        integration_ref: String,
        base: GitSha,
        branch: BranchState,
        attended: bool,
        land: LandMode,
        #[serde(default)]
        approve_exec_config: bool,
        policy_hashes: BTreeMap<PathBuf, String>,
    },
    HumanMessage {
        text: String,
    },
    Plan {
        entry: PlanEntry,
    },
    Snapshot {
        commit: GitSha,
        synced_tree: GitSha,
        ungated_commit: Option<GitSha>,
    },
    TaskClaimed {
        task: TaskId,
        envelope: TaskEnvelope,
        brief: TaskBrief,
        /// The task never runs without it: its limits hold for every attempt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<ClaimedRole>,
    },
    TaskMoved {
        task: TaskId,
        from: TaskState,
        to: TaskState,
        event: String,
        attempt: u8,
        /// Cumulative time on the step or takeover clock for `from`.
        /// Absent for unclocked states, synthetic moves and older journals.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed: Option<Duration>,
    },
    /// Passing edit withheld from the lead until review settles. A later
    /// TaskResult commits delivery, even if review failed or was interrupted.
    CriticPending {
        task: TaskId,
        attempt: u8,
        result: TaskResult,
        has_packet: bool,
        checks: String,
        notes: Vec<String>,
        error: Option<String>,
    },
    /// Measured clock at either boundary of an interruptible takeover
    /// review. A crash can leave only the pause on disk.
    TakeoverReview {
        step: StepId,
        elapsed: Duration,
        paused: bool,
    },
    TaskResult {
        task: TaskId,
        result: TaskResult,
    },
    StepSpend {
        step: StepId,
        usd: Decimal,
    },
    /// The actual increments, after applying the session and wall-clock caps.
    StepRaised {
        step: StepId,
        usd: Decimal,
        secs: u64,
    },
    /// `exec_key` is set only on merge-time approvals.
    Approval {
        task: Option<TaskId>,
        command: String,
        answer: ApprovalRecord,
        #[serde(default)]
        exec_key: Option<String>,
    },
    GateOverride {
        task: TaskId,
        reason: String,
        checks: BTreeMap<String, CheckOutcome>,
    },
    SampleDraw {
        task: TaskId,
        drawn: bool,
    },
    MergeIntent {
        task: TaskId,
        tip_before: GitSha,
        commit: GitSha,
        patch_id: String,
    },
    Merged {
        task: TaskId,
        commit: GitSha,
    },
    /// Journalled before gate run `n` starts.
    GateRun {
        n: u32,
        task: Option<TaskId>,
        commit: GitSha,
    },
    /// A pointer the supervisor made for the lead's ReadStored. Only a runtime
    /// header has an explicit null source. A missing label must never silently
    /// turn untrusted data into plain text.
    BlobLabelled {
        blob: crate::BlobRef,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        source: Option<String>,
    },
    /// `logs`: the run's logs, stored in the lead session as blobs labelled `gate_log`
    /// (Ruling 83); absent in journals written before Task 19.
    FinalGates {
        tip: GitSha,
        passed: bool,
        checks: BTreeMap<String, CheckOutcome>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        logs: Vec<crate::BlobRef>,
    },
    /// A `-p` sync that conflicted on `paths` and was skipped.
    SyncSkipped {
        paths: Vec<PathBuf>,
    },
    /// Journalled when a landing is enqueued, before any hold check.
    LandingQueued {
        landing: LandingId,
        kind: LandingKind,
    },
    /// Temps are written as `<stage>/<i>`, `i` the index in `files`.
    LandingIntent {
        landing: LandingId,
        kind: LandingKind,
        files: Vec<FileChange>,
        stage: PathBuf,
        stage_nonce: String,
        branch: BranchState,
    },
    /// `fallback`: the paths written without an atomic call. `stage_kept`: why the landing's
    /// stage is still in the tree, when it is.
    Landed {
        landing: LandingId,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fallback: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_kept: Option<String>,
        /// Gitlinks the user approved, which a landing cannot write: left out.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_landed: Vec<PathBuf>,
    },
    /// `stage_kept`: why the landing's stage is still in the tree, when it is and the reason
    /// has no error text to carry it (Ruling 85).
    LandingHeld {
        landing: LandingId,
        reason: HoldReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_kept: Option<String>,
    },
    /// `unrestored`: landed paths the revert could not restore; `error`: why, when a write
    /// failed rather than the tree moving; `stage_kept`: why the revert's stage is still in
    /// the tree, when it is.
    LandingReverted {
        landing: LandingId,
        superseding: GitSha,
        #[serde(default)]
        unrestored: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_kept: Option<String>,
    },
    /// A revert of `landing` stopped before it advanced the integration ref: its intent is
    /// abandoned and the landing is as it was before the revert.
    RevertAbandoned {
        landing: LandingId,
        reason: String,
    },
    /// The user approved held `landing` with these flags (and, with `requested`, a `--land
    /// hold` request): step 1 does not hold it on them again.
    LandingApproved {
        landing: LandingId,
        flags: Vec<Flag>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        requested: bool,
    },
    /// Before recovery writes anything to a session with open task clocks.
    /// The preceding record is the last evidence of work before the crash.
    ReconcileStarted,
    ProcessLeftover {
        task: Option<TaskId>,
        pid: i32,
        cmd: String,
        marked: bool,
    },
    Parked {
        task: TaskId,
        reason: String,
    },
    Reconciled {
        report: String,
    },
    SupervisorStopped {
        reason: String,
    },
    TaskRestarted {
        task: TaskId,
        new_task: TaskId,
        policy_hashes: BTreeMap<PathBuf, String>,
    },
    /// The base policy was rebuilt from changed policy files, found before a tool call, at a
    /// safe point or when a brief was admitted, and applies live from each session's next
    /// tool call (Ruling 87, amended 2026-11-13): later hash checks compare against these
    /// hashes.
    PolicyRebuilt {
        policy_hashes: BTreeMap<PathBuf, String>,
    },
    /// Task `task` was cancelled, and why: the lead's reason for `Delegate cancel`, or
    /// `interrupted` (Ruling 64). Journalled after its move to Cancelled.
    Cancelled {
        task: TaskId,
        reason: String,
    },
    /// A task's or gate run's marker file was made, with its identity (`TaskMark::id`):
    /// reconcile after a restart matches only this identity, never the file at the path
    /// (Ruling 73). Journalled before any process can hold it.
    /// `born`: the marker's birth time (or ctime) as seconds and nanoseconds, which tells it
    /// from a file made later at its path with the freed inode (PR #54). Absent in journals
    /// written before; reconcile then adopts no marker for it.
    /// `cgroup`: the directory of the mark's cgroup under `/sys/fs/cgroup`, where it has one
    /// (Ruling S26): reconcile kills its members and removes it. Absent without one, and in
    /// journals written before.
    MarkCreated {
        mark: String,
        dev: u64,
        ino: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        born: Option<(i64, u32)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cgroup: Option<String>,
    },
    /// Gate run `n` could not clean up after itself (its pin, its run or staging directory);
    /// reconcile removes what is left (Ruling 83). Kept apart from `Reconciled`, which only
    /// reconcile writes.
    GateCleanupFailed {
        n: u32,
        error: String,
    },
    /// The lead started a task on `step` against the router's advice (Ruling P13):
    /// `advice` is what the router said, `reason` the lead's. Journalled just before the
    /// task's `TaskClaimed`, and only when the task is claimed.
    RouterOverride {
        step: StepId,
        advice: String,
        reason: String,
    },
    /// The `-p` run's `Final` landing of `tip` over `tasks` was refused before anything was
    /// queued: the integration range holds a commit no recorded merge, sync or revert
    /// explains. Nothing lands; the run needs a person (Task 19).
    FinalRefused {
        tip: GitSha,
        tasks: Vec<TaskId>,
        reason: String,
    },
    /// The lead's permission mode by its settings name. Written for a switch
    /// (`/permissions` or Shift+Tab), an explicit launch flag or a stricter
    /// setting on resume, including when the lead runs without delegation.
    ModeChanged {
        mode: String,
    },
    /// Written once for a lead started without project settings and instructions.
    /// Sessions without this entry started with the folder's files.
    FolderFiles {
        loaded: bool,
    },
    /// A task, or the lead when there are no tasks, lost plan access.
    /// This stop applies only to the current run.
    PlanAccessStopped {
        cause: PlanCause,
        #[serde(default)]
        tasks: Vec<TaskId>,
    },
    /// A record of the choice. A resume never applies it.
    PlanAccessAnswer {
        cause: PlanCause,
        answer: PlanAnswer,
    },
}
