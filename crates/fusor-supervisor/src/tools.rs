//! The lead's harness tools (`Plan`, `Delegate`, `TaskReview`, `ReadDiff`, `Landing`) and
//! the sidekick's `Report`.
//!
//! Each lead tool's schema is a flat object: an `action` enum, the per-action fields optional,
//! and `additionalProperties: false` (Ruling 50). Per-action required fields are checked here,
//! with an error naming what is missing. The embedded `TaskBrief` schema carries no `$ref`
//! (Ruling 81).

use std::sync::Arc;

use async_trait::async_trait;
use fusor_agent::LeadEvent;
use fusor_protocol::ToolSpec;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::journal::{LandingId, LandingKind};
use fusor_protocol::plan::{PlanEntry, StepStatus};
use fusor_protocol::task::{
    SidekickReport, StepId, TaskBrief, TaskId, TaskKind, TaskState, brief_schema, parse_model_input,
};
use fusor_tools::envelope::{
    Cursor, Nonces, PAGE_RESERVE, page, page_cap, untrusted, withheld_notice,
};
use fusor_tools::{Tool, ToolCtx, ToolOutput};
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

use crate::admit::QUOTES_A_NONCE;
use crate::landing::{LandingInfo, LandingOutcome, LandingState, Resolution, Resolver};
use crate::machine::{self, Counters, Event};
use crate::review::{Decision, in_flight};
use crate::router::{Advice, Router};
use crate::supervisor::{State, Supervisor};
use crate::task::Task;

pub(crate) fn lead_tools(sup: &Arc<Supervisor>) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(PlanTool(sup.clone())),
        Box::new(DelegateTool(sup.clone())),
        Box::new(TaskReviewTool(sup.clone())),
        Box::new(ReadDiffTool(sup.clone())),
        Box::new(LandingTool(sup.clone())),
    ]
}

fn task_schema(sup: &Supervisor) -> Value {
    let mut schema = brief_schema();
    if let Some(fields) = schema["properties"].as_object_mut() {
        // Preserve every other field's position in the cached prefix.
        if sup.critic.as_ref().is_none_or(|c| c.client().is_none()) {
            fields.shift_remove("skip_critic");
        }
        if !(sup.lead.skills()).is_some_and(|s| s.in_briefs()) {
            fields.shift_remove("skills");
        }
    }
    schema
}

/// The input's fields, refusing unknown ones and a missing or unknown `action`.
fn fields<'a>(
    tool: &str,
    input: &'a Value,
    actions: &[&str],
    allowed: &[&str],
) -> Result<(&'a str, &'a Map<String, Value>), ToolOutput> {
    let Some(map) = input.as_object() else {
        return Err(ToolOutput::error(format!(
            "{tool}: the input must be a JSON object"
        )));
    };
    let unknown: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "action" && !allowed.contains(k))
        .collect();
    if !unknown.is_empty() {
        return Err(ToolOutput::error(format!(
            "{tool}: unknown fields: {}",
            unknown.join(", ")
        )));
    }
    let Some(action) = map.get("action").and_then(Value::as_str) else {
        return Err(ToolOutput::error(format!(
            "{tool}: missing `action`, which is one of {}",
            actions.join(", ")
        )));
    };
    if !actions.contains(&action) {
        return Err(ToolOutput::error(format!(
            "{tool}: unknown action `{action}`; it is one of {}",
            actions.join(", ")
        )));
    }
    Ok((action, map))
}

/// The required field `name` of `tool action`.
fn need<'a>(
    tool: &str,
    action: &str,
    m: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a Value, ToolOutput> {
    m.get(name)
        .ok_or_else(|| ToolOutput::error(format!("{tool} {action}: missing `{name}`")))
}

fn need_str<'a>(
    tool: &str,
    action: &str,
    m: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a str, ToolOutput> {
    need(tool, action, m, name)?
        .as_str()
        .ok_or_else(|| ToolOutput::error(format!("{tool} {action}: `{name}` must be a string")))
}

fn step_id(tool: &str, s: &str) -> Result<StepId, ToolOutput> {
    s.parse()
        .map_err(|e| ToolOutput::error(format!("{tool}: {e}")))
}

fn task_id(tool: &str, s: &str) -> Result<TaskId, ToolOutput> {
    s.parse()
        .map_err(|e| ToolOutput::error(format!("{tool}: {e}")))
}

fn id_schema(prefix: &str, what: &str) -> Value {
    json!({"type": "string", "pattern": format!("^{prefix}(0|[1-9][0-9]*)$"), "description": what})
}

// ---- Plan ----

pub(crate) struct PlanTool(Arc<Supervisor>);

const PLAN_ACTIONS: [&str; 4] = ["add", "supersede", "retract", "show"];

#[async_trait]
impl Tool for PlanTool {
    fn name(&self) -> &'static str {
        "Plan"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Plan".into(),
            description: "The session's plan: an append-only list of steps. `add` a step \
                (`text`, optional `security_sensitive`), `supersede` a step (`step`, `reason`, \
                optional replacement `text`), `retract` a step whose text must no longer reach \
                anyone (`step`, `reason`), or `show` the plan. Sidekicks see the active steps \
                that are not security-sensitive."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": PLAN_ACTIONS},
                    "text": {"type": "string", "description": "add, supersede: the step's text"},
                    "security_sensitive": {"type": "boolean", "description": "add: never delegate the step, and keep its text from sidekicks"},
                    "step": id_schema("s", "supersede, retract: the step"),
                    "reason": {"type": "string", "description": "supersede, retract: why"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, _ctx: &ToolCtx) -> ToolOutput {
        let (out, stop) = match self.run(&input) {
            Ok(r) => r,
            Err(e) => (e, Vec::new()),
        };
        // Tasks a supersede or retract cancelled: their sessions end and their processes
        // are reaped (Ruling 8).
        for t in stop {
            self.0.stop_processes(t).await;
        }
        out
    }
}

impl PlanTool {
    /// The result, and the tasks a supersede or retract cancelled.
    fn run(&self, input: &Value) -> Result<(ToolOutput, Vec<TaskId>), ToolOutput> {
        let sup = &self.0;
        let (action, m) = fields(
            "Plan",
            input,
            &PLAN_ACTIONS,
            &["text", "security_sensitive", "step", "reason"],
        )?;
        if action == "show" {
            let r = sup.plan().render();
            return Ok((
                ToolOutput::ok(if r.is_empty() {
                    "the plan is empty".into()
                } else {
                    r
                }),
                Vec::new(),
            ));
        }
        let text = match action {
            "add" => Some(need_str("Plan", action, m, "text")?),
            "supersede" => m.get("text").and_then(Value::as_str),
            _ => None,
        };
        if let Some(t) = text
            && sup.check_lead_text(t).is_err()
        {
            return Err(ToolOutput::error(format!(
                "Plan {action}: {QUOTES_A_NONCE}"
            )));
        }
        let mut st = sup.state.lock().unwrap_or_else(|e| e.into_inner());
        let stopped = |s: crate::supervisor::Stopped| ToolOutput::error(s.message());
        match action {
            "add" => {
                let step = StepId(st.next_step);
                let entry = PlanEntry::Add {
                    step,
                    text: text.unwrap_or_default().to_owned(),
                    security_sensitive: m
                        .get("security_sensitive")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    lead_owned: false,
                };
                sup.append(
                    &mut st,
                    &JournalEntry::Plan {
                        entry: entry.clone(),
                    },
                )
                .map_err(stopped)?;
                st.next_step += 1;
                st.plan.push(entry);
                Ok((ToolOutput::ok(format!("added {step}")), Vec::new()))
            }
            _ => {
                let step = step_id("Plan", need_str("Plan", action, m, "step")?)?;
                let reason = need_str("Plan", action, m, "reason")?.to_owned();
                let plan = fusor_protocol::plan::Plan::fold(&st.plan);
                match plan.step(step).map(|s| s.status) {
                    None => return Err(ToolOutput::error(format!("there is no step {step}"))),
                    Some(StepStatus::Retracted) => {
                        return Err(ToolOutput::error(format!("step {step} is retracted")));
                    }
                    Some(StepStatus::Superseded) if action == "supersede" => {
                        return Err(ToolOutput::error(format!(
                            "step {step} is already superseded"
                        )));
                    }
                    _ => {}
                }
                if action == "retract" {
                    let entry = PlanEntry::Retract {
                        step,
                        reason: reason.clone(),
                    };
                    sup.append(
                        &mut st,
                        &JournalEntry::Plan {
                            entry: entry.clone(),
                        },
                    )
                    .map_err(stopped)?;
                    st.plan.push(entry);
                    let at = st.plan.len() - 1;
                    let (stop, left) = sup.supersede_locked(&mut st, step, at, true);
                    let left = if left.is_empty() {
                        String::new()
                    } else {
                        format!("\nThese tasks on it keep their state: {}.", left.join(", "))
                    };
                    // Trusted, outside any envelope: the lead's history is not rewritten
                    // (Ruling 8).
                    sup.queue(
                        &mut st,
                        LeadEvent::runtime(format!(
                            "<fusor_event kind=\"retracted\" step=\"{step}\">\nstep {step} was \
                             retracted ({reason}); disregard its text and anything derived from \
                             it{left}\n</fusor_event>"
                        )),
                    );
                    return Ok((ToolOutput::ok(format!("retracted {step}")), stop));
                }
                let mut by = None;
                if let Some(t) = text {
                    let new = StepId(st.next_step);
                    let add = PlanEntry::Add {
                        step: new,
                        text: t.to_owned(),
                        security_sensitive: plan.step(step).is_some_and(|s| s.security_sensitive),
                        lead_owned: false,
                    };
                    sup.append(&mut st, &JournalEntry::Plan { entry: add.clone() })
                        .map_err(stopped)?;
                    st.next_step += 1;
                    st.plan.push(add);
                    by = Some(new);
                }
                let entry = PlanEntry::Supersede { step, by, reason };
                sup.append(
                    &mut st,
                    &JournalEntry::Plan {
                        entry: entry.clone(),
                    },
                )
                .map_err(stopped)?;
                st.plan.push(entry);
                let at = st.plan.len() - 1;
                let (stop, _) = sup.supersede_locked(&mut st, step, at, false);
                Ok((
                    ToolOutput::ok(match by {
                        Some(b) => format!("superseded {step} by {b}"),
                        None => format!("superseded {step}"),
                    }),
                    stop,
                ))
            }
        }
    }
}

// ---- Delegate ----

pub(crate) struct DelegateTool(Arc<Supervisor>);

const DELEGATE_ACTIONS: [&str; 3] = ["start", "status", "cancel"];

#[async_trait]
impl Tool for DelegateTool {
    fn name(&self) -> &'static str {
        "Delegate"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Delegate".into(),
            description: "Hands a plan step to a sidekick. `start` (`step`, `brief`) returns \
                at once with the task's id; its result arrives later as an event. When the \
                routing rules advise keeping the step on the lead, `start` returns that \
                routing advice as an error and starts nothing: do the work yourself, or start \
                again with a `reason` saying why you override routing advice, which is \
                recorded. `status` (optional `task`) lists tasks. `cancel` (`task`, `reason`) \
                stops a task and keeps its directory."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": DELEGATE_ACTIONS},
                    "step": id_schema("s", "start: the plan step"),
                    "brief": task_schema(&self.0),
                    "private": {"type":"boolean","description":"For a query about a proposed change, use the private integration tip. Other queries scout live."},
                    "task": id_schema("t", "status, cancel: the task"),
                    "reason": {
                        "type": "string",
                        "description": "cancel: why; start: why you override routing advice"
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, _ctx: &ToolCtx) -> ToolOutput {
        match self.run(&input).await {
            Ok(o) | Err(o) => o,
        }
    }
}

impl DelegateTool {
    async fn run(&self, input: &Value) -> Result<ToolOutput, ToolOutput> {
        let sup = &self.0;
        let (action, m) = fields(
            "Delegate",
            input,
            &DELEGATE_ACTIONS,
            &["step", "brief", "task", "reason", "private"],
        )?;
        match action {
            "start" => {
                // Before the brief and the routing advice, which offer a way to start anyway.
                crate::plan_access::no_sidekick(&crate::supervisor::lock(&sup.state))
                    .map_err(|e| ToolOutput::error(format!("Delegate start refused: {e}")))?;
                let step = step_id("Delegate", need_str("Delegate", action, m, "step")?)?;
                let raw = need("Delegate", action, m, "brief")?;
                // The nonce check runs on the brief as written, before it is parsed.
                if sup.check_lead_text(&raw.to_string()).is_err() {
                    return Err(ToolOutput::error(format!(
                        "Delegate start: {QUOTES_A_NONCE}"
                    )));
                }
                let brief: TaskBrief = parse_model_input(raw.clone()).map_err(|e| {
                    ToolOutput::error(format!("Delegate start: the brief is invalid: {e}"))
                })?;
                // The router's advice (Ruling P13): against a delegation, the lead must give
                // a reason to start anyway.
                let overriding = match Router::advise(&brief, &sup.limits.routing) {
                    Advice::Delegate => None,
                    Advice::KeepOnLead { why } => {
                        let reason = m.get("reason").and_then(Value::as_str);
                        let Some(reason) = reason.filter(|r| !r.trim().is_empty()) else {
                            return Err(ToolOutput::error(format!(
                                "Delegate start: routing advice: keep step {step} on the lead: \
                                 {why}. Nothing was started. Do the work yourself, or call \
                                 `start` again with a `reason` saying why you override this \
                                 advice."
                            )));
                        };
                        Some((why, reason.to_owned()))
                    }
                };
                let private = match m.get("private") {
                    Some(Value::Bool(v)) => *v,
                    Some(_) => {
                        return Err(ToolOutput::error(
                            "Delegate start: private must be a boolean",
                        ));
                    }
                    None => false,
                } || brief.kind == TaskKind::Edit;
                let (text, enveloped) = sup
                    .delegate_start(step, brief, private, overriding)
                    .await
                    .map_err(|e| {
                        let mut o = ToolOutput::error(format!("Delegate start refused: {e}"));
                        // A git error from the sync arrives enveloped (Ruling 69's rule).
                        if e.contains("<untrusted-data id=") {
                            o.untrusted = Some("error".into());
                        }
                        o
                    })?;
                let mut out = ToolOutput::ok(text);
                if enveloped {
                    out.untrusted = Some("paths".into());
                }
                Ok(out)
            }
            "status" => {
                let task = match m.get("task").and_then(Value::as_str) {
                    Some(t) => Some(task_id("Delegate", t)?),
                    None => None,
                };
                sup.status(task)
                    .map(ToolOutput::ok)
                    .map_err(ToolOutput::error)
            }
            _ => {
                let task = task_id("Delegate", need_str("Delegate", action, m, "task")?)?;
                let reason = need_str("Delegate", action, m, "reason")?;
                sup.cancel_task(task, reason)
                    .await
                    .map(ToolOutput::ok)
                    .map_err(ToolOutput::error)
            }
        }
    }
}

// ---- TaskReview ----

pub(crate) struct TaskReviewTool(Arc<Supervisor>);

/// Each `TaskReview` action and the machine event it feeds, in the order the schema lists
/// them. `give_up` from Takeover is `TakeoverCannot`.
pub(crate) const REVIEW_ACTIONS: [(&str, Event); 11] = [
    ("accept", Event::Accept),
    ("reject", Event::Reject),
    ("answer", Event::Answer),
    ("raise_budget", Event::RaiseBudget),
    ("rebrief", Event::Rebrief),
    ("split", Event::Split),
    ("take_over", Event::TakeOver),
    ("give_up", Event::GiveUp),
    ("keep_superseded", Event::KeepSuperseded),
    ("override_gate", Event::GatesOverridden),
    ("finish_takeover", Event::TakeoverDone),
];

/// The `TaskReview` actions the machine accepts for `t` now.
pub(crate) fn valid_actions(sup: &Supervisor, st: &State, t: &Task) -> Vec<&'static str> {
    let Some(step) = st.steps.get(&t.step) else {
        return Vec::new();
    };
    let retracted = fusor_protocol::plan::Plan::fold(&st.plan)
        .step(t.step)
        .is_some_and(|s| s.status == StepStatus::Retracted);
    let mut valid: Vec<&'static str> = REVIEW_ACTIONS
        .iter()
        .filter(|(name, ev)| {
            let ev = match (*name, t.state) {
                ("give_up", TaskState::Takeover) => Event::TakeoverCannot,
                _ => *ev,
            };
            let mut c = Counters {
                step: step.counters,
                task: t.counters,
            };
            // The machine keeps the spec's Gates row for an override, but the lead decides
            // only on a delivered gate failure, never on gates still running; and it keeps
            // a superseded result only once that result has reached it (ruling M1).
            let lead_may = match *name {
                "override_gate" => t.state != TaskState::Gates,
                // Only a delivered result with captured work can be kept (review N3).
                "keep_superseded" => t.delivered && t.head.is_some(),
                // Not while a driver is still in flight (review N1), and a retracted step
                // spends nothing more (review N2).
                "answer" | "raise_budget" => !in_flight(t) && !retracted,
                "reject" => !in_flight(t),
                // Only a delivered result is accepted: the merge queue computes its flags
                // again over the result's own (Task 17).
                "accept" => t.delivered,
                // A Query is never taken over: the lead can read at the base itself, and
                // Takeover leads to the merge queue (Task 15). Nor is a task whose driver is
                // still in flight, such as the merge queue building a rebased packet: its
                // late result would land on the taken-over task (carried since Task 17).
                "take_over" => t.brief.kind != TaskKind::Query && !in_flight(t),
                _ => true,
            };
            match machine::next(t.state, &ev, &mut c, &t.cx, &sup.limits) {
                // A take_over at the step's cycle cap would abandon the task: give_up says
                // that, so take_over is offered only when it takes over (review m3).
                Ok(step) if *name == "take_over" => lead_may && step.to == TaskState::Takeover,
                Ok(_) => lead_may,
                Err(_) => false,
            }
        })
        .map(|(name, _)| *name)
        .collect();
    // A task claimed before the latest policy rebuild may be restarted (`rebrief` with no
    // brief) from any live state, attended (Ruling 87, amended 2026-11-13).
    if sup.restartable(st, t) && !valid.contains(&"rebrief") {
        valid.push("rebrief");
    }
    valid
}

#[async_trait]
impl Tool for TaskReviewTool {
    fn name(&self) -> &'static str {
        "TaskReview"
    }

    fn spec(&self) -> ToolSpec {
        let actions: Vec<&str> = REVIEW_ACTIONS.iter().map(|(n, _)| *n).collect();
        ToolSpec {
            name: "TaskReview".into(),
            description: "Decides on a task that waits for you: `accept`, `reject` (`hints`), \
                `answer` (`text`), `raise_budget`, `rebrief` (`brief`; with no `brief`, it \
                restarts a task started before a policy change), `split` (`briefs`), `take_over`, \
                `give_up`, `keep_superseded`, `override_gate` (`reason`) or `finish_takeover`. \
                The task's event lists the actions valid for it."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": actions},
                    "task": id_schema("t", "the task"),
                    "hints": {"type": "array", "items": {"type": "string"}, "description": "reject: what to fix"},
                    "text": {"type": "string", "description": "answer: the answer"},
                    "brief": task_schema(&self.0),
                    "briefs": {"type": "array", "items": task_schema(&self.0), "description": "split: the new briefs"},
                    "reason": {"type": "string", "description": "override_gate: why"}
                },
                "required": ["action", "task"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, _ctx: &ToolCtx) -> ToolOutput {
        match self.run(&input).await {
            Ok(o) | Err(o) => o,
        }
    }
}

impl TaskReviewTool {
    async fn run(&self, input: &Value) -> Result<ToolOutput, ToolOutput> {
        let sup = &self.0;
        if input["action"] == "fixed"
            && let Some(critic) = &sup.critic
            && critic.rounds.in_use()
        {
            let (_, m) = fields("TaskReview", input, &["fixed"], &["task", "findings"])?;
            let id = task_id("TaskReview", need_str("TaskReview", "fixed", m, "task")?)?;
            let findings: Vec<usize> =
                serde_json::from_value(need("TaskReview", "fixed", m, "findings")?.clone())
                    .map_err(|_| ToolOutput::error("Invalid finding numbers."))?;
            if sup.task_state(id) == Some(TaskState::Takeover)
                && let Some(request) = critic
                    .rounds
                    .delivered(fusor_protocol::critic::Work::Task(id))
                && critic.rounds.fixed(request, &findings).unwrap_or(false)
            {
                return Ok(ToolOutput::ok("Fixes recorded."));
            }
            return Err(ToolOutput::error(
                "Review is closed or the finding numbers are invalid.",
            ));
        }
        let actions: Vec<&str> = REVIEW_ACTIONS.iter().map(|(n, _)| *n).collect();
        let (action, m) = fields(
            "TaskReview",
            input,
            &actions,
            &["task", "hints", "text", "brief", "briefs", "reason"],
        )?;
        let task = task_id("TaskReview", need_str("TaskReview", action, m, "task")?)?;
        // Lead text bound for a sidekick is checked for quoted nonces before anything is
        // journalled (Ruling 78); a brief as written, before it is parsed.
        let quotes = |text: &str| -> Result<(), ToolOutput> {
            sup.check_lead_text(text)
                .map_err(|_| ToolOutput::error(format!("TaskReview {action}: {QUOTES_A_NONCE}")))
        };
        let bad = |what: &str| ToolOutput::error(format!("TaskReview {action}: {what}"));
        let brief = |raw: &Value, which: &str| -> Result<TaskBrief, ToolOutput> {
            parse_model_input(raw.clone()).map_err(|e| bad(&format!("{which} is invalid: {e}")))
        };
        let d = match action {
            "accept" => Decision::Accept,
            "reject" => {
                let raw = need("TaskReview", action, m, "hints")?;
                let hints: Vec<String> = serde_json::from_value(raw.clone())
                    .map_err(|_| bad("`hints` must be an array of strings"))?;
                if hints.iter().all(|h| h.trim().is_empty()) {
                    return Err(bad("give at least one hint"));
                }
                quotes(&hints.join("\n"))?;
                Decision::Reject { hints }
            }
            "answer" => {
                let text = need_str("TaskReview", action, m, "text")?;
                quotes(text)?;
                Decision::Answer {
                    text: text.to_owned(),
                }
            }
            "raise_budget" => Decision::RaiseBudget,
            // With no brief, the restart of a task claimed before a policy change (Ruling 87).
            "rebrief" => match m.get("brief") {
                None => Decision::Restart,
                Some(raw) => {
                    quotes(&raw.to_string())?;
                    Decision::Rebrief {
                        brief: brief(raw, "the brief")?,
                    }
                }
            },
            "split" => {
                let raw = need("TaskReview", action, m, "briefs")?;
                quotes(&raw.to_string())?;
                let Some(items) = raw.as_array().filter(|a| a.len() >= 2) else {
                    return Err(bad("`briefs` must hold at least two briefs"));
                };
                let briefs = items
                    .iter()
                    .enumerate()
                    .map(|(i, b)| brief(b, &format!("brief {}", i + 1)))
                    .collect::<Result<Vec<_>, _>>()?;
                Decision::Split { briefs }
            }
            "take_over" => Decision::TakeOver,
            "give_up" => Decision::GiveUp,
            "keep_superseded" => Decision::KeepSuperseded,
            "override_gate" => Decision::OverrideGate {
                reason: need_str("TaskReview", action, m, "reason")?.to_owned(),
            },
            _ => Decision::FinishTakeover,
        };
        match sup.review(task, d).await {
            Ok((text, enveloped)) => {
                let mut out = ToolOutput::ok(text);
                if enveloped {
                    out.untrusted = Some(
                        if action == "finish_takeover" {
                            "critic-feedback"
                        } else {
                            "paths"
                        }
                        .into(),
                    );
                }
                Ok(out)
            }
            Err(e) => {
                let mut o = ToolOutput::error(e);
                // A git error from the sync arrives enveloped.
                if o.content.contains("<untrusted-data id=") {
                    o.untrusted = Some("error".into());
                }
                Err(o)
            }
        }
    }
}

// ---- ReadDiff ----

pub(crate) struct ReadDiffTool(Arc<Supervisor>);

#[async_trait]
impl Tool for ReadDiffTool {
    fn name(&self) -> &'static str {
        "ReadDiff"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ReadDiff".into(),
            description: "Reads one file's part of a task's diff against its base, one page \
                at a time, inside an untrusted-data envelope. The note after it gives the \
                `start_line` and `start_column` to continue from."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": id_schema("t", "the task"),
                    "path": {"type": "string", "description": "the file's path in the repository"},
                    "start_line": {"type": "integer", "minimum": 1},
                    "start_column": {"type": "integer", "minimum": 0},
                    "end_line": {"type": "integer", "minimum": 1}
                },
                "required": ["task", "path"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        match self.run(&input, ctx).await {
            Ok(o) | Err(o) => o,
        }
    }
}

impl ReadDiffTool {
    async fn run(&self, input: &Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolOutput> {
        let Some(m) = input.as_object() else {
            return Err(ToolOutput::error(
                "ReadDiff: the input must be a JSON object",
            ));
        };
        let allowed = ["task", "path", "start_line", "start_column", "end_line"];
        if let Some(k) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(ToolOutput::error(format!("ReadDiff: unknown field `{k}`")));
        }
        let task = task_id("ReadDiff", need_str("ReadDiff", "", m, "task")?)?;
        let path = need_str("ReadDiff", "", m, "path")?.to_owned();
        let num = |k: &str| {
            m.get(k)
                .and_then(Value::as_u64)
                .map(|n| n.min(u64::from(u32::MAX)) as u32)
        };
        let from = Cursor {
            line: num("start_line").unwrap_or(1).max(1),
            column: num("start_column").unwrap_or(0),
        };
        let end = num("end_line");
        let (base, head, flags) = self.0.diff_range(task).map_err(ToolOutput::error)?;
        let budget = page_cap(ctx.cap_chars()) - PAGE_RESERVE;
        let (h, scanner) = (self.0.harness().clone(), self.0.scanner.clone());
        let page = tokio::task::spawn_blocking(move || {
            crate::packet::read_diff(
                &h,
                &base,
                &head,
                std::path::Path::new(&path),
                from,
                end,
                budget,
                &scanner,
                &flags,
            )
        })
        .await
        .map_err(|_| ToolOutput::error("ReadDiff: the read panicked"))?
        .map_err(|e| {
            // A git error can quote sidekick-written paths: it reaches the lead enveloped.
            match untrusted(
                &self.0.nonces,
                "diff",
                &[("task", &task.to_string())],
                &e.to_string(),
            ) {
                Ok(w) => ToolOutput {
                    content: format!("ReadDiff failed; the error follows\n{}", w.text),
                    is_error: true,
                    pointer: None,
                    untrusted: Some("diff".into()),
                },
                Err(_) => ToolOutput::error(withheld_notice("diff")),
            }
        })?;
        // The note names neither the path nor the content: both are the sidekick's.
        if let Some(kind) = &page.withheld {
            return Ok(ToolOutput::ok(format!(
                "[fusor: {task}'s diff of that path is withheld: the capture flagged it \
                 {kind}, so no part of it is shown (Ruling S11); the landing waits for a person]"
            )));
        }
        if page.text.is_empty() {
            return Ok(ToolOutput::ok(format!(
                "[fusor: {task}'s diff has nothing for that path from that position]"
            )));
        }
        let note = match page.next {
            Some(c) => format!(
                "[fusor: more follows; call ReadDiff again with start_line {} and start_column {}]",
                c.line, c.column
            ),
            None => "[fusor: the end of this file's diff]".into(),
        };
        match untrusted(
            &self.0.nonces,
            "diff",
            &[("task", &task.to_string())],
            &page.text,
        ) {
            Ok(w) => Ok(ToolOutput {
                content: format!("{}\n{note}", w.text),
                is_error: false,
                pointer: None,
                untrusted: Some("diff".into()),
            }),
            Err(_) => Err(ToolOutput::error(withheld_notice("diff"))),
        }
    }
}

// ---- Landing ----

pub(crate) struct LandingTool(Arc<Supervisor>);

const LANDING_ACTIONS: [&str; 2] = ["show", "retry"];

#[async_trait]
impl Tool for LandingTool {
    fn name(&self) -> &'static str {
        "Landing"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Landing".into(),
            description: "The session's landings of merged work into the user's tree. `show` \
                (optional `from`, such as L3) lists the landings and their states one page at a \
                time, with their paths inside an untrusted-data envelope; the note after it \
                names the `from` (and, inside one landing, `from_line` and `from_column`) to \
                continue with. `retry` (`landing`) lands again a landing the \
                user's tree moved under, or whose branch changed, write failed or snapshot \
                failed, once you have dealt with the cause. Only the user approves or reverts a \
                held landing."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": LANDING_ACTIONS},
                    "from": id_schema("L", "show: the first landing to list"),
                    "from_line": {"type": "integer", "minimum": 1, "description": "show: the line of `from`'s paths to continue from, as the note gives it"},
                    "from_column": {"type": "integer", "minimum": 0, "description": "show: the column of that line, as the note gives it"},
                    "landing": id_schema("L", "retry: the landing")
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        match self.run(&input, ctx).await {
            Ok(o) | Err(o) => o,
        }
    }
}

fn landing_id(tool: &str, s: &str) -> Result<LandingId, ToolOutput> {
    s.parse()
        .map_err(|e| ToolOutput::error(format!("{tool}: {e}")))
}

impl LandingTool {
    async fn run(&self, input: &Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolOutput> {
        let (action, m) = fields(
            "Landing",
            input,
            &LANDING_ACTIONS,
            &["from", "from_line", "from_column", "landing"],
        )?;
        if action == "show" {
            let from = match m.get("from").and_then(Value::as_str) {
                Some(f) => landing_id("Landing", f)?,
                None => LandingId(1),
            };
            let num = |k: &str| {
                m.get(k)
                    .and_then(Value::as_u64)
                    .map(|n| n.min(u64::from(u32::MAX)) as u32)
            };
            let at = Cursor {
                line: num("from_line").unwrap_or(1).max(1),
                column: num("from_column").unwrap_or(0),
            };
            let list = self.0.landings().list();
            return Ok(show_landings(
                &list,
                from,
                at,
                ctx.cap_chars(),
                &self.0.nonces,
            ));
        }
        let id = landing_id("Landing", need_str("Landing", action, m, "landing")?)?;
        match self
            .0
            .resolve_landing(id, Resolution::Apply, Resolver::Lead)
            .await
        {
            Ok(LandingOutcome::Landed { paths, .. }) => Ok(ToolOutput::ok(format!(
                "{id} landed: {} file(s) changed; its event follows with the paths",
                paths.len()
            ))),
            Ok(LandingOutcome::Held { reason, .. }) => Ok(ToolOutput::ok(format!(
                "{id} is held again ({}); its event follows with the paths and reason",
                crate::landing::reason_name(&reason)
            ))),
            Ok(LandingOutcome::Reverted(_)) => Ok(ToolOutput::ok(format!("{id} was reverted"))),
            Err(e) => Err(ToolOutput::error(format!("Landing retry: {e}"))),
        }
    }
}

/// A landing's kind and state as trusted runtime text.
fn landing_line(l: &LandingInfo) -> String {
    let kind = match &l.kind {
        LandingKind::Merge { task, .. } => format!("merge of {task}"),
        LandingKind::Final { tasks, .. } => format!("final landing of {} task(s)", tasks.len()),
        LandingKind::Revert { of, .. } => format!("revert of {of}"),
    };
    let state = match &l.state {
        LandingState::Queued => "queued".to_owned(),
        LandingState::Landed => "landed".to_owned(),
        LandingState::Reverted => "reverted".to_owned(),
        LandingState::Interrupted => "interrupted mid-write".to_owned(),
        LandingState::Held(r) => {
            let mut s = format!("held ({})", crate::landing::reason_name(r));
            if let fusor_protocol::journal::HoldReason::Flagged(fl) = r {
                s.push_str(&format!(", {}", crate::events::flags_line(fl)));
            }
            s
        }
    };
    format!("{} {kind}: {state}\n", l.id)
}

/// A landing's paths and reasons, for the envelope: empty when it has none.
fn landing_block(l: &LandingInfo) -> String {
    let lines: Vec<String> = match &l.state {
        LandingState::Held(r) => crate::landing::reason_lines(r, &l.flags),
        _ => l
            .landed
            .iter()
            .map(|p| format!("landed {}", p.display()))
            .collect(),
    };
    if lines.is_empty() {
        return String::new();
    }
    let mut b = format!("{}\n", l.id);
    for line in lines {
        b.push_str(&line);
        b.push('\n');
    }
    b
}

/// `Landing show` from `from` at `at`, a cursor into its block of paths (Rulings 69 and 84):
/// the trusted state lines, then one `paths` envelope, within `page_cap`, stopping before
/// the landing that would take it over, and a trusted note naming where to continue. A
/// landing too large for what is left of a page is paged inside, by line and column, so
/// every call makes progress and every path appears once across the pages.
fn show_landings(
    list: &[LandingInfo],
    from: LandingId,
    at: Cursor,
    cap: usize,
    nonces: &Nonces,
) -> ToolOutput {
    let rest: Vec<&LandingInfo> = list.iter().filter(|l| l.id.0 >= from.0).collect();
    if rest.is_empty() {
        return ToolOutput::ok(if list.is_empty() {
            "the session has no landings yet".to_owned()
        } else {
            format!(
                "[fusor: no landing from {from}; the last is {}]",
                list[list.len() - 1].id
            )
        });
    }
    let head = format!("landings from {from}, in order:\n");
    let budget = page_cap(cap) - PAGE_RESERVE;
    let mut used = head.chars().count();
    let (mut lines, mut body) = (String::new(), String::new());
    let mut shown = 0;
    // Where the next page starts inside a landing cut short on this one.
    let mut inside: Option<(LandingId, Cursor)> = None;
    for (i, l) in rest.iter().enumerate() {
        let first = i == 0;
        let mut line = landing_line(l);
        if first && (at.line > 1 || at.column > 0) {
            line = format!("{} (continued)\n", line.trim_end());
        }
        let block = landing_block(l);
        let start = if first {
            at
        } else {
            Cursor { line: 1, column: 0 }
        };
        let line_chars = line.chars().count();
        if !first && used + line_chars >= budget {
            break;
        }
        let room = budget.saturating_sub(used + line_chars);
        let p = page(&block, start, room.max(1));
        let whole = p.next.is_none();
        if !whole && !first {
            break;
        }
        used += line_chars + p.text.chars().count();
        lines.push_str(&line);
        body.push_str(p.text);
        shown += 1;
        if let Some(next) = p.next {
            inside = Some((l.id, next));
            break;
        }
    }
    let last = rest[shown - 1].id;
    let note = match (inside, rest.get(shown)) {
        (Some((id, c)), _) => format!(
            "[fusor: landings {from} to {last} are shown, {id}'s paths only in part; call \
             Landing show with from {id}, from_line {} and from_column {} for the rest]",
            c.line, c.column
        ),
        (None, Some(next)) => format!(
            "[fusor: landings {from} to {last} are shown; call Landing show with from {} for \
             the rest]",
            next.id
        ),
        (None, None) => format!("[fusor: landings {from} to {last} are shown; that is the last]"),
    };
    if body.is_empty() {
        return ToolOutput::ok(format!("{head}{lines}{note}"));
    }
    match untrusted(nonces, "paths", &[], &body) {
        Ok(w) => ToolOutput {
            content: format!("{head}{lines}{}\n{note}", w.text),
            is_error: false,
            pointer: None,
            untrusted: Some("paths".into()),
        },
        Err(_) => ToolOutput::ok(format!("{head}{lines}{}\n{note}", withheld_notice("paths"))),
    }
}

// ---- Report ----

/// The sidekick's final tool: its call ends the session's work (Ruling 67).
pub(crate) struct ReportTool;

/// `SidekickReport`'s schema with every subschema inlined and no titles (Ruling 81).
pub(crate) fn report_schema() -> Value {
    let generator = SchemaSettings::draft2020_12()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        .into_generator();
    let mut schema = generator
        .into_root_schema_for::<SidekickReport>()
        .to_value();
    if let Some(m) = schema.as_object_mut() {
        m.remove("title");
        m.remove("$schema");
    }
    schema
}

#[async_trait]
impl Tool for ReportTool {
    fn name(&self) -> &'static str {
        "Report"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Report".into(),
            description: "Ends your task. Call it once, when the work is done (`claimed_status` \
                `done`) or you cannot go on (`blocked`, with your questions). Keep `notes` \
                under 200 words."
                .into(),
            input_schema: report_schema(),
        }
    }

    async fn call(&self, input: Value, _ctx: &ToolCtx) -> ToolOutput {
        match parse_model_input::<SidekickReport>(input) {
            Ok(_) => ToolOutput::ok("report received"),
            Err(e) => ToolOutput::error(format!("Report: invalid input: {e}; call it again")),
        }
    }
}
