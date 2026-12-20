//! What the lead's compaction re-injects after its summary (Ruling P11): the current plan and
//! each task's state, with sidekick-written notes inside fresh untrusted-data envelopes
//! (Ruling 59).

use std::fmt::Write as _;
use std::sync::Weak;

use fusor_agent::Compactor;
use fusor_protocol::ContentBlock;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::plan::{Plan, StepStatus};
use fusor_protocol::task::{Status, TaskState};
use fusor_tools::envelope::{untrusted, withheld_notice};
use serde_json::Map;

use crate::events::state_name;
use crate::supervisor::{Supervisor, lock};

/// Re-injects the plan as `Plan::fold` leaves it, without retracted or superseded steps, and
/// each task's state and its last report's notes. Tasks of a retracted step are left out.
/// An unreadable journal is an error: the notes are not silently dropped.
pub(crate) struct PlanCompactor {
    pub sup: Weak<Supervisor>,
}

impl Compactor for PlanCompactor {
    fn plan_epoch(&self) -> Option<u64> {
        let stops = self.sup.upgrade()?.plan_stops();
        (stops.closed.is_empty() && !stops.on_key).then_some(stops.seq)
    }

    fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
        let Some(sup) = self.sup.upgrade() else {
            return Ok(Vec::new());
        };
        let (plan, tasks) = {
            let st = lock(&sup.state);
            let plan = Plan::fold(&st.plan);
            let tasks: Vec<_> = st
                .tasks
                .values()
                .filter(|t| {
                    plan.step(t.step)
                        .is_none_or(|s| s.status != StepStatus::Retracted)
                })
                .map(|t| {
                    (
                        t.id,
                        t.step,
                        t.state,
                        t.counters.attempt + 1,
                        t.brief.goal.clone(),
                    )
                })
                .collect();
            (plan, tasks)
        };
        let active: Vec<_> = plan
            .steps()
            .iter()
            .filter(|s| s.status == StepStatus::Active)
            .collect();
        if active.is_empty() && tasks.is_empty() {
            return Ok(Vec::new());
        }
        let mut out =
            String::from("<fusor_plan>\nThe plan now, without retracted or superseded steps:\n");
        if active.is_empty() {
            out.push_str("(no steps)\n");
        }
        for s in &active {
            let _ = writeln!(out, "{} {}", s.step, s.text);
        }
        out.push_str("Tasks:\n");
        if tasks.is_empty() {
            out.push_str("(none)\n");
        }
        for (id, step, state, attempt, goal) in &tasks {
            let _ = writeln!(
                out,
                "{id} (step {step}, attempt {attempt}): {} - {goal}",
                state_name(*state)
            );
        }
        out.push_str("</fusor_plan>");
        let mut blocks = vec![text(out)];

        // Each task's last report's notes, from the journal, in fresh envelopes.
        let mut notes = std::collections::BTreeMap::new();
        let journal = sup
            .store
            .read_journal(sup.lead.id())
            .map_err(|e| format!("reading the journal for task notes: {e}"))?;
        for r in journal {
            match r.entry {
                JournalEntry::TaskResult { task, result } => {
                    // A journal read can race the move that commits a live
                    // result. Only publish it with a Delivered state snapshot.
                    let needs_delivery = result.base_sha.is_none() && result.status == Status::Done;
                    notes.insert(task, (result.report.notes, needs_delivery));
                }
                // The step can remain active after its scout was withdrawn.
                JournalEntry::ScoutChecked {
                    task,
                    withdrawn: true,
                    ..
                } => {
                    notes.remove(&task);
                }
                _ => {}
            }
        }
        for (id, _, state, ..) in &tasks {
            let Some((body, needs_delivery)) = notes.get(id) else {
                continue;
            };
            if body.is_empty() || (*needs_delivery && *state != TaskState::Delivered) {
                continue;
            }
            let task = id.to_string();
            let wrapped = match untrusted(
                &sup.nonces,
                "report",
                &[("task", &task), ("field", "notes")],
                body,
            ) {
                Ok(w) => w.text,
                Err(e) => {
                    if !e.withheld() {
                        tracing::error!(error = %e, "wrapping a task's notes failed; withheld");
                    }
                    withheld_notice("report")
                }
            };
            blocks.push(text(format!("{task}'s last report notes:\n{wrapped}")));
        }
        Ok(blocks)
    }
}

fn text(s: String) -> ContentBlock {
    ContentBlock::Text {
        text: s,
        extra: Map::new(),
    }
}
