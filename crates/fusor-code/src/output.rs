//! How a headless run reports its result: exit codes, and the `json` result object.

use fusor_agent::TurnOutcome;
use fusor_protocol::ErrorClass;
use fusor_provider::pricing::PriceTable;
use fusor_store::SessionId;
use fusor_supervisor::RunReport;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};

use crate::exit;
use crate::stats::{Summary, prices_json};

/// The exit code for how the run ended. With delegation, `r` is what the run left: a
/// stopped supervisor fails the run, and anything left for a person exits 7 (Ruling 34).
/// An interrupt exits 130 whatever it left, as a signal's exit should. `None` (no
/// delegation) is M0's mapping.
pub fn exit_code(o: &TurnOutcome, r: Option<&RunReport>) -> u8 {
    match r {
        _ if matches!(o, TurnOutcome::Interrupted) => exit::INTERRUPTED,
        Some(r) if r.stopped => exit::FAILED,
        Some(r) if r.needs_you() => exit::NEEDS_YOU,
        _ => session_exit_code(o),
    }
}

/// M0's exit code for how the lead's session ended.
fn session_exit_code(o: &TurnOutcome) -> u8 {
    match o {
        TurnOutcome::Completed { .. } | TurnOutcome::Reported { .. } => exit::OK,
        TurnOutcome::Failed { .. } | TurnOutcome::Truncated => exit::FAILED,
        TurnOutcome::Paused { .. } => exit::PAUSED,
        TurnOutcome::MaxTurns | TurnOutcome::BudgetReached => exit::LIMIT,
        TurnOutcome::Refused => exit::REFUSED,
        TurnOutcome::Interrupted => exit::INTERRUPTED,
    }
}

/// The outcome's snake_case name, as the session log writes it.
fn kind(o: &TurnOutcome) -> &'static str {
    match o {
        TurnOutcome::Completed { .. } => "completed",
        TurnOutcome::Truncated => "truncated",
        TurnOutcome::Refused => "refused",
        TurnOutcome::MaxTurns => "max_turns",
        TurnOutcome::BudgetReached => "budget_reached",
        TurnOutcome::Paused { .. } => "paused",
        TurnOutcome::Failed { .. } => "failed",
        TurnOutcome::Interrupted => "interrupted",
        TurnOutcome::Reported { .. } => "reported",
    }
}

/// An error class's snake_case name, without its data (`rate_limited`, not its wait).
fn class_name(c: &ErrorClass) -> String {
    match serde_json::to_value(c).expect("an error class serializes") {
        Value::String(s) => s,
        Value::Object(m) => m.keys().next().cloned().unwrap_or_default(),
        other => other.to_string(),
    }
}

fn class(o: &TurnOutcome) -> Option<&ErrorClass> {
    match o {
        TurnOutcome::Paused { class } | TurnOutcome::Failed { class } => Some(class),
        _ => None,
    }
}

/// One line saying how a run that did not complete ended.
pub fn describe(o: &TurnOutcome) -> String {
    let why = match o {
        TurnOutcome::Completed { .. } => "completed",
        TurnOutcome::Truncated => "the response hit its output token limit",
        TurnOutcome::Refused => "the model refused",
        TurnOutcome::MaxTurns => "the turn limit was reached",
        TurnOutcome::BudgetReached => "the spend limit was reached",
        TurnOutcome::Paused { .. } => "paused until you act",
        TurnOutcome::Failed { .. } => "failed",
        TurnOutcome::Interrupted => "interrupted",
        TurnOutcome::Reported { .. } => "the agent reported",
    };
    match class(o) {
        Some(c) => format!("{why} ({})", class_name(c)),
        None => why.to_owned(),
    }
}

/// The `fusor.outcome` object: the outcome, the run's exit code and, for Paused and Failed,
/// its error class; with delegation, whether the run left something for a person.
fn outcome_json(o: &TurnOutcome, r: Option<&RunReport>) -> Value {
    let mut v = json!({"kind": kind(o), "exit_code": exit_code(o, r)});
    if let Some(c) = class(o) {
        v["error_class"] = json!(class_name(c));
    }
    if let Some(r) = r {
        v["needs_you"] = json!(r.needs_you());
    }
    v
}

/// How the run delegated, for the result.
pub struct RunInfo<'a> {
    /// `on`, `off: --no-delegate` or `off: <reason>` (Ruling 77).
    pub delegation: &'a str,
    /// `--approve-exec-config` (Ruling 68).
    pub approve_exec_config: bool,
    /// What the run left, when it delegated.
    pub report: Option<&'a RunReport>,
}

/// The `-p --output-format json` result. Top-level fields use the documented `-p` result
/// names; everything Fusor adds is under `fusor`.
pub fn result_json(
    o: &TurnOutcome,
    id: &SessionId,
    duration_ms: u64,
    s: &Summary,
    prices: &PriceTable,
    run: &RunInfo<'_>,
) -> Value {
    let subtype = match o {
        TurnOutcome::Completed { .. } => "success",
        TurnOutcome::MaxTurns => "error_max_turns",
        TurnOutcome::BudgetReached => "error_max_budget_usd",
        _ => "error_during_execution",
    };
    let result = match o {
        TurnOutcome::Completed { text } => text.clone(),
        other => describe(other),
    };
    let u = &s.total.usage;
    let cost = s.total.cost_usd;
    // Without the log only the session's own spend total is known.
    let known = |v: Value| if s.logged { v } else { Value::Null };
    json!({
        "type": "result",
        "subtype": subtype,
        "is_error": !matches!(o, TurnOutcome::Completed { .. }),
        "result": result,
        "session_id": id.to_string(),
        "num_turns": known(json!(s.turns)),
        "duration_ms": duration_ms,
        // A number, as documented; the exact decimal is `fusor.total_cost_usd`.
        "total_cost_usd": cost.and_then(|c| c.to_f64()),
        "usage": known(json!({
            "input_tokens": u.input,
            "cache_creation_input_tokens": u.cache_write_5m.saturating_add(u.cache_write_1h),
            "cache_read_input_tokens": u.cache_read,
            "output_tokens": u.output,
            "cache_creation": {
                "ephemeral_5m_input_tokens": u.cache_write_5m,
                "ephemeral_1h_input_tokens": u.cache_write_1h,
            },
        })),
        "fusor": {
            "total_cost_usd": cost.map(|c| c.to_string()),
            "model_usage": known(s.models_json()),
            "prices": prices_json(prices),
            "outcome": outcome_json(o, run.report),
            // Lead plus sidekicks is `total_cost_usd`; this is the sidekicks' part.
            "sidekick_usd": s.sidekick_usd.map(|c| c.to_string()),
            "delegation": run.delegation,
            "approve_exec_config": run.approve_exec_config,
        },
    })
}
