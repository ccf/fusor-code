//! How a headless run reports its result: exit codes, and the `json` result object.

use fusor_agent::TurnOutcome;
use fusor_protocol::ErrorClass;
use fusor_provider::pricing::PriceTable;
use fusor_store::SessionId;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};

use crate::exit;
use crate::stats::{Summary, prices_json};

/// The exit code for how the session ended.
pub fn exit_code(o: &TurnOutcome) -> u8 {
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

/// The `fusor.outcome` object: the outcome, its exit code and, for Paused and Failed, its
/// error class.
fn outcome_json(o: &TurnOutcome) -> Value {
    let mut v = json!({"kind": kind(o), "exit_code": exit_code(o)});
    if let Some(c) = class(o) {
        v["error_class"] = json!(class_name(c));
    }
    v
}

/// The `-p --output-format json` result. Top-level fields use the documented `-p` result
/// names; everything Fusor adds is under `fusor`.
pub fn result_json(
    o: &TurnOutcome,
    id: &SessionId,
    duration_ms: u64,
    s: &Summary,
    prices: &PriceTable,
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
            "outcome": outcome_json(o),
        },
    })
}
