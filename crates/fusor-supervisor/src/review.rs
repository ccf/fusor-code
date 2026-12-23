//! The lead's `TaskReview` decisions, the sidekick pauses that wait for them, retries in a
//! fresh context, and the plan's supersede and retract (Task 13).
//!
//! Every decision goes through [`machine::next`](crate::machine::next) and is journalled as
//! `TaskMoved` before it acts. An answer or a budget raise resumes a sidekick session that is
//! paused in its inbox, in the same context (Ruling 67); otherwise, and for every retry, a
//! new child session starts in the same `work/`, with what went wrong written to
//! `notes/retry-<attempt>.md` (Rulings 71 and 83). Rebrief and split admit each brief as a
//! start does (Ruling 62) and divide the step as Ruling 57 says.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fusor_agent::{LeadEvent, Pause};
use fusor_git::{snapshot, task_fs};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{
    Budget, CheckOutcome, ClaimedStatus, SidekickReport, Status, StepId, TaskBrief, TaskId,
    TaskKind, TaskState, parse_model_input,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use tokio_util::sync::CancellationToken;

use crate::events;
use crate::gates::{GateReport, LogAt};
use crate::machine::Event;
use crate::plan_access::no_sidekick;
use crate::supervisor::{
    Extra, MoveError, ReapSite, State, Stopped, Supervisor, blocking, cut_notes, lock,
};
use crate::tools::valid_actions;

/// The most characters of a failing command's log tail a retry note quotes.
const LOG_TAIL_CHARS: usize = 2_000;

/// One `TaskReview` decision, with its fields checked. `Restart` is `rebrief` with no brief,
/// the restart of a task claimed before a policy change (Ruling 87).
pub(crate) enum Decision {
    Accept,
    Reject { hints: Vec<String> },
    Answer { text: String },
    RaiseBudget,
    Rebrief { brief: TaskBrief },
    Restart,
    Split { briefs: Vec<TaskBrief> },
    TakeOver,
    GiveUp,
    KeepSuperseded,
    OverrideGate { reason: String },
    FinishTakeover,
}

impl Decision {
    /// The action's name, as the schema lists it.
    pub fn name(&self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::Reject { .. } => "reject",
            Decision::Answer { .. } => "answer",
            Decision::RaiseBudget => "raise_budget",
            Decision::Rebrief { .. } | Decision::Restart => "rebrief",
            Decision::Split { .. } => "split",
            Decision::TakeOver => "take_over",
            Decision::GiveUp => "give_up",
            Decision::KeepSuperseded => "keep_superseded",
            Decision::OverrideGate { .. } => "override_gate",
            Decision::FinishTakeover => "finish_takeover",
        }
    }

    /// The machine event the decision feeds in `state`: `give_up` from Takeover is
    /// `TakeoverCannot`.
    fn event(&self, state: TaskState) -> Event {
        match self {
            Decision::Accept => Event::Accept,
            Decision::Reject { .. } => Event::Reject,
            Decision::Answer { .. } => Event::Answer,
            Decision::RaiseBudget => Event::RaiseBudget,
            Decision::Rebrief { .. } | Decision::Restart => Event::Rebrief,
            Decision::Split { .. } => Event::Split,
            Decision::TakeOver => Event::TakeOver,
            Decision::GiveUp if state == TaskState::Takeover => Event::TakeoverCannot,
            Decision::GiveUp => Event::GiveUp,
            Decision::KeepSuperseded => Event::KeepSuperseded,
            Decision::OverrideGate { .. } => Event::GatesOverridden,
            Decision::FinishTakeover => Event::TakeoverDone,
        }
    }
}

/// What a decision returns to the lead: the text, and whether it carries a `paths`
/// envelope (a `-p` sync conflict, Ruling 86) or takeover feedback.
pub(crate) type Reviewed = (String, bool);

impl Supervisor {
    // ---- TaskReview ----

    /// Applies `TaskReview` decision `d` to `task`. An action the machine refuses in the
    /// task's state is an error naming the valid actions.
    pub(crate) async fn review(
        self: &Arc<Self>,
        task: TaskId,
        d: Decision,
    ) -> Result<Reviewed, String> {
        if let Some(r) = lock(&self.state).stopped.clone() {
            return Err(Stopped(r).message());
        }
        // A restart is attended only (Ruling 87), whatever state the task is in.
        if matches!(d, Decision::Restart) && !self.attended {
            return Err(
                "TaskReview rebrief: a restart (rebrief with no brief) is attended only".into(),
            );
        }
        // Before the task's own state: with no sidekick these can do nothing in any of them.
        if matches!(
            d,
            Decision::Rebrief { .. } | Decision::Restart | Decision::Split { .. }
        ) {
            no_sidekick(&lock(&self.state))
                .map_err(|e| format!("TaskReview {} refused: {e}", d.name()))?;
        }
        if self
            .critic
            .as_ref()
            .is_some_and(|c| c.rounds.queued(fusor_protocol::critic::Work::Task(task)))
        {
            return Err("Wait for the critic feedback before deciding on this task.".into());
        }
        let step = self.check_valid(task, &d)?;
        let restartable = {
            let st = lock(&self.state);
            st.tasks
                .get(&task)
                .is_some_and(|t| self.restartable(&st, t))
        };
        match d {
            Decision::FinishTakeover => self.finish_takeover(task).await,
            // Only a restart, of a task claimed before a policy change, takes no brief
            // (Ruling 87, amended 2026-11-13).
            Decision::Restart if restartable => self.restart(task, step).await,
            Decision::Restart => Err("TaskReview rebrief: missing `brief`".into()),
            Decision::Rebrief { brief } => self.replace(task, step, vec![brief], false).await,
            Decision::Split { briefs } => self.replace(task, step, briefs, true).await,
            d => self.decide(task, d).await.map(|t| (t, false)),
        }
    }

    /// The task's step, or an error naming the actions valid for the task now.
    fn check_valid(&self, task: TaskId, d: &Decision) -> Result<StepId, String> {
        let st = lock(&self.state);
        let t = st
            .tasks
            .get(&task)
            .ok_or_else(|| format!("there is no task {task}"))?;
        if t.unreconciled {
            return Err(format!("{task} is pending reconciliation"));
        }
        // A decision that starts a new driver waits for the one in flight (review N1), and
        // so does a take_over, whose task the in-flight driver's late result would land on.
        if (starts_driver(d) || matches!(d, Decision::TakeOver)) && in_flight(t) {
            return Err(format!(
                "TaskReview {} is not available for {task} yet: its gate run is still \
                 finishing; wait for its result",
                d.name()
            ));
        }
        let valid = valid_actions(self, &st, t);
        if valid.contains(&d.name()) {
            return Ok(t.step);
        }
        let mut why = not_valid(d.name(), task, t.state, &valid);
        if t.cx.setup_failed() {
            match (d, t.state) {
                (Decision::TakeOver, TaskState::LeadDecision) => why.push_str(
                    ". Its checkout was never set up, so there is nothing to take over; answer \
                     to set it up again, or rebrief",
                ),
                (Decision::FinishTakeover, TaskState::Takeover) => {
                    why.push_str(&format!(". {NOT_SET_UP}"));
                }
                _ => {}
            }
        }
        Err(why)
    }

    /// The error for a move the machine refused.
    pub(crate) fn move_error(&self, st: &State, task: TaskId, name: &str, e: MoveError) -> String {
        match e {
            MoveError::Invalid(i) => {
                let valid = st
                    .tasks
                    .get(&task)
                    .map(|t| valid_actions(self, st, t))
                    .unwrap_or_default();
                not_valid(name, task, i.from, &valid)
            }
            MoveError::Stopped(s) => s.message(),
            MoveError::NoTask => format!("there is no task {task}"),
        }
    }

    /// Every decision but rebrief, split and finish_takeover: one move, then what it starts.
    async fn decide(self: &Arc<Self>, task: TaskId, d: Decision) -> Result<String, String> {
        let (to, waiting, note, generation) = {
            let mut st = lock(&self.state);
            let from = st
                .tasks
                .get(&task)
                .map(|t| t.state)
                .ok_or_else(|| format!("there is no task {task}"))?;
            // An override is a decision on a delivered gate failure, never on gates still
            // running, even though the machine keeps the spec's Gates row.
            if matches!(d, Decision::OverrideGate { .. }) && from == TaskState::Gates {
                return Err(not_valid("override_gate", task, from, &[]));
            }
            // The time part of a raise is checked before anything moves.
            let secs = match &d {
                Decision::RaiseBudget => self.raise_time(&st, task)?,
                _ => 0,
            };
            let to = self
                .move_locked(&mut st, task, d.event(from))
                .map_err(|e| self.move_error(&st, task, d.name(), e))?;
            let note = match &d {
                Decision::Answer { text } => Some(format!(
                    "The lead answered your report:\n{text}\nGo on with the task, and call Report \
                     again when it is done or you are blocked."
                )),
                Decision::RaiseBudget => Some(self.raise_locked(&mut st, task, secs)?),
                Decision::KeepSuperseded => {
                    let at = st.plan.len();
                    if let Some(t) = st.tasks.get_mut(&task) {
                        t.kept_at = Some(at);
                    }
                    None
                }
                Decision::OverrideGate { reason } => {
                    self.overridden_locked(&mut st, task, to, reason);
                    None
                }
                _ => None,
            };
            let t = st
                .tasks
                .get_mut(&task)
                .ok_or_else(|| format!("there is no task {task}"))?;
            let waiting = t.waiting;
            if matches!(to, TaskState::Running | TaskState::Queued) {
                t.busy = true;
                if waiting && to == TaskState::Running {
                    if let Some(text) = &note {
                        t.told(text);
                    }
                    t.resume = note.clone();
                } else {
                    // A new driver runs it: the one before may not have gone idle yet.
                    t.generation += 1;
                }
            }
            (to, waiting, note, t.generation)
        };
        // Wakes a session paused for this decision: it resumes, or ends if the task has
        // left Lead decision some other way.
        self.notify.notify_waiters();
        match to {
            TaskState::Running if waiting => {}
            TaskState::Running => {
                let note = match &d {
                    Decision::Reject { hints } => {
                        self.retry_note(task, "The lead rejected the result in review.", hints)
                            .await
                    }
                    _ => note.unwrap_or_default(),
                };
                self.rerun(task, note, generation);
            }
            TaskState::Queued => self.rerun(task, String::new(), generation),
            _ => {}
        }
        let mut text = format!(
            "{{\"task\":\"{task}\",\"state\":\"{}\"}}",
            events::state_name(to)
        );
        // A take_over, or a reject with no attempt left: where to work and what to read.
        if to == TaskState::Takeover {
            for n in self.takeover_notes(task).await {
                text.push_str(&format!("\n[fusor: {n}]"));
            }
        }
        Ok(text)
    }

    /// Raises the step's budget once (Ruling 17's bounded share): by `raise_pct_of_ceiling`
    /// of the session ceiling's remainder, or `raise_pct_of_budget` of the step's first
    /// budget when no ceiling is set; the wall clock by `raise_pct_of_budget` of the step's
    /// first wall clock, bounded as `raise_time` says. Returns the note for the sidekick.
    fn raise_locked(&self, st: &mut State, task: TaskId, secs: u64) -> Result<String, String> {
        let step = st.tasks[&task].step;
        let s = &st.steps[&step];
        let pct = |n: Decimal, p: u8| (n * Decimal::from(p) / Decimal::from(100)).round_dp(2);
        let usd = match self.limits.session_ceiling_cents {
            Some(c) => {
                let left =
                    (Decimal::new(i64::from(c), 2) - self.session_meter.spent()).max(Decimal::ZERO);
                pct(left, self.limits.raise_pct_of_ceiling)
            }
            None => pct(
                Decimal::new(i64::from(s.budget.usd_cents), 2),
                self.limits.raise_pct_of_budget,
            ),
        };
        self.append(st, &JournalEntry::StepRaised { step, usd, secs })
            .map_err(|e| e.message())?;
        Self::apply_raise(st, step, usd, secs);
        Ok(format!(
            "The lead raised the step's budget by ${usd} and {secs} s. Go on with the task, and \
             call Report when it is done or you are blocked."
        ))
    }

    /// Apply a recorded raise to the step and the shares that existed at the time.
    pub(crate) fn apply_raise(st: &State, step: StepId, usd: Decimal, secs: u64) {
        if let Some(s) = st.steps.get(&step) {
            s.meter.raise(usd);
            s.clock.extend(Duration::from_secs(secs));
            for t in st.tasks.values().filter(|t| t.step == step) {
                t.share.raise(usd);
            }
        }
    }

    /// The seconds a raise adds to the step's wall clock (ruling m1): the new limit is
    /// `min(step_budget_max_s, max(limit, elapsed) + first wall clock)`, so an overrun of any
    /// length still gets time, up to the clamp. A raise that would leave the limit at or
    /// below the time already run is refused, naming the clamp.
    fn raise_time(&self, st: &State, task: TaskId) -> Result<u64, String> {
        let s = st
            .tasks
            .get(&task)
            .and_then(|t| st.steps.get(&t.step))
            .ok_or_else(|| format!("there is no task {task}"))?;
        let elapsed = s.clock.elapsed().as_secs();
        let limit = s.clock.limit().as_secs();
        let first =
            u64::from(s.budget.wall_clock_s) * u64::from(self.limits.raise_pct_of_budget) / 100;
        let clamp = u64::from(self.limits.step_budget_max_s);
        let new = clamp.min(limit.max(elapsed) + first);
        if new <= elapsed {
            return Err(format!(
                "TaskReview raise_budget refused: the step has run {elapsed} s and its wall \
                 clock may not be raised past the {clamp} s clamp (step_budget_max_s), so a \
                 raise would give it no time; take over, rebrief or give up"
            ));
        }
        Ok(new.saturating_sub(limit))
    }

    /// `override_gate`: journals `GateOverride` with the outcomes of the gate run that failed
    /// (the merged-tree run's for a merge-gate failure, Task 17), for the user as a labelled
    /// event, parks an unattended task, and tells the lead. The overridden checks count as
    /// passing in this attempt's merged-tree gates, and the result carries `GateOverride`.
    fn overridden_locked(&self, st: &mut State, task: TaskId, to: TaskState, reason: &str) {
        let checks = st
            .tasks
            .get(&task)
            .map(|t| match t.cx.entered_by {
                Some(Event::MergeFlaky | Event::MergeGatesFailed) => t.merge_checks.clone(),
                _ => t.checks.clone(),
            })
            .unwrap_or_default();
        if let Some(t) = st.tasks.get_mut(&task) {
            let names = checks
                .iter()
                .filter(|(_, o)| **o != CheckOutcome::Pass)
                .map(|(c, _)| c.clone())
                .collect();
            t.overridden = Some((t.counters.attempt, names));
            if !t.flags.contains(&fusor_protocol::task::Flag::GateOverride) {
                t.flags.push(fusor_protocol::task::Flag::GateOverride);
            }
        }
        let failed: Vec<String> = checks
            .iter()
            .filter(|(_, o)| **o != CheckOutcome::Pass)
            .map(|(c, o)| {
                let o = serde_json::to_value(o)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                format!("{c} ({o})")
            })
            .collect();
        let entry = JournalEntry::GateOverride {
            task,
            reason: reason.to_owned(),
            checks,
        };
        if self.append(st, &entry).is_err() {
            return;
        }
        if to == TaskState::Parked {
            let _ = self.append(
                st,
                &JournalEntry::Parked {
                    task,
                    reason: "gate_override".into(),
                },
            );
        }
        let text = format!(
            "<fusor_event kind=\"gate_override\" task=\"{task}\" state=\"{}\">\nThe gate \
             failure of {task} was overridden ({reason}). The user sees the override as a \
             labelled event. Overridden checks: {}\n</fusor_event>",
            events::state_name(to),
            if failed.is_empty() {
                "none recorded".into()
            } else {
                failed.join("; ")
            }
        );
        self.queue(st, LeadEvent::runtime(text));
    }

    /// Rebrief (one brief) or split (several): each brief is admitted as a start's is
    /// (Ruling 62), then the old task is Cancelled and the new tasks are claimed on the same
    /// step at the step's attempt count. A rebrief's task runs on the step's budget; a
    /// split divides the step's remaining budget evenly as each task's own limit, the first
    /// task taking the cents that do not divide (Ruling 57).
    async fn replace(
        self: &Arc<Self>,
        task: TaskId,
        step: StepId,
        briefs: Vec<TaskBrief>,
        split: bool,
    ) -> Result<Reviewed, String> {
        // Rebriefing a private proposal keeps the version under review.
        let private = !self.is_scout(task);
        let name = if split { "split" } else { "rebrief" };
        self.delegation_refusal(&lock(&self.state))
            .map_err(|e| format!("TaskReview {name} refused: {e}"))?;
        for (i, b) in briefs.iter().enumerate() {
            self.admit_for(step, b, private || b.kind == TaskKind::Edit)
                .await
                .map_err(|r| {
                    if split {
                        format!("TaskReview split refused: brief {}: {r}", i + 1)
                    } else {
                        format!("TaskReview rebrief refused: {r}")
                    }
                })?;
        }
        let (note, tip) = self
            .task_base(private || briefs.iter().any(|b| b.kind == TaskKind::Edit))
            .await?;
        for b in &briefs {
            let tip = tip.as_ref();
            self.check_skills(b, tip.filter(|_| private || b.kind == TaskKind::Edit))
                .await
                .map_err(|e| format!("TaskReview {name} refused: {e}"))?;
        }
        let ids = {
            let mut st = lock(&self.state);
            self.delegation_refusal(&st)
                .map_err(|e| format!("TaskReview {name} refused: {e}"))?;
            let ev = if split { Event::Split } else { Event::Rebrief };
            self.move_locked(&mut st, task, ev)
                .map_err(|e| self.move_error(&st, task, name, e))?;
            let Budget {
                usd_cents: cents,
                wall_clock_s: secs,
            } = Self::step_left(&st, step);
            let n = u32::try_from(briefs.len()).unwrap_or(1).max(1);
            let mut ids = Vec::new();
            for (i, mut b) in briefs.into_iter().enumerate() {
                let (own, share) = if split {
                    let c = cents / n + if i == 0 { cents % n } else { 0 };
                    (c, Some(Decimal::new(i64::from(c), 2)))
                } else {
                    (cents, None)
                };
                // The sidekick reads what is left to it, not what the brief asked for.
                b.budget = Budget {
                    usd_cents: own,
                    wall_clock_s: secs,
                };
                let base = tip.clone().filter(|_| private || b.kind == TaskKind::Edit);
                ids.push(self.claim_locked(&mut st, step, b, base, share)?);
            }
            ids
        };
        // The old task's session, paused or not, ends, and its processes are reaped.
        self.notify.notify_waiters();
        self.stop_processes(task).await;
        // Every claim is launched; one that cannot start is cancelled, never stranded
        // (review m3).
        let failed: Vec<String> = ids.iter().filter_map(|id| self.launch(*id).err()).collect();
        let new: Vec<String> = ids.iter().map(|i| format!("\"{i}\"")).collect();
        let mut text = format!(
            "{{\"task\":\"{task}\",\"state\":\"cancelled\",\"tasks\":[{}]}}",
            new.join(",")
        );
        for f in failed {
            text.push_str(&format!("\n[fusor: {f}]"));
        }
        let enveloped = self.sync_note(&mut text, note);
        Ok((text, enveloped))
    }

    /// What is left of `step`'s budget, in whole cents and seconds.
    fn step_left(st: &State, step: StepId) -> Budget {
        let s = &st.steps[&step];
        let left = (s.meter.limit().unwrap_or_default() - s.meter.spent()).max(Decimal::ZERO);
        Budget {
            usd_cents: (left * Decimal::from(100))
                .floor()
                .to_u32()
                .unwrap_or(u32::MAX),
            wall_clock_s: u32::try_from(s.clock.remaining().as_secs()).unwrap_or(u32::MAX),
        }
    }

    /// The attended restart of a live task claimed before the latest policy rebuild (Ruling
    /// 87, amended 2026-11-13), `rebrief` with no brief: the task's own brief is admitted
    /// under the current policy (a refusal leaves the task as it was); after the snapshot
    /// and sync, the task is Cancelled, which charges no attempt and no decision,
    /// `TaskRestarted` is journalled with the policy's hashes, and a new task is claimed at
    /// the tip with the step's attempt count and what is left of its budget. The old task's
    /// work is then discarded and the new task launched.
    async fn restart(self: &Arc<Self>, task: TaskId, step: StepId) -> Result<Reviewed, String> {
        self.delegation_refusal(&lock(&self.state))
            .map_err(|e| format!("TaskReview rebrief refused: {e}"))?;
        let brief = lock(&self.state)
            .tasks
            .get(&task)
            .map(|t| t.brief.clone())
            .ok_or_else(|| format!("there is no task {task}"))?;
        let private = !self.is_scout(task);
        self.admit_for(step, &brief, private)
            .await
            .map_err(|r| format!("TaskReview rebrief refused: {r}"))?;
        let (note, tip) = self.task_base(private).await?;
        self.check_skills(&brief, tip.as_ref())
            .await
            .map_err(|e| format!("TaskReview rebrief refused: {e}"))?;
        // A merge of the task past its `MergeIntent` finishes first, and the task is then no
        // longer restartable; one before it stops once the task is cancelled (Task 17).
        let new = self
            .when_not_committing(task, |st| -> Result<TaskId, String> {
                self.delegation_refusal(st)
                    .map_err(|e| format!("TaskReview rebrief refused: {e}"))?;
                // Still live and from before the rebuild: it may have finished meanwhile.
                if !st.tasks.get(&task).is_some_and(|t| self.restartable(st, t)) {
                    return Err(format!(
                        "TaskReview rebrief refused: {task} can no longer be restarted"
                    ));
                }
                self.move_locked(st, task, Event::Cancel)
                    .map_err(|e| self.move_error(st, task, "rebrief", e))?;
                let e = JournalEntry::TaskRestarted {
                    task,
                    new_task: TaskId(st.next_task),
                    policy_hashes: st.policy_hashes.clone(),
                };
                self.append(st, &e).map_err(|s| s.message())?;
                let mut b = brief;
                b.budget = Self::step_left(st, step);
                self.claim_locked(st, step, b, tip, None)
            })
            .await?;
        // The old task's session, paused or not, ends.
        self.notify.notify_waiters();
        self.discard(task).await;
        let mut text = format!(
            "{{\"task\":\"{task}\",\"state\":\"cancelled\",\"tasks\":[\"{new}\"]}}\n[fusor: \
             {task} was restarted as {new} under the rebuilt policy; {task}'s checkout and \
             work were discarded]"
        );
        if let Err(f) = self.launch(new) {
            text.push_str(&format!("\n[fusor: {f}]"));
        }
        let enveloped = self.sync_note(&mut text, note);
        Ok((text, enveloped))
    }

    /// Discards restarted task `id`'s work (Ruling 87): its processes are killed and, once
    /// its driver has stopped, reaped a last time; its directory is removed, and only then
    /// are its base pin dropped and its capture refs deleted (a borrower goes before its
    /// pin, Spike 17). What cannot be done is journalled; a directory that cannot be removed
    /// keeps its pin and refs, as a cancelled task's do.
    async fn discard(&self, id: TaskId) {
        self.stop_processes(id).await;
        // A merge of the task reads its capture refs and base: it stops (its gate run killed
        // through the cancel token) before they are deleted (Task 17).
        if !self.wait_idle(id).await || !self.wait_merge_end(id).await {
            let _ = self.journal(&JournalEntry::Reconciled {
                report: format!(
                    "{id} restart: its driver did not stop, so its directory and refs are kept"
                ),
            });
            return;
        }
        if self.is_scout(id) {
            return;
        }
        self.reap_after_session(id).await;
        let Some((dir, mark)) = lock(&self.state)
            .tasks
            .get_mut(&id)
            .map(|t| (t.dir.clone(), t.mark.take()))
        else {
            return;
        };
        let (h, pin, root) = (
            self.private().harness.clone(),
            self.base_pin(id),
            self.private().root.clone(),
        );
        let captures = format!("refs/fusor/capture/{}/{id}", self.session);
        let errors = blocking(move || {
            let mut errors = Vec::new();
            if let Err(e) = task_fs::remove_tree_at(&root, &dir) {
                errors.push(format!("remove {}: {e}", dir.display()));
                return errors;
            }
            if let Some(Err(e)) = mark
                .as_deref()
                .map(fusor_tools::reap::TaskMark::remove_cgroup)
            {
                errors.push(e);
            }
            drop(mark);
            if let Err(e) = h.unpin_checkout(&pin) {
                errors.push(format!("unpin {pin}: {e}"));
            }
            let under = format!("{captures}/");
            match h.for_each_ref(&captures) {
                Ok(refs) => {
                    for (name, _) in refs.into_iter().filter(|(n, _)| n.starts_with(&under)) {
                        if let Err(e) = h.unpin(&name) {
                            errors.push(format!("delete {name}: {e}"));
                        }
                    }
                }
                Err(e) => errors.push(format!("list {captures}: {e}")),
            }
            errors
        })
        .await
        .unwrap_or_else(|| vec!["the cleanup task panicked".into()]);
        for e in errors {
            let _ = self.journal(&JournalEntry::Reconciled {
                report: format!("{id} restart cleanup: {e}"),
            });
        }
    }

    /// Wait up to a minute for the driver and any detached preview readers.
    async fn wait_idle(&self, id: TaskId) -> bool {
        let end = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !lock(&self.state)
                .tasks
                .get(&id)
                .is_some_and(|t| t.busy || t.previews != 0)
            {
                return true;
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(end) => return false,
            }
        }
    }

    // ---- the sidekick's pauses ----

    /// A sidekick session would stop for `why`. A Blocked report, and the budget or wall
    /// clock ending, move the task to Lead decision with its result (the budget's after the
    /// partial work is captured) and wait there for the lead: an answer or a raise resumes
    /// the session in the same context (Ruling 67), and every other decision ends it.
    /// A rate limit waits for the provider instead. Other pauses end the session.
    pub(crate) async fn sidekick_pause(
        self: &Arc<Self>,
        id: TaskId,
        why: Pause,
        cancel: &CancellationToken,
    ) -> Option<Vec<LeadEvent>> {
        let (ev, report) = match why {
            Pause::RateLimited { retry_after } => {
                return self.wait_out_limit(id, retry_after).await;
            }
            Pause::Reported(v) => match parse_model_input::<SidekickReport>(v) {
                Ok(r) if r.claimed_status == ClaimedStatus::Blocked => {
                    (Event::ReportBlocked { window: false }, Some(r))
                }
                _ => return None,
            },
            Pause::BudgetReached | Pause::Deadline => (Event::BudgetEnded, None),
            Pause::EndTurn | Pause::Interrupted | Pause::PlanStopped(_) => return None,
        };
        let running = lock(&self.state)
            .tasks
            .get(&id)
            .is_some_and(|t| t.state == TaskState::Running && !t.cancel.is_cancelled());
        if !running || cancel.is_cancelled() {
            return None;
        }
        let (report, flags) = self.prepare_report(report);
        let report = self.check_citations(id, report).await;
        let query = lock(&self.state)
            .tasks
            .get(&id)
            .is_some_and(|t| t.brief.kind == TaskKind::Query);
        // The session waits with no tool running: whatever still carries the task's mark
        // is left over, and is reaped before the task moves on. A Query's edits are never
        // captured (Task 14).
        let error = if ev == Event::BudgetEnded && !query {
            self.capture_partial(id).await
        } else {
            self.reap_after_session(id).await;
            None
        };
        let state = {
            let mut st = lock(&self.state);
            let state = self.move_locked(&mut st, id, ev).ok()?;
            if state == TaskState::LeadDecision
                && let Some(t) = st.tasks.get_mut(&id)
            {
                t.waiting = true;
                // Kept for a new attempt, which would get the lead's answer without it.
                if !report.open_questions.is_empty() {
                    let asked = report.open_questions.join("\n");
                    let limits = &self.limits;
                    let (asked, _) = cut_notes(&asked, limits.notes_words, limits.notes_chars);
                    t.told(&format!("The earlier attempt asked:\n{asked}"));
                }
            }
            state
        };
        let status = if ev == Event::BudgetEnded {
            Status::OverBudget
        } else {
            Status::Blocked
        };
        let extra = error.map_or(Extra::None, Extra::Error);
        self.hand_back(id, state, status, report, flags, None, extra);
        if state != TaskState::LeadDecision {
            self.stop_waiting(id);
            return None;
        }
        self.await_decision(id, cancel).await
    }

    /// Waits for the lead's decision on task `id`, whose session is paused. An answer or a
    /// raise resumes it once the task holds the sidekick slot again (no step time is spent
    /// waiting for it, Ruling 44); anything else ends it.
    async fn await_decision(
        &self,
        id: TaskId,
        cancel: &CancellationToken,
    ) -> Option<Vec<LeadEvent>> {
        let (text, token) = loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut st = lock(&self.state);
                let stopped = st.stopped.is_some();
                let t = st.tasks.get_mut(&id)?;
                if let Some(r) = t.resume.take() {
                    break (r, t.cancel.clone());
                }
                if t.state != TaskState::LeadDecision || stopped {
                    t.waiting = false;
                    return None;
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    self.stop_waiting(id);
                    return None;
                }
                _ = &mut notified => {}
            }
        };
        let held = self.hold_slot(id, &token).await;
        self.stop_waiting(id);
        held.then(|| vec![LeadEvent::runtime(text)])
    }

    fn stop_waiting(&self, id: TaskId) {
        if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
            t.waiting = false;
        }
    }

    /// Reaps task `id` and captures its partial work as its head, when the budget or wall
    /// clock ended its run ("the runtime writes the result and keeps partial work"). The
    /// error, for the result, when nothing could be captured.
    async fn capture_partial(&self, id: TaskId) -> Option<String> {
        let (dir, mark, claimed_at, base, attempt, k) = {
            let mut st = lock(&self.state);
            let t = st.tasks.get_mut(&id)?;
            t.partials += 1;
            (
                t.dir.clone(),
                t.mark.clone(),
                t.claimed_at,
                t.envelope.base_sha.clone()?,
                t.counters.attempt,
                t.partials,
            )
        };
        let Some(mark) = mark else {
            return Some("the task has no marker, so its partial work was not captured".into());
        };
        let reaped = match self.reap_own(&dir, &mark).await {
            Ok(r) => r,
            Err(e) => return Some(format!("{e}, so its partial work was not captured")),
        };
        self.journal_reap(Some(id), &reaped, ReapSite::Partial);
        if crate::supervisor::refuses_capture(&reaped, claimed_at) {
            return Some(
                "processes still run in the task directory, so its partial work was not \
                 captured"
                    .into(),
            );
        }
        let to_ref = format!(
            "refs/fusor/capture/{}/{id}/{}-partial-{k}",
            self.session,
            attempt + 1
        );
        let (h, user, work, caps) = (
            self.private().harness.clone(),
            self.private().user.clone(),
            dir.join("work"),
            self.limits.capture,
        );
        let (ignore, pin, scanner) = (
            self.fusorignore.clone(),
            self.base_pin(id),
            self.scanner.clone(),
        );
        let r = blocking(move || {
            snapshot::capture_task(
                &h, &user, &work, &base, &to_ref, caps, &ignore, &pin, &scanner,
            )
            .map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|| Err("the capture task panicked".into()));
        match r {
            Ok(c) => {
                if let Some(t) = lock(&self.state).tasks.get_mut(&id) {
                    t.head = Some(c.commit);
                    t.head_flags = c.flags;
                }
                None
            }
            Err(e) => Some(format!("the partial work could not be captured: {e}")),
        }
    }

    // ---- retries ----

    /// What a gate run's failure was, for a retry's notes: the outcomes, then for each
    /// command that did not pass, where its log is and its last lines.
    pub(crate) async fn gate_failure(
        &self,
        id: TaskId,
        gr: &GateReport,
        order: &[String],
    ) -> String {
        let mut s = events::checks_line(order, &gr.checks);
        s.push('\n');
        let notes = self.task_dir(id).join("notes");
        for log in &gr.logs {
            if gr.checks.get(&log.command) == Some(&CheckOutcome::Pass) {
                continue;
            }
            let i = order
                .iter()
                .position(|c| *c == log.command)
                .map_or(0, |i| i + 1);
            let LogAt::File(p) = &log.at else {
                s.push_str(&format!(
                    "- command {i}, try {}: its log is not in notes/\n",
                    log.try_no
                ));
                continue;
            };
            let Some(name) = p.file_name().map(PathBuf::from) else {
                continue;
            };
            let (root, dir, n) = (self.private().root.clone(), notes.clone(), name.clone());
            let scanner = self.scanner.clone();
            let tail = blocking(move || -> Option<String> {
                use std::io::Read;
                let mut f = task_fs::open_read(&root, &dir, &n).ok()?;
                let mut buf = Vec::new();
                f.read_to_end(&mut buf).ok()?;
                // The retry's prompt is not redacted again, so the tail is redacted here,
                // at its source, before it is cut (Ruling S10).
                let buf = crate::redact::bytes(&scanner, &buf);
                let text = String::from_utf8_lossy(&buf);
                let skip = text.chars().count().saturating_sub(LOG_TAIL_CHARS);
                Some(text.chars().skip(skip).collect())
            })
            .await
            .flatten()
            .unwrap_or_default();
            s.push_str(&format!(
                "- command {i} (`{}`), try {}: its log is notes/{}; it ends:\n```\n{}\n```\n",
                log.command,
                log.try_no,
                name.display(),
                tail.trim_end()
            ));
        }
        s
    }

    /// Writes `notes/retry-<attempt>.md` for task `id`, which has just been sent back to
    /// Running, with `failure`, the lead's `hints` and the path of the previous session's
    /// transcript, copied into `notes/` (Rulings 71 and 83). Returns the note for the new
    /// session's brief, which holds the same text.
    pub(crate) async fn retry_note(&self, id: TaskId, failure: &str, hints: &[String]) -> String {
        let Some((dir, attempt, session)) = lock(&self.state)
            .tasks
            .get(&id)
            .map(|t| (t.dir.clone(), t.counters.attempt, t.session))
        else {
            return String::new();
        };
        if self.is_scout(id) {
            return format!("Start a new live check. {failure}\n{}", hints.join("\n"));
        }
        let notes = dir.join("notes");
        let transcript = match session {
            Some(sid) => {
                let name = format!("transcript-{attempt}.jsonl");
                let (root, d, n, src, scanner) = (
                    self.private().root.clone(),
                    notes.clone(),
                    name.clone(),
                    self.store.log_path(&sid),
                    self.scanner.clone(),
                );
                // Redacted as it is copied: the log keeps the prompt and the model's output
                // as they were (Ruling S10).
                let copied = blocking(move || -> std::io::Result<()> {
                    let src = std::io::BufReader::new(std::fs::File::open(src)?);
                    let mut bytes = Vec::new();
                    crate::redact::transcript(&scanner, src, &mut bytes)?;
                    task_fs::write_new(&root, &d, Path::new(&n), &bytes)
                })
                .await
                .is_some_and(|r| r.is_ok());
                copied.then_some(name)
            }
            None => None,
        };
        let mut body = format!(
            "# Retry {attempt}\n\nAttempt {attempt} did not finish the task. Attempt {} starts \
             from its work in your checkout, in a fresh context.\n\n## What failed\n\n{}\n",
            attempt + 1,
            failure.trim_end()
        );
        if !hints.is_empty() {
            body.push_str("\n## The lead's hints\n\n");
            for h in hints {
                body.push_str(&format!("- {h}\n"));
            }
        }
        body.push_str("\n## The previous attempt\n\n");
        match &transcript {
            Some(n) => body.push_str(&format!(
                "Its transcript is notes/{n}, one JSON record per line.\n"
            )),
            None => body.push_str("Its transcript could not be copied.\n"),
        }
        let file = format!("retry-{attempt}.md");
        let (root, d, f, b) = (
            self.private().root.clone(),
            notes.clone(),
            file.clone(),
            body.clone(),
        );
        // A planted file refuses the write (Ruling 71); the note still reaches the sidekick
        // in its brief.
        let written = blocking(move || task_fs::write_new(&root, &d, Path::new(&f), b.as_bytes()))
            .await
            .is_some_and(|r| r.is_ok());
        let at = if written {
            format!(", and is in notes/{file} ({})", notes.join(&file).display())
        } else {
            String::new()
        };
        format!(
            "This is attempt {}. What went wrong before follows{at}.\n\n{body}",
            attempt + 1
        )
    }

    // ---- supersede and retract ----

    /// Applies `Superseded` to the live tasks of `step` after plan entry `at`, a supersede
    /// or a retract (`what`) (Rulings 8 and 52): Queued and Running tasks are Cancelled, and
    /// Gates, Review and Merge queue tasks go to Lead decision with an event, except a
    /// Merge queue task the lead kept after that entry. The machine has no Superseded row
    /// for Setup, which is cancelled instead, nor for Lead decision, Takeover, Takeover
    /// gates, Citation check, Waiting and Parked, which keep their own path. A retract
    /// cancels Lead decision, Waiting and Parked tasks too, so a retracted step spends
    /// nothing more (ruling m2), and Citation check, so its findings never reach the lead
    /// (Task 14). Returns the cancelled tasks, whose processes the caller stops, and the
    /// tasks left in their state, as `t<n> (<state>)`; a supersede names those in an event
    /// of its own, since the lead may keep their results.
    pub(crate) fn supersede_locked(
        &self,
        st: &mut State,
        step: StepId,
        at: usize,
        retract: bool,
    ) -> (Vec<TaskId>, Vec<String>) {
        let what = if retract { "retracted" } else { "superseded" };
        let on_step: Vec<(TaskId, TaskState, Option<usize>)> = st
            .tasks
            .values()
            .filter(|t| t.step == step && !t.unreconciled)
            .map(|t| (t.id, t.state, t.kept_at))
            .collect();
        let mut stop = Vec::new();
        for (id, from, kept) in on_step {
            if retract && from == TaskState::Delivered && st.tasks[&id].scout() {
                let _ = self.withdraw_scout(st, id);
            }
            let ev = match from {
                TaskState::Queued | TaskState::Running | TaskState::Gates | TaskState::Review => {
                    Event::Superseded
                }
                TaskState::MergeQueue if kept.is_some_and(|k| k > at) => continue,
                // A merge past its `MergeIntent` finishes (Task 17).
                TaskState::MergeQueue if st.queue.merging == Some(id) && st.queue.committing => {
                    continue;
                }
                TaskState::MergeQueue => Event::Superseded,
                TaskState::Setup => Event::Cancel,
                // A retracted step's findings must not reach the lead (Task 14).
                // A retracted step is not finished by a takeover either (Task 15).
                TaskState::LeadDecision
                | TaskState::Waiting
                | TaskState::Parked
                | TaskState::CitationCheck
                | TaskState::Takeover
                | TaskState::TakeoverGates
                    if retract =>
                {
                    Event::Cancel
                }
                _ => continue,
            };
            match self.move_locked(st, id, ev) {
                Ok(TaskState::Cancelled) => stop.push(id),
                Ok(TaskState::LeadDecision) => {
                    let actions = st
                        .tasks
                        .get(&id)
                        .map(|t| valid_actions(self, st, t))
                        .unwrap_or_default();
                    let text = format!(
                        "<fusor_event kind=\"task\" task=\"{id}\" state=\"lead_decision\">\nstep \
                         {step} was {what}, so {id} left {} for your decision. TaskReview \
                         actions: {}\n</fusor_event>",
                        events::state_name(from),
                        actions.join(", ")
                    );
                    self.queue(st, LeadEvent::runtime(text));
                }
                _ => {}
            }
        }
        let left: Vec<String> = st
            .tasks
            .values()
            .filter(|t| t.step == step && !t.state.is_terminal() && !stop.contains(&t.id))
            .filter(|t| {
                t.cx.entered_by != Some(Event::Superseded) || t.state != TaskState::LeadDecision
            })
            .map(|t| format!("{} ({})", t.id, events::state_name(t.state)))
            .collect();
        if !retract && !left.is_empty() {
            let text = format!(
                "<fusor_event kind=\"superseded\" step=\"{step}\">\nstep {step} was superseded; \
                 these tasks on it keep their state: {}\n</fusor_event>",
                left.join(", ")
            );
            self.queue(st, LeadEvent::runtime(text));
        }
        (stop, left)
    }
}

/// Whether decision `d` can start a new driver on its task: an answer or a raise without a
/// paused session, a reject's retry, or Takeover gates.
fn starts_driver(d: &Decision) -> bool {
    matches!(
        d,
        Decision::Answer { .. }
            | Decision::RaiseBudget
            | Decision::Reject { .. }
            | Decision::FinishTakeover
    )
}

/// Whether task `t`'s driver is still working on it with no session paused for the lead:
/// a superseded task whose gate run is finishing.
pub(crate) fn in_flight(t: &crate::task::Task) -> bool {
    t.busy && !t.waiting
}

/// Why a takeover that an earlier version allowed after a failed setup cannot finish.
pub(crate) const NOT_SET_UP: &str = "Its checkout was never set up, so files could be missing \
    from it; copy out any edits you need, then give_up and start the step again";

/// The error for `action` on `task` in `state`, naming the valid actions.
fn not_valid(action: &str, task: TaskId, state: TaskState, valid: &[&str]) -> String {
    format!(
        "TaskReview {action} is not valid for {task} in {}; valid actions: {}",
        events::state_name(state),
        if valid.is_empty() {
            "none".into()
        } else {
            valid.join(", ")
        }
    )
}
