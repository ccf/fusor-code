//! What the supervisor keeps per task and per step, the sidekick's inbox, and the brief as the
//! sidekick reads it.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint, SpendMeter};
use fusor_protocol::task::{GitSha, StepId, TaskBrief, TaskEnvelope, TaskId, TaskKind, TaskState};
use fusor_tools::reap::TaskMark;
use tokio_util::sync::CancellationToken;

use crate::clock::StepClock;
use crate::gates::Baseline;
use crate::machine::{Cx, StepCounters, TaskCounters};

/// One task.
pub(crate) struct Task {
    pub id: TaskId,
    pub step: StepId,
    pub brief: TaskBrief,
    pub envelope: TaskEnvelope,
    pub state: TaskState,
    pub counters: TaskCounters,
    pub cx: Cx,
    /// `<tasks root>/<session>/<task>`.
    pub dir: PathBuf,
    /// Cancels the task's sidekick session; a child of the supervisor's token.
    pub cancel: CancellationToken,
    /// The last capture commit.
    pub head: Option<GitSha>,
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
    /// Whether the provider paused the task's run (it keeps its state, or waits).
    pub paused: bool,
    /// The sidekick slot while the task is Running (Ruling 9); released when it leaves.
    pub slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Task {
    /// Whether the runtime advances the task without the lead (Ruling 51).
    pub fn runtime_advances(&self) -> bool {
        self.busy
            || !self.paused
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

    /// Whether the task is not finished: neither terminal nor Parked.
    pub fn live(&self) -> bool {
        !self.state.is_terminal() && self.state != TaskState::Parked
    }
}

/// One step's shared state (Ruling 57).
pub(crate) struct StepState {
    pub meter: Arc<SpendMeter>,
    pub counters: StepCounters,
    pub clock: Arc<StepClock>,
}

/// A sidekick's inbox: its safe points report the step's deadline, and every pause ends the
/// session, so the supervisor acts on its outcome. Task 13 answers a Blocked here instead.
pub(crate) struct TaskInbox {
    pub clock: Arc<StepClock>,
}

#[async_trait]
impl Inbox for TaskInbox {
    async fn at_safe_point(&self) -> SafePoint {
        SafePoint {
            events: Vec::new(),
            deadline: self.clock.expired(),
        }
    }

    async fn wait(&self, _why: Pause, _cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        None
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
        env.task_id, env.plan_ref.step, env.base_sha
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
        if brief.may_edit_tests { "yes" } else { "no" }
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
    let _ = writeln!(s, "When you are done, or blocked, call Report once.");
    s.push_str("</task>");
    s
}
