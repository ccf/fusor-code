//! The task state machine: the spec's State machine table as one pure function.
//!
//! [`next`] takes a task's state and an [`Event`] and returns the next state, or
//! [`Invalid`] when the table has no row for the pair. It does no I/O; the caller journals
//! and acts on the [`Step`]. Every row of the table is implemented, including the rows that
//! later plans own and plan 1 never emits (Ruling 36): Setup (plan 4), Waiting and the run's
//! pause (plan 3, emitted since), and Parked answered from the review queue (M2). The integration-branch
//! rows describe landings, not tasks, and live with landing.
//!
//! Counters follow Ruling 57: lead decisions, the budget raise and takeover cycles belong to
//! the step and are shared by every task on it; attempts and the "once more" counters
//! belong to the task.

use fusor_protocol::task::{TaskKind, TaskState};

use crate::limits::Limits;

/// One event the supervisor feeds the machine: one variant per row of the table, plus the
/// rows the plan adds (Rulings 37, 55, 80 and 87).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// A slot is free and setup is ready.
    SlotFree,
    /// Setup is needed for this task's key.
    SetupNeeded,
    /// Setup finished.
    SetupDone,
    /// Setup failed. The lead's `Answer` that follows retries setup and is not charged to
    /// the cap.
    SetupFailed,
    /// The sidekick reported Done.
    ReportDone,
    /// The sidekick reported Blocked. `window` marks a sidekick nearing its own context
    /// window; the lead's `Answer` that follows is not charged to the cap.
    ReportBlocked { window: bool },
    /// The budget or wall clock ran out; the runtime wrote the result and kept partial work.
    BudgetEnded,
    /// A provider outage or crash.
    Crashed,
    /// The sidekick ended its turn without a valid `Report` (Ruling 37).
    Malformed,
    /// The lead answered.
    Answer,
    /// The lead raised the step's budget (once per step).
    RaiseBudget,
    /// The lead split the step.
    Split,
    /// The lead re-briefed the step, or restarted a task parked by a hazard (Ruling 87).
    Rebrief,
    /// The lead kept a result whose step was superseded.
    KeepSuperseded,
    /// The lead took over.
    TakeOver,
    /// The lead gave up.
    GiveUp,
    /// Acceptance failed, or a new failure against the baseline.
    GatesFailed,
    /// A gate timed out, hit an infrastructure error or a flaky test.
    GatesFlaky,
    /// The lead overrode a gate failure.
    GatesOverridden,
    /// The gates passed.
    GatesPassed,
    /// The task's step was superseded or retracted (Ruling 52).
    Superseded,
    /// The lead accepted the result in review.
    Accept,
    /// The lead rejected the result with hints.
    Reject,
    /// The diff is over the hard size limit.
    DiffTooLarge,
    /// The merged-tree gates passed.
    MergedGatesPass,
    /// A merge-queue gate timed out, hit an infrastructure error or a flaky test.
    MergeFlaky,
    /// The merge-queue rebase conflicted.
    MergeConflict,
    /// A new failure against the tip's baseline.
    MergeGatesFailed,
    /// The merge-queue rebase changed the patch ID (Ruling 37).
    PatchChanged,
    /// The lead finished the step it took over.
    TakeoverDone,
    /// The lead cannot finish the step it took over, or its takeover budget is spent (also
    /// from Takeover gates).
    TakeoverCannot,
    /// Takeover gates passed.
    TakeoverGatesPass,
    /// Takeover gates failed.
    TakeoverGatesFail,
    /// Takeover gates could not run: a second run with only `Infra` or `Flaky` outcomes
    /// (review m4). Back to Takeover without a cycle; the takeover budget bounds the loop.
    TakeoverGatesInfra,
    /// No gate is available for the takeover.
    NoGate,
    /// A provider limit; the task waits.
    ProviderLimit,
    /// Spend cap, exhausted credits, auth failure, a retired model, or the lead's provider
    /// out past backoff: the run is paused and the task keeps its state.
    ProviderPause,
    /// The task needs a person and the run is unattended.
    NeedsPerson,
    /// `auto` reviewer denials reached 3 in a row or 20 in total, unattended. Attended, the
    /// limit falls back to a prompt (Ruling 12).
    DenialLimit,
    /// The provider limit lifted (Ruling 80).
    LimitLifted,
    /// The person changed the sidekick, which removes what the task waits on or is paused
    /// for. The supervisor sends it to a Running task only while its provider's pause
    /// stands: the pause is not the machine's to know.
    SidekickChanged,
    /// The user answered a parked task from the review queue.
    UserAnswered,
    /// The user cancelled a parked task.
    UserCancelled,
    /// The user abandoned a parked task.
    UserAbandoned,
    /// `delegate.cancel`.
    Cancel,
    /// The run budget or wall clock was reached (Ruling 55).
    RunLimit,
    /// A restart (plan 5's resume).
    Restart,
    /// Plan 1's reconcile found the task left over from a crash (Ruling 80).
    Orphaned,
    /// The Query task's citations were checked.
    CitationsChecked,
    /// Executable config that the run may not approve (Rulings 53 and 68).
    ExecutableConfigRefused,
    /// An unmarked process in the task directory at `Report Done`, attended (Ruling 87).
    ForeignProcess,
    /// A policy-file hash mismatch (Ruling 87).
    Hazard,
}

/// The events of rows that later plans own; the supervisor never emits them yet
/// (Ruling 36). The review queue's answers are M2's. Waiting and the pause are emitted
/// since plan 3, and Restart since plan 5.
pub const DORMANT: &[Event] = &[
    Event::SetupNeeded,
    Event::SetupDone,
    Event::SetupFailed,
    Event::UserAnswered,
    Event::UserCancelled,
    Event::UserAbandoned,
];

/// The step's counters, shared by every task on the step (Ruling 57).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StepCounters {
    /// Lead decisions charged to the step's cap.
    pub decisions: u8,
    /// Whether the step's one budget raise is used.
    pub raised: bool,
    /// Takeover cycles on the step.
    pub takeovers: u8,
}

/// Which "once more" counters the current attempt has used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Once {
    pub running: bool,
    pub gates: bool,
    pub merge: bool,
}

/// A task's own counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskCounters {
    /// Attempts used: each gate regression or review rejection uses one.
    pub attempt: u8,
    pub once: Once,
}

/// The counters [`next`] reads and updates: the step's and the task's own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub step: StepCounters,
    pub task: TaskCounters,
}

/// What the machine needs to know beyond the state and the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cx {
    pub kind: TaskKind,
    pub unattended: bool,
    /// The state to return to after Waiting, Parked or a restart.
    pub saved: Option<TaskState>,
    /// Whether the task was parked by [`Event::Hazard`].
    pub parked_by_hazard: bool,
    /// The event that put the task into Lead decision. The Lead-decision rows that depend
    /// on how the task got there key on it. Cleared when the task runs again.
    pub entered_by: Option<Event>,
}

impl Cx {
    /// The context carried forward by a recorded move, live or replayed. An orphan
    /// parked while Waiting still needs the state it was waiting to return to.
    pub(crate) fn moved(&mut self, from: TaskState, to: TaskState, event: Option<Event>) {
        use TaskState::{LeadDecision, Parked, Waiting};
        if matches!(to, Parked | Waiting) && !matches!(from, Parked | Waiting) {
            self.saved = Some(from);
        }
        if to != Parked || from != Parked {
            self.parked_by_hazard = to == Parked && event == Some(Event::Hazard);
        }
        // Returning to an unanswered decision preserves which actions are valid.
        if to == LeadDecision
            && from != to
            && !(matches!(from, Parked | Waiting) && self.saved == Some(LeadDecision))
        {
            self.entered_by = event;
        }
        // A task runs only in a finished checkout, so an earlier failed setup is over.
        if to == TaskState::Running {
            self.entered_by = None;
        }
    }

    /// Whether the task's last setup failed and it has not run since. Its `work/` can be
    /// missing or cut off partway, so a capture would read the missing files as deletions.
    pub(crate) fn setup_failed(&self) -> bool {
        self.entered_by == Some(Event::SetupFailed)
    }

    /// An attended task of `kind` with nothing saved.
    pub const fn new(kind: TaskKind) -> Cx {
        Cx {
            kind,
            unattended: false,
            saved: None,
            parked_by_hazard: false,
            entered_by: None,
        }
    }
}

/// A valid transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub to: TaskState,
    /// Whether the transition used one of the step's attempts.
    pub uses_attempt: bool,
    /// Whether a new attempt starts, which resets the "once more" counters.
    pub new_attempt: bool,
}

/// Why an event is not valid in a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The table has no row for the state and event.
    NoRow,
    /// The step has used its lead decisions; the lead takes over or gives up.
    DecisionCap,
    /// The step has used its budget raise.
    AlreadyRaised,
    /// The event applies only to attended sessions.
    AttendedOnly,
    /// The event applies only to unattended runs.
    UnattendedOnly,
    /// The transition needs a saved state the task does not have.
    NoSavedState,
}

/// An event that is not valid in a state. The counters are unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid {
    pub from: TaskState,
    pub event: Event,
    pub why: Why,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} is not valid in {:?}: {:?}",
            self.event, self.from, self.why
        )
    }
}

impl std::error::Error for Invalid {}

/// The next state for a task in `from` on `ev`. On success the counters are updated; on
/// [`Invalid`] they are unchanged.
pub fn next(
    from: TaskState,
    ev: &Event,
    c: &mut Counters,
    cx: &Cx,
    l: &Limits,
) -> Result<Step, Invalid> {
    let mut n = *c;
    let step = transition(from, *ev, &mut n, cx, l).map_err(|why| Invalid {
        from,
        event: *ev,
        why,
    })?;
    *c = n;
    Ok(step)
}

/// The table as one match. Rows specific to a state come first, then the rows that apply
/// to every non-terminal state.
fn transition(
    from: TaskState,
    ev: Event,
    n: &mut Counters,
    cx: &Cx,
    l: &Limits,
) -> Result<Step, Why> {
    use Event as E;
    use TaskState as S;

    if from.is_terminal() {
        return Err(Why::NoRow);
    }
    let step = match (from, ev) {
        (S::Queued, E::SlotFree) => go(S::Running),
        (S::Queued, E::SetupNeeded) => go(S::Setup),
        (S::Setup, E::SetupDone) => go(S::Queued),
        (S::Setup, E::SetupFailed) => go(S::LeadDecision),

        (S::Running, E::ReportDone) => match cx.kind {
            TaskKind::Edit => go(S::Gates),
            TaskKind::Query => go(S::CitationCheck),
        },
        (S::Running, E::ReportBlocked { .. } | E::BudgetEnded) => go(S::LeadDecision),
        (S::Running, E::Crashed | E::Malformed) => once_more(&mut n.task.once.running, S::Running),
        (S::Running, E::ForeignProcess) if cx.unattended => return Err(Why::AttendedOnly),
        (S::Running, E::ForeignProcess) => go(S::LeadDecision),
        (S::CitationCheck, E::CitationsChecked) => go(S::Delivered),

        (S::LeadDecision, E::Answer) => {
            // An answer after a failed setup or a Blocked for a full context window is not
            // charged to the cap.
            if !matches!(
                cx.entered_by,
                Some(E::SetupFailed | E::ReportBlocked { window: true })
            ) {
                decide(n, l)?;
            }
            go(after_lead(cx))
        }
        (S::LeadDecision, E::RaiseBudget) => {
            if n.step.raised {
                return Err(Why::AlreadyRaised);
            }
            decide(n, l)?;
            n.step.raised = true;
            go(after_lead(cx))
        }
        // The old task is Cancelled; the supervisor queues the new ones.
        (S::LeadDecision, E::Split | E::Rebrief) => {
            decide(n, l)?;
            go(S::Cancelled)
        }
        // Only a result whose step was superseded can be kept (Ruling 52).
        (S::LeadDecision, E::KeepSuperseded) if cx.entered_by != Some(E::Superseded) => {
            return Err(Why::NoRow);
        }
        (S::LeadDecision, E::KeepSuperseded) => {
            decide(n, l)?;
            go(S::MergeQueue)
        }
        // A gate failure reaches Lead decision from Gates only through Gates once more,
        // and from Merge queue through its gates failing or flaking twice (pre-flight I21).
        (S::LeadDecision, E::GatesOverridden) => {
            let to = match cx.entered_by {
                Some(E::GatesFlaky) => S::Review,
                Some(E::MergeFlaky | E::MergeGatesFailed) => S::MergeQueue,
                _ => return Err(Why::NoRow),
            };
            decide(n, l)?;
            go(if cx.unattended { S::Parked } else { to })
        }
        // There is no complete checkout to edit after a failed setup.
        (S::LeadDecision, E::TakeOver) if cx.setup_failed() => return Err(Why::NoRow),
        (S::LeadDecision | S::Review, E::TakeOver) => take_over(n, l, false),
        (S::LeadDecision, E::GiveUp) => go(S::Abandoned),

        (S::Gates, E::GatesFailed) | (S::Review, E::Reject) => retry(n, l),
        (S::Gates, E::GatesFlaky) => once_more(&mut n.task.once.gates, S::Gates),
        (S::Gates, E::GatesOverridden) => {
            decide(n, l)?;
            go(if cx.unattended { S::Parked } else { S::Review })
        }
        (S::Gates, E::GatesPassed) => go(S::Review),

        (S::Review, E::Accept) => go(S::MergeQueue),
        (S::Review, E::DiffTooLarge) => go(S::LeadDecision),

        (S::MergeQueue, E::MergedGatesPass) => go(S::Merged),
        (S::MergeQueue, E::MergeFlaky) => once_more(&mut n.task.once.merge, S::MergeQueue),
        (S::MergeQueue, E::MergeConflict | E::MergeGatesFailed) => go(S::LeadDecision),
        (S::MergeQueue, E::PatchChanged) => go(S::Review),
        (S::MergeQueue, E::ExecutableConfigRefused) => go(if cx.unattended {
            S::Parked
        } else {
            S::LeadDecision
        }),

        (S::Queued | S::Running, E::Superseded) => go(S::Cancelled),
        (S::Gates | S::Review | S::MergeQueue, E::Superseded) => go(S::LeadDecision),

        // Earlier versions allowed a takeover after a failed setup.
        (S::Takeover, E::TakeoverDone) if cx.setup_failed() => return Err(Why::NoRow),
        (S::Takeover, E::TakeoverDone) => go(S::TakeoverGates),
        (S::Takeover, E::TakeoverCannot) => go(S::Abandoned),
        // The takeover budget spent while its gates ran (PRRT_kwDOVnmkic63JT0s).
        (S::TakeoverGates, E::TakeoverCannot) => go(S::Abandoned),
        (S::TakeoverGates, E::TakeoverGatesPass | E::NoGate) => go(S::MergeQueue),
        (S::TakeoverGates, E::TakeoverGatesFail) => take_over(n, l, false),
        (S::TakeoverGates, E::TakeoverGatesInfra) => go(S::Takeover),

        (S::Running | S::LeadDecision | S::Review | S::Takeover, E::ProviderLimit) => {
            go(S::Waiting)
        }
        // The run is paused and the task keeps its state.
        (S::Running | S::LeadDecision | S::Review | S::Takeover, E::ProviderPause) => go(from),
        (S::Waiting, E::LimitLifted) => go(saved(cx)?.ok_or(Why::NoSavedState)?),

        // A new attempt that uses none of the limit: the last one did not fail.
        (S::Waiting | S::Running, E::SidekickChanged) => {
            if from == S::Waiting && cx.saved != Some(S::Running) {
                return Err(Why::NoSavedState);
            }
            n.task.once = Once::default();
            Step {
                new_attempt: true,
                ..go(S::Running)
            }
        }

        // A hazard park is left by restart or cancel only (Ruling 87).
        (S::Parked, E::UserAnswered) if cx.parked_by_hazard => return Err(Why::NoRow),
        (S::Parked, E::UserAnswered) => go(saved(cx)?.unwrap_or(S::LeadDecision)),
        (S::Parked, E::UserCancelled) => go(S::Cancelled),
        (S::Parked, E::UserAbandoned) => go(S::Abandoned),
        // Restart after a policy change (Ruling 87): no attempt and no lead decision.
        (S::Parked, E::Rebrief) if !cx.parked_by_hazard => return Err(Why::NoRow),
        (S::Parked, E::Rebrief) if cx.unattended => return Err(Why::AttendedOnly),
        (S::Parked, E::Rebrief) => go(S::Cancelled),

        // Attended, the reviewer's denial limit falls back to a prompt (Ruling 12).
        (_, E::NeedsPerson | E::DenialLimit) if !cx.unattended => {
            return Err(Why::UnattendedOnly);
        }
        (_, E::NeedsPerson | E::DenialLimit | E::Hazard) => go(S::Parked),
        (_, E::Cancel) => go(S::Cancelled),
        // Past Review the merge queue finishes (Ruling 55).
        (S::MergeQueue, E::RunLimit) => go(S::MergeQueue),
        (_, E::RunLimit) => go(S::Parked),
        // Reconcile lets the merge queue finish its entries (Ruling 38).
        (S::MergeQueue, E::Orphaned) => return Err(Why::NoRow),
        (_, E::Orphaned) => go(S::Parked),
        (_, E::Restart) => {
            let to = match from {
                S::Waiting | S::Parked => saved(cx)?.ok_or(Why::NoSavedState)?,
                _ => match saved(cx)? {
                    None => from,
                    Some(s) if s == from => from,
                    Some(_) => return Err(Why::NoSavedState),
                },
            };
            if to == S::Running {
                once_more(&mut n.task.once.running, S::Running)
            } else {
                go(to)
            }
        }

        _ => return Err(Why::NoRow),
    };
    Ok(step)
}

fn go(to: TaskState) -> Step {
    Step {
        to,
        uses_attempt: false,
        new_attempt: false,
    }
}

/// The "once more" rows: the first time stays in `stay`, the next goes to Lead decision.
fn once_more(used: &mut bool, stay: TaskState) -> Step {
    if *used {
        go(TaskState::LeadDecision)
    } else {
        *used = true;
        go(stay)
    }
}

/// Charges one lead decision to the step's cap.
fn decide(n: &mut Counters, l: &Limits) -> Result<(), Why> {
    if n.step.decisions >= l.lead_decisions {
        return Err(Why::DecisionCap);
    }
    n.step.decisions += 1;
    Ok(())
}

/// Where an answer or a budget raise sends the task: back to Running, or, after a failed
/// setup, back to Queued so setup runs again.
fn after_lead(cx: &Cx) -> TaskState {
    if cx.setup_failed() {
        TaskState::Queued
    } else {
        TaskState::Running
    }
}

/// One takeover cycle, or Abandoned once the step's cycles are used.
fn take_over(n: &mut Counters, l: &Limits, uses_attempt: bool) -> Step {
    let to = if n.step.takeovers >= l.takeover_cycles {
        TaskState::Abandoned
    } else {
        n.step.takeovers += 1;
        TaskState::Takeover
    };
    Step {
        to,
        uses_attempt,
        new_attempt: false,
    }
}

/// The shared retry path of a gate regression and a review rejection: it uses an attempt,
/// then runs again with a fresh attempt if one remains, or goes to Takeover.
fn retry(n: &mut Counters, l: &Limits) -> Step {
    n.task.attempt = n.task.attempt.saturating_add(1);
    if n.task.attempt < l.max_attempts {
        n.task.once = Once::default();
        Step {
            to: TaskState::Running,
            uses_attempt: true,
            new_attempt: true,
        }
    } else {
        take_over(n, l, true)
    }
}

/// The saved state, which must be one a task can return to.
fn saved(cx: &Cx) -> Result<Option<TaskState>, Why> {
    match cx.saved {
        Some(s) if s.is_terminal() || matches!(s, TaskState::Waiting | TaskState::Parked) => {
            Err(Why::NoSavedState)
        }
        s => Ok(s),
    }
}
