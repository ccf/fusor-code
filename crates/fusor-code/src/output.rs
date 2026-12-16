//! How a headless run reports its result: exit codes, and the `json` result object.

use std::time::Duration;

use fusor_agent::TurnOutcome;
use fusor_agent::live::clock_time;
pub use fusor_agent::live::wait_line;
use fusor_protocol::journal::LandingKind;
use fusor_protocol::{ErrorClass, ProviderId, Timestamp, timestamp};
use fusor_provider::models::retired_replacement;
use fusor_provider::pricing::PriceTable;
use fusor_store::SessionId;
use fusor_supervisor::RunReport;
use fusor_supervisor::landing::{self, LandingInfo, LandingState, PendingMerge};
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};

use crate::exit;
use crate::headless::OutputFormat;
use crate::stats::{Summary, Tally, prices_as_of, prices_json};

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
pub(crate) fn class_name(c: &ErrorClass) -> String {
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

/// The fix for an error class that pauses a run, as one phrase for stderr.
pub fn pause_hint(c: &ErrorClass) -> &'static str {
    match c {
        ErrorClass::SpendCap => "raise the spend limit in the provider's console",
        ErrorClass::CreditsExhausted => "add credits",
        ErrorClass::Auth => "check the key with fusor setup",
        ErrorClass::SignInEnded => "run fusor login",
        ErrorClass::PlanLimit => {
            "buy usage at https://chatgpt.com/settings/usage, or set sidekick.model"
        }
        ErrorClass::RetiredModel => "pick another model with --model or fusor setup",
        ErrorClass::RateLimited { .. } => "run again once the provider's rate limit resets",
        ErrorClass::Overloaded | ErrorClass::Dropped => "run again later",
        ErrorClass::ContextOverflow | ErrorClass::Invalid => "see the session log",
    }
}

/// The fix for `c` when `model` paused on it: [`pause_hint`], led for a retired model by
/// the model to try instead, when one is known.
pub fn pause_fix(c: &ErrorClass, model: &str) -> String {
    match (c, retired_replacement(model, &[])) {
        (ErrorClass::RetiredModel, Some(new)) => {
            format!("model {model} is retired; try {new}; {}", pause_hint(c))
        }
        _ => pause_hint(c).to_owned(),
    }
}

/// The line a paused lead on `model` prints: its class and the fix. A rate limit past
/// `providers.maxWaitMinutes` (`max_wait`) gives the reset time, counted from `ended_at`,
/// when the provider sent one.
pub fn pause_line(
    c: &ErrorClass,
    provider: ProviderId,
    model: &str,
    max_wait: Duration,
    ended_at: Timestamp,
) -> String {
    let name = class_name(c);
    match c {
        ErrorClass::RateLimited {
            retry_after: Some(d),
        } => {
            let reset = timestamp::from_std(*d).and_then(|d| ended_at.checked_add(d));
            let at = reset.map_or_else(|| "a time too far to show".to_owned(), clock_time);
            format!(
                "paused: {name}; the {} rate limit wait would pass the providers.maxWaitMinutes budget ({} min): \
                 the limit resets at {at}; {}",
                provider.as_str(),
                max_wait.as_secs() / 60,
                pause_hint(c)
            )
        }
        ErrorClass::RateLimited { retry_after: None } => format!(
            "paused: {name}; the {} rate limit did not lift after retries and its reset time is \
             unknown; {}",
            provider.as_str(),
            pause_hint(c)
        ),
        _ => format!("paused: {name}; {}", pause_fix(c, model)),
    }
}

/// The tasks parked for the person, less those the provider paused, which
/// `paused_task_lines` names with their fix.
pub fn parked_line(r: &RunReport) -> Option<String> {
    let ids: Vec<String> = r
        .parked
        .iter()
        .filter(|t| !r.paused.iter().any(|(p, _)| p == *t))
        .map(ToString::to_string)
        .collect();
    (!ids.is_empty()).then(|| {
        format!(
            "parked for you: {}; their task directories are kept",
            ids.join(", ")
        )
    })
}

/// One line for each task the provider paused or left waiting: its class and the fix.
pub fn paused_task_lines(r: &RunReport) -> Vec<String> {
    r.paused
        .iter()
        .map(|(task, c)| format!("task {task} paused: {}; {}", class_name(c), pause_hint(c)))
        .collect()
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
/// its error class; with delegation, whether the run left something for a person, and what.
fn outcome_json(o: &TurnOutcome, id: &SessionId, run: &RunInfo<'_>) -> Value {
    let r = run.report;
    let mut v = json!({"kind": kind(o), "exit_code": exit_code(o, r)});
    if let Some(c) = class(o) {
        v["error_class"] = json!(class_name(c));
    }
    if let Some(r) = r {
        v["needs_you"] = json!(r.needs_you());
        v["left"] = left_json(r, &id.tag(), run);
    }
    v
}

/// What the run left for a person (final review m4): the tasks parked or left in the merge
/// queue, the landings left held, tree-moved, interrupted or queued with their addresses
/// (`<tag>/L<n>`, Ruling 60), the merges no landing records, and whether the final gates
/// failed, the Final was refused or the supervisor stopped.
fn left_json(r: &RunReport, tag: &str, run: &RunInfo<'_>) -> Value {
    let ids = |v: &[fusor_protocol::task::TaskId]| -> Vec<String> {
        v.iter().map(ToString::to_string).collect()
    };
    let landings: Vec<Value> = run
        .landings
        .iter()
        .filter(|l| r.held.contains(&l.id) || r.tree_moved.contains(&l.id))
        .map(|l| {
            let reason = match &l.state {
                LandingState::Held(h) => Some(landing::reason_name(h)),
                _ => None,
            };
            json!({
                "address": format!("{tag}/{}", l.id),
                "landing": l.id.to_string(),
                "kind": match l.kind {
                    LandingKind::Merge { .. } => "merge",
                    LandingKind::Final { .. } => "final",
                    LandingKind::Revert { .. } => "revert",
                },
                "state": match l.state {
                    LandingState::Queued => "queued",
                    LandingState::Held(_) => "held",
                    LandingState::Landed => "landed",
                    LandingState::Reverted => "reverted",
                    LandingState::Interrupted => "interrupted",
                },
                "reason": reason,
            })
        })
        .collect();
    let pending: Vec<Value> = run
        .pending
        .iter()
        .map(|p| {
            json!({
                "task": p.task.to_string(),
                "not_landed": p.not_landed.map(landing::not_landed_name),
            })
        })
        .collect();
    let paused: Vec<Value> = r
        .paused
        .iter()
        .map(|(task, c)| {
            json!({"task": task.to_string(), "error_class": class_name(c), "fix": pause_hint(c)})
        })
        .collect();
    json!({
        "parked": ids(&r.parked),
        "queued": ids(&r.queued),
        "paused": paused,
        "landings": landings,
        "pending": pending,
        "final_gates_failed": r.final_gates_failed,
        "final_refused": r.final_refused,
        "stopped": r.stopped,
    })
}

/// How the run delegated, for the result.
pub struct RunInfo<'a> {
    /// `on`, `off: --no-delegate` or `off: <reason>` (Ruling 77).
    pub delegation: &'a str,
    /// The pairing profile and level, `<name>@<version>/<level>`.
    pub profile: &'a str,
    /// `--approve-exec-config` (Ruling 68).
    pub approve_exec_config: bool,
    /// What the run left, when it delegated.
    pub report: Option<&'a RunReport>,
    /// The session's landings as the run ended, including successful ones.
    pub landings: &'a [LandingInfo],
    /// The merges the run left with no landing record.
    pub pending: &'a [PendingMerge],
}

/// The `-p --output-format json` result. Top-level fields use the documented `-p` result
/// names; everything Fusor adds is under `fusor`.
pub fn result_json(
    format: OutputFormat,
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
    // Only completed writes and actual holds. Queued or interrupted work is described
    // separately in outcome.left, along with the reasons for holds.
    let tag = id.tag();
    let (mut landed, mut held) = (Vec::new(), Vec::new());
    for l in run.landings {
        let address = format!("{tag}/{}", l.id);
        match l.state {
            LandingState::Landed => landed.push(json!({
                "landing": l.id.to_string(), "address": address, "files": l.landed.len(),
            })),
            LandingState::Held(_) => held.push(json!({
                "landing": l.id.to_string(), "address": address,
            })),
            _ => {}
        }
    }
    // Without the log only the session's own spend total is known.
    let known = |v: Value| if s.logged { v } else { Value::Null };
    let mut value = json!({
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
            "cache_creation_input_tokens": u.cache_writes.total(),
            "cache_read_input_tokens": u.cache_read,
            "output_tokens": u.output,
            "cache_creation": {
                "ephemeral_5m_input_tokens": u.cache_writes.short(),
                "ephemeral_1h_input_tokens": u.cache_writes.long(),
            },
        })),
        "fusor": {
            "total_cost_usd": cost.map(|c| c.to_string()),
            "model_usage": known(s.models_json(format == OutputFormat::Json)),
            // `provider:model` to USD; the values sum to `total_cost_usd`.
            "cost_by_model": known(
                s.models
                    .iter()
                    .map(|(m, t)| (m.clone(), json!(t.cost_usd.map(|c| c.to_string()))))
                    .collect::<serde_json::Map<_, _>>()
                    .into()
            ),
            "prices_as_of": prices.as_of.to_string(),
            "prices": prices_json(prices),
            "outcome": outcome_json(o, id, run),
            "landed": landed,
            "held": held,
            // Lead plus sidekicks is `total_cost_usd`; this is the sidekicks' part.
            "sidekick_usd": s.sidekick_usd.map(|c| c.to_string()),
            "delegation": run.delegation,
            "profile": run.profile,
            "approve_exec_config": run.approve_exec_config,
        },
    });
    if s.has_plan() {
        value["fusor"]["plan_usage"] = known(s.plan_json());
    }
    value
}

/// The run's one cost line for stderr: the total, then the lead's and the sidekicks' cost
/// per `provider:model`, then the price table's date, labelled when it may be stale.
pub fn cost_line(s: &Summary, prices: &PriceTable) -> String {
    // When the total is unknown, qualify each known role amount instead.
    let usd = |c: Option<rust_decimal::Decimal>, qualify: bool| {
        let suffix = if qualify && s.has_plan() {
            " metered"
        } else {
            ""
        };
        c.map_or_else(|| "unknown".to_owned(), |c| format!("${c}{suffix}"))
    };
    let mut parts = Vec::new();
    let mut role = |name: &str, models: &std::collections::BTreeMap<String, Tally>| {
        for (m, t) in models {
            let amount = usd(t.cost_usd, s.total.cost_usd.is_none());
            parts.push(format!("{name} {m} {amount}"));
        }
    };
    role("lead", &s.lead_models);
    role("sidekick", &s.sidekick_models);
    let split = if s.logged && !parts.is_empty() {
        format!(": {}", parts.join(", "))
    } else {
        String::new()
    };
    let total = usd(s.total.cost_usd, true);
    let plan_clause = if s.has_plan() {
        match s.plan_turns() {
            _ if s.plan_unread => " · ChatGPT plan turns are not in this figure".into(),
            0 => " · ChatGPT plan attempts are not in this figure".into(),
            turns => {
                let unit = if turns == 1 { "turn" } else { "turns" };
                format!(" · {turns} {unit} on your ChatGPT plan (no dollar figure)")
            }
        }
    } else {
        String::new()
    };
    format!(
        "fusor: cost {total}{split}{plan_clause}; prices {}",
        prices_as_of(prices)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::task::TaskId;

    #[test]
    fn each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key() {
        for (class, name, expected) in [
            (ErrorClass::SignInEnded, "sign_in_ended", "run fusor login"),
            (
                ErrorClass::PlanLimit,
                "plan_limit",
                "buy usage at https://chatgpt.com/settings/usage, or set sidekick.model",
            ),
        ] {
            assert_eq!(class_name(&class), name);
            let hint = pause_hint(&class);
            assert_eq!(hint, expected);
            for word in ["key", "api", "openai", "--openai-auth", "setup"] {
                assert!(
                    !hint.to_ascii_lowercase().contains(word),
                    "{word} in {hint}"
                );
            }

            let report = RunReport {
                paused: vec![(TaskId(3), class)],
                ..RunReport::default()
            };
            let run = RunInfo {
                delegation: "on",
                profile: "test",
                approve_exec_config: false,
                report: Some(&report),
                landings: &[],
                pending: &[],
            };
            assert_eq!(
                paused_task_lines(&report),
                [format!("task t3 paused: {name}; {expected}")]
            );
            assert_eq!(
                left_json(&report, "test", &run)["paused"],
                json!([{"task": "t3", "error_class": name, "fix": expected}])
            );
        }
    }
}
