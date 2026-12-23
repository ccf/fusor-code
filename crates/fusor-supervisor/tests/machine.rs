//! The task state machine, row by row against the spec's State machine table.

use fusor_protocol::task::{TaskKind, TaskState};
use fusor_supervisor::Limits;
use fusor_supervisor::machine::{
    Counters, Cx, DORMANT, Event, Invalid, Once, Step, StepCounters, TaskCounters, Why, next,
};

use Event as E;
use TaskState as S;

const SPEC: &str = include_str!("../../../docs/specs/2026-11-12-fusion-architecture.md");

const ALL_STATES: [S; 16] = [
    S::Queued,
    S::Setup,
    S::Running,
    S::Gates,
    S::CitationCheck,
    S::LeadDecision,
    S::Review,
    S::MergeQueue,
    S::Merged,
    S::Takeover,
    S::TakeoverGates,
    S::Waiting,
    S::Parked,
    S::Cancelled,
    S::Abandoned,
    S::Delivered,
];

const ALL_EVENTS: [E; 53] = [
    E::SlotFree,
    E::SetupNeeded,
    E::SetupDone,
    E::SetupFailed,
    E::ReportDone,
    E::ReportBlocked { window: false },
    E::ReportBlocked { window: true },
    E::BudgetEnded,
    E::Crashed,
    E::Malformed,
    E::Answer,
    E::RaiseBudget,
    E::Split,
    E::Rebrief,
    E::KeepSuperseded,
    E::TakeOver,
    E::GiveUp,
    E::GatesFailed,
    E::GatesFlaky,
    E::GatesOverridden,
    E::GatesPassed,
    E::Superseded,
    E::Accept,
    E::Reject,
    E::DiffTooLarge,
    E::MergedGatesPass,
    E::MergeFlaky,
    E::MergeConflict,
    E::MergeGatesFailed,
    E::PatchChanged,
    E::TakeoverDone,
    E::TakeoverCannot,
    E::TakeoverGatesPass,
    E::TakeoverGatesFail,
    E::TakeoverGatesInfra,
    E::NoGate,
    E::ProviderLimit,
    E::ProviderPause,
    E::NeedsPerson,
    E::DenialLimit,
    E::LimitLifted,
    E::SidekickChanged,
    E::UserAnswered,
    E::UserCancelled,
    E::UserAbandoned,
    E::Cancel,
    E::RunLimit,
    E::Restart,
    E::Orphaned,
    E::CitationsChecked,
    E::ExecutableConfigRefused,
    E::ForeignProcess,
    E::Hazard,
];

fn non_terminal() -> Vec<S> {
    ALL_STATES
        .into_iter()
        .filter(|s| !s.is_terminal())
        .collect()
}

/// The states that call a model: the sidekick's Running and the lead's own states.
const CALLING_A_MODEL: [S; 4] = [S::Running, S::LeadDecision, S::Review, S::Takeover];

const EDIT: Cx = Cx::new(TaskKind::Edit);
const QUERY: Cx = Cx::new(TaskKind::Query);
const UNATTENDED: Cx = Cx {
    unattended: true,
    ..Cx::new(TaskKind::Edit)
};

fn fresh() -> Counters {
    Counters::default()
}

fn attempts_used(n: u8) -> Counters {
    Counters {
        task: TaskCounters {
            attempt: n,
            once: Once::default(),
        },
        ..Counters::default()
    }
}

fn once(running: bool, gates: bool, merge: bool) -> Counters {
    Counters {
        task: TaskCounters {
            attempt: 0,
            once: Once {
                running,
                gates,
                merge,
            },
        },
        ..Counters::default()
    }
}

fn takeovers(n: u8) -> Counters {
    Counters {
        step: StepCounters {
            takeovers: n,
            ..StepCounters::default()
        },
        ..Counters::default()
    }
}

fn entered_by(ev: E) -> Cx {
    Cx {
        entered_by: Some(ev),
        ..EDIT
    }
}

fn saved(s: S) -> Cx {
    Cx {
        saved: Some(s),
        ..EDIT
    }
}

/// One assertion: from `from` on `ev`, with `c` and `cx`, the machine goes to `to`.
/// `saved_target` marks a case whose target is the task's saved state, which the spec's
/// Next-state cell names as "the saved state".
struct Case {
    from: S,
    ev: E,
    c: Counters,
    cx: Cx,
    to: S,
    saved_target: bool,
}

impl Case {
    fn saved(self) -> Case {
        Case {
            saved_target: true,
            ..self
        }
    }
}

fn case(from: S, ev: E, to: S) -> Case {
    Case {
        from,
        ev,
        c: fresh(),
        cx: EDIT,
        to,
        saved_target: false,
    }
}

fn case_with(from: S, ev: E, c: Counters, cx: Cx, to: S) -> Case {
    Case {
        from,
        ev,
        c,
        cx,
        to,
        saved_target: false,
    }
}

/// One row of the spec's table: its State, Event and Next-state cells verbatim, and the
/// cases that pin it.
struct Row {
    state: &'static str,
    event: &'static str,
    next: &'static str,
    cases: Vec<Case>,
}

fn row(state: &'static str, event: &'static str, next: &'static str, cases: Vec<Case>) -> Row {
    Row {
        state,
        event,
        next,
        cases,
    }
}

/// Every task row of the State machine table, in the table's order, as the spec states
/// it. The integration-branch rows describe landings, not tasks, and are listed in
/// [`LANDING_ROWS`].
fn table() -> Vec<Row> {
    let nt = non_terminal();
    vec![
        row(
            "Queued",
            "Slot free and setup ready",
            "Running",
            vec![case(S::Queued, E::SlotFree, S::Running)],
        ),
        row(
            "Running",
            "Report says Done, Edit task",
            "Gates",
            vec![case(S::Running, E::ReportDone, S::Gates)],
        ),
        row(
            "Running",
            "Report says Done, Query task",
            "Citation check, then Delivered",
            vec![
                case_with(S::Running, E::ReportDone, fresh(), QUERY, S::CitationCheck),
                case_with(
                    S::CitationCheck,
                    E::CitationsChecked,
                    fresh(),
                    QUERY,
                    S::Delivered,
                ),
            ],
        ),
        row(
            "Running",
            "Report says Blocked",
            "Lead decision",
            vec![
                case(
                    S::Running,
                    E::ReportBlocked { window: false },
                    S::LeadDecision,
                ),
                case(
                    S::Running,
                    E::ReportBlocked { window: true },
                    S::LeadDecision,
                ),
            ],
        ),
        row(
            "Running",
            "Budget or wall clock ends; the runtime writes the result and keeps partial work",
            "Lead decision",
            vec![case(S::Running, E::BudgetEnded, S::LeadDecision)],
        ),
        row(
            "Running",
            "Provider outage, crash or malformed report",
            "Running once more, then Lead decision",
            vec![
                case(S::Running, E::Crashed, S::Running),
                case_with(
                    S::Running,
                    E::Crashed,
                    once(true, false, false),
                    EDIT,
                    S::LeadDecision,
                ),
                case(S::Running, E::Malformed, S::Running),
                case_with(
                    S::Running,
                    E::Malformed,
                    once(true, false, false),
                    EDIT,
                    S::LeadDecision,
                ),
            ],
        ),
        row(
            "Lead decision",
            "Answer, or raise the budget once per step, by a bounded share of the run's remaining budget",
            "Running, same attempt",
            vec![
                case(S::LeadDecision, E::Answer, S::Running),
                case(S::LeadDecision, E::RaiseBudget, S::Running),
            ],
        ),
        row(
            "Lead decision",
            "Split or re-brief",
            "Old task Cancelled; new task Queued",
            vec![
                case(S::LeadDecision, E::Split, S::Cancelled),
                case(S::LeadDecision, E::Rebrief, S::Cancelled),
            ],
        ),
        row(
            "Lead decision",
            "Keep a superseded result",
            "Merge queue",
            vec![case_with(
                S::LeadDecision,
                E::KeepSuperseded,
                fresh(),
                entered_by(E::Superseded),
                S::MergeQueue,
            )],
        ),
        row(
            "Lead decision",
            "Take over",
            "Takeover",
            vec![case(S::LeadDecision, E::TakeOver, S::Takeover)],
        ),
        row(
            "Lead decision",
            "Give up",
            "Abandoned",
            vec![case(S::LeadDecision, E::GiveUp, S::Abandoned)],
        ),
        row(
            "Gates",
            "Acceptance fails, or a new failure against the baseline",
            "Running if attempts remain, else Takeover",
            vec![
                case(S::Gates, E::GatesFailed, S::Running),
                case_with(
                    S::Gates,
                    E::GatesFailed,
                    attempts_used(1),
                    EDIT,
                    S::Takeover,
                ),
            ],
        ),
        row(
            "Gates",
            "Timeout, infrastructure error or flaky test",
            "Gates once more, then Lead decision",
            vec![
                case(S::Gates, E::GatesFlaky, S::Gates),
                case_with(
                    S::Gates,
                    E::GatesFlaky,
                    once(false, true, false),
                    EDIT,
                    S::LeadDecision,
                ),
            ],
        ),
        row(
            "Gates",
            "Lead overrides a failure, shown to the user as a labelled event",
            "Review; Parked if unattended",
            vec![
                case(S::Gates, E::GatesOverridden, S::Review),
                case_with(S::Gates, E::GatesOverridden, fresh(), UNATTENDED, S::Parked),
            ],
        ),
        row(
            "Gates",
            "Passes",
            "Review",
            vec![case(S::Gates, E::GatesPassed, S::Review)],
        ),
        row(
            "Gates or Review",
            "Step superseded",
            "Lead decision",
            vec![
                case(S::Gates, E::Superseded, S::LeadDecision),
                case(S::Review, E::Superseded, S::LeadDecision),
            ],
        ),
        row(
            "Review",
            "Accept",
            "Merge queue",
            vec![case(S::Review, E::Accept, S::MergeQueue)],
        ),
        row(
            "Review",
            "Reject with hints",
            "Running if attempts remain, else Takeover",
            vec![
                case(S::Review, E::Reject, S::Running),
                case_with(S::Review, E::Reject, attempts_used(1), EDIT, S::Takeover),
            ],
        ),
        row(
            "Review",
            "Take over",
            "Takeover",
            vec![case(S::Review, E::TakeOver, S::Takeover)],
        ),
        row(
            "Review",
            "Diff over the hard size limit",
            "Lead decision, to split",
            vec![case(S::Review, E::DiffTooLarge, S::LeadDecision)],
        ),
        row(
            "Merge queue",
            "Merged-tree gates pass",
            "Merged",
            vec![case(S::MergeQueue, E::MergedGatesPass, S::Merged)],
        ),
        row(
            "Merge queue",
            "Timeout, infrastructure error or flaky test",
            "Merge queue once more, then Lead decision",
            vec![
                case(S::MergeQueue, E::MergeFlaky, S::MergeQueue),
                case_with(
                    S::MergeQueue,
                    E::MergeFlaky,
                    once(false, false, true),
                    EDIT,
                    S::LeadDecision,
                ),
            ],
        ),
        row(
            "Merge queue",
            "Conflict, new failure against the tip's baseline, or step superseded",
            "Lead decision",
            vec![
                case(S::MergeQueue, E::MergeConflict, S::LeadDecision),
                case(S::MergeQueue, E::MergeGatesFailed, S::LeadDecision),
                case(S::MergeQueue, E::Superseded, S::LeadDecision),
            ],
        ),
        row(
            "Takeover",
            "Lead finishes the step",
            "Takeover gates",
            vec![case(S::Takeover, E::TakeoverDone, S::TakeoverGates)],
        ),
        row(
            "Takeover",
            "Lead cannot finish, or a delegated step or unattended run reaches the takeover cap",
            "Abandoned",
            vec![
                case(S::Takeover, E::TakeoverCannot, S::Abandoned),
                case_with(
                    S::TakeoverGates,
                    E::TakeoverGatesFail,
                    takeovers(2),
                    EDIT,
                    S::Abandoned,
                ),
                case_with(
                    S::LeadDecision,
                    E::TakeOver,
                    takeovers(2),
                    EDIT,
                    S::Abandoned,
                ),
            ],
        ),
        row(
            "Takeover gates",
            "Pass",
            "Merge queue, flagged self-reviewed",
            vec![case(S::TakeoverGates, E::TakeoverGatesPass, S::MergeQueue)],
        ),
        row(
            "Takeover gates",
            "Fail",
            "Takeover",
            vec![case(S::TakeoverGates, E::TakeoverGatesFail, S::Takeover)],
        ),
        row(
            "Any state calling a model",
            "Provider limit",
            "Waiting, then back to the saved state",
            CALLING_A_MODEL
                .iter()
                .map(|&s| case(s, E::ProviderLimit, S::Waiting))
                .chain([case_with(
                    S::Waiting,
                    E::LimitLifted,
                    fresh(),
                    saved(S::Review),
                    S::Review,
                )
                .saved()])
                .collect(),
        ),
        row(
            "Waiting, saved state Running",
            "The person changes the sidekick to another model, not on a stopped plan",
            "Running, as a new attempt on the new sidekick",
            vec![case_with(
                S::Waiting,
                E::SidekickChanged,
                fresh(),
                saved(S::Running),
                S::Running,
            )],
        ),
        row(
            "Running, paused by the sidekick's provider",
            "The person changes the sidekick, not to a stopped plan, and the change removes the cause",
            "Running, as a new attempt on the new sidekick",
            vec![case(S::Running, E::SidekickChanged, S::Running)],
        ),
        row(
            "Any non-terminal",
            "Needs a person and the run is unattended, or `auto` denials reach 3 in a row or 20 in total",
            "Parked; other tasks continue",
            nt.iter()
                .map(|&s| case_with(s, E::NeedsPerson, fresh(), UNATTENDED, S::Parked))
                .chain(
                    nt.iter()
                        .map(|&s| case_with(s, E::DenialLimit, fresh(), UNATTENDED, S::Parked)),
                )
                .collect(),
        ),
        row(
            "Parked",
            "The user answers from the review queue",
            "The saved state, or Lead decision if the lead must choose",
            vec![
                case_with(
                    S::Parked,
                    E::UserAnswered,
                    fresh(),
                    saved(S::Running),
                    S::Running,
                )
                .saved(),
                case(S::Parked, E::UserAnswered, S::LeadDecision),
            ],
        ),
        row(
            "Parked",
            "The user cancels or abandons",
            "Cancelled or Abandoned",
            vec![
                case(S::Parked, E::UserCancelled, S::Cancelled),
                case(S::Parked, E::UserAbandoned, S::Abandoned),
            ],
        ),
        row(
            "Any non-terminal",
            "`delegate.cancel`, or the step is superseded while Queued or Running",
            "Cancelled",
            nt.iter()
                .map(|&s| case(s, E::Cancel, S::Cancelled))
                .chain([
                    case(S::Queued, E::Superseded, S::Cancelled),
                    case(S::Running, E::Superseded, S::Cancelled),
                ])
                .collect(),
        ),
        row(
            "Any non-terminal",
            "Run budget or wall clock reached",
            "Past Review: finish the merge queue. Otherwise Parked",
            nt.iter()
                .map(|&s| {
                    let to = if s == S::MergeQueue {
                        S::MergeQueue
                    } else {
                        S::Parked
                    };
                    case(s, E::RunLimit, to)
                })
                .collect(),
        ),
        row(
            "Any non-terminal",
            "Restart",
            "Reconcile from the journal and kill leftover process trees, then the saved state. In-flight tool calls fail, and Running resumes up to the cap, then Lead decision",
            nt.iter()
                .filter(|&&s| !matches!(s, S::Waiting | S::Parked))
                .map(|&s| case(s, E::Restart, s).saved())
                .chain([
                    case_with(
                        S::Running,
                        E::Restart,
                        once(true, false, false),
                        EDIT,
                        S::LeadDecision,
                    ),
                    case_with(
                        S::Waiting,
                        E::Restart,
                        fresh(),
                        saved(S::Running),
                        S::Running,
                    )
                    .saved(),
                    case_with(S::Parked, E::Restart, fresh(), saved(S::Review), S::Review).saved(),
                ])
                .collect(),
        ),
        row(
            "Any state calling a model",
            "Spend cap, exhausted credits, auth failure or retired model; or the lead's provider stays out past backoff",
            "Saved state kept, and the run is Paused",
            CALLING_A_MODEL
                .iter()
                .map(|&s| case(s, E::ProviderPause, s).saved())
                .collect(),
        ),
        row(
            "Queued",
            "Setup needed for this key",
            "Setup, shared by tasks with the same key; the step clock does not run",
            vec![case(S::Queued, E::SetupNeeded, S::Setup)],
        ),
        row(
            "Setup",
            "Done",
            "Queued",
            vec![case(S::Setup, E::SetupDone, S::Queued)],
        ),
        row(
            "Setup",
            "Fails",
            "Lead decision, including retrying setup; not charged to the decision cap",
            vec![case(S::Setup, E::SetupFailed, S::LeadDecision)],
        ),
        row(
            "Takeover gates",
            "No gate available",
            "Merge queue, flagged ungated",
            vec![case(S::TakeoverGates, E::NoGate, S::MergeQueue)],
        ),
    ]
}

/// The integration-branch rows: they move landings, not tasks, so the task machine has
/// no event for them.
const LANDING_ROWS: [&str; 2] = ["Integration branch", "Held or Tree moved"];

/// The spec table's rows as (state, event, next state, uses an attempt).
fn spec_rows() -> Vec<(String, String, String, bool)> {
    let start = SPEC
        .find("### State machine")
        .expect("the State machine heading");
    let section = &SPEC[start..];
    let end = section[3..].find("\n### ").map_or(section.len(), |i| i + 3);
    section[..end]
        .lines()
        .filter(|l| l.starts_with("| "))
        .skip(2)
        .map(|l| {
            let cells: Vec<&str> = l.trim_matches('|').split(" | ").map(str::trim).collect();
            assert_eq!(cells.len(), 4, "a table row has four cells: {l}");
            let uses = match cells[3] {
                "Yes" => true,
                "No" => false,
                other => panic!("unexpected attempt cell {other:?}"),
            };
            (
                cells[0].to_owned(),
                cells[1].to_owned(),
                cells[2].to_owned(),
                uses,
            )
        })
        .collect()
}

fn run(case: &Case) -> (Result<Step, Invalid>, Counters) {
    let mut c = case.c;
    let r = next(case.from, &case.ev, &mut c, &case.cx, &Limits::default());
    (r, c)
}

/// A state's name as the spec's table writes it.
fn spec_name(s: S) -> &'static str {
    match s {
        S::Queued => "Queued",
        S::Setup => "Setup",
        S::Running => "Running",
        S::Gates => "Gates",
        S::CitationCheck => "Citation check",
        S::LeadDecision => "Lead decision",
        S::Review => "Review",
        S::MergeQueue => "Merge queue",
        S::Merged => "Merged",
        S::Takeover => "Takeover",
        S::TakeoverGates => "Takeover gates",
        S::Waiting => "Waiting",
        S::Parked => "Parked",
        S::Cancelled => "Cancelled",
        S::Abandoned => "Abandoned",
        S::Delivered => "Delivered",
    }
}

/// Whether a Next-state cell names `s`, ignoring case, and not only inside a longer
/// state name ("Takeover" inside "Takeover gates", "Gates" inside "Takeover gates").
fn names(cell: &str, s: S) -> bool {
    let cell = cell.to_lowercase();
    let name = spec_name(s).to_lowercase();
    cell.match_indices(&name).any(|(at, _)| {
        ALL_STATES.iter().all(|&other| {
            let long = spec_name(other).to_lowercase();
            if long.len() <= name.len() || !long.contains(&name) {
                return true;
            }
            long.match_indices(&name)
                .all(|(off, _)| at < off || !cell[at - off..].starts_with(&long))
        })
    })
}

#[test]
fn security_doc_names_each_permission_mode() {
    use fusor_policy::PermissionMode;

    let security = include_str!("../../../SECURITY.md");
    for mode in [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Plan,
        PermissionMode::DontAsk,
        PermissionMode::BypassPermissions,
        PermissionMode::Auto,
    ] {
        let name = mode.name();
        assert_eq!(PermissionMode::parse(name), Some(mode));
        assert!(
            security.contains(&format!("`{name}`")),
            "SECURITY.md must name the permission mode {name}"
        );
    }
}

#[test]
fn every_row_of_the_spec_table_is_implemented() {
    let all = spec_rows();
    let landing = all
        .iter()
        .filter(|(state, _, _, _)| LANDING_ROWS.contains(&state.as_str()))
        .count();
    assert_eq!(landing, 6, "the spec's integration-branch rows");
    let spec: Vec<_> = all
        .into_iter()
        .filter(|(state, _, _, _)| !LANDING_ROWS.contains(&state.as_str()))
        .collect();
    let table = table();
    let ours: Vec<_> = table.iter().map(|r| (r.state, r.event, r.next)).collect();
    let theirs: Vec<_> = spec
        .iter()
        .map(|(s, e, n, _)| (s.as_str(), e.as_str(), n.as_str()))
        .collect();
    assert_eq!(
        ours, theirs,
        "the test table must copy the spec's task rows in order"
    );
    assert_eq!(table.len(), 41);

    for (row, (_, _, _, uses)) in table.iter().zip(&spec) {
        assert!(!row.cases.is_empty(), "{} / {}", row.state, row.event);
        for case in &row.cases {
            let (r, _) = run(case);
            let step = r.unwrap_or_else(|e| panic!("{} / {}: {e}", row.state, row.event));
            assert_eq!(
                step.to, case.to,
                "{} / {}: {:?} on {:?}",
                row.state, row.event, case.from, case.ev
            );
            if case.saved_target {
                assert!(
                    row.next.to_lowercase().contains("saved state"),
                    "{} / {}: the Next-state cell names no saved state",
                    row.state,
                    row.event
                );
            } else {
                assert!(
                    names(row.next, case.to),
                    "{} / {}: {:?} on {:?} goes to {:?}, which the spec's {:?} does not name",
                    row.state,
                    row.event,
                    case.from,
                    case.ev,
                    case.to,
                    row.next
                );
            }
            assert_eq!(
                step.uses_attempt, *uses,
                "{} / {}: {:?} on {:?} uses an attempt",
                row.state, row.event, case.from, case.ev
            );
        }
    }
}

#[test]
fn next_state_names_match_whole_state_names() {
    assert!(names("Takeover gates", S::TakeoverGates));
    assert!(!names("Takeover gates", S::Takeover));
    assert!(!names("Takeover gates", S::Gates));
    assert!(names("Merge queue, flagged self-reviewed", S::MergeQueue));
    assert!(!names("Merge queue", S::Merged));
    assert!(names(
        "Past Review: finish the merge queue. Otherwise Parked",
        S::MergeQueue
    ));
    assert!(names(
        "Running once more, then Lead decision",
        S::LeadDecision
    ));
}

/// The target of a (state, event) pair that needs no context: the same in every context
/// and with any counters. `None` for a pair that is invalid or depends on its context.
fn fixed_target(from: S, ev: E) -> Option<S> {
    use E::*;
    if from.is_terminal() {
        return None;
    }
    let to = match (from, ev) {
        (S::Queued, SlotFree) => S::Running,
        (S::Queued, SetupNeeded) => S::Setup,
        (S::Setup, SetupDone) => S::Queued,
        (S::Setup, SetupFailed) => S::LeadDecision,
        (S::Running, ReportBlocked { .. } | BudgetEnded) => S::LeadDecision,
        (S::CitationCheck, CitationsChecked) => S::Delivered,
        (S::LeadDecision, GiveUp) => S::Abandoned,
        (S::Gates, GatesPassed) => S::Review,
        (S::Review, Accept) => S::MergeQueue,
        (S::Review, DiffTooLarge) => S::LeadDecision,
        (S::MergeQueue, MergedGatesPass) => S::Merged,
        (S::MergeQueue, MergeConflict | MergeGatesFailed) => S::LeadDecision,
        (S::MergeQueue, PatchChanged) => S::Review,
        (S::Queued | S::Running, Superseded) => S::Cancelled,
        (S::Gates | S::Review | S::MergeQueue, Superseded) => S::LeadDecision,
        (S::Takeover, TakeoverCannot) => S::Abandoned,
        (S::TakeoverGates, TakeoverGatesPass | NoGate) => S::MergeQueue,
        (S::TakeoverGates, TakeoverGatesInfra) => S::Takeover,
        (S::TakeoverGates, TakeoverCannot) => S::Abandoned,
        (S::Running | S::LeadDecision | S::Review | S::Takeover, ProviderLimit) => S::Waiting,
        (S::Running | S::LeadDecision | S::Review | S::Takeover, ProviderPause) => from,
        (S::Running, SidekickChanged) => S::Running,
        (S::Parked, UserCancelled) => S::Cancelled,
        (S::Parked, UserAbandoned) => S::Abandoned,
        (_, Cancel) => S::Cancelled,
        (_, Hazard) => S::Parked,
        (S::MergeQueue, RunLimit) => S::MergeQueue,
        (_, RunLimit) => S::Parked,
        (S::MergeQueue, Orphaned) => return None,
        (_, Orphaned) => S::Parked,
        _ => return None,
    };
    Some(to)
}

/// The (state, event) pairs that some context makes valid. Every other pair is invalid
/// in every context.
fn valid_somewhere(from: S, ev: E) -> bool {
    use E::*;
    if from.is_terminal() {
        return false;
    }
    let any = matches!(
        ev,
        NeedsPerson | DenialLimit | Cancel | RunLimit | Restart | Hazard
    ) || (ev == Orphaned && from != S::MergeQueue);
    let model = CALLING_A_MODEL.contains(&from) && matches!(ev, ProviderLimit | ProviderPause);
    let own = match from {
        S::Queued => matches!(ev, SlotFree | SetupNeeded | Superseded),
        S::Setup => matches!(ev, SetupDone | SetupFailed),
        S::Running => matches!(
            ev,
            ReportDone
                | ReportBlocked { .. }
                | BudgetEnded
                | Crashed
                | Malformed
                | ForeignProcess
                | Superseded
                | SidekickChanged
        ),
        S::Gates => matches!(
            ev,
            GatesFailed | GatesFlaky | GatesOverridden | GatesPassed | Superseded
        ),
        S::CitationCheck => ev == CitationsChecked,
        S::LeadDecision => matches!(
            ev,
            Answer
                | RaiseBudget
                | Split
                | Rebrief
                | KeepSuperseded
                | TakeOver
                | GiveUp
                | GatesOverridden
        ),
        S::Review => matches!(ev, Accept | Reject | TakeOver | DiffTooLarge | Superseded),
        S::MergeQueue => matches!(
            ev,
            MergedGatesPass
                | MergeFlaky
                | MergeConflict
                | MergeGatesFailed
                | Superseded
                | PatchChanged
                | ExecutableConfigRefused
        ),
        S::Takeover => matches!(ev, TakeoverDone | TakeoverCannot),
        S::TakeoverGates => matches!(
            ev,
            TakeoverGatesPass | TakeoverGatesFail | TakeoverGatesInfra | NoGate | TakeoverCannot
        ),
        S::Waiting => matches!(ev, LimitLifted | SidekickChanged),
        S::Parked => matches!(ev, UserAnswered | UserCancelled | UserAbandoned | Rebrief),
        _ => false,
    };
    any || model || own
}

/// Every event that puts a task into Lead decision, in some state and context.
const INTO_LEAD_DECISION: [E; 16] = [
    E::SetupFailed,
    E::ReportBlocked { window: false },
    E::ReportBlocked { window: true },
    E::BudgetEnded,
    E::Crashed,
    E::Malformed,
    E::ForeignProcess,
    E::GatesFlaky,
    E::Superseded,
    E::DiffTooLarge,
    E::MergeFlaky,
    E::MergeConflict,
    E::MergeGatesFailed,
    E::ExecutableConfigRefused,
    E::Restart,
    E::UserAnswered,
];

/// Contexts that between them enable every conditional row.
fn contexts() -> Vec<Cx> {
    let mut out = Vec::new();
    for kind in [TaskKind::Edit, TaskKind::Query] {
        for unattended in [false, true] {
            for parked_by_hazard in [false, true] {
                for saved in [None, Some(S::Running), Some(S::Review)] {
                    for entered_by in std::iter::once(None).chain(INTO_LEAD_DECISION.map(Some)) {
                        out.push(Cx {
                            kind,
                            unattended,
                            saved,
                            parked_by_hazard,
                            entered_by,
                        });
                    }
                }
            }
        }
    }
    out
}

fn presets() -> [Counters; 5] {
    let capped = Counters {
        step: StepCounters {
            decisions: 3,
            raised: true,
            takeovers: 0,
        },
        ..fresh()
    };
    [
        fresh(),
        attempts_used(1),
        once(true, true, true),
        takeovers(2),
        capped,
    ]
}

#[test]
fn every_other_transition_is_invalid() {
    let contexts = contexts();
    for from in ALL_STATES {
        for ev in ALL_EVENTS {
            let mut ever_valid = false;
            let mut targets = std::collections::BTreeSet::new();
            let mut ever_invalid = false;
            for cx in &contexts {
                for c in presets() {
                    let mut after = c;
                    match next(from, &ev, &mut after, cx, &Limits::default()) {
                        Ok(step) => {
                            ever_valid = true;
                            targets.insert(format!("{:?}", step.to));
                        }
                        Err(e) => {
                            ever_invalid = true;
                            assert_eq!(
                                after, c,
                                "{from:?} on {ev:?}: Invalid changed the counters"
                            );
                            assert_eq!((e.from, e.event), (from, ev));
                        }
                    }
                }
            }
            assert_eq!(
                ever_valid,
                valid_somewhere(from, ev),
                "{from:?} on {ev:?}: valid in some context"
            );
            // A pair with one target in every context is a context-free row, and its
            // target is pinned independently.
            let context_free = ever_valid && !ever_invalid && targets.len() == 1;
            let fixed = fixed_target(from, ev);
            assert_eq!(
                context_free,
                fixed.is_some(),
                "{from:?} on {ev:?}: context-free (targets {targets:?})"
            );
            if let Some(to) = fixed {
                assert!(
                    targets.contains(&format!("{to:?}")),
                    "{from:?} on {ev:?} goes to {targets:?}, not {to:?}"
                );
            }
        }
    }
}

#[test]
fn into_lead_decision_is_complete() {
    let mut seen = Vec::new();
    for from in ALL_STATES {
        for ev in ALL_EVENTS {
            let reaches = contexts().iter().any(|cx| {
                presets().into_iter().any(|mut c| {
                    next(from, &ev, &mut c, cx, &Limits::default())
                        .is_ok_and(|s| s.to == S::LeadDecision && from != S::LeadDecision)
                })
            });
            if reaches && !seen.contains(&ev) {
                seen.push(ev);
            }
        }
    }
    let mut want = INTO_LEAD_DECISION.to_vec();
    want.sort_by_key(|e| format!("{e:?}"));
    seen.sort_by_key(|e| format!("{e:?}"));
    assert_eq!(seen, want);
}

#[test]
fn a_checkout_that_was_never_set_up_is_not_taken_over() {
    let l = Limits::default();
    for by in INTO_LEAD_DECISION {
        for c in [fresh(), takeovers(2)] {
            for (from, ev) in [
                (S::LeadDecision, E::TakeOver),
                // A journal from before the first row was guarded can be in Takeover.
                (S::Takeover, E::TakeoverDone),
            ] {
                let mut after = c;
                let r = next(from, &ev, &mut after, &entered_by(by), &l);
                if by == E::SetupFailed {
                    assert_eq!(r.unwrap_err().why, Why::NoRow, "{ev:?}");
                    assert_eq!(after, c);
                } else {
                    assert!(r.is_ok(), "{ev:?} entered by {by:?}");
                }
            }
        }
    }
    // The other ways out stay.
    let cx = entered_by(E::SetupFailed);
    for (ev, to) in [
        (E::Answer, S::Queued),
        (E::Rebrief, S::Cancelled),
        (E::GiveUp, S::Abandoned),
    ] {
        let s = next(S::LeadDecision, &ev, &mut fresh(), &cx, &l).unwrap();
        assert_eq!(s.to, to);
    }
    let s = next(S::Takeover, &E::TakeoverCannot, &mut fresh(), &cx, &l).unwrap();
    assert_eq!(s.to, S::Abandoned);
}

#[test]
fn keep_superseded_needs_a_supersede() {
    let l = Limits::default();
    for by in INTO_LEAD_DECISION {
        let mut c = fresh();
        let r = next(
            S::LeadDecision,
            &E::KeepSuperseded,
            &mut c,
            &entered_by(by),
            &l,
        );
        if by == E::Superseded {
            assert_eq!(r.unwrap().to, S::MergeQueue);
            assert_eq!(c.step.decisions, 1);
        } else {
            assert_eq!(r.unwrap_err().why, Why::NoRow, "entered by {by:?}");
            assert_eq!(c, fresh());
        }
    }
    let e = next(S::LeadDecision, &E::KeepSuperseded, &mut fresh(), &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::NoRow);
}

#[test]
fn second_failure_without_attempts_goes_to_takeover() {
    let l = Limits::default();
    let mut c = fresh();
    let s = next(S::Gates, &E::GatesFailed, &mut c, &EDIT, &l).unwrap();
    assert_eq!(
        s,
        Step {
            to: S::Running,
            uses_attempt: true,
            new_attempt: true
        }
    );
    assert_eq!(c.task.attempt, 1);
    let s = next(S::Gates, &E::GatesFailed, &mut c, &EDIT, &l).unwrap();
    assert_eq!(s.to, S::Takeover);
    assert!(s.uses_attempt);
    assert!(!s.new_attempt);
    assert_eq!(c.task.attempt, 2);
    assert_eq!(c.step.takeovers, 1);
}

#[test]
fn review_reject_shares_the_retry_path() {
    let l = Limits::default();
    let mut c = fresh();
    assert_eq!(
        next(S::Gates, &E::GatesFailed, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Running
    );
    let s = next(S::Review, &E::Reject, &mut c, &EDIT, &l).unwrap();
    assert_eq!(s.to, S::Takeover);
    assert!(s.uses_attempt);
    assert_eq!(c.task.attempt, 2);
}

#[test]
fn new_attempt_resets_once_more() {
    let l = Limits::default();
    let mut c = once(true, true, true);
    let s = next(S::Gates, &E::GatesFailed, &mut c, &EDIT, &l).unwrap();
    assert!(s.new_attempt);
    assert_eq!(c.task.once, Once::default());
}

#[test]
fn once_more_then_lead_decision() {
    let l = Limits::default();
    let mut c = fresh();
    assert_eq!(
        next(S::Running, &E::Crashed, &mut c, &EDIT, &l).unwrap().to,
        S::Running
    );
    assert!(c.task.once.running);
    assert_eq!(
        next(S::Running, &E::Crashed, &mut c, &EDIT, &l).unwrap().to,
        S::LeadDecision
    );
    // Crash and malformed share the one "Running once more".
    let mut c = fresh();
    assert_eq!(
        next(S::Running, &E::Malformed, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Running
    );
    assert_eq!(
        next(S::Running, &E::Crashed, &mut c, &EDIT, &l).unwrap().to,
        S::LeadDecision
    );
    // Gates and Merge queue have their own.
    let mut c = once(true, false, false);
    assert_eq!(
        next(S::Gates, &E::GatesFlaky, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Gates
    );
    assert_eq!(
        next(S::MergeQueue, &E::MergeFlaky, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::MergeQueue
    );
    assert_eq!(
        c.task.once,
        Once {
            running: true,
            gates: true,
            merge: true
        }
    );
}

/// The decisions charged to the cap, each from a Lead decision that allows it.
fn charged() -> Vec<(E, Cx)> {
    vec![
        (E::Answer, EDIT),
        (E::RaiseBudget, EDIT),
        (E::Split, EDIT),
        (E::Rebrief, EDIT),
        (E::KeepSuperseded, entered_by(E::Superseded)),
        (E::GatesOverridden, entered_by(E::GatesFlaky)),
    ]
}

#[test]
fn fourth_decision_must_take_over_or_give_up() {
    let l = Limits::default();
    let mut c = fresh();
    for _ in 0..3 {
        next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l).unwrap();
    }
    assert_eq!(c.step.decisions, 3);
    for (ev, cx) in charged() {
        let before = c;
        let e = next(S::LeadDecision, &ev, &mut c, &cx, &l).unwrap_err();
        assert!(
            matches!(e.why, Why::DecisionCap | Why::AlreadyRaised),
            "{ev:?}: {e}"
        );
        assert_eq!(c, before);
    }
    assert_eq!(
        next(S::LeadDecision, &E::TakeOver, &mut c.clone(), &EDIT, &l)
            .unwrap()
            .to,
        S::Takeover
    );
    assert_eq!(
        next(S::LeadDecision, &E::GiveUp, &mut c.clone(), &EDIT, &l)
            .unwrap()
            .to,
        S::Abandoned
    );
}

#[test]
fn only_lead_decision_events_count_toward_the_cap() {
    let l = Limits::default();
    for (ev, cx) in charged() {
        let mut c = fresh();
        next(S::LeadDecision, &ev, &mut c, &cx, &l).unwrap();
        assert_eq!(c.step.decisions, 1, "{ev:?} counts");
    }
    // Accept and Reject in Review count nothing; nor do TakeOver and GiveUp, which stay
    // valid after three decisions.
    let mut c = fresh();
    next(S::Review, &E::Accept, &mut c, &EDIT, &l).unwrap();
    next(S::Review, &E::Reject, &mut c, &EDIT, &l).unwrap();
    assert_eq!(c.step.decisions, 0);
    let mut c = Counters {
        step: StepCounters {
            decisions: 3,
            ..StepCounters::default()
        },
        ..fresh()
    };
    next(S::LeadDecision, &E::TakeOver, &mut c, &EDIT, &l).unwrap();
    assert_eq!(c.step.decisions, 3);
    next(S::LeadDecision, &E::GiveUp, &mut c, &EDIT, &l).unwrap();
    assert_eq!(c.step.decisions, 3);
    // User answers count nothing.
    let mut c = fresh();
    next(S::Parked, &E::UserAnswered, &mut c, &saved(S::Running), &l).unwrap();
    assert_eq!(c.step.decisions, 0);
}

#[test]
fn only_answer_after_setup_failure_or_window_blocked_is_uncharged() {
    let l = Limits::default();
    let full = Counters {
        step: StepCounters {
            decisions: 3,
            ..StepCounters::default()
        },
        ..fresh()
    };
    let setup = entered_by(E::SetupFailed);
    let window = entered_by(E::ReportBlocked { window: true });
    // Retrying setup re-queues the task, uncharged, even with the cap used.
    let mut c = full;
    let s = next(S::LeadDecision, &E::Answer, &mut c, &setup, &l).unwrap();
    assert_eq!(s.to, S::Queued);
    assert_eq!(c.step.decisions, 3);
    // A Blocked for a full context window: the answer resumes the task, uncharged.
    let mut c = full;
    let s = next(S::LeadDecision, &E::Answer, &mut c, &window, &l).unwrap();
    assert_eq!(s.to, S::Running);
    assert_eq!(c.step.decisions, 3);
    // Every other decision from those Lead decisions is charged.
    for cx in [setup, window] {
        for (ev, _) in charged() {
            if ev == E::Answer {
                continue;
            }
            let mut c = full;
            let r = next(S::LeadDecision, &ev, &mut c, &cx, &l);
            assert!(r.is_err(), "{ev:?} entered by {:?}", cx.entered_by);
            assert_eq!(c, full);
        }
    }
    // An ordinary Blocked is charged.
    let mut c = fresh();
    let blocked = entered_by(E::ReportBlocked { window: false });
    next(S::LeadDecision, &E::Answer, &mut c, &blocked, &l).unwrap();
    assert_eq!(c.step.decisions, 1);
    // SetupFailed itself counts nothing.
    let mut c = fresh();
    next(S::Setup, &E::SetupFailed, &mut c, &EDIT, &l).unwrap();
    assert_eq!(c, fresh());
}

#[test]
fn raise_budget_after_setup_failure_requeues() {
    let l = Limits::default();
    let mut c = fresh();
    let s = next(
        S::LeadDecision,
        &E::RaiseBudget,
        &mut c,
        &entered_by(E::SetupFailed),
        &l,
    )
    .unwrap();
    assert_eq!(s.to, S::Queued);
    assert!(c.step.raised);
    assert_eq!(c.step.decisions, 1);
}

#[test]
fn gate_override_is_valid_from_a_lead_decision_after_gates() {
    let l = Limits::default();
    // The ways a gate failure enters Lead decision: Gates once more is used up, or the
    // merged tree fails or flakes twice.
    let expect = |by: E| match by {
        E::GatesFlaky => Some(S::Review),
        E::MergeFlaky | E::MergeGatesFailed => Some(S::MergeQueue),
        _ => None,
    };
    for by in INTO_LEAD_DECISION {
        let mut c = fresh();
        let r = next(
            S::LeadDecision,
            &E::GatesOverridden,
            &mut c,
            &entered_by(by),
            &l,
        );
        match expect(by) {
            Some(to) => {
                assert_eq!(r.unwrap().to, to, "entered by {by:?}");
                assert_eq!(c.step.decisions, 1);
                let cx = Cx {
                    unattended: true,
                    ..entered_by(by)
                };
                let s = next(S::LeadDecision, &E::GatesOverridden, &mut fresh(), &cx, &l);
                assert_eq!(s.unwrap().to, S::Parked);
            }
            None => {
                assert_eq!(r.unwrap_err().why, Why::NoRow, "entered by {by:?}");
                assert_eq!(c, fresh());
            }
        }
    }
    let e = next(
        S::LeadDecision,
        &E::GatesOverridden,
        &mut fresh(),
        &EDIT,
        &l,
    )
    .unwrap_err();
    assert_eq!(e.why, Why::NoRow);
}

#[test]
fn new_merged_tree_failure_goes_to_lead_decision() {
    let s = next(
        S::MergeQueue,
        &E::MergeGatesFailed,
        &mut fresh(),
        &EDIT,
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(s.to, S::LeadDecision);
    assert!(!s.uses_attempt);
}

#[test]
fn decision_cap_is_shared_by_tasks_of_a_step() {
    let l = Limits::default();
    let mut step = StepCounters::default();
    let mut t1 = TaskCounters::default();
    let mut t2 = TaskCounters::default();
    for _ in 0..2 {
        let mut c = Counters { step, task: t1 };
        next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l).unwrap();
        (step, t1) = (c.step, c.task);
    }
    let mut c = Counters { step, task: t2 };
    next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l).unwrap();
    (step, t2) = (c.step, c.task);
    assert_eq!(step.decisions, 3);
    let mut c = Counters { step, task: t2 };
    let e = next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::DecisionCap);
}

#[test]
fn budget_raise_only_once_per_step() {
    let l = Limits::default();
    let mut c = fresh();
    next(S::LeadDecision, &E::RaiseBudget, &mut c, &EDIT, &l).unwrap();
    assert!(c.step.raised);
    let before = c;
    let e = next(S::LeadDecision, &E::RaiseBudget, &mut c, &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::AlreadyRaised);
    assert_eq!(c, before);
    // Another task on the same step shares the flag.
    let mut other = Counters {
        step: c.step,
        task: TaskCounters::default(),
    };
    let e = next(S::LeadDecision, &E::RaiseBudget, &mut other, &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::AlreadyRaised);
}

#[test]
fn unattended_gate_override_parks() {
    let l = Limits::default();
    assert_eq!(
        next(S::Gates, &E::GatesOverridden, &mut fresh(), &UNATTENDED, &l)
            .unwrap()
            .to,
        S::Parked
    );
    let cx = Cx {
        entered_by: Some(E::GatesFlaky),
        ..UNATTENDED
    };
    assert_eq!(
        next(S::LeadDecision, &E::GatesOverridden, &mut fresh(), &cx, &l)
            .unwrap()
            .to,
        S::Parked
    );
}

/// A takeover whose budget is spent while its gates run is abandoned, whatever they say
/// (PRRT_kwDOVnmkic63JT0s, plan amendment to the limits table).
#[test]
fn takeover_gates_past_the_budget_abandon() {
    for n in [1, 2] {
        let mut c = takeovers(n);
        let s = next(
            S::TakeoverGates,
            &E::TakeoverCannot,
            &mut c,
            &EDIT,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(s.to, S::Abandoned);
        assert_eq!(c, takeovers(n));
    }
}

/// Takeover gates that could not run (a second Infra or Flaky run) go back to Takeover
/// without a cycle, at the cap too (review m4, plan amendment to the limits table).
#[test]
fn takeover_gates_infra_spends_no_cycle() {
    let l = Limits::default();
    for n in [1, 2] {
        let mut c = takeovers(n);
        let s = next(S::TakeoverGates, &E::TakeoverGatesInfra, &mut c, &EDIT, &l).unwrap();
        assert_eq!(s.to, S::Takeover);
        assert_eq!(c, takeovers(n));
    }
}

#[test]
fn takeover_cap_abandons() {
    let l = Limits::default();
    let mut c = fresh();
    assert_eq!(
        next(S::LeadDecision, &E::TakeOver, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Takeover
    );
    assert_eq!(
        next(S::Takeover, &E::TakeoverDone, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::TakeoverGates
    );
    assert_eq!(
        next(S::TakeoverGates, &E::TakeoverGatesFail, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Takeover
    );
    assert_eq!(c.step.takeovers, 2);
    assert_eq!(
        next(S::Takeover, &E::TakeoverDone, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::TakeoverGates
    );
    assert_eq!(
        next(S::TakeoverGates, &E::TakeoverGatesFail, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Abandoned
    );
    // Every way into Takeover counts against the cap.
    for (from, ev, c0) in [
        (S::Review, E::TakeOver, fresh()),
        (S::Gates, E::GatesFailed, attempts_used(1)),
        (S::Review, E::Reject, attempts_used(1)),
    ] {
        let mut c = Counters {
            step: StepCounters {
                takeovers: 2,
                ..c0.step
            },
            ..c0
        };
        assert_eq!(
            next(from, &ev, &mut c, &EDIT, &l).unwrap().to,
            S::Abandoned,
            "{from:?} {ev:?}"
        );
    }
}

#[test]
fn superseded_in_merge_queue_goes_to_lead_decision() {
    let l = Limits::default();
    for from in [S::Gates, S::Review, S::MergeQueue] {
        assert_eq!(
            next(from, &E::Superseded, &mut fresh(), &EDIT, &l)
                .unwrap()
                .to,
            S::LeadDecision
        );
    }
    for from in [S::Queued, S::Running] {
        assert_eq!(
            next(from, &E::Superseded, &mut fresh(), &EDIT, &l)
                .unwrap()
                .to,
            S::Cancelled
        );
    }
    for from in [
        S::Setup,
        S::CitationCheck,
        S::LeadDecision,
        S::Takeover,
        S::TakeoverGates,
        S::Waiting,
        S::Parked,
    ] {
        assert!(
            next(from, &E::Superseded, &mut fresh(), &EDIT, &l).is_err(),
            "{from:?}"
        );
    }
}

#[test]
fn run_limit_parks_all_but_merge_queue() {
    let l = Limits::default();
    for from in non_terminal() {
        for cx in [EDIT, UNATTENDED] {
            let to = next(from, &E::RunLimit, &mut fresh(), &cx, &l).unwrap().to;
            let want = if from == S::MergeQueue {
                S::MergeQueue
            } else {
                S::Parked
            };
            assert_eq!(to, want, "{from:?}");
        }
    }
}

#[test]
fn query_done_goes_to_citation_check_then_delivered() {
    let l = Limits::default();
    let mut c = fresh();
    assert_eq!(
        next(S::Running, &E::ReportDone, &mut c, &QUERY, &l)
            .unwrap()
            .to,
        S::CitationCheck
    );
    assert_eq!(
        next(S::CitationCheck, &E::CitationsChecked, &mut c, &QUERY, &l)
            .unwrap()
            .to,
        S::Delivered
    );
    assert_eq!(
        next(S::Running, &E::ReportDone, &mut c, &EDIT, &l)
            .unwrap()
            .to,
        S::Gates
    );
}

#[test]
fn patch_changed_returns_to_review() {
    let s = next(
        S::MergeQueue,
        &E::PatchChanged,
        &mut fresh(),
        &EDIT,
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(s.to, S::Review);
    assert!(!s.uses_attempt);
}

#[test]
fn executable_config_refusal_goes_to_lead_decision_or_parks() {
    let l = Limits::default();
    let ev = E::ExecutableConfigRefused;
    assert_eq!(
        next(S::MergeQueue, &ev, &mut fresh(), &EDIT, &l)
            .unwrap()
            .to,
        S::LeadDecision
    );
    assert_eq!(
        next(S::MergeQueue, &ev, &mut fresh(), &UNATTENDED, &l)
            .unwrap()
            .to,
        S::Parked
    );
}

#[test]
fn terminal_states_accept_no_event() {
    let l = Limits::default();
    for from in [S::Merged, S::Delivered, S::Cancelled, S::Abandoned] {
        for ev in ALL_EVENTS {
            for cx in contexts() {
                let e = next(from, &ev, &mut fresh(), &cx, &l).unwrap_err();
                assert_eq!(e.why, Why::NoRow, "{from:?} {ev:?}");
            }
        }
    }
}

#[test]
fn restart_returns_to_saved_state_and_running_uses_once_more() {
    let l = Limits::default();
    let cx = saved(S::Running);
    let mut c = fresh();
    assert_eq!(
        next(S::Running, &E::Restart, &mut c, &cx, &l).unwrap().to,
        S::Running
    );
    assert!(c.task.once.running);
    assert_eq!(
        next(S::Running, &E::Restart, &mut c, &cx, &l).unwrap().to,
        S::LeadDecision
    );
    // From Waiting or Parked it returns to the saved state, and needs one.
    assert_eq!(
        next(S::Waiting, &E::Restart, &mut fresh(), &saved(S::Gates), &l)
            .unwrap()
            .to,
        S::Gates
    );
    let e = next(S::Parked, &E::Restart, &mut fresh(), &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::NoSavedState);
}

#[test]
fn orphaned_parks_all_but_merge_queue() {
    let l = Limits::default();
    for from in non_terminal() {
        let r = next(from, &E::Orphaned, &mut fresh(), &EDIT, &l);
        if from == S::MergeQueue {
            assert_eq!(r.unwrap_err().why, Why::NoRow);
        } else {
            assert_eq!(r.unwrap().to, S::Parked, "{from:?}");
        }
    }
}

#[test]
fn limit_lifted_returns_to_saved_state() {
    let l = Limits::default();
    for s in CALLING_A_MODEL {
        let mut c = fresh();
        assert_eq!(
            next(s, &E::ProviderLimit, &mut c, &EDIT, &l).unwrap().to,
            S::Waiting
        );
        assert_eq!(
            next(S::Waiting, &E::LimitLifted, &mut c, &saved(s), &l)
                .unwrap()
                .to,
            s
        );
    }
    let e = next(S::Waiting, &E::LimitLifted, &mut fresh(), &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::NoSavedState);
}

#[test]
fn a_sidekick_change_restarts_without_using_an_attempt() {
    let l = Limits::default();
    let used = Counters {
        step: StepCounters {
            decisions: 3,
            raised: true,
            takeovers: 1,
        },
        task: TaskCounters {
            attempt: 2,
            once: Once {
                running: true,
                gates: true,
                merge: true,
            },
        },
    };
    for (from, cx) in [(S::Waiting, saved(S::Running)), (S::Running, EDIT)] {
        let mut c = used;
        let step = next(from, &E::SidekickChanged, &mut c, &cx, &l).unwrap();
        assert_eq!(
            step,
            Step {
                to: S::Running,
                uses_attempt: false,
                new_attempt: true
            }
        );
        // The step keeps what it spent, and the new attempt has its "once more" again.
        assert_eq!(c.step, used.step);
        assert_eq!((c.task.attempt, c.task.once), (2, Once::default()));
    }
    // A wait in a state of the lead's own is not the sidekick's.
    for cx in [
        saved(S::LeadDecision),
        saved(S::Review),
        saved(S::Takeover),
        EDIT,
    ] {
        let mut c = used;
        next(S::Waiting, &E::SidekickChanged, &mut c, &cx, &l).unwrap_err();
        assert_eq!(c, used);
    }
}

#[test]
fn needs_person_is_invalid_when_attended() {
    let l = Limits::default();
    for from in non_terminal() {
        let e = next(from, &E::NeedsPerson, &mut fresh(), &EDIT, &l).unwrap_err();
        assert_eq!(e.why, Why::UnattendedOnly, "{from:?}");
        assert_eq!(
            next(from, &E::NeedsPerson, &mut fresh(), &UNATTENDED, &l)
                .unwrap()
                .to,
            S::Parked
        );
    }
}

#[test]
fn foreign_process_goes_to_lead_decision_when_attended() {
    let l = Limits::default();
    assert_eq!(
        next(S::Running, &E::ForeignProcess, &mut fresh(), &EDIT, &l)
            .unwrap()
            .to,
        S::LeadDecision
    );
    let e = next(
        S::Running,
        &E::ForeignProcess,
        &mut fresh(),
        &UNATTENDED,
        &l,
    )
    .unwrap_err();
    assert_eq!(e.why, Why::AttendedOnly);
}

#[test]
fn hazard_parks_in_both_modes() {
    let l = Limits::default();
    for from in non_terminal() {
        for cx in [EDIT, UNATTENDED] {
            assert_eq!(
                next(from, &E::Hazard, &mut fresh(), &cx, &l).unwrap().to,
                S::Parked,
                "{from:?}"
            );
        }
    }
}

#[test]
fn rebrief_from_hazard_park_is_attended_only() {
    let l = Limits::default();
    let hazard = Cx {
        parked_by_hazard: true,
        ..EDIT
    };
    let mut c = Counters {
        step: StepCounters {
            decisions: 3,
            ..StepCounters::default()
        },
        task: TaskCounters {
            attempt: 1,
            once: Once::default(),
        },
    };
    let before = c;
    let s = next(S::Parked, &E::Rebrief, &mut c, &hazard, &l).unwrap();
    assert_eq!(
        s,
        Step {
            to: S::Cancelled,
            uses_attempt: false,
            new_attempt: false
        }
    );
    assert_eq!(c, before);
    let unattended = Cx {
        unattended: true,
        ..hazard
    };
    let e = next(S::Parked, &E::Rebrief, &mut fresh(), &unattended, &l).unwrap_err();
    assert_eq!(e.why, Why::AttendedOnly);
    let e = next(S::Parked, &E::Rebrief, &mut fresh(), &EDIT, &l).unwrap_err();
    assert_eq!(e.why, Why::NoRow);
}

#[test]
fn dormant_rows_are_implemented() {
    // Plan 1 never emits these (Ruling 36), nor plan 3; each still has a row.
    let l = Limits::default();
    let cases = [
        (S::Queued, E::SetupNeeded, EDIT),
        (S::Setup, E::SetupDone, EDIT),
        (S::Setup, E::SetupFailed, EDIT),
        (S::Parked, E::UserAnswered, saved(S::Running)),
        (S::Parked, E::UserCancelled, EDIT),
        (S::Parked, E::UserAbandoned, EDIT),
    ];
    let events: Vec<E> = cases.iter().map(|(_, e, _)| *e).collect();
    assert_eq!(DORMANT, events.as_slice());
    for (from, ev, cx) in cases {
        assert!(
            next(from, &ev, &mut fresh(), &cx, &l).is_ok(),
            "{from:?} {ev:?}"
        );
    }
}

#[test]
fn resume_emits_restart() {
    assert!(!DORMANT.contains(&E::Restart));
}

#[test]
fn provider_waits_are_no_longer_dormant() {
    // Plan 3 emits them (Task 8).
    let l = Limits::default();
    for (from, ev, cx) in [
        (S::Running, E::ProviderLimit, EDIT),
        (S::Running, E::ProviderPause, EDIT),
        (S::Waiting, E::LimitLifted, saved(S::Running)),
    ] {
        assert!(!DORMANT.contains(&ev), "{ev:?}");
        assert!(
            next(from, &ev, &mut fresh(), &cx, &l).is_ok(),
            "{from:?} {ev:?}"
        );
    }
}

#[test]
fn provider_pause_keeps_the_state() {
    let l = Limits::default();
    for s in CALLING_A_MODEL {
        let mut c = fresh();
        let step = next(s, &E::ProviderPause, &mut c, &EDIT, &l).unwrap();
        assert_eq!(step.to, s);
        assert_eq!(c, fresh());
    }
}

#[test]
fn lowered_limits_apply() {
    let l = Limits {
        max_attempts: 1,
        lead_decisions: 1,
        takeover_cycles: 0,
        ..Limits::default()
    };
    let mut c = fresh();
    next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l).unwrap();
    assert_eq!(
        next(S::LeadDecision, &E::Answer, &mut c, &EDIT, &l)
            .unwrap_err()
            .why,
        Why::DecisionCap
    );
    assert_eq!(
        next(S::Gates, &E::GatesFailed, &mut fresh(), &EDIT, &l)
            .unwrap()
            .to,
        S::Abandoned
    );
}

#[test]
fn limits_hold_ruling_17_values() {
    let l = Limits::default();
    assert_eq!(
        (l.max_attempts, l.lead_decisions, l.takeover_cycles),
        (2, 3, 2)
    );
    assert_eq!((l.denials_in_a_row, l.denials_total), (3, 20));
    assert_eq!((l.notes_words, l.notes_chars), (200, 2_000));
    assert_eq!((l.raise_pct_of_ceiling, l.raise_pct_of_budget), (25, 100));
    assert_eq!(
        (l.step_budget_max_cents, l.step_budget_max_s),
        (1_000, 7_200)
    );
    assert_eq!(l.session_ceiling_cents, None);
    assert_eq!(l.circuit_breaker_takeovers, 3);
    assert_eq!((l.diff_max_lines, l.diff_max_bytes), (3_000, 1 << 20));
    assert_eq!(l.full_packet_sample_pct, 10);
    assert_eq!(l.packet_inline_chars, 20_000);
    assert_eq!(l.final_gate_fix_rounds, 1);
    assert_eq!(l.min_free_bytes, 5 << 30);
    assert_eq!(l.capture, fusor_git::Caps::default());
    assert_eq!(
        (l.capture.per_file, l.capture.total_streamed),
        (100 << 20, 1 << 30)
    );
}

#[test]
fn restart_outside_waiting_and_parked_needs_a_matching_saved_state() {
    let l = Limits::default();
    for from in non_terminal() {
        if matches!(from, S::Waiting | S::Parked) {
            continue;
        }
        let same = next(
            from,
            &E::Restart,
            &mut once(true, true, true),
            &saved(from),
            &l,
        );
        assert!(same.is_ok(), "{from:?}");
        let other = if from == S::Review {
            S::Gates
        } else {
            S::Review
        };
        let mut c = fresh();
        let e = next(from, &E::Restart, &mut c, &saved(other), &l).unwrap_err();
        assert_eq!(e.why, Why::NoSavedState, "{from:?} saved {other:?}");
        assert_eq!(c, fresh());
    }
}

#[test]
fn denial_limit_parks_only_unattended() {
    // Attended, the reviewer's denial limit falls back to a prompt (Ruling 12).
    let l = Limits::default();
    for from in non_terminal() {
        let e = next(from, &E::DenialLimit, &mut fresh(), &EDIT, &l).unwrap_err();
        assert_eq!(e.why, Why::UnattendedOnly, "{from:?}");
        let s = next(from, &E::DenialLimit, &mut fresh(), &UNATTENDED, &l).unwrap();
        assert_eq!(s.to, S::Parked);
    }
}

#[test]
fn user_answer_is_invalid_on_a_hazard_park() {
    let l = Limits::default();
    let cx = Cx {
        parked_by_hazard: true,
        ..saved(S::Running)
    };
    let e = next(S::Parked, &E::UserAnswered, &mut fresh(), &cx, &l).unwrap_err();
    assert_eq!(e.why, Why::NoRow);
    let cx = Cx {
        unattended: true,
        ..cx
    };
    assert!(next(S::Parked, &E::UserAnswered, &mut fresh(), &cx, &l).is_err());
    // The user may still cancel or abandon it.
    assert!(next(S::Parked, &E::UserCancelled, &mut fresh(), &cx, &l).is_ok());
}
