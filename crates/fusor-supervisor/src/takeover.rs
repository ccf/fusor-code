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
//! clock does not run (Ruling 44); the takeover's own clock stops while a lead ask waits at
//! the approver, so a slow answer spends none of the takeover budget.

use std::sync::Arc;
use std::time::Duration;

use fusor_agent::LeadEvent;
use rust_decimal::Decimal;

use fusor_git::snapshot;
use fusor_protocol::task::{
    Budget, CheckOutcome, ClaimedStatus, Flag, SidekickReport, Status, StepId, TaskId, TaskState,
};

use crate::clock::StepClock;
use crate::events;
use crate::gates::{GateSet, GateVerdict};
use crate::machine::Event;
use crate::supervisor::{
    Extra, HeaderExtra, ReapSite, State, Supervisor, blocking, lock, refuses_capture,
};

/// A step's takeover budget (review M1): the step's clamped original budget, in dollars of
/// the lead's usage and in wall seconds, spent while the step is in Takeover or Takeover
/// gates. Made on the step's first entry to Takeover; a fail-back never refills it.
pub(crate) struct TakeoverMeter {
    pub limit: Decimal,
    pub spent: Decimal,
    /// The lead's spend when this meter was last charged.
    pub seen: Decimal,
    pub clock: Arc<StepClock>,
}

impl TakeoverMeter {
    fn exhausted(&self) -> bool {
        self.spent >= self.limit || self.clock.expired()
    }
}

/// Whether any task of `step` is in Takeover or Takeover gates.
fn in_takeover(st: &State, step: StepId) -> bool {
    st.tasks.values().any(|t| {
        t.step == step
            && !t.unreconciled
            && matches!(t.state, TaskState::Takeover | TaskState::TakeoverGates)
    })
}

impl Supervisor {
    /// Only the lead charges the session directly. Both sidekick and
    /// critic charges propagate from child meters. Resume restores the
    /// earlier intervals separately and takes a fresh reading here.
    pub(crate) fn lead_spent(&self) -> Decimal {
        self.session_meter.direct_spend()
    }

    /// Charges the lead's usage since the last charge to every step now in Takeover or
    /// Takeover gates, each in full: two takeovers at once both pay (review M1).
    pub(crate) fn charge_takeovers(&self, st: &mut State) {
        let now = self.lead_spent();
        let live: Vec<StepId> = st
            .steps
            .iter()
            .filter(|(_, s)| s.takeover.is_some())
            .map(|(id, _)| *id)
            .filter(|id| in_takeover(st, *id))
            .collect();
        for (id, s) in st.steps.iter_mut() {
            if let Some(m) = &mut s.takeover {
                if live.contains(id) {
                    m.spent += (now - m.seen).max(Decimal::ZERO);
                }
                m.seen = now;
            }
        }
    }

    /// A takeover always uses the original step budget, even after a raise.
    pub(crate) fn takeover_meter(&self, b: Budget, seen: Decimal) -> TakeoverMeter {
        TakeoverMeter {
            limit: Decimal::new(i64::from(b.usd_cents), 2),
            spent: Decimal::ZERO,
            seen,
            clock: Arc::new(StepClock::new(
                self.clock.clone(),
                Duration::from_secs(u64::from(b.wall_clock_s)),
            )),
        }
    }

    /// After a move on `step`: makes its takeover meter on the first entry to Takeover, and
    /// runs its clock while the step is in Takeover or Takeover gates and no lead ask is
    /// pending at the approver (Ruling 44, as the step clock stops for a sidekick's ask).
    pub(crate) fn sync_takeover(&self, st: &mut State, step: StepId) {
        let live = in_takeover(st, step);
        let asking = st.lead_asks > 0;
        let now = self.lead_spent();
        let Some(s) = st.steps.get_mut(&step) else {
            return;
        };
        if live && s.takeover.is_none() {
            s.takeover = Some(self.takeover_meter(s.budget, now));
        }
        if let Some(m) = &s.takeover {
            if live && !asking {
                m.clock.start();
            } else {
                m.clock.stop();
            }
        }
    }

    /// Runs or stops every step's takeover clock, after a lead ask begins or ends.
    pub(crate) fn sync_takeover_clocks(&self, st: &mut State) {
        let steps: Vec<StepId> = st.steps.keys().copied().collect();
        for step in steps {
            self.sync_takeover(st, step);
        }
    }

    /// Charges the takeovers, then abandons each task in Takeover whose step's takeover
    /// budget is spent (`TakeoverCannot`, which removes its write root) and tells the lead.
    /// Returns the tasks abandoned.
    pub(crate) fn check_takeovers_locked(&self, st: &mut State) -> Vec<TaskId> {
        self.abandon_spent_locked(st, None)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    /// As [`Supervisor::check_takeovers_locked`], with what each abandoned takeover used;
    /// `quiet` queues no event for that task, whose caller reports it in its own result.
    fn abandon_spent_locked(&self, st: &mut State, quiet: Option<TaskId>) -> Vec<(TaskId, String)> {
        if st.stopped.is_some() {
            return Vec::new();
        }
        self.charge_takeovers(st);
        let over: Vec<(TaskId, String)> = st
            .tasks
            .values()
            .filter(|t| !t.unreconciled && t.state == TaskState::Takeover)
            .filter_map(|t| Some((t.id, self.budget_spent(st, t.id)?)))
            .collect();
        let mut done = Vec::new();
        for (id, used) in over {
            if self.move_locked(st, id, Event::TakeoverCannot).is_err() {
                continue;
            }
            if quiet == Some(id) {
                done.push((id, used));
                continue;
            }
            let text = format!(
                "<fusor_event kind=\"takeover_budget\" task=\"{id}\" state=\"abandoned\">\nthe \
                 takeover of {id} has used its budget ({used}: the step's original budget), so \
                 the task is abandoned and its checkout is no longer writable\n</fusor_event>"
            );
            self.queue(st, LeadEvent::runtime(text));
            done.push((id, used));
        }
        done
    }

    /// What task `id`'s takeover used, when its step's takeover budget is spent.
    fn budget_spent(&self, st: &State, id: TaskId) -> Option<String> {
        let t = st.tasks.get(&id)?;
        let m = st.steps.get(&t.step)?.takeover.as_ref()?;
        m.exhausted().then(|| {
            format!(
                "${} of ${} and {} s of {} s",
                m.spent.round_dp(4),
                m.limit,
                m.clock.elapsed().as_secs(),
                m.clock.limit().as_secs()
            )
        })
    }

    /// Sets the lead's extra write roots to the `work/` of every task in Takeover, none once
    /// the supervisor has stopped (Ruling 42). Called after every move and on a stop.
    pub(crate) fn sync_write_roots(&self, st: &State) {
        let roots = if st.stopped.is_some() {
            Vec::new()
        } else {
            st.tasks
                .values()
                .filter(|t| !t.unreconciled && t.state == TaskState::Takeover)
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
            // streamed into the blob rather than read whole (review m8), redacted on the way
            // through a spill file (Ruling S10).
            let (store, lead, path, scanner) = (
                self.store.clone(),
                self.lead.lock().clone(),
                self.store.log_path(sid),
                self.scanner.clone(),
            );
            let stored = blocking(move || {
                let src = std::io::BufReader::new(std::fs::File::open(&path).ok()?);
                let (mut file, spill) = store.spill_file(&lead).ok()?;
                let written = crate::redact::transcript(&scanner, src, &mut file)
                    .and_then(|()| file.sync_all())
                    .ok()
                    .and_then(|()| store.put_blob_from_file(&lead, &spill).ok());
                let _ = std::fs::remove_file(&spill);
                written
            })
            .await
            .flatten()
            .and_then(|r| self.label_blob(r, "transcript"));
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
    pub(crate) async fn finish_takeover(
        self: &Arc<Self>,
        task: TaskId,
    ) -> Result<crate::review::Reviewed, String> {
        let (dir, mark, claimed_at) = lock(&self.state)
            .tasks
            .get(&task)
            .map(|t| (t.dir.clone(), t.mark.clone(), t.claimed_at))
            .ok_or_else(|| format!("there is no task {task}"))?;
        {
            let mut st = lock(&self.state);
            if self.check_takeovers_locked(&mut st).contains(&task) {
                return Err(format!(
                    "TaskReview finish_takeover refused: the takeover of {task} has used its \
                     budget, so the task is abandoned"
                ));
            }
        }
        if let Some(mark) = mark {
            let reaped = self.reap_own(&dir, &mark).await.map_err(|e| {
                format!(
                    "TaskReview finish_takeover refused: {e}, so {task}'s work cannot be \
                     captured; finish again"
                )
            })?;
            self.journal_reap(Some(task), &reaped, ReapSite::FinishTakeover);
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
                    match crate::supervisor::task_unreadable(&reaped).count() {
                        0 => String::new(),
                        n => format!(", and {n} that could not be inspected"),
                    }
                ));
            }
        }
        if let Some(feedback) = self.preview_takeover(task).await? {
            return Ok((feedback, true));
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
        Ok((
            format!(
                "{{\"task\":\"{task}\",\"state\":\"{}\"}}",
                events::state_name(TaskState::TakeoverGates)
            ),
            false,
        ))
    }

    /// Takeover gates for task `id`: capture `work/` with Ruling 48's checks, then the
    /// brief's acceptance commands against the baseline, under the gate slot; an `Infra`
    /// run gets one more try. A pass enters the merge queue flagged `SelfReviewed` (and
    /// `Ungated` with no gate to run); a failed capture or gate goes back to Takeover, or to
    /// Abandoned at the cycle cap. The lead gets the result.
    pub(crate) async fn takeover_gates(self: &Arc<Self>, id: TaskId) {
        let Some((dir, base, brief, k, setup_failed)) =
            lock(&self.state).tasks.get_mut(&id).map(|t| {
                t.takeover_captures += 1;
                (
                    t.dir.clone(),
                    t.envelope.base_sha.clone().expect("edit takeover base"),
                    t.brief.clone(),
                    t.takeover_captures,
                    t.cx.setup_failed(),
                )
            })
        else {
            return;
        };
        let mut this_finish = Vec::new();
        let to_ref = format!("refs/fusor/capture/{}/{id}/takeover-{k}", self.session);
        let (h, user, work, b, caps) = (
            self.private().harness.clone(),
            self.private().user.clone(),
            dir.join("work"),
            base.clone(),
            self.limits.capture,
        );
        let (ignore, pin, scanner) = (
            self.fusorignore.clone(),
            self.base_pin(id),
            self.scanner.clone(),
        );
        let captured = blocking(move || {
            if setup_failed {
                return Err(crate::review::NOT_SET_UP.to_owned());
            }
            snapshot::capture_task(&h, &user, &work, &b, &to_ref, caps, &ignore, &pin, &scanner)
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|| Err("the capture task panicked".into()));
        let order: Vec<String> = brief.acceptance.iter().map(|c| c.command.clone()).collect();
        let mut flags = Vec::new();
        let mut errors = Vec::new();
        let (ev, report) = match captured {
            // A restart can bring back gates that an earlier version started.
            Err(e) if setup_failed => {
                errors.push(e);
                (Event::TakeoverGatesInfra, None)
            }
            Err(e) => {
                errors.push(format!("the capture failed: {e}"));
                (Event::TakeoverGatesFail, None)
            }
            Ok(cap) => {
                let head = cap.commit.clone();
                if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
                    t.head = Some(head.clone());
                    t.head_flags = cap.flags.clone();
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
                            GateVerdict::Retry if tries < 2 => {
                                // Its logs are evidence too: stored before the retry
                                // (PRRT_kwDOVnmkic63JT00).
                                this_finish.extend(self.store_gate_logs(id, &r, &order).await);
                                continue;
                            }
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
        // A takeover whose budget was spent while its gates ran never reaches the merge
        // queue, whatever they say (PRRT_kwDOVnmkic63JT0s).
        let over = {
            let mut st = lock(&self.state);
            self.charge_takeovers(&mut st);
            self.budget_spent(&st, id)
        };
        let (ev, over) = match over {
            Some(used) if matches!(ev, Event::TakeoverGatesPass | Event::NoGate) => {
                (Event::TakeoverCannot, Some(used))
            }
            _ => (ev, None),
        };
        let passed = matches!(ev, Event::TakeoverGatesPass | Event::NoGate);
        if passed {
            flags.insert(0, Flag::SelfReviewed);
            if ev == Event::NoGate {
                flags.push(Flag::Ungated);
            }
            // The merge queue may take the task as soon as it moves: it computes the merge's
            // flags over these (Task 17).
            if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
                t.flags = flags.clone();
            }
        }
        let Ok(mut state) = self.move_task(id, ev) else {
            return;
        };
        let hook = lock(&self.before_takeover_result).as_ref().map(|h| h(id));
        if let Some(h) = hook {
            h.await;
        }
        // A fail-back past the takeover budget is abandoned here, in this one result.
        let mut spent = over;
        if state == TaskState::Takeover {
            let mut st = lock(&self.state);
            if let Some((_, used)) = self
                .abandon_spent_locked(&mut st, Some(id))
                .into_iter()
                .find(|(t, _)| *t == id)
            {
                state = TaskState::Abandoned;
                spent = Some(used);
            }
        }
        let checks = report
            .as_ref()
            .map(|r| r.checks.clone())
            .unwrap_or_default();
        if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
            t.checks = checks.clone();
        }
        let mut notes = Vec::new();
        if let Some(r) = &report {
            this_finish.extend(self.store_gate_logs(id, r, &order).await);
        }
        if state == TaskState::Takeover {
            // Back for another cycle: every log so far, the transcripts and the checkout.
            notes = self.takeover_notes(id).await;
        } else {
            // Every run of this finish, the retried one included, by its runtime name: from
            // what was stored, not the task's kept list, which drops its oldest
            // (PRRT_kwDOVnmkic63J15U).
            for l in &this_finish {
                notes.push(format!("gate log {}: {}", l.label, l.blob));
            }
        }
        if let Some(used) = spent {
            notes.insert(
                0,
                format!(
                    "the takeover of {id} has used its budget ({used}: \
                     the step's original budget), so the task is abandoned and its checkout \
                     is no longer writable"
                ),
            );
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
