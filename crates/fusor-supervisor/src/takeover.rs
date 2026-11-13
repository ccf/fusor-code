//! The lead's takeover of a task (Ruling 42) and Takeover gates (Task 15).
//!
//! While a task is in Takeover its `work/` is an extra write root of the lead's policy
//! overlay; [`Supervisor::sync_write_roots`] keeps the overlay equal to the `work/` of every
//! task in Takeover, so each way out (finishing, giving up, the cycle cap, a cancel, a park
//! or a stop) removes it. Entering Takeover stores the task's sidekick transcripts in the
//! lead's session as labelled blobs and points at the gate logs the runtime stored for it
//! (Ruling 69), which `ReadStored` returns in untrusted-data envelopes. `finish_takeover` captures the lead's work as Ruling 48 says and
//! runs Takeover gates under the gate slot; a pass enters the merge queue flagged
//! `SelfReviewed`, and a failure goes back to Takeover, using a cycle, until the cycle cap
//! abandons the task. The lead works in Takeover, so no sidekick slot is held and the step
//! clock does not run (Ruling 44).

use std::sync::Arc;

use fusor_git::snapshot;
use fusor_protocol::task::{
    CheckOutcome, ClaimedStatus, Flag, SidekickReport, Status, TaskId, TaskState,
};

use crate::events;
use crate::gates::{GateSet, GateVerdict};
use crate::machine::Event;
use crate::supervisor::{Extra, HeaderExtra, State, Supervisor, blocking, lock, refuses_capture};

impl Supervisor {
    /// Sets the lead's extra write roots to the `work/` of every task in Takeover, none once
    /// the supervisor has stopped (Ruling 42). Called after every move and on a stop.
    pub(crate) fn sync_write_roots(&self, st: &State) {
        let roots = if st.stopped.is_some() {
            Vec::new()
        } else {
            st.tasks
                .values()
                .filter(|t| t.state == TaskState::Takeover)
                .map(|t| t.dir.join("work"))
                .collect()
        };
        self.lead_overlay.set_write_roots(roots);
    }

    /// What the lead gets on entering Takeover with task `id`: where to edit, then each
    /// sidekick transcript, stored as a labelled blob in the lead's session, and each gate
    /// log the runtime stored for the task (Rulings 42 and 69); never a file from `notes/`,
    /// which the sidekick can write (review m5). Each line is trusted runtime text: paths the
    /// runtime made and blob pointers.
    pub(crate) async fn takeover_notes(&self, id: TaskId) -> Vec<String> {
        let Some((dir, sessions, cycle)) = ({
            let st = lock(&self.state);
            st.tasks.get(&id).map(|t| {
                let cycle = st.steps.get(&t.step).map_or(0, |s| s.counters.takeovers);
                (t.dir.clone(), t.sessions.clone(), cycle)
            })
        }) else {
            return Vec::new();
        };
        let mut out = vec![format!(
            "you have taken over {id} (takeover cycle {cycle} of {}): its checkout {} is a \
             write root for you until the task leaves Takeover. Edit it there, then call \
             TaskReview finish_takeover to capture it and run its gates, or give_up. git \
             commands in it still ask",
            self.limits.takeover_cycles,
            dir.join("work").display()
        )];
        for (i, sid) in sessions.iter().enumerate() {
            // The store's own log, which the sidekick cannot write, not the copy in notes/,
            // streamed into the blob rather than read whole (review m8).
            let (store, lead, path) = (
                self.store.clone(),
                self.lead.lock().clone(),
                self.store.log_path(sid),
            );
            let stored = blocking(move || store.put_blob_from_file(&lead, &path).ok())
                .await
                .flatten()
                .filter(|r| self.stored.remember_labelled(r, "transcript").is_ok());
            match stored {
                Some(r) => out.push(format!("transcript of sidekick session {}: {r}", i + 1)),
                None => out.push(format!(
                    "transcript of sidekick session {}: it could not be stored",
                    i + 1
                )),
            }
        }
        let logs = lock(&self.state)
            .tasks
            .get(&id)
            .map(|t| t.gate_logs.clone())
            .unwrap_or_default();
        for (name, r) in logs {
            out.push(format!("gate log {name}: {r}"));
        }
        out.push(
            "read each pointer with ReadStored: it returns the text one page at a time inside \
             an untrusted-data envelope"
                .into(),
        );
        out
    }

    /// `TaskReview finish_takeover`: refused while a process still runs in the task's
    /// directory (it would refuse the capture, Rulings 73 and 87); otherwise the task moves
    /// to Takeover gates, which drops the write root, and a new driver captures `work/` and
    /// runs the gates.
    pub(crate) async fn finish_takeover(self: &Arc<Self>, task: TaskId) -> Result<String, String> {
        let (dir, mark, claimed_at) = lock(&self.state)
            .tasks
            .get(&task)
            .map(|t| (t.dir.clone(), t.mark.clone(), t.claimed_at))
            .ok_or_else(|| format!("there is no task {task}"))?;
        if let Some(mark) = mark {
            let reaped = self.reap_own(&dir, &mark).await;
            self.journal_leftovers(task, &reaped, true);
            if refuses_capture(&reaped, claimed_at) {
                let pids: Vec<String> = reaped
                    .spared
                    .iter()
                    .map(|f| f.pid.as_raw_nonzero().get().to_string())
                    .collect();
                return Err(format!(
                    "TaskReview finish_takeover refused: processes still run in {task}'s \
                     directory (pids {}{}), so its work cannot be captured; stop them and \
                     finish again",
                    if pids.is_empty() {
                        "none listed".into()
                    } else {
                        pids.join(" ")
                    },
                    if reaped.unreadable.is_empty() {
                        String::new()
                    } else {
                        format!(
                            ", and {} that could not be inspected",
                            reaped.unreadable.len()
                        )
                    }
                ));
            }
        }
        let generation = {
            let mut st = lock(&self.state);
            self.move_locked(&mut st, task, Event::TakeoverDone)
                .map_err(|e| self.move_error(&st, task, "finish_takeover", e))?;
            let t = st
                .tasks
                .get_mut(&task)
                .ok_or_else(|| format!("there is no task {task}"))?;
            t.busy = true;
            t.generation += 1;
            t.generation
        };
        let sup = self.clone();
        self.spawn_driver(task, generation, async move {
            sup.takeover_gates(task).await;
        });
        Ok(format!(
            "{{\"task\":\"{task}\",\"state\":\"{}\"}}",
            events::state_name(TaskState::TakeoverGates)
        ))
    }

    /// Takeover gates for task `id`: capture `work/` with Ruling 48's checks, then the
    /// brief's acceptance commands against the baseline, under the gate slot; an `Infra`
    /// run gets one more try. A pass enters the merge queue flagged `SelfReviewed` (and
    /// `Ungated` with no gate to run); a failed capture or gate goes back to Takeover, or to
    /// Abandoned at the cycle cap. The lead gets the result.
    async fn takeover_gates(self: &Arc<Self>, id: TaskId) {
        let Some((dir, base, brief, k)) = lock(&self.state).tasks.get_mut(&id).map(|t| {
            t.takeover_captures += 1;
            (
                t.dir.clone(),
                t.envelope.base_sha.clone(),
                t.brief.clone(),
                t.takeover_captures,
            )
        }) else {
            return;
        };
        let to_ref = format!("refs/fusor/capture/{}/{id}/takeover-{k}", self.session);
        let (h, user, work, b, caps) = (
            self.harness.clone(),
            self.user.clone(),
            dir.join("work"),
            base.clone(),
            self.limits.capture,
        );
        let captured = blocking(move || {
            snapshot::capture_task(&h, &user, &work, &b, &to_ref, caps).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|| Err("the capture task panicked".into()));
        let order: Vec<String> = brief.acceptance.iter().map(|c| c.command.clone()).collect();
        let mut flags = Vec::new();
        let mut errors = Vec::new();
        let (ev, report) = match captured {
            Err(e) => {
                errors.push(format!("the capture failed: {e}"));
                (Event::TakeoverGatesFail, None)
            }
            Ok(cap) => {
                let head = cap.commit.clone();
                if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
                    t.head = Some(head.clone());
                }
                // The capture's own flags stay whatever happens to the rest.
                flags = cap.flags.clone();
                let computed = self
                    .compute_flags(&base, &head, &brief, cap.flags.clone())
                    .await;
                let set = GateSet::new(brief.acceptance.clone(), Vec::new());
                match computed {
                    Ok(f) => flags = f,
                    // Without flags no hold can be judged (Ruling 28): fail closed, back to
                    // Takeover (review M2). The error is enveloped in the result.
                    Err(e) => errors.push(format!("flags could not be computed: {e}")),
                }
                if !errors.is_empty() {
                    (Event::TakeoverGatesFail, None)
                } else if set.acceptance.is_empty() {
                    (Event::NoGate, None)
                } else {
                    let mut tries = 0;
                    loop {
                        tries += 1;
                        let Some(r) = self.run_task_gates(id, &set, &base, &head, &brief).await
                        else {
                            return;
                        };
                        for f in &r.flags {
                            if !flags.contains(f) {
                                flags.push(f.clone());
                            }
                        }
                        match r.verdict {
                            GateVerdict::Pass => break (Event::TakeoverGatesPass, Some(r)),
                            GateVerdict::Retry if tries < 2 => continue,
                            // Twice unable to run: no cycle is spent, but a timeout is the
                            // work's own and counts (review m4).
                            GateVerdict::Retry
                                if !r.checks.values().any(|o| *o == CheckOutcome::Timeout) =>
                            {
                                break (Event::TakeoverGatesInfra, Some(r));
                            }
                            _ => break (Event::TakeoverGatesFail, Some(r)),
                        }
                    }
                }
            }
        };
        let passed = matches!(ev, Event::TakeoverGatesPass | Event::NoGate);
        if passed {
            flags.insert(0, Flag::SelfReviewed);
            if ev == Event::NoGate {
                flags.push(Flag::Ungated);
            }
        }
        let Ok(state) = self.move_task(id, ev) else {
            return;
        };
        let checks = report
            .as_ref()
            .map(|r| r.checks.clone())
            .unwrap_or_default();
        if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
            t.checks = checks.clone();
        }
        let mut notes = Vec::new();
        let stored = match &report {
            Some(r) => self.store_gate_logs(id, r, &order).await,
            None => Default::default(),
        };
        if state == TaskState::Takeover {
            // Back for another cycle: every log so far, the transcripts and the checkout.
            notes = self.takeover_notes(id).await;
        } else {
            for (key, p) in stored {
                notes.push(format!("gate log {key}: {p}"));
            }
        }
        let extra = if errors.is_empty() {
            Extra::None
        } else {
            Extra::Error(errors.join("\n"))
        };
        let status = if passed { Status::Done } else { Status::Failed };
        let header = HeaderExtra {
            checks: events::checks_line(&order, &checks),
            notes,
        };
        self.hand_back(
            id,
            state,
            status,
            lead_report(),
            flags,
            Some((None, checks, header)),
            extra,
        );
    }
}

/// The report of a step the lead finished itself: it holds no sidekick text.
fn lead_report() -> SidekickReport {
    SidekickReport {
        claimed_status: ClaimedStatus::Done,
        findings: Vec::new(),
        open_questions: Vec::new(),
        notes: String::new(),
    }
}
