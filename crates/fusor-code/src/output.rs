//! How a headless run reports its result: exit codes, and the `json` result object.

use std::time::Duration;

use fusor_agent::TurnOutcome;
use fusor_agent::live::clock_time;
pub use fusor_agent::live::wait_line;
use fusor_protocol::journal::{LandingKind, PlanCause};
use fusor_protocol::task::TaskId;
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

const BUY_USAGE: &str = "buy usage at https://chatgpt.com/settings/usage";
const KEY_CLAUSE: &str = ", or pass --openai-auth api-key";

/// A plan provider can also return a class shared with metered providers.
pub fn plan_pause_hint(c: &ErrorClass) -> &'static str {
    match c {
        ErrorClass::SpendCap => {
            "raise the limit you set for Fusor at https://chatgpt.com/settings/usage"
        }
        ErrorClass::CreditsExhausted => BUY_USAGE,
        ErrorClass::RetiredModel => "pick another model with --model or --sidekick-model",
        ErrorClass::Auth => "run fusor login",
        _ => pause_hint(c),
    }
}

fn hint(c: &ErrorClass, on_plan: bool, key: bool) -> String {
    if !on_plan {
        return pause_hint(c).to_owned();
    }
    let mut text = plan_pause_hint(c).to_owned();
    if key && *c == ErrorClass::PlanLimit {
        text.push_str(KEY_CLAUSE);
    }
    text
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
    on_plan: bool,
) -> String {
    let name = class_name(c);
    let hint = if on_plan { plan_pause_hint } else { pause_hint };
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
                hint(c)
            )
        }
        ErrorClass::RateLimited { retry_after: None } => format!(
            "paused: {name}; the {} rate limit did not lift after retries and its reset time is \
             unknown; {}",
            provider.as_str(),
            hint(c)
        ),
        _ if on_plan => format!("paused: {name}; {}", hint(c)),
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
            "parked for you: {} · any private copies are kept",
            ids.join(", ")
        )
    })
}

/// In print mode the single plan stop line already names the tasks it covers.
pub fn paused_task_lines(r: &RunReport, key: bool, print: bool) -> Vec<String> {
    r.paused
        .iter()
        .filter_map(|(task, c)| {
            let on_plan = r.plan_paused.contains(task);
            if print
                && on_plan
                && let (Some(stops), Some(cause)) = (&r.plan_access, PlanCause::of(c))
                && stops.tasks.contains(&(*task, cause))
            {
                return None;
            }
            let fix = hint(c, on_plan, key);
            Some(format!("task {task} paused: {}; {fix}", class_name(c)))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInFix {
    Login,
    Reconsent,
    OtherAccount,
}

impl SignInFix {
    fn remedy(self) -> &'static str {
        match self {
            Self::Login => "run fusor login",
            Self::Reconsent => "run fusor login --reconsent",
            Self::OtherAccount => {
                "start a new session to use the account ChatGPT is signed in to now"
            }
        }
    }
}

/// All stops in this run, including tasks the lead later cancelled.
pub struct PlanStopView {
    cause: PlanCause,
    /// Task, its cause and whether it is still paused.
    tasks: Vec<(TaskId, PlanCause, bool)>,
    lead: Option<PlanCause>,
    completed: bool,
    sign_in: SignInFix,
}

/// A signal during shutdown changes the result, but the lead's stop still happened.
pub fn run_outcome(
    lead: TurnOutcome,
    interrupted: bool,
    lead_on_plan: bool,
    r: Option<&RunReport>,
    sign_in: SignInFix,
) -> (TurnOutcome, Option<PlanStopView>) {
    let mut stop = plan_stop(&lead, lead_on_plan, r, sign_in);
    if interrupted {
        if let Some(view) = &mut stop {
            view.completed = false;
        }
        return (TurnOutcome::Interrupted, stop);
    }
    (lead, stop)
}

pub fn plan_stop(
    o: &TurnOutcome,
    lead_on_plan: bool,
    r: Option<&RunReport>,
    sign_in: SignInFix,
) -> Option<PlanStopView> {
    let lead = match o {
        TurnOutcome::Paused { class } if lead_on_plan => PlanCause::of(class),
        _ => None,
    };
    let mut tasks = Vec::new();
    if let Some(r) = r
        && let Some(stop) = &r.plan_access
    {
        for &(id, cause) in &stop.tasks {
            tasks.push((id, cause, r.paused.iter().any(|(t, _)| *t == id)));
        }
    }
    // A lead's stop ends the run, so a task's stop always comes first.
    let cause = tasks.first().map(|t| t.1).or(lead)?;
    Some(PlanStopView {
        cause,
        tasks,
        lead,
        completed: matches!(o, TurnOutcome::Completed { .. }),
        sign_in,
    })
}

impl PlanStopView {
    fn also(&self) -> Option<PlanCause> {
        self.tasks
            .iter()
            .map(|t| t.1)
            .chain(self.lead)
            .find(|c| *c != self.cause)
    }

    fn json(&self) -> Value {
        // The top-level list covers the whole run. Only the second list is filtered.
        let entry = |cause| {
            let tasks: Vec<_> = self
                .tasks
                .iter()
                .filter(|t| cause == self.cause || t.1 == cause)
                .map(|t| t.0)
                .collect();
            let mut obj = json!({"stopped": cause, "tasks": tasks});
            if self.lead == Some(cause) {
                obj["lead"] = json!(true);
            }
            obj
        };
        let mut obj = entry(self.cause);
        if let Some(also) = self.also() {
            obj["also"] = entry(also);
        }
        obj
    }

    fn subjects(&self, cause: PlanCause) -> String {
        let tasks: Vec<_> = self.tasks.iter().filter(|t| t.1 == cause).collect();
        let mut parts = Vec::new();
        if tasks.len() > 1 && tasks.iter().all(|t| t.2) {
            let ids: Vec<_> = tasks.iter().map(|t| t.0.to_string()).collect();
            parts.push(format!("tasks {} are paused", ids.join(" and ")));
        } else {
            for (id, _, paused) in tasks {
                let state = if *paused {
                    "is paused"
                } else {
                    "paused (since cancelled)"
                };
                parts.push(format!("task {id} {state}"));
            }
        }
        if self.lead == Some(cause) {
            parts.push("the lead is paused".into());
        } else if self.completed && cause == self.cause {
            parts.push("the lead is carrying on without the sidekick".into());
        }
        parts.join(" and ")
    }
}

/// Each cause names only the tasks and lead that stopped for that reason. `own_sidekick` is
/// whether the session has its own choice of sidekick, which comes before the settings.
pub fn plan_stop_line(v: &PlanStopView, key: bool, own_sidekick: bool, id: &SessionId) -> String {
    let clause = |cause| {
        let lead = v.lead == Some(cause);
        let action = if cause != v.cause {
            "For that"
        } else if lead {
            "To continue"
        } else {
            "To use the sidekick again"
        };
        let (why, mut fix) = match cause {
            PlanCause::PlanLimit => {
                let mut fix = BUY_USAGE.to_owned();
                if key {
                    fix.push_str(KEY_CLAUSE);
                }
                if !lead {
                    fix.push_str(if own_sidekick {
                        ", or pass --sidekick-model NAME"
                    } else {
                        ", or set sidekick.model"
                    });
                }
                ("plan limit reached", fix)
            }
            PlanCause::SignInEnded => ("sign-in ended", v.sign_in.remedy().to_owned()),
        };
        if cause == v.cause
            && !(cause == PlanCause::SignInEnded && v.sign_in == SignInFix::OtherAccount)
        {
            fix.push_str(&format!("; then fusor --resume {id}"));
        }
        format!("ChatGPT {why}; {}. {action}: {fix}.", v.subjects(cause))
    };
    let mut line = clause(v.cause);
    if let Some(also) = v.also() {
        line.push_str(" Also: ");
        line.push_str(&clause(also));
    }
    line
}

pub fn budget_note(o: &TurnOutcome, lead_on_plan: bool) -> Option<&'static str> {
    (lead_on_plan && matches!(o, TurnOutcome::BudgetReached))
        .then_some("the dollar budget is used up; plan turns are stopped too")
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
            let on_plan = r.plan_paused.contains(task);
            let fix = match (c, on_plan, run.plan_stop) {
                (ErrorClass::SignInEnded, true, Some(v)) => v.sign_in.remedy().to_owned(),
                _ => hint(c, on_plan, run.openai_key),
            };
            json!({"task": task.to_string(), "error_class": class_name(c), "fix": fix})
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
    /// Released only when checking the review stopped without a new answer.
    pub fallback: Option<&'a str>,
    /// `on`, `off: --no-delegate` or `off: <reason>` (Ruling 77).
    pub delegation: &'a str,
    /// The pairing profile and level, `<name>@<version>/<level>`.
    pub profile: &'a str,
    /// `--approve-exec-config` (Ruling 68).
    pub approve_exec_config: bool,
    /// What the run left, when it delegated.
    pub report: Option<&'a RunReport>,
    pub plan_stop: Option<&'a PlanStopView>,
    pub openai_key: bool,
    /// The session's log has its own choice of sidekick, or None.
    pub own_sidekick: bool,
    /// Tasks an earlier run left unfinished, when this one did not delegate.
    pub unfinished: &'a [TaskId],
    /// The session's landings as the run ended, including successful ones.
    pub landings: &'a [LandingInfo],
    /// The merges the run left with no landing record.
    pub pending: &'a [PendingMerge],
}

impl RunInfo<'_> {
    pub fn answer<'a>(&'a self, outcome: &'a TurnOutcome) -> Option<&'a str> {
        match outcome {
            TurnOutcome::Completed { text } => Some(text),
            _ => self.fallback,
        }
    }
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
    let result = run.answer(o).map_or_else(|| describe(o), str::to_owned);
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
            // This is the sidekicks' part of the total across all roles.
            "sidekick_usd": s.sidekick_usd.map(|c| c.to_string()),
            "delegation": run.delegation,
            "profile": run.profile,
            "approve_exec_config": run.approve_exec_config,
        },
    });
    if s.has_plan() {
        value["fusor"]["plan_usage"] = known(s.plan_json());
    }
    if let Some(known) = s.partial_with_critic() {
        value["fusor"]["known_cost_usd"] = json!(known.to_string());
    }
    if let Some(critic) = s.critic_json() {
        value["fusor"]["critic"] = critic;
    }
    if !run.unfinished.is_empty() {
        let ids: Vec<_> = run.unfinished.iter().map(ToString::to_string).collect();
        value["fusor"]["unfinished_tasks"] = json!(ids);
    }
    if let Some(stop) = run.plan_stop {
        value["fusor"]["plan_access"] = stop.json();
    }
    value
}

/// The run's one cost line for stderr: the total, then each role's cost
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
    for (model, tally) in &s.critic_models {
        let amount = usd(tally.cost_usd, s.total.cost_usd.is_none());
        parts.push(format!("critic {model} {amount}{}", tally.partial_note()));
    }
    parts.extend(s.critic_plan_lines());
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
    use crate::headless::report_notes;
    use crate::launch::LaunchMode;
    use fusor_protocol::journal::PlanCause::{PlanLimit, SignInEnded};
    use fusor_supervisor::PlanStopReport;

    fn id() -> SessionId {
        "019f1249-592a-7522-8f05-01ca8dd70bf6".parse().unwrap()
    }

    fn assert_line(view: &PlanStopView, key: bool, expected: &str) {
        let id = id();
        assert_eq!(
            plan_stop_line(view, key, false, &id),
            expected.replace("<session>", &id.to_string())
        );
    }

    fn completed() -> TurnOutcome {
        TurnOutcome::Completed {
            text: "done".into(),
        }
    }

    fn stopped(tasks: &[(u32, PlanCause)]) -> RunReport {
        let mut r = RunReport::default();
        let mut stops = PlanStopReport {
            cause: tasks[0].1,
            tasks: Vec::new(),
        };
        for &(n, cause) in tasks {
            let class = match cause {
                PlanLimit => ErrorClass::PlanLimit,
                SignInEnded => ErrorClass::SignInEnded,
            };
            r.paused.push((TaskId(n), class));
            r.plan_paused.push(TaskId(n));
            stops.tasks.push((TaskId(n), cause));
        }
        r.plan_access = Some(stops);
        r
    }

    fn printed(
        o: &TurnOutcome,
        report: Option<&RunReport>,
        plan_stop: Option<&PlanStopView>,
        openai_key: bool,
    ) -> Value {
        let prices = fusor_provider::pricing::load_price_table(
            r#"{"as_of":"2000-02-29","source":"test","models":{}}"#,
            None,
        )
        .unwrap();
        result_json(
            OutputFormat::Json,
            o,
            &id(),
            42,
            &Summary::default(),
            &prices,
            &RunInfo {
                fallback: None,
                delegation: "on",
                profile: "test",
                approve_exec_config: false,
                report,
                plan_stop,
                openai_key,
                own_sidekick: false,
                unfinished: &[],
                landings: &[],
                pending: &[],
            },
        )
    }

    #[test]
    fn a_key_run_has_no_plan_line_and_no_plan_fields() {
        let report = RunReport {
            paused: vec![(TaskId(3), ErrorClass::CreditsExhausted)],
            ..RunReport::default()
        };
        let o = completed();
        let stop = plan_stop(&o, false, Some(&report), SignInFix::Login);
        assert!(stop.is_none());
        assert_eq!(budget_note(&TurnOutcome::BudgetReached, false), None);
        assert_eq!(
            paused_task_lines(&report, false, true),
            ["task t3 paused: credits_exhausted; add credits"]
        );
        let result = printed(&o, Some(&report), stop.as_ref(), false);
        let fusor = &result["fusor"];
        assert!(fusor.get("plan_access").is_none());
        assert!(fusor.get("plan_usage").is_none());
        assert_eq!(fusor["outcome"]["left"]["paused"][0]["fix"], "add credits");
        assert_eq!(exit_code(&o, Some(&report)), 7);
    }

    #[test]
    fn an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task() {
        let o = completed();
        let r = stopped(&[(3, PlanLimit)]);
        assert_eq!(exit_code(&o, Some(&r)), 7);
        let v = plan_stop(&o, false, Some(&r), SignInFix::Login).unwrap();
        assert_line(
            &v,
            true,
            "ChatGPT plan limit reached; task t3 is paused and the lead is carrying on \
             without the sidekick. To use the sidekick again: buy usage at \
             https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set \
             sidekick.model; then fusor --resume <session>.",
        );
        assert!(!plan_stop_line(&v, false, false, &id()).contains("--openai-auth"));
        for (key, clause) in [(false, ""), (true, ", or pass --openai-auth api-key")] {
            let lines = report_notes(LaunchMode::Print, &r, &[], &id().tag(), &[], key);
            assert!(lines.is_empty(), "{lines:?}");
            let result = printed(&o, Some(&r), Some(&v), key);
            assert_eq!(
                result["fusor"]["plan_access"],
                json!({"stopped":"plan_limit","tasks":["t3"]})
            );
            let fix = &result["fusor"]["outcome"]["left"]["paused"][0]["fix"];
            let expected = format!("{}{clause}", pause_hint(&ErrorClass::PlanLimit));
            assert_eq!(fix, &expected);
            assert_eq!(
                paused_task_lines(&r, key, false),
                [format!("task t3 paused: plan_limit; {expected}")]
            );
        }

        let r = stopped(&[(3, SignInEnded)]);
        assert!(paused_task_lines(&r, true, true).is_empty());
        for (fix, remedy) in [
            (
                SignInFix::Login,
                "run fusor login; then fusor --resume <session>.",
            ),
            (
                SignInFix::Reconsent,
                "run fusor login --reconsent; then fusor --resume <session>.",
            ),
            (
                SignInFix::OtherAccount,
                "start a new session to use the account ChatGPT is signed in to now.",
            ),
        ] {
            let v = plan_stop(&o, false, Some(&r), fix).unwrap();
            let line = format!(
                "ChatGPT sign-in ended; task t3 is paused and the lead is carrying on \
                 without the sidekick. To use the sidekick again: {remedy}"
            );
            assert_line(&v, true, &line);
        }
    }

    #[test]
    fn an_ended_sign_in_gives_the_same_fix_in_json_and_on_stderr() {
        let mut r = stopped(&[(3, PlanLimit), (5, SignInEnded)]);
        // A metered task with the same class must keep its own hint.
        r.paused.push((TaskId(7), ErrorClass::SignInEnded));
        assert_eq!(
            paused_task_lines(&r, true, true),
            ["task t7 paused: sign_in_ended; run fusor login"]
        );
        let o = completed();
        let fixes = |stop: Option<&PlanStopView>| {
            let result = printed(&o, Some(&r), stop, true);
            result["fusor"]["outcome"]["left"]["paused"].clone()
        };
        assert_eq!(fixes(None)[1]["fix"], "run fusor login");
        for (fix, expected) in [
            (SignInFix::Login, "run fusor login"),
            (SignInFix::Reconsent, "run fusor login --reconsent"),
            (
                SignInFix::OtherAccount,
                "start a new session to use the account ChatGPT is signed in to now",
            ),
        ] {
            let v = plan_stop(&o, false, Some(&r), fix).unwrap();
            let paused = fixes(Some(&v));
            assert_eq!(paused[1]["fix"], expected);
            assert_eq!(paused[2]["fix"], "run fusor login");
            assert!(
                plan_stop_line(&v, true, false, &id()).ends_with(&format!("For that: {expected}."))
            );
        }
    }

    #[test]
    fn a_task_stop_says_the_lead_carried_on_only_for_a_completed_turn() {
        use TurnOutcome::*;
        let r = stopped(&[(3, PlanLimit)]);
        for o in [
            completed(),
            BudgetReached,
            Interrupted,
            Paused {
                class: ErrorClass::SpendCap,
            },
            Failed {
                class: ErrorClass::Invalid,
            },
            MaxTurns,
            Refused,
            Truncated,
            Reported { report: json!({}) },
        ] {
            let v = plan_stop(&o, true, Some(&r), SignInFix::Login).unwrap();
            let line = plan_stop_line(&v, false, false, &id());
            assert_eq!(
                line.contains("the lead is carrying on without the sidekick"),
                matches!(o, Completed { .. }),
                "{o:?}: {line}"
            );
        }
    }

    #[test]
    fn a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads() {
        let o = completed();
        let mut r = stopped(&[(3, PlanLimit)]);
        r.paused.clear();
        r.plan_paused.clear();
        let v = plan_stop(&o, false, Some(&r), SignInFix::Login).unwrap();
        assert_eq!(exit_code(&o, Some(&r)), 0);
        assert!(
            plan_stop_line(&v, false, false, &id()).contains("task t3 paused (since cancelled)")
        );
        assert_eq!(
            printed(&o, Some(&r), Some(&v), false)["fusor"]["plan_access"],
            json!({"stopped":"plan_limit","tasks":["t3"]})
        );
    }

    #[test]
    fn a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left() {
        let o = TurnOutcome::Paused {
            class: ErrorClass::PlanLimit,
        };
        assert_eq!(exit_code(&o, None), 4);
        assert!(plan_stop(&o, false, None, SignInFix::Login).is_none());
        let v = plan_stop(&o, true, None, SignInFix::Login).unwrap();
        assert_line(
            &v,
            true,
            "ChatGPT plan limit reached; the lead is paused. To continue: buy usage at \
             https://chatgpt.com/settings/usage, or pass --openai-auth api-key; then \
             fusor --resume <session>.",
        );
        assert_eq!(
            printed(&o, None, Some(&v), true)["fusor"]["plan_access"],
            json!({"stopped":"plan_limit","tasks":[],"lead":true})
        );
        assert_eq!(exit_code(&o, Some(&stopped(&[(3, PlanLimit)]))), 7);
    }

    #[test]
    fn no_hint_under_plan_access_names_api_key_billing() {
        use ErrorClass::*;
        for class in [
            Overloaded,
            Dropped,
            RateLimited { retry_after: None },
            SpendCap,
            CreditsExhausted,
            Auth,
            RetiredModel,
            ContextOverflow,
            Invalid,
            SignInEnded,
            PlanLimit,
        ] {
            let text = plan_pause_hint(&class).to_ascii_lowercase();
            for word in ["key", "console", "setup", "api", "openai"] {
                assert!(!text.contains(word), "{word} in {text}");
            }
            for on_plan in [false, true] {
                for key in [false, true] {
                    assert_eq!(
                        hint(&class, on_plan, key).contains("--openai-auth"),
                        class == PlanLimit && on_plan && key
                    );
                }
            }
        }
        let r = RunReport {
            paused: vec![(TaskId(3), CreditsExhausted), (TaskId(5), CreditsExhausted)],
            plan_paused: vec![TaskId(3)],
            ..RunReport::default()
        };
        let buy = "buy usage at https://chatgpt.com/settings/usage";
        assert_eq!(
            paused_task_lines(&r, true, true),
            [
                format!("task t3 paused: credits_exhausted; {buy}"),
                "task t5 paused: credits_exhausted; add credits".into(),
            ]
        );
        let result = printed(&completed(), Some(&r), None, true);
        let paused = &result["fusor"]["outcome"]["left"]["paused"];
        assert_eq!(paused[0]["fix"], buy);
        assert_eq!(paused[1]["fix"], "add credits");
    }

    /// The session's own choice comes before the settings on the next resume.
    #[test]
    fn a_sidekick_the_session_chose_is_replaced_by_the_flag_not_the_setting() {
        let r = stopped(&[(3, PlanLimit)]);
        let v = plan_stop(&completed(), false, Some(&r), SignInFix::Login).unwrap();
        let own = plan_stop_line(&v, false, true, &id());
        assert!(own.contains(", or pass --sidekick-model NAME; then fusor --resume"));
        assert!(!own.contains("sidekick.model"), "{own}");
        assert!(plan_stop_line(&v, false, false, &id()).contains(", or set sidekick.model;"));
    }

    #[test]
    fn several_stopped_tasks_are_named_once_each() {
        let mut r = stopped(&[(3, PlanLimit), (5, PlanLimit)]);
        let line = |r: &RunReport| {
            let v = plan_stop(&completed(), false, Some(r), SignInFix::Login).unwrap();
            plan_stop_line(&v, false, false, &id())
        };
        assert!(line(&r).contains("tasks t3 and t5 are paused"));
        r.paused.pop();
        r.plan_paused.pop();
        let text = line(&r);
        assert!(text.contains("task t3 is paused and task t5 paused (since cancelled)"));
        for task in ["t3", "t5"] {
            assert_eq!(text.matches(task).count(), 1);
        }
    }

    #[test]
    fn a_paused_lead_with_a_stopped_task_gets_the_leads_remedy() {
        let r = stopped(&[(3, PlanLimit)]);
        let o = TurnOutcome::Paused {
            class: ErrorClass::PlanLimit,
        };
        let v = plan_stop(&o, true, Some(&r), SignInFix::Login).unwrap();
        assert_eq!(exit_code(&o, Some(&r)), 7);
        assert_line(
            &v,
            true,
            "ChatGPT plan limit reached; task t3 is paused and the lead is paused. \
             To continue: buy usage at https://chatgpt.com/settings/usage, or pass \
             --openai-auth api-key; then fusor --resume <session>.",
        );
        assert_eq!(
            printed(&o, Some(&r), Some(&v), true)["fusor"]["plan_access"],
            json!({"stopped":"plan_limit","tasks":["t3"],"lead":true})
        );
    }

    #[test]
    fn a_lead_and_a_task_stopped_for_different_causes_each_get_their_own_remedy() {
        let r = stopped(&[(3, PlanLimit)]);
        let ended = TurnOutcome::Paused {
            class: ErrorClass::SignInEnded,
        };
        let v = plan_stop(&ended, true, Some(&r), SignInFix::Login).unwrap();
        assert_eq!(v.cause, PlanLimit);
        assert_line(
            &v,
            true,
            "ChatGPT plan limit reached; task t3 is paused. To use the sidekick again: \
             buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, \
             or set sidekick.model; then fusor --resume <session>. Also: ChatGPT sign-in ended; \
             the lead is paused. For that: run fusor login.",
        );
        assert_eq!(v.lead, Some(SignInEnded));
        assert_eq!(exit_code(&ended, Some(&r)), 7);
        assert_eq!(
            printed(&ended, Some(&r), Some(&v), true)["fusor"]["plan_access"],
            json!({"stopped":"plan_limit","tasks":["t3"],
                   "also":{"stopped":"sign_in_ended","tasks":[],"lead":true}})
        );
        for (fix, remedy) in [
            (
                SignInFix::Reconsent,
                "For that: run fusor login --reconsent.",
            ),
            (
                SignInFix::OtherAccount,
                "For that: start a new session to use the account ChatGPT is signed in to now.",
            ),
        ] {
            let v = plan_stop(&ended, true, Some(&r), fix).unwrap();
            assert!(plan_stop_line(&v, true, false, &id()).ends_with(remedy));
        }

        let r = stopped(&[(3, SignInEnded)]);
        let limit = TurnOutcome::Paused {
            class: ErrorClass::PlanLimit,
        };
        let v = plan_stop(&limit, true, Some(&r), SignInFix::Login).unwrap();
        assert_line(
            &v,
            true,
            "ChatGPT sign-in ended; task t3 is paused. To use the sidekick again: run \
             fusor login; then fusor --resume <session>. Also: ChatGPT plan limit reached; the \
             lead is paused. For that: buy usage at https://chatgpt.com/settings/usage, \
             or pass --openai-auth api-key.",
        );
        assert_eq!(
            printed(&limit, Some(&r), Some(&v), true)["fusor"]["plan_access"],
            json!({"stopped":"sign_in_ended","tasks":["t3"],
                   "also":{"stopped":"plan_limit","tasks":[],"lead":true}})
        );

        let r = stopped(&[(3, PlanLimit), (5, SignInEnded)]);
        let v = plan_stop(&ended, true, Some(&r), SignInFix::Login).unwrap();
        let line = plan_stop_line(&v, true, false, &id());
        assert!(line.ends_with(
            " Also: ChatGPT sign-in ended; task t5 is paused and the lead is paused. \
             For that: run fusor login."
        ));
    }

    #[test]
    fn two_causes_each_get_their_own_tasks_and_remedy() {
        let o = completed();
        let r = stopped(&[(3, PlanLimit), (5, SignInEnded)]);
        let v = plan_stop(&o, false, Some(&r), SignInFix::Login).unwrap();
        assert_line(
            &v,
            true,
            "ChatGPT plan limit reached; task t3 is paused and the lead is carrying on \
             without the sidekick. To use the sidekick again: buy usage at \
             https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set \
             sidekick.model; then fusor --resume <session>. Also: ChatGPT sign-in ended; \
             task t5 is paused. For that: run fusor login.",
        );
        assert_eq!(
            printed(&o, Some(&r), Some(&v), true)["fusor"]["plan_access"],
            json!({"stopped":"plan_limit","tasks":["t3","t5"],
                   "also":{"stopped":"sign_in_ended","tasks":["t5"]}})
        );
        let r = stopped(&[(5, SignInEnded), (3, PlanLimit)]);
        let v = plan_stop(&o, false, Some(&r), SignInFix::Login).unwrap();
        assert_line(
            &v,
            false,
            "ChatGPT sign-in ended; task t5 is paused and the lead is carrying on \
             without the sidekick. To use the sidekick again: run fusor login; then \
             fusor --resume <session>. Also: ChatGPT plan limit reached; task t3 is paused. \
             For that: buy usage at https://chatgpt.com/settings/usage, or set sidekick.model.",
        );
    }

    #[test]
    fn a_used_up_dollar_budget_says_plan_turns_stop_too() {
        use TurnOutcome::*;
        assert_eq!(
            budget_note(&BudgetReached, true),
            Some("the dollar budget is used up; plan turns are stopped too")
        );
        assert_eq!(budget_note(&BudgetReached, false), None);
        for o in [
            completed(),
            Truncated,
            Refused,
            MaxTurns,
            Interrupted,
            Reported { report: json!({}) },
            Paused {
                class: ErrorClass::PlanLimit,
            },
            Failed {
                class: ErrorClass::Invalid,
            },
        ] {
            assert_eq!(budget_note(&o, true), None);
        }
    }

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
                fallback: None,
                delegation: "on",
                profile: "test",
                approve_exec_config: false,
                report: Some(&report),
                plan_stop: None,
                openai_key: false,
                own_sidekick: false,
                unfinished: &[],
                landings: &[],
                pending: &[],
            };
            assert_eq!(
                paused_task_lines(&report, false, false),
                [format!("task t3 paused: {name}; {expected}")]
            );
            assert_eq!(
                left_json(&report, "test", &run)["paused"],
                json!([{"task": "t3", "error_class": name, "fix": expected}])
            );
        }
    }
}
