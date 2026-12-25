//! The merge queue (Task 17): one tokio task that merges accepted results into the
//! integration ref, one entry at a time.
//!
//! A task enters the queue on every move into Merge queue: `Accept`, `KeepSuperseded`,
//! Takeover gates passing (`finish_takeover`) and an override of a merge-gate failure. For each
//! entry, in order:
//!
//! 0. the flags are computed again, and a flag error fails closed; if they name executable
//!    config, the merge-time approval (Rulings 53, 68 and 70) decides whether it goes on;
//! 1. the result is rebased onto the tip in the bare harness repo (`three_way`);
//! 2. it is committed on the tip as the harness identity, with a one-line subject and the
//!    `Fusor-Task` and `Fusor-Patch-Id` trailers;
//! 3. a patch ID other than the reviewed one sends the task back to Review (Ruling 37);
//!    otherwise a change to an approved file needs a new answer before the gates run;
//! 4. the merged-tree gates (Ruling 19) run against a baseline at the tip;
//! 5. the step's status is read from the plan again, with "built on" (Ruling 52);
//! 6. `MergeIntent` is journalled and the integration ref advanced from the tip, which a
//!    moved ref restarts from step 1;
//! 7. `Merged` is journalled, the task's directory deleted, its pin dropped, and the merge,
//!    with its flags recomputed over the merged diff, handed to landing (Task 18).
//!
//! Before `MergeIntent` an entry stops at every step if its task has left Merge queue (a
//! cancel, a restart or a supersede); its gate run is killed by its mark through the task's
//! cancel token and a pending approval is dropped. Once `MergeIntent` is journalled the merge
//! finishes: a cancel or restart waits for it ([`Supervisor::when_not_committing`]).
//!
//! [`MergeQueue::finish_pending`] runs the same steps for reconcile over an ended session's
//! journal, with no model call and no approver (Rulings 38 and 70).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fusor_agent::approval::{MergeCause, MergeDetails, MergeDiff, MergeFile};
use fusor_agent::{Answer, ApprovalDetails, ApprovalRequest, Asker, LeadEvent};
use fusor_git::merge::{self, MergeOutcome};
use fusor_git::task_fs::{self, create_private_dir};
use fusor_git::{CheckoutFactory, GitError, HarnessRepo, TasksRoot, UserRepo, diff};
use fusor_protocol::AskClass;
use fusor_protocol::journal::{
    AnswerSource, ApprovalRecord, FileChange, JournalEntry, RecordedAnswer,
};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{
    AcceptanceCommand, CheckOutcome, ClaimedStatus, Flag, GitSha, SidekickReport, Status, StepId,
    TaskBrief, TaskEnvelope, TaskId, TaskState,
};
use fusor_store::{LiveLock, SessionStore};
use fusor_tools::Exec;
use fusor_tools::reap::Reaped;
use tokio_util::sync::CancellationToken;

use crate::events::{self, Item};
use crate::flags::{self, ExecFiles, needs_merge_approval};
use crate::gates::{
    Baseline, GateMode, GateReport, GateRun, GateSet, GateVerdict, LogSink, Unreaped, gate_commit,
    run_gates,
};
use crate::limits::Limits;
use crate::machine::Event;
use crate::packet;
use crate::supervisor::{
    Extra, HeaderExtra, ReapSite, State, StoredLog, Supervisor, blocking, lock, reap_entries,
};

/// Tries of steps 1 to 6 when the integration ref keeps moving under the merge.
const ADVANCE_TRIES: usize = 5;

/// The most characters of a goal a merge commit's subject holds.
const GOAL_CHARS: usize = 200;

/// How long a cancel or restart waits for a merge of its task to stop.
pub(crate) const MERGE_WAIT: Duration = Duration::from_secs(60);

/// A merge the queue finished, handed to landing (Task 18), or returned by
/// [`MergeQueue::finish_pending`] for Task 19 to record as a Held landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedEntry {
    pub task: TaskId,
    pub commit: GitSha,
    pub tip_before: GitSha,
    pub patch_id: String,
    /// The flags of the merged diff, computed again at merge time over the task's own
    /// (`SelfReviewed`, `Ungated`, the capture's), with `GateOverride` and `BuiltOnSuperseded`
    /// when they apply. Never empty because a computation failed: that fails the merge.
    pub flags: Vec<Flag>,
    /// Those of `flags` that hold an attended landing ([`holds`]).
    pub holds: Vec<Flag>,
}

/// What reconcile's [`MergeQueue::finish_pending`] runs with: what step 4's gates need, the
/// user's repo for its program paths, and the tasks root the task directories are under.
pub struct QueueDeps {
    pub store: Arc<SessionStore>,
    pub harness: Arc<HarnessRepo>,
    pub exec: Arc<dyn Exec>,
    pub checkouts: Arc<dyn CheckoutFactory>,
    pub limits: Limits,
    pub tasks: TasksRoot,
    pub user: UserRepo,
    /// The environment gate environments are built from (Ruling 66).
    pub parent_env: BTreeMap<String, String>,
    /// `sidekick.keepRemoteCredentials` (Ruling 16).
    pub keep_remote: bool,
    /// The run's secret scanner: gate logs and the journal's free text are redacted with it
    /// (Ruling S10).
    pub scanner: Arc<fusor_secrets::Scanner>,
    /// Runs on each gate run's reap result before it is journalled, for tests: it can add
    /// an unreadable process no test can make for real. `None` outside tests.
    #[doc(hidden)]
    pub gate_reap_for_tests: Option<GateReapHook>,
}

/// A test hook over a gate run's reap result ([`QueueDeps::gate_reap_for_tests`]).
pub type GateReapHook = Arc<dyn Fn(&mut Unreaped) + Send + Sync>;

/// The merge queue's reconcile entry point; the live queue is the supervisor's.
pub struct MergeQueue;

/// The queue's state, kept in the supervisor's [`State`].
#[derive(Default)]
pub(crate) struct QueueState {
    /// Entries waiting, in order.
    pub entries: VecDeque<TaskId>,
    /// The entry being merged.
    pub merging: Option<TaskId>,
    /// The identity of that entry ([`crate::task::Task::queue_entry`]).
    pub merging_entry: u64,
    /// The last entry identity given out.
    pub last_entry: u64,
    /// Whether that merge has journalled `MergeIntent`, so it finishes whatever happens.
    pub committing: bool,
    /// Every merge of the session, in order.
    pub merges: Vec<MergeRecord>,
    /// Every keyed merge-time answer journalled, in order (Ruling 70).
    pub answers: Vec<KeyedAnswer>,
    /// Merges handed to landing.
    pub for_landing: Vec<MergedEntry>,
    /// Whether the queue is held, for tests.
    pub held: bool,
}

impl QueueState {
    /// A session can alternate between versions. Journal order decides across both keys.
    fn latest(&self, task: TaskId, key: &str, files: &ExecFiles) -> Option<&KeyedAnswer> {
        let mut legacy = None;
        self.answers.iter().rev().find(|a| {
            a.task == task
                && (a.key == key || &a.key == legacy.get_or_insert_with(|| files.legacy_key()))
        })
    }

    /// An old key can still prove a refusal, but never a yes.
    fn answer(&self, task: TaskId, key: &str, files: &ExecFiles) -> Option<bool> {
        self.latest(task, key, files)
            .filter(|a| !a.yes || a.key == key)
            .map(|a| a.yes)
    }

    /// Whether the last answer about these files, in either form, was a yes.
    pub(crate) fn said_yes(&self, task: TaskId, files: &ExecFiles) -> bool {
        self.latest(task, &files.key(), files)
            .is_some_and(|a| a.yes)
    }

    pub(crate) fn legacy_yes(&self, task: TaskId, files: &ExecFiles) -> bool {
        let key = files.key();
        self.latest(task, &key, files)
            .is_some_and(|a| a.yes && a.key != key)
    }
}

/// A legacy yes supplies the old preview, but every path still needs confirmation.
#[derive(Default)]
struct PreviousApproval {
    files: ExecFiles,
    legacy: bool,
}

/// One merge of the session.
#[derive(Debug, Clone)]
pub(crate) struct MergeRecord {
    pub step: StepId,
    pub commit: GitSha,
    pub acceptance: Vec<AcceptanceCommand>,
}

/// A journalled merge-time answer with its key (Ruling 70). An `Unavailable` No is never one.
#[derive(Debug, Clone)]
pub(crate) struct KeyedAnswer {
    pub task: TaskId,
    pub key: String,
    pub yes: bool,
}

/// The flags that hold an attended landing (Ruling 28, with `CrossDevice` from Task 4), plus
/// `Submodule`: a gitlink is filtered before landing (Task 18), so it is never landed
/// silently; and `SecretContent` (Ruling S11), so a secret never lands without a person.
pub fn holds(flags: &[Flag]) -> Vec<Flag> {
    flags
        .iter()
        .filter(|f| {
            matches!(
                f,
                Flag::ProtectedPath { .. }
                    | Flag::InTreeProgram { .. }
                    | Flag::RemovedTest { .. }
                    | Flag::GateOverride
                    | Flag::Symlink { .. }
                    | Flag::ModeChange { .. }
                    | Flag::Filtered { .. }
                    | Flag::CrossDevice { .. }
                    | Flag::Submodule { .. }
                    | Flag::SecretContent { .. }
            )
        })
        .cloned()
        .collect()
}

/// `goal` as one line of at most [`GOAL_CHARS`] characters: every control character and
/// Unicode line or paragraph separator becomes a space, and runs of white space become one,
/// so lead text can add no line, and so no trailer, to a commit message.
pub fn one_line(goal: &str) -> String {
    let spaced: String = goal
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{85}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= GOAL_CHARS {
        return line;
    }
    let cut: String = line.chars().take(GOAL_CHARS - 3).collect();
    format!("{}...", cut.trim_end())
}

/// A merge commit's message: `fusor: <task> <goal>`, then the trailers.
pub(crate) fn commit_message(session: &str, task: TaskId, goal: &str, patch_id: &str) -> String {
    format!(
        "fusor: {task} {}\n\nFusor-Task: {session}/{task}\nFusor-Patch-Id: {patch_id}\n",
        one_line(goal)
    )
}

/// `Submodule` for each gitlink a change adds or changes.
pub(crate) fn gitlink_flags(changes: &[fusor_protocol::journal::FileChange]) -> Vec<Flag> {
    changes
        .iter()
        .filter(|c| c.after.as_ref().is_some_and(|(m, _)| *m == 0o160000))
        .map(|c| Flag::Submodule {
            path: c.path.clone(),
        })
        .collect()
}

/// The index of the last plan entry that superseded or retracted `step`.
fn supersede_at(plan: &[PlanEntry], step: StepId) -> Option<usize> {
    plan.iter().rposition(|e| match e {
        PlanEntry::Supersede { step: s, .. } | PlanEntry::Retract { step: s, .. } => *s == step,
        PlanEntry::Add { .. } => false,
    })
}

/// Whether `step` is superseded or retracted with no `keep_superseded` after that entry
/// (`kept_at`, the plan's length when the task was kept) (Ruling 52).
pub(crate) fn blocked(plan: &[PlanEntry], step: StepId, kept_at: Option<usize>) -> bool {
    supersede_at(plan, step).is_some_and(|at| kept_at.is_none_or(|k| k <= at))
}

/// The merged-tree gate set (Ruling 19): this task's acceptance commands, which must pass,
/// then those of every task merged before it, judged against their outcome at the tip.
pub(crate) fn merge_gate_set(brief: &TaskBrief, merges: &[MergeRecord]) -> GateSet {
    GateSet::new(
        brief.acceptance.clone(),
        merges
            .iter()
            .flat_map(|m| m.acceptance.iter().cloned())
            .collect(),
    )
}

/// The verdict of a merged-tree compare run: as the gates judge it, with each command in
/// `overridden` (a `GateOverride` for this attempt, Task 10) counted as passing.
pub(crate) fn merge_verdict(
    set: &GateSet,
    baseline: &Baseline,
    checks: &BTreeMap<String, CheckOutcome>,
    overridden: &BTreeSet<String>,
) -> GateVerdict {
    let (mut fail, mut retry) = (false, false);
    let failed =
        |o: Option<CheckOutcome>| matches!(o, Some(CheckOutcome::Fail | CheckOutcome::Timeout));
    let commands = set
        .acceptance
        .iter()
        .map(|c| (c, true))
        .chain(set.standard.iter().map(|c| (c, false)));
    for (c, acceptance) in commands {
        if overridden.contains(&c.command) {
            continue;
        }
        let outcome = checks
            .get(&c.command)
            .copied()
            .unwrap_or(CheckOutcome::Infra);
        // An earlier task's command that already failed at the tip is no new failure.
        if !acceptance
            && failed(Some(outcome))
            && failed(baseline.outcomes.get(&c.command).copied())
        {
            continue;
        }
        match outcome {
            CheckOutcome::Pass => {}
            CheckOutcome::Fail => fail = true,
            CheckOutcome::Flaky | CheckOutcome::Timeout | CheckOutcome::Infra => retry = true,
        }
    }
    if fail {
        GateVerdict::Fail
    } else if retry {
        GateVerdict::Retry
    } else {
        GateVerdict::Pass
    }
}

/// A merged-tree baseline run's verdict with each command in `overridden` counted as
/// passing: `Retry` only for an `Infra` check not overridden. When only overridden checks
/// were `Infra`, `baseline` is filled from the others, as a clean baseline run fills it, so
/// an override given after a MergeFlaky at the tip lets the merge go on (PR #47).
pub(crate) fn baseline_verdict(
    r: &GateReport,
    baseline: &mut Baseline,
    overridden: &BTreeSet<String>,
) -> GateVerdict {
    if r.verdict != GateVerdict::Retry {
        return r.verdict;
    }
    if r.checks
        .iter()
        .any(|(c, o)| *o == CheckOutcome::Infra && !overridden.contains(c))
    {
        return GateVerdict::Retry;
    }
    baseline.outcomes.extend(
        r.checks
            .iter()
            .filter(|(c, _)| !overridden.contains(*c))
            .map(|(c, o)| (c.clone(), *o)),
    );
    GateVerdict::Pass
}

/// What steps 1 to 3 made.
enum Rebased {
    /// The rebased commit on `tip` and its patch ID.
    Clean {
        commit: GitSha,
        patch_id: String,
    },
    Conflict(Vec<PathBuf>),
}

/// Steps 1 and 2: rebases `from..head` onto `tip` and commits it with `tip` as its parent.
fn rebase(
    h: &HarnessRepo,
    from: &GitSha,
    tip: &GitSha,
    head: &GitSha,
    message: impl FnOnce(&str) -> String,
) -> Result<Rebased, GitError> {
    let tree = match merge::three_way(h, from, tip, head)? {
        MergeOutcome::Clean { tree } => tree,
        MergeOutcome::Conflict { paths } => return Ok(Rebased::Conflict(paths)),
    };
    let patch_id = diff::patch_id(h, tip, &tree)?;
    let commit = merge::commit(h, &tree, std::slice::from_ref(tip), &message(&patch_id))?;
    Ok(Rebased::Clean { commit, patch_id })
}

/// The flags of `from..to` over `seed` (Ruling 28's set and the rest), with gitlinks, and
/// `Filtered` for each changed path whose attributes at `to` convert content (`check-attr
/// --source=<to>` with the work tree's attributes copy, Ruling 48): a filter another merged
/// task brought in applies to this task's paths only in the merged tree.
pub(crate) fn flags_between(
    h: &HarnessRepo,
    user: &UserRepo,
    from: &GitSha,
    to: &GitSha,
    brief: &TaskBrief,
    seed: Vec<Flag>,
    limits: &Limits,
) -> Result<(Vec<Flag>, Vec<FileChange>), String> {
    let changes = diff::changes(h, from, to).map_err(|e| e.to_string())?;
    let programs = user.program_paths().map_err(|e| e.to_string())?;
    let read = |sha: &str| GitSha::parse(sha).ok().and_then(|s| h.read_blob(&s).ok());
    let mut f = flags::compute(&changes, brief, &programs, seed, &read, limits);
    let present: Vec<PathBuf> = changes
        .iter()
        .filter(|c| c.after.is_some())
        .map(|c| c.path.clone())
        .collect();
    let converted = h
        .conversion_attrs(user, &present, to)
        .map_err(|e| e.to_string())?;
    let extra = gitlink_flags(&changes).into_iter().chain(
        converted
            .into_iter()
            .map(|(path, attr)| Flag::Filtered { path, attr }),
    );
    for g in extra {
        let filtered_already = matches!(&g, Flag::Filtered { path, .. }
            if f.iter().any(|x| matches!(x, Flag::Filtered { path: p, .. } if p == path)));
        if !f.contains(&g) && !filtered_already {
            f.push(g);
        }
    }
    Ok((f, changes))
}

/// The steps of the merges recorded in the session that are ancestors of `base`: those the
/// result is built on (Ruling 52).
fn built_on(
    h: &HarnessRepo,
    merges: &[MergeRecord],
    base: &GitSha,
) -> Result<Vec<StepId>, GitError> {
    let mut steps = Vec::new();
    for m in merges {
        if h.is_ancestor(&m.commit, base)? && !steps.contains(&m.step) {
            steps.push(m.step);
        }
    }
    Ok(steps)
}

/// `paths`, one per line, for an envelope.
fn path_lines(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| format!("{}\n", p.display())).collect()
}

fn approval_command(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn up_front_answer() -> ApprovalRecord {
    ApprovalRecord {
        answer: RecordedAnswer::Yes,
        source: AnswerSource::UpFront,
    }
}

/// Use the merge's modes and blobs. A mode-only recheck compares the proposed
/// text with the approved result, since the merge itself has no text diff.
/// A failed preview still carries every listed path and the flags that made us ask.
async fn merge_files(
    h: Arc<HarnessRepo>,
    paths: &[PathBuf],
    flags: &[Flag],
    changes: Vec<FileChange>,
    approved: Option<&ExecFiles>,
    mut budget: u64,
) -> (Vec<MergeFile>, Vec<String>) {
    let withheld = diff::withheld(flags);
    // A rebase can move a marked approved blob to a new name.
    let withheld_blobs: BTreeSet<_> = withheld
        .keys()
        .filter_map(|path| approved?.result(path).map(|(_, id)| id))
        .collect();
    let mut causes = BTreeMap::<_, Vec<_>>::new();
    for (path, cause) in flags.iter().filter_map(flags::merge_cause) {
        let list = causes.entry(path).or_default();
        if !list.contains(&cause) {
            list.push(cause);
        }
    }
    let mut changes: BTreeMap<_, _> = changes.into_iter().map(|c| (c.path.clone(), c)).collect();
    let mut files = Vec::with_capacity(paths.len());
    let mut pending = Vec::new();
    for path in paths {
        let mut file = MergeFile {
            path: path.display().to_string(),
            causes: causes.remove(path).unwrap_or_default(),
            before_mode: None,
            after_mode: None,
            diff: MergeDiff::Unavailable,
        };
        if let Some(mut change) = changes.remove(path) {
            file.before_mode = change.before.as_ref().map(|(mode, _)| *mode);
            file.after_mode = change.after.as_ref().map(|(mode, _)| *mode);
            if withheld.contains_key(path.as_path())
                || change
                    .before
                    .iter()
                    .chain(&change.after)
                    .any(|(_, id)| withheld_blobs.contains(id))
            {
                file.diff = MergeDiff::Withheld;
            } else {
                let recheck = approved.is_some()
                    && matches!((&change.before, &change.after),
                        (Some((0o100644, a)), Some((0o100755, b)))
                        | (Some((0o100755, a)), Some((0o100644, b))) if a == b);
                if recheck {
                    change.before = approved.and_then(|files| files.result(path)).cloned();
                }
                pending.push((files.len(), change, recheck));
            }
        }
        files.push(file);
    }
    if let Some(previews) = blocking(move || {
        pending
            .into_iter()
            .filter_map(|(i, mut change, recheck)| {
                let mut diff = read_merge_diff(&h, &change, &mut budget, recheck);
                if recheck && diff.is_none() {
                    // The approved blob may no longer exist. Show the proposed text alone.
                    change.before = None;
                    diff = read_merge_diff(&h, &change, &mut budget, true);
                }
                diff.map(|diff| (i, diff))
            })
            .collect::<Vec<_>>()
    })
    .await
    {
        for (i, (diff, comparison)) in previews {
            files[i].diff = diff;
            files[i].causes.extend(comparison);
        }
    }
    let others = changes
        .into_keys()
        .map(|p| p.display().to_string())
        .collect();
    (files, others)
}

/// Read neither side until both fit in the remaining budget. A missing object,
/// a non-blob (a submodule) or an unreadable exclusion list gives no preview.
fn read_merge_diff(
    h: &HarnessRepo,
    change: &FileChange,
    budget: &mut u64,
    recheck: bool,
) -> Option<(MergeDiff, Option<MergeCause>)> {
    if h.excluded(&change.path).ok()? {
        return Some((MergeDiff::Withheld, None));
    }
    let sides = [&change.before, &change.after];
    let ids = sides
        .into_iter()
        .flatten()
        .map(|(_, sha)| GitSha::parse(sha))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let ids: Vec<_> = ids.iter().collect();
    let bytes = h
        .blob_sizes(&ids)
        .ok()?
        .into_iter()
        .try_fold(0u64, u64::checked_add)?;
    if bytes > *budget {
        return Some((MergeDiff::TooLarge, None));
    }
    let mut blobs = h.read_blobs(&ids).ok()?.into_iter();
    *budget -= bytes;
    let [before, after] = sides.map(|side| {
        if side.is_none() {
            return Some(String::new());
        }
        let bytes = blobs.next()?;
        String::from_utf8(bytes).ok().filter(|s| !s.contains('\0'))
    });
    // An empty approved file is still a real comparison.
    let comparison = recheck.then_some(MergeCause::PermissionsOnly {
        approved_text: change.before.is_some() && before.is_some(),
    });
    let diff = match (before, after) {
        (Some(before), Some(after)) => MergeDiff::Text { before, after },
        (None, Some(after)) if recheck => MergeDiff::Text {
            before: String::new(),
            after,
        },
        _ => return Some((MergeDiff::Binary, None)),
    };
    Some((diff, comparison))
}

/// An entry as the queue reads it from its task.
struct Entry {
    step: StepId,
    brief: TaskBrief,
    /// The reviewed range: the task's base and head, or after a changed patch ID the tip it
    /// was rebased onto and the rebased commit.
    from: GitSha,
    head: Option<GitSha>,
    flags: Vec<Flag>,
    overridden: BTreeSet<String>,
    token: CancellationToken,
}

/// What step 4 decided.
enum Gated {
    Pass {
        checks: BTreeMap<String, CheckOutcome>,
        order: Vec<String>,
        logs: Vec<StoredLog>,
    },
    /// The task moved on, or the run was cancelled.
    Stop,
}

/// What steps 5 and 6 decided.
enum Intent {
    /// `MergeIntent` is journalled; the steps the result is built on that are superseded
    /// (kept).
    Go(Vec<StepId>),
    Stop,
}

impl Drop for Supervisor {
    /// Wakes the queue's task, idle on its wake, so it sees the supervisor gone and ends.
    fn drop(&mut self) {
        self.queue_wake.notify_one();
    }
}

impl Supervisor {
    // ---- the live queue ----

    /// Starts the queue's one tokio task. It runs outside every driver's scope, so no
    /// task's driver generation judges its moves (review N1). It holds the supervisor only
    /// weakly, and ends once the supervisor is dropped (its `Drop` wakes it).
    pub(crate) fn spawn_queue(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let wake = self.queue_wake.clone();
        tokio::spawn(async move {
            loop {
                let next = match weak.upgrade() {
                    Some(sup) => sup.next_entry(),
                    None => return,
                };
                match next {
                    Some(id) => {
                        let Some(sup) = weak.upgrade() else { return };
                        sup.merge_entry(id).await;
                        sup.entry_done();
                    }
                    None => wake.notified().await,
                }
            }
        });
    }

    /// Puts `task`, which has just entered Merge queue, at the end of the queue, with every
    /// entry that waits for an answer nobody could give (they ask again now), and wakes it.
    pub(crate) fn enqueue_locked(&self, st: &mut State, task: TaskId) {
        st.queue.last_entry += 1;
        let entry = st.queue.last_entry;
        if let Some(t) = st.tasks.get_mut(&task) {
            t.queue_entry = Some(entry);
            t.entry_cancel = Some(t.cancel.child_token());
        }
        st.queue.entries.push_back(task);
        Self::requeue_deferred_locked(st);
        self.queue_wake.notify_one();
    }

    /// Puts every entry that waits for an answer nobody could give back at the end of the
    /// queue, to ask again; `true` if there was one.
    fn requeue_deferred_locked(st: &mut State) -> bool {
        let deferred: Vec<TaskId> = st
            .tasks
            .values()
            .filter(|t| t.merge_deferred && t.state == TaskState::MergeQueue)
            .map(|t| t.id)
            .collect();
        for id in &deferred {
            if let Some(t) = st.tasks.get_mut(id) {
                t.merge_deferred = false;
            }
            if !st.queue.entries.contains(id) {
                st.queue.entries.push_back(*id);
            }
        }
        !deferred.is_empty()
    }

    /// The lead's tool call: every deferred entry asks again (Ruling 70). The lead's own
    /// calls bound how often, so an approver that can never answer gives no loop, and a
    /// lone deferred entry does not wait for another to enter the queue.
    pub(crate) fn reask_deferred(&self) {
        let mut st = lock(&self.state);
        if Self::requeue_deferred_locked(&mut st) {
            self.queue_wake.notify_one();
        }
    }

    /// Withdraws `task`'s entry, which has left Merge queue.
    pub(crate) fn withdraw_locked(st: &mut State, task: TaskId) {
        st.queue.entries.retain(|x| *x != task);
        if let Some(t) = st.tasks.get_mut(&task) {
            t.merge_deferred = false;
            t.queue_entry = None;
            // A run of this entry stops waiting at once: its ask is dropped, and its gate run
            // is killed by its mark and reaped.
            if let Some(c) = t.entry_cancel.take() {
                c.cancel();
            }
        }
    }

    /// The next entry whose task is still in Merge queue, marked as merging.
    fn next_entry(&self) -> Option<TaskId> {
        let mut st = lock(&self.state);
        if st.queue.held || st.stopped.is_some() {
            return None;
        }
        while let Some(id) = st.queue.entries.pop_front() {
            let entry = st
                .tasks
                .get(&id)
                .filter(|t| t.state == TaskState::MergeQueue)
                .and_then(|t| t.queue_entry);
            if let Some(entry) = entry {
                st.queue.merging = Some(id);
                st.queue.merging_entry = entry;
                st.queue.committing = false;
                return Some(id);
            }
        }
        None
    }

    /// The entry being merged is done with, whatever happened to it.
    fn entry_done(&self) {
        {
            let mut st = lock(&self.state);
            st.queue.merging = None;
            st.queue.committing = false;
        }
        self.notify.notify_waiters();
    }

    /// Runs `f` under the state lock once no merge of `task` is past its `MergeIntent`: a
    /// cancel or restart waits for such a merge to finish rather than cut it short.
    pub(crate) async fn when_not_committing<T>(
        &self,
        task: TaskId,
        f: impl FnOnce(&mut State) -> T,
    ) -> T {
        let mut f = Some(f);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut st = lock(&self.state);
                if !(st.queue.merging == Some(task) && st.queue.committing)
                    && let Some(f) = f.take()
                {
                    return f(&mut st);
                }
            }
            notified.await;
        }
    }

    /// Waits until no merge of `task` runs: one that saw the task leave Merge queue stops at
    /// its next step, and its gate run is killed through the task's cancel token. `false` if
    /// it is still running after [`MERGE_WAIT`] (or the wait a test set).
    pub(crate) async fn wait_merge_end(&self, task: TaskId) -> bool {
        let end = tokio::time::Instant::now() + *lock(&self.merge_wait);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock(&self.state).queue.merging != Some(task) {
                return true;
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(end) => return false,
            }
        }
    }

    /// Holds the queue (`true`) or lets it run, for tests.
    #[doc(hidden)]
    pub fn hold_queue_for_tests(&self, held: bool) {
        lock(&self.state).queue.held = held;
        if !held {
            self.queue_wake.notify_one();
        }
    }

    /// The task being merged, if any, for tests.
    #[doc(hidden)]
    pub fn merging_for_tests(&self) -> Option<TaskId> {
        lock(&self.state).queue.merging
    }

    /// Clears a task's acceptance commands, standing in for a brief with no gate to run (an
    /// Edit brief needs one to be admitted), for tests of the `Ungated` path.
    #[doc(hidden)]
    pub fn clear_acceptance_for_tests(&self, task: TaskId) {
        if let Some(t) = lock(&self.state).tasks.get_mut(&task) {
            t.brief.acceptance.clear();
        }
    }

    /// Runs `hook` after an entry's `MergeIntent` and before its advance, for tests.
    #[doc(hidden)]
    pub fn set_before_advance(&self, hook: crate::supervisor::IdleHook) {
        *lock(&self.before_advance) = Some(hook);
    }

    /// Runs `hook` as the queue starts an entry, before it reads the entry and whatever the
    /// task's cancel token says, for tests.
    #[doc(hidden)]
    pub fn set_merge_start(&self, hook: crate::supervisor::IdleHook) {
        *lock(&self.merge_start) = Some(hook);
    }

    /// Runs `hook` between an entry's merged-tree gates and its `MergeIntent`, for tests.
    #[doc(hidden)]
    pub fn set_before_intent(&self, hook: crate::supervisor::IdleHook) {
        *lock(&self.before_intent) = Some(hook);
    }

    /// Makes the flags over the merged change (not step 0's) fail with `error`, for tests.
    #[doc(hidden)]
    pub fn set_merge_flags_fault(&self, error: Option<String>) {
        *lock(&self.merge_flags_fault) = error;
    }

    /// Cancels `task` straight through the machine, past every check a cancel makes (a
    /// stand-in for any move that breaks the queue's invariants), for tests.
    #[doc(hidden)]
    pub fn cancel_unchecked_for_tests(&self, task: TaskId) {
        let mut st = lock(&self.state);
        let _ = self.move_locked(&mut st, task, Event::Cancel);
    }

    /// The notify that wakes the merge queue's task, for tests.
    #[doc(hidden)]
    pub fn queue_wake_for_tests(&self) -> Arc<tokio::sync::Notify> {
        self.queue_wake.clone()
    }

    /// Runs `hook` between a merge's move to Merged and its event to the lead, for tests.
    #[doc(hidden)]
    pub fn set_before_merged_event(&self, hook: crate::supervisor::IdleHook) {
        *lock(&self.before_merged_event) = Some(hook);
    }

    /// Sets how long a restart or cancel waits for a merge of its task to stop, for tests.
    #[doc(hidden)]
    pub fn set_merge_wait_for_tests(&self, wait: Duration) {
        *lock(&self.merge_wait) = wait;
    }

    /// The merges handed to landing so far, in order (Task 18 takes them).
    pub fn merged_for_landing(&self) -> Vec<MergedEntry> {
        lock(&self.state).queue.for_landing.clone()
    }

    /// The entry of task `id`, if it is in Merge queue.
    fn entry(&self, id: TaskId) -> Option<Entry> {
        let st = lock(&self.state);
        let t = st.tasks.get(&id)?;
        if t.state != TaskState::MergeQueue {
            return None;
        }
        let (from, head) = match &t.reviewed {
            Some((from, head)) => (from.clone(), Some(head.clone())),
            None => (t.envelope.base_sha.clone()?, t.head.clone()),
        };
        let overridden = match &t.overridden {
            Some((attempt, cmds)) if *attempt == t.counters.attempt => cmds.clone(),
            _ => BTreeSet::new(),
        };
        Some(Entry {
            step: t.step,
            brief: t.brief.clone(),
            from,
            head,
            flags: t.flags.clone(),
            overridden,
            token: t.entry_cancel.clone().unwrap_or_else(|| t.cancel.clone()),
        })
    }

    /// Whether the entry being merged is still task `id`'s entry: the task has not left
    /// Merge queue since the run began, nor left and come back as a new entry, and is not
    /// cancelled. A run whose entry is gone writes nothing to the task.
    fn current_locked(st: &State, id: TaskId) -> bool {
        st.queue.merging == Some(id)
            && st.tasks.get(&id).is_some_and(|t| {
                t.state == TaskState::MergeQueue
                    && t.queue_entry == Some(st.queue.merging_entry)
                    && !t.cancel.is_cancelled()
            })
    }

    /// Whether task `id`'s entry is still the one being merged ([`Self::current_locked`]).
    fn still_queued(&self, id: TaskId) -> bool {
        Self::current_locked(&lock(&self.state), id)
    }

    /// Steps 0 to 7 for task `id`.
    async fn merge_entry(self: &Arc<Self>, id: TaskId) {
        let hook = lock(&self.merge_start).as_ref().map(|h| h(id));
        if let Some(h) = hook {
            h.await;
        }
        let Some(e) = self.entry(id) else { return };
        let Some(head) = e.head.clone() else {
            self.merge_failed(
                id,
                Event::MergeFlaky,
                "it has no captured work",
                Vec::new(),
                "",
            )
            .await;
            return;
        };
        // Step 0, over flags computed again now: a flag error fails closed, and nothing
        // merges unflagged.
        let flags = match self
            .compute_flags(&e.from, &head, &e.brief, e.flags.clone())
            .await
        {
            Ok(f) => f,
            Err(err) => {
                self.merge_failed(
                    id,
                    Event::MergeFlaky,
                    "its flags could not be computed",
                    vec![error_item(&err)],
                    "",
                )
                .await;
                return;
            }
        };
        let paths = needs_merge_approval(&flags);
        let Some(mut approved) = self.reviewed_approval(id, &e, &head, &flags, &paths).await else {
            return;
        };
        let (h, from, hd) = (self.private().harness.clone(), e.from.clone(), head.clone());
        let reviewed = match blocking(move || diff::patch_id(&h, &from, &hd)).await {
            Some(Ok(p)) => p,
            other => {
                let err = other.map_or("the task panicked".into(), |r| {
                    r.err().map(|e| e.to_string()).unwrap_or_default()
                });
                self.merge_failed(
                    id,
                    Event::MergeFlaky,
                    "the reviewed patch ID could not be computed",
                    vec![error_item(&err)],
                    "",
                )
                .await;
                return;
            }
        };
        for _ in 0..ADVANCE_TRIES {
            if !self.still_queued(id) {
                return;
            }
            let Ok(tip) = self.tip() else {
                self.merge_failed(
                    id,
                    Event::MergeFlaky,
                    "the integration branch cannot be read",
                    Vec::new(),
                    "",
                )
                .await;
                return;
            };
            // Steps 1 and 2.
            let (h, from, t2, hd) = (
                self.private().harness.clone(),
                e.from.clone(),
                tip.clone(),
                head.clone(),
            );
            let (session, goal) = (self.session.clone(), e.brief.goal.clone());
            let rebased = blocking(move || {
                rebase(&h, &from, &t2, &hd, |pid| {
                    commit_message(&session, id, &goal, pid)
                })
            })
            .await;
            let (commit, patch_id) = match rebased {
                Some(Ok(Rebased::Clean { commit, patch_id })) => (commit, patch_id),
                Some(Ok(Rebased::Conflict(paths))) => {
                    let item = Item {
                        source: "paths",
                        field: "conflicts",
                        body: path_lines(&paths),
                        limit: events::PATHS_CHARS,
                    };
                    self.merge_failed(
                        id,
                        Event::MergeConflict,
                        &format!(
                            "rebasing it onto the integration branch conflicted on {} paths, \
                             listed below",
                            paths.len()
                        ),
                        vec![item],
                        "",
                    )
                    .await;
                    return;
                }
                other => {
                    let err = other.map_or("the task panicked".into(), |r| {
                        r.err().map(|e| e.to_string()).unwrap_or_default()
                    });
                    self.merge_failed(
                        id,
                        Event::MergeFlaky,
                        "the rebase failed",
                        vec![error_item(&err)],
                        "",
                    )
                    .await;
                    return;
                }
            };
            // Step 3.
            if patch_id != reviewed {
                self.patch_changed(id, &e, &tip, &commit, flags.clone())
                    .await;
                return;
            }
            // The merged diff's own flags: what lands is judged on these.
            let (merged_flags, changes) = match self
                .merge_flags(&tip, &commit, &e.brief, flags.clone())
                .await
            {
                Ok(f) => f,
                Err(err) => {
                    self.merge_failed(
                        id,
                        Event::MergeFlaky,
                        "the merged change's flags could not be computed",
                        vec![error_item(&err)],
                        "",
                    )
                    .await;
                    return;
                }
            };
            // These are the immutable tip and commit passed to advance below.
            // A moved ref loses that conditional update and repeats this check.
            if !paths.is_empty() {
                // The merged flags retain the old name and can add the destination of a rename.
                let current = ExecFiles::new(&needs_merge_approval(&merged_flags), &changes);
                if approved.legacy || current != approved.files {
                    if !self
                        .merge_approval(
                            id,
                            &e,
                            &merged_flags,
                            changes.clone(),
                            &current,
                            Some(&approved),
                        )
                        .await
                    {
                        return;
                    }
                    approved = PreviousApproval {
                        files: current,
                        legacy: false,
                    };
                }
            }
            // Step 4.
            let (checks, order, logs) = match self.merge_gates(id, &e, &tip, &commit).await {
                Gated::Pass {
                    checks,
                    order,
                    logs,
                } => (checks, order, logs),
                Gated::Stop => return,
            };
            // Step 5.
            let merges = lock(&self.state).queue.merges.clone();
            let (h, from) = (self.private().harness.clone(), e.from.clone());
            let built = match blocking(move || built_on(&h, &merges, &from)).await {
                Some(Ok(b)) => b,
                other => {
                    let err = other.map_or("the task panicked".into(), |r| {
                        r.err().map(|e| e.to_string()).unwrap_or_default()
                    });
                    self.merge_failed(
                        id,
                        Event::MergeFlaky,
                        "what the result is built on could not be read",
                        vec![error_item(&err)],
                        "",
                    )
                    .await;
                    return;
                }
            };
            // Step 6.
            let hook = lock(&self.before_intent).as_ref().map(|h| h(id));
            if let Some(h) = hook {
                h.await;
            }
            // A step superseded outside this session's tools (a landing revert on a live
            // session) is in the live plan before step 5's check (PR #51, G1).
            self.follow_journal_plan().await;
            let superseded = match self.intend(id, &e, &tip, &commit, &patch_id, &built).await {
                Intent::Go(s) => s,
                Intent::Stop => return,
            };
            let hook = lock(&self.before_advance).as_ref().map(|h| h(id));
            if let Some(h) = hook {
                h.await;
            }
            let (h, r, c, t2) = (
                self.private().harness.clone(),
                self.integration_ref().to_owned(),
                commit.clone(),
                tip.clone(),
            );
            match blocking(move || merge::advance(&h, &r, &c, &t2)).await {
                Some(Ok(())) => {}
                failed => {
                    lock(&self.state).queue.committing = false;
                    self.notify.notify_waiters();
                    // The ref moved: from step 1 again. One that has not moved failed for
                    // another reason (a stale lock), which another try does not mend.
                    if self.tip().is_ok_and(|now| now != tip) {
                        continue;
                    }
                    let err = match failed {
                        Some(Err(e)) => e.to_string(),
                        _ => "the task panicked".into(),
                    };
                    self.merge_failed(
                        id,
                        Event::MergeFlaky,
                        "the integration branch could not be advanced, though it had not moved",
                        vec![error_item(&err)],
                        "",
                    )
                    .await;
                    return;
                }
            }
            // Step 7.
            let mut flags = merged_flags;
            for step in superseded {
                let f = Flag::BuiltOnSuperseded { step };
                if !flags.contains(&f) {
                    flags.push(f);
                }
            }
            if !e.overridden.is_empty() && !flags.contains(&Flag::GateOverride) {
                flags.push(Flag::GateOverride);
            }
            self.merged(
                id, &e, tip, commit, patch_id, flags, changes, &checks, &order, logs,
            )
            .await;
            return;
        }
        self.merge_failed(
            id,
            Event::MergeFlaky,
            &format!("the integration branch moved under each of {ADVANCE_TRIES} tries"),
            Vec::new(),
            "",
        )
        .await;
    }

    /// Step 0. Keep just the entries that the question and its key covered.
    async fn reviewed_approval(
        &self,
        id: TaskId,
        e: &Entry,
        head: &GitSha,
        flags: &[Flag],
        paths: &[PathBuf],
    ) -> Option<PreviousApproval> {
        if paths.is_empty() {
            return Some(PreviousApproval::default());
        }
        let (h, from, hd) = (self.private().harness.clone(), e.from.clone(), head.clone());
        let changes = match blocking(move || diff::changes(&h, &from, &hd)).await {
            Some(Ok(c)) => c,
            other => {
                let err = other.map_or("the task panicked".into(), |r| {
                    r.err().map(|e| e.to_string()).unwrap_or_default()
                });
                self.merge_failed(
                    id,
                    Event::MergeFlaky,
                    "its executable config could not be read",
                    vec![error_item(&err)],
                    "",
                )
                .await;
                return None;
            }
        };
        let files = ExecFiles::new(paths, &changes);
        // Wait for the actual merge comparison before replacing an old yes.
        let legacy = self.attended && lock(&self.state).queue.legacy_yes(id, &files);
        if legacy {
            return Some(PreviousApproval { files, legacy });
        }
        self.merge_approval(id, e, flags, changes, &files, None)
            .await
            .then_some(PreviousApproval { files, legacy })
    }

    /// Ask a person only about changed paths. The unattended flag answers
    /// every missing key, including after a rebase. A recorded refusal wins.
    async fn merge_approval(
        &self,
        id: TaskId,
        e: &Entry,
        flags: &[Flag],
        changes: Vec<FileChange>,
        files: &ExecFiles,
        previous: Option<&PreviousApproval>,
    ) -> bool {
        let approved = previous.filter(|a| !a.legacy).map(|a| &a.files);
        let paths = files.changed_since(approved);
        let key = files.key();
        let recorded = lock(&self.state).queue.answer(id, &key, files);
        match recorded {
            Some(true) => return true,
            Some(false) => {
                self.exec_refused(id, &paths, "the user refused this executable config before")
                    .await;
                return false;
            }
            // A retry can drop a previously added path and leave all others intact.
            None if paths.is_empty() => return true,
            None => {}
        }
        let command = approval_command(&paths);
        if !self.attended {
            if self.approve_exec_config {
                return self.record_answer(id, &command, up_front_answer(), &key, true);
            }
            self.exec_refused(
                id,
                &paths,
                "nobody can approve executable config in this run",
            )
            .await;
            return false;
        }
        let baseline = previous.map(|a| &a.files);
        // A rebase can combine several tasks' captures. On a second question
        // respect every mark for the path, even if the scanner is new. Keep
        // these flags out of the merge and landing decisions.
        let mut preview_flags = std::borrow::Cow::Borrowed(flags);
        if baseline.is_some() {
            for task in lock(&self.state).tasks.values() {
                for flag in task.flags.iter().chain(&task.head_flags) {
                    if matches!(flag, Flag::SecretContent { .. }) {
                        preview_flags.to_mut().push(flag.clone());
                    }
                }
            }
        }
        let (mut previews, other_files) = tokio::select! {
            files = merge_files(self.private().harness.clone(), &paths, &preview_flags, changes, baseline, self.limits.diff_max_bytes) => files,
            _ = e.token.cancelled() => return false,
        };
        if !self.still_queued(id) {
            return false;
        }
        if let Some(old) = baseline {
            for (path, file) in paths.iter().zip(&mut previews) {
                if approved.is_none() && old.result(path) == files.result(path) {
                    continue;
                }
                file.causes.insert(0, MergeCause::ChangedAfterApproval);
            }
        }
        let req = ApprovalRequest {
            details: ApprovalDetails {
                home: self.paths.home.clone(),
                merge: Some(MergeDetails {
                    title: e.brief.goal.lines().next().unwrap_or("").trim().to_owned(),
                    files: previews,
                    other_files,
                }),
                ..Default::default()
            },
            tool: "Merge".into(),
            input: serde_json::json!({
                "task": id.to_string(),
                "paths": paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            }),
            cwd: self.private().user.root().to_path_buf(),
            reason: format!(
                "{id}'s change touches executable config ({} paths: build scripts, CI, agent \
                 config, git metadata or a program git runs); approve it before it merges",
                paths.len()
            ),
            asker: Asker::Runtime { task: id },
            // The merge-time approval of executable config is a person's (Ruling S3).
            class: AskClass::Person,
        }
        .with_redacted_details(&self.scanner);
        let answered = tokio::select! {
            a = self.approver.ask(req) => a,
            _ = e.token.cancelled() => return false,
        };
        // The task may have left the queue while it was asked (a supersede): the answer no
        // longer decides anything.
        if !self.still_queued(id) {
            return false;
        }
        if answered.source == AnswerSource::Unavailable {
            self.defer(id, &paths, &key);
            return false;
        }
        let yes = !matches!(answered.answer, Answer::No { .. });
        if !self.record_answer(id, &command, answered.record(), &key, yes) {
            return false;
        }
        if !yes {
            self.exec_refused(id, &paths, "the user refused this executable config")
                .await;
        }
        yes
    }

    /// Journals a keyed merge-time answer and keeps it; `false` if the journal failed.
    fn record_answer(
        &self,
        id: TaskId,
        command: &str,
        answer: ApprovalRecord,
        key: &str,
        yes: bool,
    ) -> bool {
        let mut st = lock(&self.state);
        if !Self::current_locked(&st, id) {
            return false;
        }
        let e = JournalEntry::Approval {
            task: Some(id),
            command: command.to_owned(),
            answer,
            exec_key: Some(key.to_owned()),
        };
        if self.append(&mut st, &e).is_err() {
            return false;
        }
        st.queue.answers.push(KeyedAnswer {
            task: id,
            key: key.to_owned(),
            yes,
        });
        true
    }

    /// `ExecutableConfigRefused`: Lead decision attended, Parked (`exec_config`) unattended.
    async fn exec_refused(&self, id: TaskId, paths: &[PathBuf], why: &str) {
        let item = Item {
            source: "paths",
            field: "executable_config",
            body: path_lines(paths),
            limit: events::PATHS_CHARS,
        };
        self.merge_failed(
            id,
            Event::ExecutableConfigRefused,
            &format!("{why}; its executable config paths are listed below"),
            vec![item],
            "exec_config",
        )
        .await;
    }

    /// Leaves task `id` in Merge queue, out of the queue's order, after nobody could answer
    /// its approval of `key`: it asks again on the queue's next run. The lead is told once
    /// per key.
    fn defer(&self, id: TaskId, paths: &[PathBuf], key: &str) {
        {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return;
            }
            let Some(t) = st.tasks.get_mut(&id) else {
                return;
            };
            t.merge_deferred = true;
            if t.deferral_told.as_deref() == Some(key) {
                return;
            }
            t.deferral_told = Some(key.to_owned());
        }
        let lines = format!(
            "nobody could answer the approval of {id}'s executable config, so nothing was \
             refused: {id} stays in the merge queue and is asked again at your next tool \
             call, or when another task enters the queue. Delegate cancel withdraws it. Its \
             paths are listed below"
        );
        let items = vec![Item {
            source: "paths",
            field: "executable_config",
            body: path_lines(paths),
            limit: events::PATHS_CHARS,
        }];
        self.task_event(id, TaskState::MergeQueue, &lines, items);
    }

    /// Moves task `id` on `ev` from Merge queue and tells the lead why (`what`), with `items`
    /// enveloped. A move back into Merge queue (the once-more of `MergeFlaky`) puts the
    /// entry first again, quietly. A park is journalled with `park` as its reason, or the
    /// event's name.
    async fn merge_failed(&self, id: TaskId, ev: Event, what: &str, items: Vec<Item>, park: &str) {
        let to = {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return;
            }
            let Ok(to) = self.move_locked(&mut st, id, ev) else {
                return;
            };
            if to == TaskState::MergeQueue {
                st.queue.entries.push_front(id);
                return;
            }
            if to == TaskState::Parked {
                let reason = if park.is_empty() {
                    park_reason(ev)
                } else {
                    park.to_owned()
                };
                let _ = self.append(&mut st, &JournalEntry::Parked { task: id, reason });
            }
            to
        };
        let lines = format!("{id} did not merge: {what}.");
        self.task_event(id, to, &lines, items);
    }

    /// Queues an event about task `id`, now in `state`: `lines` (runtime text only), the
    /// valid actions when it awaits the lead, then `items` in envelopes.
    fn task_event(&self, id: TaskId, state: TaskState, lines: &str, items: Vec<Item>) {
        self.task_event_then(id, state, lines, items, || {});
    }

    /// [`Supervisor::task_event`], running `then` under the same state lock as the queueing,
    /// so no waiter sees the event without what `then` did.
    fn task_event_then(
        &self,
        id: TaskId,
        state: TaskState,
        lines: &str,
        items: Vec<Item>,
        then: impl FnOnce(),
    ) {
        let actions = {
            let st = lock(&self.state);
            st.tasks
                .get(&id)
                .filter(|t| t.state.awaits_lead())
                .map(|t| crate::tools::valid_actions(self, &st, t).join(", "))
        };
        let mut header = format!(
            "<fusor_event kind=\"task\" task=\"{id}\" state=\"{}\">\n{lines}\n",
            events::state_name(state)
        );
        if let Some(a) = actions {
            header.push_str(&format!("TaskReview actions: {a}\n"));
        }
        header.push_str("</fusor_event>");
        let text = events::build(&header, id, items, &self.nonces, crate::result_cap(), self);
        let mut st = lock(&self.state);
        self.queue(&mut st, LeadEvent::runtime(text));
        then();
    }

    /// The merged change's flags (`tip..commit`) over the step-0 flags.
    async fn merge_flags(
        &self,
        tip: &GitSha,
        commit: &GitSha,
        brief: &TaskBrief,
        seed: Vec<Flag>,
    ) -> Result<(Vec<Flag>, Vec<FileChange>), String> {
        if let Some(e) = lock(&self.merge_flags_fault).clone() {
            return Err(e);
        }
        let (h, user, t, c, b, lim) = (
            self.private().harness.clone(),
            self.private().user.clone(),
            tip.clone(),
            commit.clone(),
            brief.clone(),
            self.limits.clone(),
        );
        blocking(move || flags_between(&h, &user, &t, &c, &b, seed, &lim))
            .await
            .unwrap_or_else(|| Err("the flag task panicked".into()))
    }

    /// Step 3's way out: the rebase changed the patch ID, so task `id` goes back to Review
    /// (Ruling 37) with a fresh packet of the rebased change, whose range the lead reviews
    /// and a later accept merges from. The rebased commit is kept under the task's capture
    /// refs.
    async fn patch_changed(
        &self,
        id: TaskId,
        e: &Entry,
        tip: &GitSha,
        commit: &GitSha,
        flags: Vec<Flag>,
    ) {
        let k = {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return;
            }
            let Some(t) = st.tasks.get_mut(&id) else {
                return;
            };
            t.rebased += 1;
            t.rebased
        };
        let name = format!("refs/fusor/capture/{}/{id}/rebased-{k}", self.session);
        let (h, c) = (self.private().harness.clone(), commit.clone());
        if !matches!(blocking(move || h.pin(&name, &c)).await, Some(Ok(()))) {
            self.merge_failed(
                id,
                Event::MergeFlaky,
                "the rebased change could not be kept for review",
                Vec::new(),
                "",
            )
            .await;
            return;
        }
        let flags = self
            .merge_flags(tip, commit, &e.brief, flags.clone())
            .await
            .map(|(flags, _)| flags)
            .unwrap_or(flags);
        let checks = {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id)
                || self.move_locked(&mut st, id, Event::PatchChanged).is_err()
            {
                return;
            }
            let Some(t) = st.tasks.get_mut(&id) else {
                return;
            };
            // Nothing is delivered until the fresh packet is: accept waits for it (Ruling 37).
            // The task is in flight until then, so no reject or answer starts a driver whose
            // work the late result would overwrite; `hand_back` clears it.
            t.delivered = false;
            t.busy = true;
            t.reviewed = Some((tip.clone(), commit.clone()));
            t.head = Some(commit.clone());
            // The rebased commit holds the result's files: its flags withhold the same ones.
            t.head_flags = flags.clone();
            t.checks.clone()
        };
        let (h, b, c, br, fl, lim, sc) = (
            self.private().harness.clone(),
            tip.clone(),
            commit.clone(),
            e.brief.clone(),
            flags.clone(),
            self.limits.clone(),
            self.scanner.clone(),
        );
        let mut notes = vec![
            "the merge queue rebased this result onto the integration branch and its patch ID \
             changed, so it is back for review: the packet is of the rebased change, and \
             accept merges it as reviewed"
                .to_owned(),
        ];
        let packet = match blocking(move || packet::build(&h, &b, &c, &br, &fl, true, &lim, &sc))
            .await
        {
            Some(Ok((mut p, patch))) => {
                p.patch = self.store_blob(&patch, "diff");
                Some(p)
            }
            _ => {
                notes.push(
                    "the rebased change's packet could not be built; read it with ReadDiff".into(),
                );
                None
            }
        };
        let order: Vec<String> = e
            .brief
            .acceptance
            .iter()
            .map(|c| c.command.clone())
            .collect();
        let header = HeaderExtra {
            checks: events::checks_line(&order, &checks),
            notes,
        };
        let has_packet = packet.is_some();
        let result = self.result(id, Status::Done, lead_report(), flags, packet, checks);
        self.deliver_edit(TaskState::Review, result, has_packet, header, Extra::None)
            .await;
    }

    /// Step 4: the merged-tree gates (Ruling 19), a baseline run at the tip then a compare
    /// run at the merge, each its own journalled gate run of the task (Ruling 83).
    async fn merge_gates(&self, id: TaskId, e: &Entry, tip: &GitSha, commit: &GitSha) -> Gated {
        let merges = lock(&self.state).queue.merges.clone();
        let set = merge_gate_set(&e.brief, &merges);
        let order: Vec<String> = set
            .acceptance
            .iter()
            .chain(set.standard.iter())
            .map(|c| c.command.clone())
            .collect();
        if order.is_empty() {
            return Gated::Pass {
                checks: BTreeMap::new(),
                order,
                logs: Vec::new(),
            };
        }
        let mut baseline = Baseline::new(tip.clone());
        let Some(b) = self
            .one_gate_run_on(id, &set, tip, &mut baseline, GateMode::Baseline, &e.token)
            .await
        else {
            return Gated::Stop;
        };
        if baseline_verdict(&b, &mut baseline, &e.overridden) == GateVerdict::Retry {
            // The checks an override names come from this run (`override_gate`).
            {
                let mut st = lock(&self.state);
                if !Self::current_locked(&st, id) {
                    return Gated::Stop;
                }
                // Only the checks that could not run: at the tip the task's own acceptance
                // commands fail as a matter of course (its work is not there yet), and an
                // override must never cover them.
                if let Some(t) = st.tasks.get_mut(&id) {
                    t.merge_checks = b
                        .checks
                        .iter()
                        .filter(|(_, o)| **o == CheckOutcome::Infra)
                        .map(|(c, o)| (c.clone(), *o))
                        .collect();
                }
            }
            let logs = self.store_gate_logs(id, &b, &order).await;
            self.gates_failed(
                id,
                Event::MergeFlaky,
                "its gates could not run at the tip",
                &b,
                &order,
                &logs,
            )
            .await;
            return Gated::Stop;
        }
        let (h, t, c, may) = (
            self.private().harness.clone(),
            tip.clone(),
            commit.clone(),
            e.brief.may_edit_tests,
        );
        let gc = match blocking(move || gate_commit(&h, &t, &c, may)).await {
            Some(Ok(gc)) => gc,
            _ => {
                self.merge_failed(
                    id,
                    Event::MergeFlaky,
                    "the gate commit could not be built",
                    Vec::new(),
                    "",
                )
                .await;
                return Gated::Stop;
            }
        };
        let r = self
            .one_gate_run_on(
                id,
                &set,
                &gc.sha,
                &mut baseline,
                GateMode::Compare,
                &e.token,
            )
            .await;
        let h = self.private().harness.clone();
        if let Some(Err(e)) = blocking(move || gc.release(&h)).await {
            tracing::warn!(error = %e, "releasing a gate commit failed");
        }
        let Some(r) = r else {
            return Gated::Stop;
        };
        let logs = self.store_gate_logs(id, &r, &order).await;
        {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return Gated::Stop;
            }
            if let Some(t) = st.tasks.get_mut(&id) {
                t.merge_checks = r.checks.clone();
            }
        }
        match merge_verdict(&set, &baseline, &r.checks, &e.overridden) {
            GateVerdict::Pass => Gated::Pass {
                checks: r.checks,
                order,
                logs,
            },
            GateVerdict::Fail => {
                self.gates_failed(
                    id,
                    Event::MergeGatesFailed,
                    "the merged tree failed a gate that passed at the tip",
                    &r,
                    &order,
                    &logs,
                )
                .await;
                Gated::Stop
            }
            GateVerdict::Retry => {
                self.gates_failed(
                    id,
                    Event::MergeFlaky,
                    "a merged-tree gate was flaky, timed out or could not run",
                    &r,
                    &order,
                    &logs,
                )
                .await;
                Gated::Stop
            }
        }
    }

    /// A merge-gate failure, with the outcomes and the gate log pointers.
    async fn gates_failed(
        &self,
        id: TaskId,
        ev: Event,
        what: &str,
        r: &GateReport,
        order: &[String],
        logs: &[StoredLog],
    ) {
        let mut what = format!("{what} ({})", events::checks_line(order, &r.checks));
        for l in logs {
            what.push_str(&format!("\ngate log {}: {}", l.label, l.blob));
        }
        if !logs.is_empty() {
            what.push_str(
                "\nread each gate log with ReadStored, which returns it inside an \
                 untrusted-data envelope",
            );
        }
        self.merge_failed(id, ev, &what, Vec::new(), "").await;
    }

    /// Steps 5 and 6 under one lock: the step's status from the plan, and "built on"; then
    /// `MergeIntent`, after which the merge finishes (a cancel waits for it).
    async fn intend(
        &self,
        id: TaskId,
        e: &Entry,
        tip: &GitSha,
        commit: &GitSha,
        patch_id: &str,
        built: &[StepId],
    ) -> Intent {
        let stop = {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return Intent::Stop;
            }
            let Some(t) = st.tasks.get(&id) else {
                return Intent::Stop;
            };
            let kept = t.kept_at;
            let own = blocked(&st.plan, e.step, kept);
            let on: Vec<StepId> = built
                .iter()
                .copied()
                .filter(|s| blocked(&st.plan, *s, kept))
                .collect();
            if own || !on.is_empty() {
                Some((own, on))
            } else {
                let superseded: Vec<StepId> = built
                    .iter()
                    .copied()
                    .filter(|s| supersede_at(&st.plan, *s).is_some())
                    .collect();
                let entry = JournalEntry::MergeIntent {
                    task: id,
                    tip_before: tip.clone(),
                    commit: commit.clone(),
                    patch_id: patch_id.to_owned(),
                };
                if self.append(&mut st, &entry).is_err() {
                    return Intent::Stop;
                }
                st.queue.committing = true;
                return Intent::Go(superseded);
            }
        };
        let Some((own, on)) = stop else {
            return Intent::Stop;
        };
        // The result's flags carry what it is built on, for the lead and, if kept, landing.
        {
            let mut st = lock(&self.state);
            if !Self::current_locked(&st, id) {
                return Intent::Stop;
            }
            if let Some(t) = st.tasks.get_mut(&id) {
                for step in &on {
                    let f = Flag::BuiltOnSuperseded { step: *step };
                    if !t.flags.contains(&f) {
                        t.flags.push(f);
                    }
                }
            }
        }
        let mut what = if own {
            format!("its step {} was superseded or retracted", e.step)
        } else {
            String::new()
        };
        if !on.is_empty() {
            let steps: Vec<String> = on.iter().map(StepId::to_string).collect();
            if !what.is_empty() {
                what.push_str(", and ");
            }
            what.push_str(&format!(
                "it is built on merged work of superseded steps {} (flags: \
                 built_on_superseded)",
                steps.join(" ")
            ));
        }
        what.push_str("; keep_superseded merges it as it is");
        self.merge_failed(id, Event::Superseded, &what, Vec::new(), "")
            .await;
        Intent::Stop
    }

    /// Step 7: `Merged`, the move, the hand-off to landing and the lead's event; then the
    /// task's directory is deleted and its pin dropped.
    #[allow(clippy::too_many_arguments)]
    async fn merged(
        &self,
        id: TaskId,
        e: &Entry,
        tip: GitSha,
        commit: GitSha,
        patch_id: String,
        flags: Vec<Flag>,
        changes: Vec<FileChange>,
        checks: &BTreeMap<String, CheckOutcome>,
        order: &[String],
        logs: Vec<StoredLog>,
    ) {
        let holds = holds(&flags);
        {
            let mut st = lock(&self.state);
            let entry = JournalEntry::Merged {
                task: id,
                commit: commit.clone(),
            };
            if self.append(&mut st, &entry).is_err() {
                st.queue.committing = false;
                return;
            }
            let moved = self.move_locked(&mut st, id, Event::MergedGatesPass);
            st.queue.committing = false;
            // The commit is on the integration branch whatever happened to the task.
            st.queue.merges.push(MergeRecord {
                step: e.step,
                commit: commit.clone(),
                acceptance: e.brief.acceptance.clone(),
            });
            // Past its intent nothing moves the task: if something did, that is a breach,
            // journalled as one, and the merge is neither handed to landing nor retired.
            if let Err(err) = moved {
                let now = st.tasks.get(&id).map(|t| t.state);
                let state = now.map_or("gone".to_owned(), events::state_name);
                let report = format!(
                    "{id} merged as {commit} but could not move to Merged from {state} \
                     ({err:?}): it is not handed to landing, and its directory and pin are kept"
                );
                let _ = self.append(&mut st, &JournalEntry::Reconciled { report });
                drop(st);
                self.task_event(
                    id,
                    now.unwrap_or(TaskState::Merged),
                    &format!(
                        "{id} merged into the integration branch as {commit}, but it had left \
                         the merge queue ({state}): it is not handed to landing, and its \
                         directory is kept"
                    ),
                    Vec::new(),
                );
                return;
            }
            let entry = MergedEntry {
                task: id,
                commit: commit.clone(),
                tip_before: tip,
                patch_id,
                flags: flags.clone(),
                holds: holds.clone(),
            };
            st.queue.for_landing.push(entry.clone());
            if let Some(t) = st.tasks.get_mut(&id) {
                t.flags = flags.clone();
            }
            // Attended, the merge is a landing at once, under this lock, which runs at the
            // lead's next safe point or wait (Task 18); `-p` lands once, at the end (Ruling
            // 34).
            if self.attended
                && let Err(err) =
                    self.landings
                        .enqueue_merge_with(&entry, e.step, changes.into(), |je| {
                            self.append(&mut st, je).map_err(|s| s.message())
                        })
            {
                tracing::error!(task = %id, error = %err, "the landing could not be queued");
            }
        }
        let mut lines = format!(
            "{id} merged into the integration branch as {commit}.\n{}\n{}",
            events::checks_line(order, checks),
            events::flags_line(&flags)
        );
        if !holds.is_empty() {
            lines.push_str(&format!(
                "\n{} of its flags hold its landing for the user's approval",
                holds.len()
            ));
        }
        for l in &logs {
            lines.push_str(&format!("\ngate log {}: {}", l.label, l.blob));
        }
        let hook = lock(&self.before_merged_event).as_ref().map(|h| h(id));
        if let Some(h) = hook {
            h.await;
        }
        // Its landing runs only once the lead has the merge's event, and becomes runnable in
        // the same step that queues it: a wait or safe point that takes the event runs the
        // landing before it returns, so the lead gets both, in order (Task 18).
        self.task_event_then(id, TaskState::Merged, &lines, Vec::new(), || {
            self.landings.ready(id)
        });
        self.retire(id).await;
    }
}

/// The report of a result the runtime re-issues: it holds no sidekick text.
fn lead_report() -> SidekickReport {
    SidekickReport {
        claimed_status: ClaimedStatus::Done,
        findings: Vec::new(),
        open_questions: Vec::new(),
        notes: String::new(),
    }
}

/// An error item: git's text can quote sidekick-written paths.
fn error_item(error: &str) -> Item {
    Item {
        source: "diff",
        field: "error",
        body: error.to_owned(),
        limit: events::FIELD_CHARS,
    }
}

/// A park's reason named after the event.
fn park_reason(ev: Event) -> String {
    match ev {
        Event::ExecutableConfigRefused => "exec_config",
        Event::MergeConflict => "merge_conflict",
        Event::PatchChanged => "patch_changed",
        Event::MergeGatesFailed => "merge_gates_failed",
        Event::MergeFlaky => "merge_flaky",
        Event::Superseded => "superseded",
        _ => "merge_queue",
    }
    .to_owned()
}

// ---- reconcile ----

/// A task as an ended session's journal leaves it.
struct Folded {
    step: StepId,
    brief: TaskBrief,
    envelope: TaskEnvelope,
    state: TaskState,
    attempt: u8,
    /// The reviewed range, from the last result with a head.
    reviewed: Option<(GitSha, GitSha)>,
    flags: Vec<Flag>,
    kept_at: Option<usize>,
    overridden: Option<(u8, BTreeSet<String>)>,
    /// Where in the journal the task last moved into Merge queue: its place in the queue.
    queued_at: usize,
}

/// An ended session's journal, as `finish_pending` needs it.
#[derive(Default)]
struct Fold {
    /// The session's first integration commit, below which no merge can sit.
    base: Option<GitSha>,
    integration_ref: String,
    attended: bool,
    approve_exec_config: bool,
    plan: Vec<PlanEntry>,
    tasks: BTreeMap<TaskId, Folded>,
    merges: Vec<MergeRecord>,
    answers: QueueState,
    next_gate: u32,
    intents: Vec<(TaskId, GitSha, GitSha, String)>,
    /// The tasks with a `Merged` entry: a crash may come before its move.
    merged: BTreeSet<TaskId>,
}

impl Fold {
    fn read(entries: Vec<JournalEntry>) -> Fold {
        let mut f = Fold {
            next_gate: 1,
            ..Fold::default()
        };
        for (at, e) in entries.into_iter().enumerate() {
            match e {
                JournalEntry::SessionInit {
                    integration_ref,
                    attended,
                    approve_exec_config,
                    base,
                    ..
                } => {
                    f.base = Some(base);
                    f.integration_ref = integration_ref;
                    f.attended = attended;
                    f.approve_exec_config = approve_exec_config;
                }
                JournalEntry::Plan { entry } => f.plan.push(entry),
                JournalEntry::TaskClaimed {
                    task,
                    envelope,
                    brief,
                    ..
                } => {
                    f.tasks.insert(
                        task,
                        Folded {
                            step: envelope.plan_ref.step,
                            brief,
                            envelope,
                            state: TaskState::Queued,
                            attempt: 0,
                            reviewed: None,
                            flags: Vec::new(),
                            kept_at: None,
                            overridden: None,
                            queued_at: 0,
                        },
                    );
                }
                JournalEntry::TaskMoved {
                    task,
                    to,
                    event,
                    attempt,
                    ..
                } => {
                    let plan_len = f.plan.len();
                    if let Some(t) = f.tasks.get_mut(&task) {
                        t.state = to;
                        t.attempt = attempt;
                        if to == TaskState::MergeQueue && event == "KeepSuperseded" {
                            t.kept_at = Some(plan_len);
                        }
                        if to == TaskState::MergeQueue {
                            t.queued_at = at;
                        }
                        if matches!(to, TaskState::Running | TaskState::Takeover) {
                            t.reviewed = None;
                        }
                    }
                }
                JournalEntry::TaskResult { task, result } => {
                    if let Some(t) = f.tasks.get_mut(&task) {
                        if let Some(pair) = result.base_sha.zip(result.head_sha) {
                            t.reviewed = Some(pair);
                        }
                        t.flags = result.flags;
                    }
                }
                JournalEntry::GateOverride { task, checks, .. } => {
                    if let Some(t) = f.tasks.get_mut(&task) {
                        let names = checks
                            .into_iter()
                            .filter(|(_, o)| *o != CheckOutcome::Pass)
                            .map(|(c, _)| c)
                            .collect();
                        t.overridden = Some((t.attempt, names));
                        if !t.flags.contains(&Flag::GateOverride) {
                            t.flags.push(Flag::GateOverride);
                        }
                    }
                }
                JournalEntry::Approval {
                    task: Some(task),
                    answer,
                    exec_key: Some(key),
                    ..
                } => f.answers.answers.push(KeyedAnswer {
                    task,
                    key,
                    yes: !matches!(answer.answer, RecordedAnswer::No { .. }),
                }),
                JournalEntry::GateRun { n, .. } => f.next_gate = f.next_gate.max(n + 1),
                JournalEntry::MergeIntent {
                    task,
                    tip_before,
                    commit,
                    patch_id,
                } => f.intents.push((task, tip_before, commit, patch_id)),
                JournalEntry::Merged { task, commit } => {
                    f.merged.insert(task);
                    if let Some(t) = f.tasks.get(&task) {
                        f.merges.push(MergeRecord {
                            step: t.step,
                            commit,
                            acceptance: t.brief.acceptance.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        f
    }
}

/// The flags a merge lands with: `flags` over the merged change, plus each superseded step
/// in `built` (what the result is built on) and `GateOverride` when checks were overridden.
fn final_flags(
    mut flags: Vec<Flag>,
    built: &[StepId],
    plan: &[PlanEntry],
    overridden: &BTreeSet<String>,
) -> Vec<Flag> {
    for s in built.iter().filter(|s| supersede_at(plan, **s).is_some()) {
        let f = Flag::BuiltOnSuperseded { step: *s };
        if !flags.contains(&f) {
            flags.push(f);
        }
    }
    if !overridden.is_empty() && !flags.contains(&Flag::GateOverride) {
        flags.push(Flag::GateOverride);
    }
    flags
}

/// Each commit on `tip`'s first-parent chain above `base` (the session's first integration
/// commit, below which no merge can sit), with its depth (the tip is 0). One `git rev-list`,
/// bounded; on an error, no commit gets a depth (PR #54: a walk through the user's history
/// cost one subprocess per commit).
pub fn branch_depths(
    h: &HarnessRepo,
    tip: &GitSha,
    base: &GitSha,
) -> std::collections::BTreeMap<GitSha, usize> {
    match h.first_parents_since(tip, base, 100_000) {
        Ok(chain) => chain.into_iter().enumerate().map(|(d, c)| (c, d)).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "the integration branch's order cannot be read");
            Default::default()
        }
    }
}

/// What one reconciled entry came to.
enum Settled {
    Merged(MergedEntry),
    Parked,
}

/// The journal and the harness of one ended session, for `finish_pending`.
struct Pending<'a> {
    lock: &'a LiveLock,
    deps: &'a QueueDeps,
    session: String,
    fold: Fold,
}

impl MergeQueue {
    /// Finishes the queue entries an ended session left in Merge queue (Rulings 38 and 70),
    /// in task order, with no model call and no approver. `session` is the session's own
    /// lock, which reconcile holds. The initial and post-rebase answers come only from
    /// that session's journal: a keyed `Yes` for the task and key, or, when its
    /// `SessionInit` has `approve_exec_config` (unattended `-p` only), an `UpFront` answer
    /// journalled into it. The reconciling run's own flag is no input here. Without either
    /// the task is Parked `exec_config`. Every other way an entry does not merge parks it
    /// with a reason naming the event (`merge_conflict`, `patch_changed`, `superseded`,
    /// `built_on_superseded`, `merge_gates_failed`, `merge_flaky`, `flags`). An entry whose
    /// `MergeIntent` the tip already holds is finished as merged. Returns each merge, for
    /// Task 19 to record as `LandingHeld { reason: Reconciled { flags } }`.
    pub async fn finish_pending(
        session: &LiveLock,
        deps: &QueueDeps,
    ) -> Result<Vec<MergedEntry>, String> {
        Self::finish_pending_with(session, deps, &mut |_| Ok(())).await
    }

    /// [`MergeQueue::finish_pending`], calling `on_merged` with each merge as soon as it is
    /// journalled `Merged` and moved, before the next entry starts: reconcile records its
    /// landing there, so a reconcile cut short never leaves a finished merge unrecorded
    /// (Task 19 review M1). An error from `on_merged` stops the run.
    pub async fn finish_pending_with(
        session: &LiveLock,
        deps: &QueueDeps,
        on_merged: &mut (dyn FnMut(&MergedEntry) -> Result<(), String> + Send),
    ) -> Result<Vec<MergedEntry>, String> {
        let entries: Vec<JournalEntry> = deps
            .store
            .read_journal(session.id())
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|r| r.entry)
            .collect();
        let mut p = Pending {
            lock: session,
            deps,
            session: session.id().to_string(),
            fold: Fold::read(entries),
        };
        let pending = p.order_pending()?;
        let mut merged = Vec::new();
        for id in pending {
            if let Settled::Merged(m) = p.settle(id).await? {
                on_merged(&m)?;
                merged.push(m);
            }
        }
        Ok(merged)
    }
}

impl Pending<'_> {
    /// The entries to settle, in branch order (Task 19 re-review of 4f49fd1): first each
    /// whose last intent's commit the tip already holds (a roll-forward), oldest on the branch
    /// first; then the rest in the order they entered the queue, never by task id, so each
    /// merge is journalled, and its landing numbered, in its order on the branch.
    fn order_pending(&self) -> Result<Vec<TaskId>, String> {
        let h = &self.deps.harness;
        let tip = self.tip()?;
        let pending = self
            .fold
            .tasks
            .values()
            .filter(|t| t.state == TaskState::MergeQueue)
            .count();
        // Only when there is an order to choose (PR #54).
        let depth = match &self.fold.base {
            Some(base) if pending >= 2 => branch_depths(h, &tip, base),
            _ => Default::default(),
        };
        let mut advanced: Vec<(usize, TaskId)> = Vec::new();
        let mut queued: Vec<(usize, TaskId)> = Vec::new();
        for (id, t) in self
            .fold
            .tasks
            .iter()
            .filter(|(_, t)| t.state == TaskState::MergeQueue)
        {
            let commit = self
                .fold
                .intents
                .iter()
                .rev()
                .find(|i| i.0 == *id)
                .map(|i| i.2.clone());
            match commit.and_then(|c| depth.get(&c).copied()) {
                Some(d) => advanced.push((d, *id)),
                None => queued.push((t.queued_at, *id)),
            }
        }
        // Deepest first: the oldest commit on the branch.
        advanced.sort_by_key(|a| std::cmp::Reverse(a.0));
        queued.sort();
        Ok(advanced
            .into_iter()
            .chain(queued)
            .map(|(_, id)| id)
            .collect())
    }

    fn journal(&self, e: &JournalEntry) -> Result<(), String> {
        let e = crate::redact::journal_entry(&self.deps.scanner, e);
        self.deps
            .store
            .journal_append(self.lock, &e)
            .map(drop)
            .map_err(|e| format!("writing the journal failed: {e}"))
    }

    /// Journals a gate run's marker into the session as `MarkCreated` (Rulings 73 and S26).
    fn journal_mark(&self, mark: &fusor_tools::reap::TaskMark) -> Result<(), String> {
        self.journal(&crate::supervisor::mark_created(mark))
    }

    /// Journals task `id`'s move from Merge queue to `to`.
    fn moved(&self, id: TaskId, to: TaskState, event: &str) -> Result<(), String> {
        let attempt = self.fold.tasks.get(&id).map_or(0, |t| t.attempt);
        self.journal(&JournalEntry::TaskMoved {
            task: id,
            from: TaskState::MergeQueue,
            to,
            event: event.to_owned(),
            attempt,
            elapsed: None,
        })
    }

    /// Parks task `id` with `reason`, journalling first what failed; its directory and pin
    /// are kept (Ruling 38).
    fn park_why(&mut self, id: TaskId, reason: &str, error: &str) -> Result<Settled, String> {
        self.journal(&JournalEntry::Reconciled {
            report: format!("{id} merge queue: {reason}: {error}"),
        })?;
        self.park(id, reason)
    }

    /// Parks task `id` with `reason`; its directory and pin are kept (Ruling 38).
    fn park(&mut self, id: TaskId, reason: &str) -> Result<Settled, String> {
        self.moved(id, TaskState::Parked, &format!("Reconcile({reason})"))?;
        self.journal(&JournalEntry::Parked {
            task: id,
            reason: reason.to_owned(),
        })?;
        if let Some(t) = self.fold.tasks.get_mut(&id) {
            t.state = TaskState::Parked;
        }
        Ok(Settled::Parked)
    }

    fn tip(&self) -> Result<GitSha, String> {
        self.deps
            .harness
            .resolve(&self.fold.integration_ref)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the integration branch cannot be read".to_owned())
    }

    /// Steps 0 to 7 for task `id`.
    async fn settle(&mut self, id: TaskId) -> Result<Settled, String> {
        let h = self.deps.harness.clone();
        let tip = self.tip()?;
        // A merge whose advance the tip already holds is finished, not run again; one whose
        // `Merged` is journalled already is not journalled again. A git error asking is no
        // answer: the entry is left, with the error, for the next reconcile, never run again
        // on a tip that may hold it (final coverage review m3).
        let intent = self.fold.intents.iter().rev().find(|i| i.0 == id).cloned();
        let advanced = match &intent {
            Some((_, _, commit, _)) => h.is_ancestor(commit, &tip).map_err(|e| {
                format!(
                    "{id} merge queue: whether the integration branch holds its merge {commit} \
                     cannot be read ({e}), so it is left in the merge queue"
                )
            })?,
            None => false,
        };
        if let Some((_, before, commit, pid)) = intent.filter(|_| advanced) {
            let t = &self.fold.tasks[&id];
            let overridden = match &t.overridden {
                Some((a, c)) if *a == t.attempt => c.clone(),
                _ => BTreeSet::new(),
            };
            let flags = match flags_between(
                &h,
                &self.deps.user,
                &before,
                &commit,
                &t.brief,
                t.flags.clone(),
                &self.deps.limits,
            ) {
                Ok((f, _)) => f,
                Err(e) => {
                    let flags = t.flags.clone();
                    self.journal(&JournalEntry::Reconciled {
                        report: format!(
                            "{id} merge queue: the merged change's flags could not be \
                             computed ({e}), so its result's flags stand in for them"
                        ),
                    })?;
                    flags
                }
            };
            // What the result is built on, as the live merge flags it.
            let t = &self.fold.tasks[&id];
            let from = t
                .reviewed
                .as_ref()
                .map(|r| r.0.clone())
                .or_else(|| t.envelope.base_sha.clone())
                .ok_or("missing merge base")?;
            let built = built_on(&h, &self.fold.merges, &from).unwrap_or_default();
            let flags = final_flags(flags, &built, &self.fold.plan, &overridden);
            let logged = self.fold.merged.contains(&id);
            return self.finish(id, before, commit, pid, flags, logged).await;
        }
        let t = &self.fold.tasks[&id];
        let (brief, step, kept, envelope) =
            (t.brief.clone(), t.step, t.kept_at, t.envelope.clone());
        let Some((from, head)) = t.reviewed.clone() else {
            return self.park(id, "flags");
        };
        let overridden = match &t.overridden {
            Some((a, c)) if *a == t.attempt => c.clone(),
            _ => BTreeSet::new(),
        };
        // Step 0.
        let (flags, changes) = match flags_between(
            &h,
            &self.deps.user,
            &from,
            &head,
            &brief,
            t.flags.clone(),
            &self.deps.limits,
        ) {
            Ok(pair) => pair,
            Err(e) => return self.park_why(id, "flags", &e),
        };
        let paths = needs_merge_approval(&flags);
        let mut approved = ExecFiles::new(&paths, &changes);
        if !paths.is_empty() && !self.merge_approval(id, &approved, None)? {
            return self.park(id, "exec_config");
        }
        let Ok(reviewed) = diff::patch_id(&h, &from, &head) else {
            return self.park(id, "merge_flaky");
        };
        let _ = envelope;
        for _ in 0..ADVANCE_TRIES {
            let tip = self.tip()?;
            // Steps 1 to 3.
            let session = self.session.clone();
            let rebased = rebase(&h, &from, &tip, &head, |pid| {
                commit_message(&session, id, &brief.goal, pid)
            });
            let (commit, pid) = match rebased {
                Ok(Rebased::Clean { commit, patch_id }) => (commit, patch_id),
                Ok(Rebased::Conflict(_)) => return self.park(id, "merge_conflict"),
                Err(e) => return self.park_why(id, "merge_flaky", &e.to_string()),
            };
            if pid != reviewed {
                return self.park(id, "patch_changed");
            }
            let (merged_flags, changes) = match flags_between(
                &h,
                &self.deps.user,
                &tip,
                &commit,
                &brief,
                flags.clone(),
                &self.deps.limits,
            ) {
                Ok(pair) => pair,
                Err(e) => return self.park_why(id, "flags", &e),
            };
            if !paths.is_empty() {
                // The merged flags retain the old name and can add the destination of a rename.
                let current = ExecFiles::new(&needs_merge_approval(&merged_flags), &changes);
                if current != approved {
                    if !self.merge_approval(id, &current, Some(&approved))? {
                        return self.park(id, "exec_config");
                    }
                    approved = current;
                }
            }
            // Step 4.
            if let Some(reason) = self.gates(id, &brief, &tip, &commit, &overridden).await? {
                return self.park(id, reason);
            }
            // Step 5.
            let Ok(built) = built_on(&h, &self.fold.merges, &from) else {
                return self.park(id, "merge_flaky");
            };
            if blocked(&self.fold.plan, step, kept) {
                return self.park(id, "superseded");
            }
            if built.iter().any(|s| blocked(&self.fold.plan, *s, kept)) {
                return self.park(id, "built_on_superseded");
            }
            // Step 6.
            self.journal(&JournalEntry::MergeIntent {
                task: id,
                tip_before: tip.clone(),
                commit: commit.clone(),
                patch_id: pid.clone(),
            })?;
            if merge::advance(&h, &self.fold.integration_ref, &commit, &tip).is_err() {
                continue;
            }
            let flags = final_flags(merged_flags, &built, &self.fold.plan, &overridden);
            return self.finish(id, tip, commit, pid, flags, false).await;
        }
        self.park(id, "merge_flaky")
    }

    /// Reuse the original session's answer or let its flag answer for this
    /// comparison. A later run cannot grant approval to a session it recovers.
    fn merge_approval(
        &mut self,
        id: TaskId,
        files: &ExecFiles,
        approved: Option<&ExecFiles>,
    ) -> Result<bool, String> {
        let key = files.key();
        if let Some(yes) = self.fold.answers.answer(id, &key, files) {
            return Ok(yes);
        }
        let paths = files.changed_since(approved);
        if paths.is_empty() {
            return Ok(true);
        }
        if self.fold.attended || !self.fold.approve_exec_config {
            return Ok(false);
        }
        self.journal(&JournalEntry::Approval {
            task: Some(id),
            command: approval_command(&paths),
            answer: up_front_answer(),
            exec_key: Some(key.clone()),
        })?;
        self.fold.answers.answers.push(KeyedAnswer {
            task: id,
            key,
            yes: true,
        });
        Ok(true)
    }

    /// Step 4 for reconcile: `Some(reason)` to park; a flaky run gets one more.
    async fn gates(
        &mut self,
        id: TaskId,
        brief: &TaskBrief,
        tip: &GitSha,
        commit: &GitSha,
        overridden: &BTreeSet<String>,
    ) -> Result<Option<&'static str>, String> {
        let set = merge_gate_set(brief, &self.fold.merges);
        if set.acceptance.is_empty() && set.standard.is_empty() {
            return Ok(None);
        }
        for _ in 0..2 {
            let mut baseline = Baseline::new(tip.clone());
            let b = self
                .run(id, &set, tip, &mut baseline, GateMode::Baseline)
                .await?;
            if baseline_verdict(&b, &mut baseline, overridden) == GateVerdict::Retry {
                continue;
            }
            let Ok(gc) = gate_commit(&self.deps.harness, tip, commit, brief.may_edit_tests) else {
                continue;
            };
            let r = self
                .run(id, &set, &gc.sha, &mut baseline, GateMode::Compare)
                .await;
            let _ = gc.release(&self.deps.harness);
            match merge_verdict(&set, &baseline, &r?.checks, overridden) {
                GateVerdict::Pass => return Ok(None),
                GateVerdict::Fail => return Ok(Some("merge_gates_failed")),
                GateVerdict::Retry => continue,
            }
        }
        Ok(Some("merge_flaky"))
    }

    /// One journalled gate run of task `id` (Ruling 83), its logs in the task's `notes/`.
    async fn run(
        &mut self,
        id: TaskId,
        set: &GateSet,
        at: &GitSha,
        baseline: &mut Baseline,
        mode: GateMode,
    ) -> Result<GateReport, String> {
        let n = self.fold.next_gate;
        self.fold.next_gate += 1;
        self.journal(&JournalEntry::GateRun {
            n,
            task: Some(id),
            commit: at.clone(),
        })?;
        let root = &self.deps.tasks;
        let session_dir = root.path().join(&self.session);
        let gates_dir = session_dir.join(".gates");
        if !gates_dir.is_dir() {
            let _ = create_private_dir(root, &session_dir, ".gates");
        }
        let run = GateRun {
            n,
            mark: format!("{}/g{n}", self.session),
            parent_env: self.deps.parent_env.clone(),
            keep_remote: self.deps.keep_remote,
            root: root.clone(),
            run_dir: gates_dir.join(n.to_string()),
            pin: format!("refs/fusor/gate/{}/{n}", self.session),
            logs: LogSink::TaskNotes(session_dir.join(id.to_string()).join("notes")),
            mode,
            log_bytes: self.deps.limits.gate_log_bytes,
            cancel: None,
            scanner: self.deps.scanner.clone(),
            cleanup_hook: None,
        };
        let mut r = run_gates(
            set,
            at,
            baseline,
            self.deps.harness.clone(),
            self.deps.checkouts.clone(),
            self.deps.exec.as_ref(),
            &run,
            Some(&|m: &fusor_tools::reap::TaskMark| self.journal_mark(m)),
        )
        .await;
        if let Some(f) = &self.deps.gate_reap_for_tests {
            f(&mut r.unreaped);
        }
        // What the run's reap killed, could not kill, and could not inspect but may be the
        // task's, as the supervisor's gate runs journal theirs (Ruling S28).
        let reaped = Reaped {
            killed: r.leftovers.clone(),
            failed: r.unreaped.failed.clone(),
            unreadable: r.unreaped.unreadable.clone(),
            ..Reaped::default()
        };
        for e in reap_entries(Some(id), &reaped, ReapSite::MergeGateRun) {
            let _ = self.journal(&e);
        }
        // Its own record, apart from `Reconciled`, which only reconcile writes (Task 19).
        for e in &r.cleanup_errors {
            let _ = self.journal(&JournalEntry::GateCleanupFailed {
                n,
                error: e.clone(),
            });
        }
        Ok(r)
    }

    /// Step 7 for reconcile: `Merged` (unless `logged`: journalled before a crash), the
    /// move, then the task's directory and pin go.
    async fn finish(
        &mut self,
        id: TaskId,
        tip_before: GitSha,
        commit: GitSha,
        patch_id: String,
        flags: Vec<Flag>,
        logged: bool,
    ) -> Result<Settled, String> {
        if !logged {
            self.journal(&JournalEntry::Merged {
                task: id,
                commit: commit.clone(),
            })?;
        }
        self.moved(id, TaskState::Merged, "MergedGatesPass")?;
        self.fold.merged.insert(id);
        if let Some(t) = self.fold.tasks.get_mut(&id) {
            t.state = TaskState::Merged;
            // A journalled `Merged` is in the fold's merges already.
            if !logged {
                self.fold.merges.push(MergeRecord {
                    step: t.step,
                    commit: commit.clone(),
                    acceptance: t.brief.acceptance.clone(),
                });
            }
        }
        let dir = self
            .deps
            .tasks
            .path()
            .join(&self.session)
            .join(id.to_string());
        let pin = format!("refs/fusor/base/{}/{id}", self.session);
        let mut errors = Vec::new();
        // A directory already gone, or a session directory never made, is nothing to remove.
        if let Err(e) = task_fs::remove_tree_at(&self.deps.tasks, &dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            errors.push(format!("remove {}: {e}", dir.display()));
        }
        if errors.is_empty()
            && let Err(e) = self.deps.harness.unpin_checkout(&pin)
        {
            errors.push(format!("unpin {pin}: {e}"));
        }
        for e in errors {
            self.journal(&JournalEntry::Reconciled {
                report: format!("{id} cleanup: {e}"),
            })?;
        }
        let holds = holds(&flags);
        Ok(Settled::Merged(MergedEntry {
            task: id,
            commit,
            tip_before,
            patch_id,
            flags,
            holds,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview_repo() -> (tempfile::TempDir, Arc<HarnessRepo>) {
        use fusor_config::{ConfigPaths, StdFs};
        use fusor_git::UserEnv;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let folder = home.join("project");
        std::fs::create_dir(&folder).unwrap();
        let env = [("HOME".into(), home.display().to_string())].into();
        let paths = ConfigPaths::from_env(&env, &folder, &StdFs::new(&env));
        let user = UserRepo::discover_for_edits_with(&folder, UserEnv::isolated(&home))
            .unwrap()
            .for_copy(&paths, "test", &fusor_secrets::Scanner::empty())
            .unwrap();
        let h = Arc::new(HarnessRepo::open_or_create(&paths.fusor_dir, &user).unwrap());
        (tmp, h)
    }

    #[tokio::test]
    async fn a_recheck_withholds_the_marked_approved_blob_even_under_a_new_name() {
        let (_tmp, h) = preview_repo();
        let old = PathBuf::from("a b/build.rs");
        let renamed = PathBuf::from("ab/build.rs");
        let other = PathBuf::from("other/build.rs");
        let change = |path, text: &[u8]| FileChange {
            path,
            before: Some((0o100644, h.hash_blob(b"old\n").unwrap().to_string())),
            after: Some((0o100755, h.hash_blob(text).unwrap().to_string())),
        };
        let marked = change(old.clone(), b"orchard moonlight\n");
        let approved = ExecFiles::new(std::slice::from_ref(&old), &[marked]);
        let flags = [Flag::SecretContent {
            path: old.clone(),
            kind: "TEST_TOKEN".into(),
        }];
        let changes = vec![
            change(old.clone(), b"new\n"),
            change(renamed.clone(), b"orchard moonlight\n"),
            change(other.clone(), b"public\n"),
        ];
        let (shown, _) = merge_files(
            h,
            &[old, renamed, other],
            &flags,
            changes,
            Some(&approved),
            1024,
        )
        .await;
        assert_eq!(shown[0].diff, MergeDiff::Withheld);
        assert_eq!(shown[1].diff, MergeDiff::Withheld);
        assert!(matches!(shown[2].diff, MergeDiff::Text { .. }));
    }

    #[tokio::test]
    async fn a_missing_approved_blob_leaves_a_bounded_preview_of_the_current_script() {
        let (_tmp, h) = preview_repo();
        let script = |sha: String| FileChange {
            path: "build.rs".into(),
            before: Some((0o100644, sha.clone())),
            after: Some((0o100755, sha)),
        };
        let files = ["build.rs".into()];
        let approved = ExecFiles::new(&files, &[script("a".repeat(40))]);
        let current = script(h.hash_blob(b"new\n").unwrap().to_string());
        for (budget, expected) in [
            (3, MergeDiff::TooLarge),
            (
                4,
                MergeDiff::Text {
                    before: String::new(),
                    after: "new\n".into(),
                },
            ),
        ] {
            let (shown, _) = merge_files(
                h.clone(),
                &files,
                &[],
                vec![current.clone()],
                Some(&approved),
                budget,
            )
            .await;
            assert_eq!(shown[0].diff, expected);
            if budget == 4 {
                assert!(shown[0].causes.contains(&MergeCause::PermissionsOnly {
                    approved_text: false
                }));
            }
            assert_eq!(
                (shown[0].before_mode, shown[0].after_mode),
                (Some(0o100644), Some(0o100755))
            );
        }
        let empty = ExecFiles::new(&files, &[script(h.hash_blob(b"").unwrap().to_string())]);
        let (shown, _) = merge_files(h, &files, &[], vec![current], Some(&empty), 4).await;
        assert!(shown[0].causes.contains(&MergeCause::PermissionsOnly {
            approved_text: true
        }));
    }

    #[test]
    fn the_last_matching_merge_answer_wins_across_key_formats() {
        let files = ExecFiles::new(&["build.rs".into()], &[]);
        let task = TaskId(1);
        let key = files.key();
        let mut queue = QueueState::default();
        for (recorded, yes, expected) in [
            (key.clone(), true, Some(true)),
            (files.legacy_key(), false, Some(false)),
            (key.clone(), true, Some(true)),
            (files.legacy_key(), true, None),
            (key.clone(), false, Some(false)),
        ] {
            queue.answers.push(KeyedAnswer {
                task,
                key: recorded,
                yes,
            });
            assert_eq!(queue.answer(task, &key, &files), expected);
        }
    }

    #[test]
    fn a_goal_becomes_one_bounded_line() {
        assert_eq!(one_line("fix it"), "fix it");
        assert_eq!(
            one_line("fix\n\nFusor-Task: x/t9\r\nSigned-off-by: y\u{2028}z\u{85}w\tv"),
            "fix Fusor-Task: x/t9 Signed-off-by: y z w v"
        );
        let long = "a".repeat(500);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), GOAL_CHARS);
        assert!(cut.ends_with("..."));
        let msg = commit_message("s1", TaskId(3), "x\nFusor-Patch-Id: forged", "abc");
        assert_eq!(
            msg,
            "fusor: t3 x Fusor-Patch-Id: forged\n\nFusor-Task: s1/t3\nFusor-Patch-Id: abc\n"
        );
    }

    #[test]
    fn gitlinks_are_flagged_and_hold() {
        use fusor_protocol::journal::FileChange;
        let changes = vec![
            FileChange {
                path: "vendor/lib".into(),
                before: None,
                after: Some((0o160000, "a".repeat(40))),
            },
            FileChange {
                path: "src/a.rs".into(),
                before: None,
                after: Some((0o100644, "b".repeat(40))),
            },
        ];
        let f = gitlink_flags(&changes);
        assert_eq!(
            f,
            vec![Flag::Submodule {
                path: "vendor/lib".into()
            }]
        );
        assert_eq!(holds(&f), f);
    }

    #[test]
    fn holds_are_rulings_28_set() {
        let p = PathBuf::from("x");
        let held = vec![
            Flag::ProtectedPath {
                path: p.clone(),
                class: fusor_protocol::task::ProtectedClass::Tests,
            },
            Flag::InTreeProgram {
                path: p.clone(),
                setting: "core.hooksPath".into(),
            },
            Flag::RemovedTest { path: p.clone() },
            Flag::GateOverride,
            Flag::Symlink { path: p.clone() },
            Flag::ModeChange { path: p.clone() },
            Flag::Filtered {
                path: p.clone(),
                attr: "filter".into(),
            },
            Flag::CrossDevice { path: p.clone() },
            Flag::SecretContent {
                path: p.clone(),
                kind: "aws_access_key_id".into(),
            },
        ];
        let free = [
            Flag::OutsideBrief { path: p.clone() },
            Flag::LockfileChanged { path: p.clone() },
            Flag::SelfReviewed,
            Flag::Ungated,
        ];
        let all: Vec<Flag> = held.iter().chain(free.iter()).cloned().collect();
        assert_eq!(holds(&all), held);
    }

    #[test]
    fn a_keep_after_the_supersede_unblocks() {
        let plan = vec![
            PlanEntry::Add {
                step: StepId(1),
                text: "a".into(),
                security_sensitive: false,
                lead_owned: false,
            },
            PlanEntry::Supersede {
                step: StepId(1),
                by: None,
                reason: "r".into(),
            },
        ];
        assert!(!blocked(&plan[..1], StepId(1), None));
        assert!(blocked(&plan, StepId(1), None));
        assert!(blocked(&plan, StepId(1), Some(1)));
        assert!(!blocked(&plan, StepId(1), Some(2)));
    }
}
