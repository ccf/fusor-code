//! What the supervisor keeps per task and per step, the sidekick's inbox, and the brief as the
//! sidekick reads it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use async_trait::async_trait;
use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint, SpendMeter};
use fusor_protocol::ModelRef;
use fusor_protocol::journal::ClaimedRole;
use fusor_protocol::task::{
    Budget, CheckOutcome, Finding, GitSha, StepId, TaskBrief, TaskEnvelope, TaskId, TaskKind,
    TaskState,
};
use fusor_store::SessionId;
use fusor_tools::reap::TaskMark;
use tokio_util::sync::CancellationToken;

use crate::approvals::Denials;
use crate::clock::StepClock;
use crate::gates::Baseline;
use crate::machine::{Cx, StepCounters, TaskCounters};
use crate::supervisor::{Supervisor, lock};

/// One task.
pub(crate) struct Task {
    pub id: TaskId,
    pub step: StepId,
    pub brief: TaskBrief,
    pub envelope: TaskEnvelope,
    /// The role it was claimed with, kept across attempts and restarts.
    pub role: Option<ClaimedRole>,
    pub state: TaskState,
    /// Reconcile left this task alone. No driver or queue entry owns it.
    pub unreconciled: bool,
    pub counters: TaskCounters,
    pub cx: Cx,
    /// `<tasks root>/<session>/<task>`.
    pub dir: PathBuf,
    /// Cancels the task's sidekick session; a child of the supervisor's token.
    pub cancel: CancellationToken,
    /// The last capture commit.
    pub head: Option<GitSha>,
    /// The flags of `head`'s capture, set with it, so `ReadDiff` withholds the files they
    /// flag `SecretContent` from the moment `head` is readable (Ruling S11): `flags` holds
    /// the last result's, which a later capture's result replaces only when it is delivered.
    pub head_flags: Vec<fusor_protocol::task::Flag>,
    /// The task's share of the step's budget (Ruling 57).
    pub share: Arc<SpendMeter>,
    /// The task's marker, held open until its last reap (Ruling 73).
    pub mark: Option<Arc<TaskMark>>,
    /// When the task was claimed: an unreadable process started since then refuses a
    /// capture (Ruling 87).
    pub claimed_at: SystemTime,
    pub baseline: Option<Baseline>,
    /// Whether the task's driver is working on it, so its state may change or its result
    /// is not queued yet.
    pub busy: bool,
    /// Access of the provider taken by the last sidekick session.
    pub on_plan: bool,
    /// Why the provider paused the task's run (it keeps its state), or the rate limit it
    /// waits out in Waiting; cleared when the limit lifts.
    pub paused: Option<fusor_protocol::ErrorClass>,
    /// Ends the rate-limit wait the task is in. Each wait makes its own, so an end meant for
    /// one never reaches the next.
    pub wait_over: CancellationToken,
    /// The note of a new attempt that the task's own driver must start, set by a change of
    /// the sidekick while that driver still has the last one. Cleared as it starts.
    pub restart: Option<String>,
    /// What the latest attempt was told beside the brief, the lead's answers to it included.
    pub note: String,
    /// Rate-limit waits in a row with no reset time, which double each wait.
    pub limit_waits: u32,
    /// The sidekick slot while the task is Running (Ruling 9); released when it leaves.
    pub slot: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Whether a sidekick session is paused in its inbox for the lead's decision (a Blocked
    /// report, or the budget or wall clock ending), so an answer or a raise resumes it.
    pub waiting: bool,
    /// What resumes the waiting session: the lead's answer, or the note of a raise.
    pub resume: Option<String>,
    /// The task's last sidekick session, whose transcript a retry's notes point at.
    pub session: Option<SessionId>,
    /// The latest attempt's model, set as its session is marked live; `None` before the
    /// first attempt.
    pub model: Option<ModelRef>,
    /// Every sidekick session the task ran, in order, whose transcripts a takeover stores
    /// for the lead (Ruling 42).
    pub sessions: Vec<SessionId>,
    /// Whether the task has entered Takeover, so the circuit breaker counts it once.
    pub taken_over: bool,
    /// Captures of the lead's work at `finish_takeover`, which name their refs.
    pub takeover_captures: u32,
    /// Preview workers and reviews still borrowing this checkout and its refs.
    pub previews: usize,
    /// The gate logs the runtime stored for the task as `gate_log` blobs, by their runtime
    /// name, oldest first: a takeover lists these and never reads notes/ (review m5).
    pub gate_logs: Vec<(String, fusor_protocol::BlobRef)>,
    /// The outcomes of the task's last gate run, which `override_gate` journals.
    pub checks: BTreeMap<String, CheckOutcome>,
    /// The plan's length when the lead kept the task's superseded result (Ruling 52): a
    /// supersede or retract journalled before it does not send the task back.
    pub kept_at: Option<usize>,
    /// Partial-work captures made in the current attempt, which name their refs.
    pub partials: u32,
    /// The task's driver generation: bumped each time a decision starts a new driver, so a
    /// replaced driver's idle leaves the new one's busy flag and slot alone.
    pub generation: u64,
    /// Whether a `TaskResult` for the task's current work has reached the lead; reset when
    /// the task runs again. `keep_superseded` needs one (review M1).
    pub delivered: bool,
    /// A Query's findings as the citation check left them, with the count it dropped and,
    /// of those, how many were past `Limits::query_findings_max` and so unchecked, for the
    /// next result: a Query's result carries only these, so an unchecked finding never
    /// reaches the lead (Task 14).
    pub checked: Option<(Vec<Finding>, usize, usize)>,
    /// Only the current scout attempt can supply findings.
    pub evidence: Option<Arc<fusor_tools::EvidenceBook>>,
    pub scout_git: crate::scout_git::ScoutGit,
    pub observations: Vec<fusor_protocol::evidence::Observation>,
    pub finding_count: usize,
    /// The sidekick's approvals now pending: while any is, the step clock stops (Ruling 44).
    pub asks_pending: u32,
    /// The reviewer's denials of the task's asks (Ruling 12).
    pub denials: Denials,
    /// Whether the task's asks go to the user, after the reviewer's denial limit in an
    /// attended session (Ruling 12).
    pub user_channel: bool,
    /// The base policy's rebuild generation when the task was claimed (Ruling 87).
    pub policy_gen: u64,
    /// The mode at claim, kept across sidekick sessions and policy reloads (Ruling T11).
    pub mode: fusor_policy::PermissionMode,
    /// The overlay of the task's current sidekick session, which a policy rebuild reaches it
    /// through.
    pub overlay: Option<Arc<fusor_policy::PolicyOverlay>>,
    /// Whether a sidekick session of the task runs now, paused or not: only such a task can
    /// go on under an old policy, so only it is cancelled when a rebuild cannot build its
    /// own (Task 17).
    pub session_live: bool,
    /// The flags of the task's last result, which the merge queue computes again over.
    pub flags: Vec<fusor_protocol::task::Flag>,
    /// The range the lead reviewed when it is not `(base_sha, head)`: after the merge queue
    /// changed the patch ID, the tip it rebased onto and the rebased commit (Ruling 37).
    pub reviewed: Option<(fusor_protocol::task::GitSha, fusor_protocol::task::GitSha)>,
    /// The outcomes of the task's last merged-tree gate run, which `override_gate` journals
    /// from a merge-gate failure (Task 17).
    pub merge_checks: BTreeMap<String, CheckOutcome>,
    /// The checks a `GateOverride` named, with the attempt it was given in: they count as
    /// passing in that attempt's merged-tree gates (Task 10).
    pub overridden: Option<(u8, std::collections::BTreeSet<String>)>,
    /// Whether the task waits in Merge queue, out of the queue's order, for an approval
    /// nobody could answer: it asks again at the lead's next tool call, or when another
    /// entry arrives (Ruling 70).
    pub merge_deferred: bool,
    /// The identity of the task's queue entry, while it has one: each move into Merge queue
    /// makes a new entry, so a merge run of an entry withdrawn since writes nothing (PR #47).
    pub queue_entry: Option<u64>,
    /// The cancel token of that entry, a child of the task's: withdrawing the entry cancels
    /// it, so a run of the entry stops waiting on an ask or a gate run at once.
    pub entry_cancel: Option<tokio_util::sync::CancellationToken>,
    /// The `exec_key` whose deferral the lead was last told of: a re-ask that nobody can
    /// answer again is silent, so it never wakes the lead again (Task 17).
    pub deferral_told: Option<String>,
    /// Rebased commits kept for review, which name their refs.
    pub rebased: u32,
}

impl Task {
    pub fn scout(&self) -> bool {
        self.envelope.base_sha.is_none()
    }

    /// Adds what the lead tells the attempt in its own conversation, which a new one lacks.
    pub fn told(&mut self, text: &str) {
        if !self.note.is_empty() {
            self.note.push('\n');
        }
        self.note.push_str(text);
    }

    /// Child sessions arrive in creation order, including on resume.
    pub fn record_session(&mut self, session: SessionId, model: ModelRef) {
        self.sessions.push(session);
        self.session = Some(session);
        self.model = Some(model);
    }

    /// Whether the runtime advances the task without the lead (Ruling 51).
    pub fn runtime_advances(&self) -> bool {
        if self.unreconciled {
            return false;
        }
        self.busy
            || self.paused.is_none()
                && !self.merge_deferred
                && matches!(
                    self.state,
                    TaskState::Queued
                        | TaskState::Setup
                        | TaskState::Running
                        | TaskState::Gates
                        | TaskState::CitationCheck
                        | TaskState::MergeQueue
                        | TaskState::TakeoverGates
                )
    }

    /// Whether the supervisor is responsible for a nonterminal, unparked task.
    pub fn live(&self) -> bool {
        !self.unreconciled && !self.state.is_terminal() && self.state != TaskState::Parked
    }
}

/// One step's shared state (Ruling 57).
pub(crate) struct StepState {
    pub meter: Arc<SpendMeter>,
    pub counters: StepCounters,
    pub clock: Arc<StepClock>,
    /// The step's budget as first claimed, before any raise; a raise is a share of it.
    pub budget: Budget,
    /// The takeover's own budget, made on the step's first entry to Takeover and never
    /// refilled (review M1).
    pub takeover: Option<crate::takeover::TakeoverMeter>,
}

/// A sidekick's inbox: each safe point re-checks the policy files, rebuilding the policy on a
/// change (Ruling 87), and reports the step's deadline, or a deadline at once when the task
/// has left Running, so a parked or cancelled task sends no further request. A Blocked
/// report and the budget or wall clock ending wait here for the lead's decision, so an answer
/// or a raise resumes the same context (Ruling 67). A rate limit waits here too, without
/// adding a message to the conversation.
pub(crate) struct TaskInbox {
    pub clock: Arc<StepClock>,
    pub sup: Weak<Supervisor>,
    pub id: TaskId,
}

#[async_trait]
impl Inbox for TaskInbox {
    async fn at_safe_point(&self) -> SafePoint {
        let gone = match self.sup.upgrade() {
            Some(sup) => {
                sup.check_policy().await;
                !lock(&sup.state)
                    .tasks
                    .get(&self.id)
                    .is_some_and(|t| t.state == TaskState::Running && !t.cancel.is_cancelled())
            }
            None => true,
        };
        SafePoint {
            events: Vec::new(),
            deadline: gone || self.clock.expired(),
        }
    }

    /// Before each tool call: a policy change applies from this call (Ruling 87).
    async fn before_call(&self) {
        if let Some(sup) = self.sup.upgrade() {
            sup.check_policy().await;
            sup.refresh_scout(self.id).await;
        }
    }

    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        let sup = self.sup.upgrade()?;
        sup.sidekick_pause(self.id, why, cancel).await
    }
}

/// The brief as the sidekick's first user message: rendered from the envelope and the brief,
/// lead text only, never a nonce (Ruling 59).
pub(crate) fn render_brief(env: &TaskEnvelope, brief: &TaskBrief, attempt_note: &str) -> String {
    let mut s = String::new();
    let kind = match brief.kind {
        TaskKind::Edit => "edit",
        TaskKind::Query => "query",
    };
    let _ = writeln!(
        s,
        "<task id=\"{}\" step=\"{}\" kind=\"{kind}\" base=\"{}\">",
        env.task_id,
        env.plan_ref.step,
        env.base_sha.as_ref().map_or("live", GitSha::as_str)
    );
    let _ = writeln!(s, "Goal: {}", brief.goal);
    if !brief.files.is_empty() {
        let _ = writeln!(s, "Files:");
        for f in &brief.files {
            let _ = writeln!(s, "- {}", f.display());
        }
    }
    if !brief.constraints.is_empty() {
        let _ = writeln!(s, "Constraints:");
        for c in &brief.constraints {
            let _ = writeln!(s, "- {c}");
        }
    }
    if !brief.acceptance.is_empty() {
        let _ = writeln!(
            s,
            "Acceptance commands (the runtime runs each in a fresh checkout after you report):"
        );
        for a in &brief.acceptance {
            let _ = writeln!(s, "- `{}` (timeout {} s)", a.command, a.timeout_s);
        }
    }
    let _ = writeln!(
        s,
        "You may edit tests: {}",
        if env.base_sha.is_some() && brief.may_edit_tests {
            "yes"
        } else {
            "no"
        }
    );
    if !brief.hints.is_empty() {
        let _ = writeln!(s, "Hints:");
        for h in &brief.hints {
            let _ = writeln!(s, "- {h}");
        }
    }
    let _ = writeln!(
        s,
        "Budget: ${}.{:02} and {} s of wall clock.",
        brief.budget.usd_cents / 100,
        brief.budget.usd_cents % 100,
        brief.budget.wall_clock_s
    );
    if !attempt_note.is_empty() {
        let _ = writeln!(s, "{attempt_note}");
    }
    if env.base_sha.is_none() {
        s.push_str("You are scouting live in the user's working directory. Read and search only. In Report, use each observation id as the finding's path. Quote the exact complete lines without display numbers, with start_line and end_line as shown. Never quote across cuts. State any gaps or uncertainty.\n");
    } else if brief.kind == TaskKind::Query {
        let _ = writeln!(
            s,
            "This is a query: answer with findings in your Report. Each cites a file of the \
             base commit by its path from the repository root, its first and last line \
             (counted from 1) and text quoted exactly from those lines. The runtime checks \
             each citation against the base commit and drops those that do not match; \
             changes you make to files are discarded."
        );
    }
    let _ = writeln!(s, "When you are done, or blocked, call Report once.");
    s.push_str("</task>");
    s
}
