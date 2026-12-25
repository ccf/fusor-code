//! Recovery of a delegated session after reconcile and the lead's reopen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fusor_agent::Inbox;
use fusor_git::task_fs::create_private_dir;
use fusor_protocol::journal::{BranchState, JournalEntry as J, RecordedAnswer};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{
    CheckOutcome, ClaimedStatus, Flag, GitSha, SidekickReport, StepId, TaskId, TaskState as S,
    parse_model_input,
};
use fusor_protocol::{LogEvent, Usage};
use fusor_store::JournalRecord;
use fusor_tools::reap::TaskMark;
use rust_decimal::Decimal;

use super::{MoveError, Next, State, Supervisor, SupervisorDeps, SupervisorError, lock};
use crate::admit::kind_name;
use crate::machine::{self, Event};

#[path = "resume/setup.rs"]
mod setup;

/// A step has one clock even when split siblings work concurrently. Open an
/// interval on the first entry and close it on the last exit.
#[derive(Default)]
struct Intervals {
    active: usize,
    elapsed: Duration,
    since: Option<SystemTime>,
    // Lead billing still needs the original wall-time spans, including
    // attempts logged after the last supervisor journal entry.
    spans: Vec<(SystemTime, Option<SystemTime>)>,
}

impl Intervals {
    fn moved(&mut self, was: bool, now: bool, at: SystemTime, measured: Option<Duration>) {
        // The live clock already accounts for approvals, slot waits and
        // overlapping siblings. Estimate only the stretch after its last reading.
        if was && let Some(elapsed) = measured {
            self.elapsed = elapsed;
            self.since = Some(at);
        }
        if was == now {
            return;
        }
        if now {
            if self.active == 0 {
                self.since = Some(at);
                self.spans.push((at, None));
            }
            self.active += 1;
        } else {
            self.active -= 1;
            if self.active == 0
                && let Some(last) = self.spans.last_mut()
            {
                last.1 = Some(at);
                self.stop(at);
            }
        }
    }

    fn stop(&mut self, at: SystemTime) {
        if let Some(start) = self.since.take() {
            self.elapsed += at.duration_since(start).unwrap_or_default();
        }
    }

    fn contains(&self, at: SystemTime) -> bool {
        self.spans
            .iter()
            .any(|&(start, end)| start <= at && end.is_none_or(|t| at <= t))
    }
}

impl Supervisor {
    /// Reopens delegation on the lead's existing integration branch. The caller runs
    /// reconcile before reopening the lead and reads the journal under its lock.
    pub async fn resume(
        deps: SupervisorDeps,
        journal: &[JournalRecord],
    ) -> Result<(Arc<Supervisor>, Arc<dyn Inbox>), SupervisorError> {
        Self::open(deps, Some(journal)).await
    }

    /// The last stop in the reopened journal, separate from a journal failure in
    /// this run. An interrupt does not disable the next run's delegation.
    pub fn last_stop_reason(&self) -> Option<String> {
        lock(&self.state).last_stop_reason.clone()
    }

    /// Why a task remains parked, including a failed restart on this resume.
    pub fn parked_reason(&self, task: TaskId) -> Option<String> {
        let st = lock(&self.state);
        if st.tasks.get(&task)?.state != S::Parked {
            return None;
        }
        st.parked_reasons.get(&task).cloned()
    }

    /// A task left in the journal for reconcile, listed but not run.
    pub fn unreconciled(&self, task: TaskId) -> bool {
        lock(&self.state)
            .tasks
            .get(&task)
            .is_some_and(|t| t.unreconciled)
    }
}

/// The original base and branch also govern landings after a restart.
pub(super) fn original(
    harness: &fusor_git::HarnessRepo,
    journal: &[JournalRecord],
) -> Result<(String, BranchState, GitSha, GitSha), SupervisorError> {
    let (integration_ref, branch, base) = journal
        .iter()
        .find_map(|r| match &r.entry {
            J::SessionInit {
                integration_ref,
                branch,
                base,
                ..
            } => Some((integration_ref.clone(), branch.clone(), base.clone())),
            _ => None,
        })
        .ok_or_else(|| SupervisorError::Resume("the journal has no session start".into()))?;
    if harness
        .resolve(&integration_ref)
        .map_err(SupervisorError::Git)?
        .is_none()
    {
        return Err(SupervisorError::Resume(
            "the integration branch is missing".into(),
        ));
    }
    let tree = harness
        .resolve(&format!("{base}^{{tree}}"))
        .map_err(SupervisorError::Git)?
        .ok_or_else(|| SupervisorError::Resume(format!("missing session base {base}")))?;
    Ok((integration_ref, branch, base, tree))
}

impl Supervisor {
    /// Fold first. No driver, queue entry or fresh sidekick may run against a
    /// half-restored plan or an empty set of landings.
    pub(super) async fn restore(
        self: &Arc<Self>,
        journal: &[JournalRecord],
    ) -> Result<(), SupervisorError> {
        let retired = match self.private.get() {
            Some(copy) => {
                let owner = self.clone();
                super::blocking(move || owner.release_stranded_previews()).await;
                crate::reconcile::retired_copies(
                    journal.iter().map(|r| &r.entry),
                    &copy.user,
                    &copy.harness,
                    &self.paths,
                    &self.session,
                    self.limits.capture,
                    self.snapshot_progress(),
                )
                .await
            }
            None => BTreeSet::new(),
        };
        if !retired.is_empty() {
            self.copy_unavailable(
                "An earlier copy could not be verified. Its tasks remain stopped.",
            );
        }
        let mut st = lock(&self.state);
        if journal
            .iter()
            .any(|r| matches!(r.entry, J::SessionInit { .. }))
        {
            self.landings
                .restore(journal)
                .map_err(|e| SupervisorError::Resume(e.to_string()))?;
        }
        if let Some(copy) = self.private.get() {
            // A snapshot may have been taken for a landing without a Snapshot record.
            st.next_snapshot = copy
                .harness
                .for_each_ref(&format!("refs/fusor/snapshot/{}/", self.session))
                .map_err(SupervisorError::Git)?
                .iter()
                .filter_map(|(name, _)| name.rsplit('/').next()?.parse::<u32>().ok())
                .max()
                .unwrap_or(1)
                + 1;
        }
        let active = self.fold(&mut st, journal, &retired)?;
        // Make the same repairs as a solo reopen. Fold each durable correction
        // into the task panel and tell the lead before starting any drivers.
        for entry in crate::reconcile::scout_repairs(journal) {
            self.append(&mut st, &entry)
                .map_err(|e| SupervisorError::Resume(e.message()))?;
            match entry {
                J::TaskMoved {
                    task,
                    from,
                    to,
                    event,
                    attempt,
                    ..
                } => {
                    moved(&mut st, task, from, to, &event, attempt);
                }
                J::ScoutChecked { task, .. } => self.notify_withdrawal(&mut st, task),
                _ => unreachable!("only scout moves and withdrawals are repaired"),
            }
        }
        let mut drivers = Vec::new();
        let mut decisions = Vec::new();
        for id in active {
            // A Restart into MergeQueue already enqueues through move_locked.
            if st.tasks[&id].state == S::MergeQueue {
                self.enqueue_locked(&mut st, id);
                continue;
            }
            let state = match self.move_locked(&mut st, id, Event::Restart) {
                Ok(state) => state,
                // A failed journal stops the entire supervisor (Ruling 63).
                Err(MoveError::Stopped(e)) => return Err(SupervisorError::Resume(e.message())),
                Err(e) => {
                    let reason = match e {
                        MoveError::Invalid(i) if i.why == machine::Why::NoSavedState => {
                            "restart failed because the task has no valid saved state".into()
                        }
                        _ => self.move_error(&st, id, "restart", e),
                    };
                    st.parked_reasons.insert(id, reason);
                    continue;
                }
            };
            // A parked task may have passed gates without ever publishing
            // its result. Recover that exact redacted packet, not a recapture.
            if matches!(state, S::Review | S::LeadDecision)
                && let Some(pending) = journal.iter().rev().find_map(|r| match &r.entry {
                    J::CriticPending {
                        task,
                        attempt,
                        result,
                        ..
                    } if *task == id
                        && *attempt == st.tasks[&id].counters.attempt
                        && result.head_sha == st.tasks[&id].head =>
                    {
                        Some(&r.entry)
                    }
                    _ => None,
                })
                && (!st.tasks[&id].delivered
                    || self.critic.as_ref().is_some_and(|c| {
                        c.client().is_some()
                            && c.rounds.has_advice(fusor_protocol::critic::Work::Task(id))
                    }))
            {
                let pending = pending.clone();
                st.tasks.get_mut(&id).unwrap().busy = true;
                let sup = self.clone();
                self.spawn_driver(
                    id,
                    0,
                    async move { sup.restore_pending(state, pending).await },
                );
                continue;
            }
            match state {
                S::LeadDecision => decisions.push(id),
                S::Queued
                | S::Setup
                | S::Running
                | S::Gates
                | S::CitationCheck
                | S::TakeoverGates => {
                    if let Some(task) = st.tasks.get_mut(&id) {
                        task.busy = true;
                        drivers.push((id, state));
                    }
                }
                _ => {}
            }
        }
        for step in st.steps.keys().copied().collect::<Vec<_>>() {
            Self::sync_clock(&st, step);
            self.sync_takeover(&mut st, step);
        }
        self.sync_write_roots(&st);
        drop(st);
        for id in decisions {
            self.decision_after_restart(id);
        }
        for (id, state) in drivers {
            let sup = self.clone();
            self.spawn_driver(id, 0, async move { sup.resume_driver(id, state).await });
        }
        Ok(())
    }

    pub(super) fn decision_after_restart(&self, id: TaskId) {
        let saved = {
            let st = lock(&self.state);
            let task = &st.tasks[&id];
            // Restoring a critic report can take long enough for a cancel.
            if task.state != S::LeadDecision {
                return;
            }
            task.cx.saved
        };
        let reason = if saved == Some(S::Running) {
            "The retry for this attempt has already been used."
        } else {
            "The task was waiting for a lead decision when it was parked."
        };
        self.failure_event(
            id,
            S::LeadDecision,
            "needs a decision after restart",
            reason,
        );
    }

    /// Read the existing records without writing new ones. Reopen the marks of
    /// all the tasks that can continue before charging any of their restarts.
    fn fold(
        &self,
        st: &mut State,
        journal: &[JournalRecord],
        retired: &BTreeSet<TaskId>,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        let mut marks = BTreeMap::new();
        let mut spend = BTreeMap::new();
        let mut unsettled = BTreeSet::new();
        let mut splitting = BTreeSet::new();
        let mut running = BTreeMap::<StepId, Intervals>::new();
        let mut takeovers = BTreeMap::<StepId, Intervals>::new();
        let mut last_live = None;
        for (i, r) in journal.iter().enumerate() {
            let at = r.ts.into();
            // Older journals have no boundary. Ignore possible cleanup writes
            // before the first synthetic move, then stop all siblings together.
            let cutoff = match &r.entry {
                J::ReconcileStarted => journal[..i].last().map(|r| r.ts.into()),
                J::TaskMoved { event, .. }
                    if event == "Orphaned" || event.starts_with("Reconcile(") =>
                {
                    last_live
                }
                J::Reconciled { report } if report.starts_with(crate::reconcile::RECONCILE) => {
                    last_live
                }
                J::ProcessLeftover { .. }
                | J::LandingIntent { .. }
                | J::Landed { .. }
                | J::LandingHeld { .. }
                | J::LandingReverted { .. }
                | J::RevertAbandoned { .. } => None,
                J::Parked { reason, .. } if reason == "orphaned" => None,
                _ => {
                    last_live = Some(at);
                    None
                }
            };
            if let Some(end) = cutoff {
                for clock in running.values_mut().chain(takeovers.values_mut()) {
                    clock.stop(end);
                }
                last_live = None;
            }
            match &r.entry {
                J::Plan { entry } => {
                    if let PlanEntry::Add { step, .. } = entry {
                        st.next_step = st.next_step.max(step.0 + 1);
                    }
                    st.plan.push(entry.clone());
                }
                J::HumanMessage { text } => st.human.push(text.clone()),
                J::Snapshot {
                    commit,
                    synced_tree,
                    ..
                } => st.synced = Some((commit.clone(), synced_tree.clone())),
                J::GateRun { n, .. } => st.next_gate = st.next_gate.max(n + 1),
                J::TaskClaimed {
                    task,
                    envelope,
                    brief,
                    role,
                } => {
                    if envelope.base_sha.is_none()
                        && brief.kind != fusor_protocol::task::TaskKind::Query
                    {
                        return Err(SupervisorError::Resume(format!(
                            "missing private base for {task}"
                        )));
                    }
                    // Split writes the children's shares into their briefs and
                    // claims them all before the next move on the step.
                    let share = splitting
                        .contains(&envelope.plan_ref.step)
                        .then(|| Decimal::new(i64::from(brief.budget.usd_cents), 2));
                    self.insert_claim(st, envelope.clone(), brief.clone(), role.clone(), share);
                    if let Some(t) = st.tasks.get_mut(task) {
                        t.claimed_at = r.ts.into();
                        t.busy = false;
                    }
                }
                J::MarkCreated {
                    mark,
                    dev,
                    ino,
                    born,
                    ..
                } => {
                    marks.insert(mark.as_str(), ((*dev, *ino), *born));
                }
                J::TaskMoved {
                    task,
                    from,
                    to,
                    event,
                    attempt,
                    elapsed,
                } => {
                    // Reconcile checked that the tip didn't take this intent
                    // before it could park the merge for approval.
                    if event == "Reconcile(exec_config)" {
                        unsettled.remove(task);
                    }
                    if let Some(t) = st.tasks.get(task) {
                        let work = |s| matches!(s, S::Running | S::Gates);
                        let takeover = |s| matches!(s, S::Takeover | S::TakeoverGates);
                        running.entry(t.step).or_default().moved(
                            work(t.state),
                            work(*to),
                            at,
                            *elapsed,
                        );
                        if takeover(t.state) || takeover(*to) {
                            takeovers.entry(t.step).or_default().moved(
                                takeover(t.state),
                                takeover(*to),
                                at,
                                *elapsed,
                            );
                        }
                        if event == "Split" {
                            splitting.insert(t.step);
                        } else {
                            splitting.remove(&t.step);
                        }
                    }
                    moved(st, *task, *from, *to, event, *attempt);
                }
                J::Parked { task, reason } => {
                    st.parked_reasons.insert(*task, reason.clone());
                }
                J::SupervisorStopped { reason } => st.last_stop_reason = Some(reason.clone()),
                J::TakeoverReview {
                    step,
                    elapsed,
                    paused,
                } => {
                    if let Some(clock) = takeovers.get_mut(step) {
                        clock.elapsed = *elapsed;
                        clock.since = (!paused && clock.active != 0).then_some(at);
                    }
                }
                J::StepSpend { step, usd } => {
                    spend.insert(*step, *usd);
                }
                J::StepRaised { step, usd, secs } => Self::apply_raise(st, *step, *usd, *secs),
                J::CriticPending { task, result, .. } | J::TaskResult { task, result } => {
                    if let Some(t) = st.tasks.get_mut(task) {
                        t.delivered = matches!(r.entry, J::TaskResult { .. });
                        t.finding_count = result.report.findings.len();
                        t.head.clone_from(&result.head_sha);
                        t.head_flags.clone_from(&result.flags);
                        t.flags.clone_from(&result.flags);
                        t.checks.clone_from(&result.checks);
                        t.reviewed = result.base_sha.clone().zip(result.head_sha.clone());
                    }
                }
                J::GateOverride { task, checks, .. } => {
                    if let Some(t) = st.tasks.get_mut(task) {
                        let names = checks
                            .iter()
                            .filter(|(_, o)| **o != CheckOutcome::Pass)
                            .map(|(name, _)| name.clone())
                            .collect();
                        t.overridden = Some((t.counters.attempt, names));
                        if !t.flags.contains(&Flag::GateOverride) {
                            t.flags.push(Flag::GateOverride);
                        }
                    }
                }
                J::Approval {
                    task: Some(task),
                    exec_key: Some(key),
                    answer,
                    ..
                } => {
                    st.queue.answers.push(crate::queue::KeyedAnswer {
                        task: *task,
                        key: key.clone(),
                        yes: !matches!(answer.answer, RecordedAnswer::No { .. }),
                    });
                }
                J::MergeIntent { task, .. } => {
                    unsettled.insert(*task);
                }
                J::Merged { task, commit } => {
                    unsettled.remove(task);
                    if let Some(t) = st.tasks.get(task) {
                        let record = crate::queue::MergeRecord {
                            step: t.step,
                            commit: commit.clone(),
                            acceptance: t.brief.acceptance.clone(),
                        };
                        st.queue.merges.push(record);
                    }
                }
                _ => {}
            }
        }
        // Only the child logs attribute spend to a task. Keep every session for
        // retry notes and takeovers, and count its known costs against the share.
        if !st.tasks.is_empty() {
            let list = self
                .store
                .sessions()
                .map_err(|e| SupervisorError::Resume(e.to_string()))?;
            for (session, meta) in list.sessions {
                if let Some(parent) = meta.parent
                    && parent.session == self.session
                    && let Some(t) = st.tasks.get_mut(&parent.task)
                {
                    t.record_session(session, meta.model);
                    if let Ok(log) = self.store.read_log(&session) {
                        if fusor_agent::has_plan_records(&log) {
                            t.share.mark_plan();
                        }
                        // Unlike billed_costs, token counts include plan requests.
                        let mut usage: Option<Usage> = None;
                        for record in &log {
                            match &record.event {
                                LogEvent::ModelTurn { usage: u, .. }
                                | LogEvent::ProviderError { usage: Some(u), .. } => {
                                    usage.get_or_insert_default().add(u);
                                }
                                _ => {}
                            }
                        }
                        t.share.charge_with_usage(
                            fusor_agent::billed_costs(&log, &self.prices)
                                .flatten()
                                .sum(),
                            usage.as_ref(),
                        );
                    }
                }
            }
        }
        // Share charges flow up to the step, including runs that crashed before
        // StepSpend. The cumulative checkpoint may cover costs missing from logs.
        for (step, s) in &st.steps {
            if let Some(usd) = spend.get(step) {
                s.meter.charge((*usd - s.meter.spent()).max(Decimal::ZERO));
            }
            // Launch already counted the children against the session ceiling.
            self.session_meter.charge(-s.meter.spent());
        }
        // If recovery never wrote a move, the journal itself bounds open clocks.
        if let Some(last) = journal.last() {
            for clock in running.values_mut().chain(takeovers.values_mut()) {
                clock.stop(last.ts.into());
            }
        }
        for (step, work) in running {
            st.steps[&step].clock.add_elapsed(work.elapsed);
        }
        if !takeovers.is_empty() {
            let log = self
                .store
                .read_log(self.lead.id())
                .map_err(|e| SupervisorError::Resume(e.to_string()))?;
            let seen = self.lead_spent();
            for (step, periods) in takeovers {
                let mut meter = self.takeover_meter(st.steps[&step].budget, seen);
                meter.clock.add_elapsed(periods.elapsed);
                // Each concurrent takeover pays the lead's usage in full.
                // An unpriced billed attempt cannot safely leave budget free.
                meter.spent = fusor_agent::billed_attempts(&log, &self.prices)
                    .filter(|(r, _)| periods.contains(r.ts.into()))
                    .map(|(_, cost)| cost)
                    .sum::<Option<Decimal>>()
                    .unwrap_or(meter.limit);
                if let Some(s) = st.steps.get_mut(&step) {
                    s.takeover = Some(meter);
                }
            }
        }
        let mut active = Vec::new();
        for (&id, task) in &mut st.tasks {
            // Only reconcile can settle an intent or confirm that an orphan's
            // processes are gone. Leave all other live states as it found them.
            // Live commands are never replayed, even from a parked scout.
            if task.state.is_terminal() || task.scout() {
                continue;
            }
            if self.private.get().is_none() || retired.contains(&id) {
                // Missing or retired history must never start a private driver on a new base.
                task.unreconciled = true;
                continue;
            }
            let entering_queue = match task.state {
                S::Parked => {
                    match st.parked_reasons.get(&id).map(String::as_str) {
                        Some("orphaned" | "user_quit") => {}
                        // Reconcile has no approver. Only restart an exec_config
                        // hold for a person who said yes before. The live queue
                        // asks about whatever that yes does not cover.
                        Some("exec_config")
                            if self.attended
                                && task.cx.saved == Some(S::MergeQueue)
                                && self.needs_merge_confirmation(task, &st.queue) => {}
                        _ => continue,
                    }
                    task.cx.saved == Some(S::MergeQueue)
                }
                S::MergeQueue => true,
                _ => {
                    task.unreconciled = true;
                    continue;
                }
            };
            if entering_queue && unsettled.contains(&id) {
                task.unreconciled = true;
                continue;
            }
            let name = format!("{}/{id}", self.session);
            if let Some(&(identity, born)) = marks.get(name.as_str()) {
                let mark = TaskMark::open(&self.private().root, &task.dir, &name, identity, born)
                    .map_err(SupervisorError::Io)?;
                task.mark = mark.map(Arc::new);
            }
            active.push(id);
        }
        Ok(active)
    }

    fn needs_merge_confirmation(
        &self,
        task: &crate::task::Task,
        queue: &crate::queue::QueueState,
    ) -> bool {
        use crate::flags::{ExecFiles, needs_merge_approval};

        let Some((from, head)) = &task.reviewed else {
            return false;
        };
        let copy = self.private();
        let Ok((flags, changes)) = crate::queue::flags_between(
            &copy.harness,
            &copy.user,
            from,
            head,
            &task.brief,
            task.flags.clone(),
            &self.limits,
        ) else {
            return false;
        };
        let paths = needs_merge_approval(&flags);
        !paths.is_empty() && queue.said_yes(task.id, &ExecFiles::new(&paths, &changes))
    }

    /// A sidekick that reached Gates or CitationCheck has already finished. Its
    /// submitted Report is in the log, while TaskResult is written only *after*
    /// those checks. Recover that input without running any call again.
    fn submitted_report(&self, id: TaskId) -> Option<SidekickReport> {
        let session = lock(&self.state).tasks.get(&id)?.session?;
        let log = self.store.read_log(&session).ok()?;
        log.into_iter().rev().find_map(|r| match r.event {
            LogEvent::ToolCall { name, input, .. } if name == "Report" => {
                parse_model_input::<SidekickReport>(input)
                    .ok()
                    .filter(|r| r.claimed_status == ClaimedStatus::Done)
            }
            _ => None,
        })
    }

    async fn resume_driver(self: Arc<Self>, id: TaskId, state: S) {
        match state {
            S::Running => {
                self.run_loop(
                    id,
                    "Continue the task in its kept working directory.".into(),
                    false,
                )
                .await
            }
            S::Queued | S::Setup => {
                let dir = self.task_dir(id);
                if !dir.is_dir()
                    && let Err(e) = create_private_dir(
                        &self.private().root,
                        &self.private().session_dir,
                        &id.to_string(),
                    )
                {
                    if let Ok(state) = self.move_task(id, Event::Cancel) {
                        self.failure_event(id, state, "could not be set up", &e.to_string());
                    }
                    return;
                }
                self.resume_checkout(id).await;
            }
            S::Gates | S::CitationCheck => {
                let (report, mut flags) = self.prepare_report(self.submitted_report(id));
                if state == S::CitationCheck {
                    self.citation_check(id, report, flags).await;
                } else if let Next::Again(note) = self.gates(id, report, &mut flags).await {
                    self.run_loop(id, note, false).await;
                }
            }
            S::TakeoverGates => self.takeover_gates(id).await,
            _ => {}
        }
    }
}

/// The destination and attempt in the record are authoritative, even for a
/// synthetic move from reconcile, which has no row in the live machine.
fn moved(st: &mut State, id: TaskId, from: S, to: S, event: &str, attempt: u8) {
    let Some(t) = st.tasks.get_mut(&id) else {
        return;
    };
    let Some(step) = st.steps.get_mut(&t.step) else {
        return;
    };
    t.state = to;
    if t.counters.attempt != attempt {
        t.counters = machine::TaskCounters {
            attempt,
            ..Default::default()
        };
    }
    st.parked_reasons.remove(&id);
    if to == S::Parked {
        let reason = match event {
            "Orphaned" => Some("orphaned"),
            "RunLimit" => Some("run_limit"),
            _ => event
                .strip_prefix("Reconcile(")
                .and_then(|s| s.strip_suffix(')')),
        };
        if let Some(reason) = reason {
            st.parked_reasons.insert(id, reason.to_owned());
        }
    }
    if to == S::Running {
        t.delivered = false;
        t.head = None;
        t.head_flags.clear();
    }
    if matches!(to, S::Running | S::Takeover) {
        t.reviewed = None;
    }
    if to == S::Takeover {
        if !t.taken_over {
            *st.takeovers
                .entry(kind_name(t.brief.kind).to_owned())
                .or_default() += 1;
            t.taken_over = true;
        }
        if matches!(
            event,
            "TakeOver" | "TakeoverGatesFail" | "Reject" | "GatesFailed"
        ) {
            step.counters.takeovers += 1;
        }
    }
    // A restart into Running shares the per-attempt retry with a crash or
    // malformed report. Never replenish it merely by opening the session again.
    match event {
        "Crashed" | "Malformed" => t.counters.once.running = true,
        "Restart" if to == S::Running => t.counters.once.running = true,
        "SidekickChanged" => t.counters.once = Default::default(),
        "GatesFlaky" => t.counters.once.gates = true,
        "MergeFlaky" => t.counters.once.merge = true,
        "Answer"
            if matches!(
                t.cx.entered_by,
                Some(Event::SetupFailed | Event::ReportBlocked { window: true })
            ) => {}
        "Answer" | "RaiseBudget" | "Rebrief" | "Split" | "KeepSuperseded" | "GatesOverridden" => {
            step.counters.decisions += 1;
            step.counters.raised |= event == "RaiseBudget";
            if event == "KeepSuperseded" {
                t.kept_at = Some(st.plan.len());
            }
        }
        "TakeoverDone" => t.takeover_captures += 1,
        "PatchChanged" => t.delivered = false,
        _ => {}
    }
    // Only these entering events affect later machine decisions.
    let by = match event {
        "SetupFailed" => Some(Event::SetupFailed),
        "ReportBlocked { window: true }" => Some(Event::ReportBlocked { window: true }),
        "Superseded" => Some(Event::Superseded),
        "GatesFlaky" => Some(Event::GatesFlaky),
        "MergeFlaky" => Some(Event::MergeFlaky),
        "MergeGatesFailed" => Some(Event::MergeGatesFailed),
        "Hazard" => Some(Event::Hazard),
        _ => None,
    };
    t.cx.moved(from, to, by);
}
