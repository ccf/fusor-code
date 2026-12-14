//! Recovery of a delegated session after reconcile and the lead's reopen.

use std::collections::BTreeMap;
use std::sync::Arc;

use fusor_agent::Inbox;
use fusor_git::task_fs::create_private_dir;
use fusor_protocol::LogEvent;
use fusor_protocol::journal::{BranchState, JournalEntry as J, RecordedAnswer};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{
    CheckOutcome, ClaimedStatus, Flag, GitSha, SidekickReport, TaskId, TaskState as S,
    parse_model_input,
};
use fusor_store::JournalRecord;
use fusor_tools::reap::TaskMark;

use super::{Next, State, Supervisor, SupervisorDeps, SupervisorError, lock};
use crate::admit::kind_name;
use crate::machine::{self, Event};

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

    /// Why a task remains parked, as recorded by the run that parked it.
    pub fn parked_reason(&self, task: TaskId) -> Option<String> {
        let st = lock(&self.state);
        if st.tasks.get(&task)?.state != S::Parked {
            return None;
        }
        st.parked_reasons.get(&task).cloned()
    }
}

/// The original base and branch also govern landings after a restart.
pub(super) fn original(
    deps: &SupervisorDeps,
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
    if deps
        .harness
        .resolve(&integration_ref)
        .map_err(SupervisorError::Git)?
        .is_none()
    {
        return Err(SupervisorError::Resume(
            "the integration branch is missing".into(),
        ));
    }
    let tree = deps
        .harness
        .resolve(&format!("{base}^{{tree}}"))
        .map_err(SupervisorError::Git)?
        .ok_or_else(|| SupervisorError::Resume(format!("missing session base {base}")))?;
    Ok((integration_ref, branch, base, tree))
}

impl Supervisor {
    /// Fold first. No driver, queue entry or fresh sidekick may run against a
    /// half-restored plan or an empty set of landings.
    pub(super) fn restore(
        self: &Arc<Self>,
        journal: &[JournalRecord],
    ) -> Result<(), SupervisorError> {
        self.landings
            .restore(journal)
            .map_err(|e| SupervisorError::Resume(e.to_string()))?;
        let mut st = lock(&self.state);
        // A snapshot may have been taken for a landing without a Snapshot record.
        st.next_snapshot = self
            .harness
            .for_each_ref(&format!("refs/fusor/snapshot/{}/", self.session))
            .map_err(SupervisorError::Git)?
            .iter()
            .filter_map(|(name, _)| name.rsplit('/').next()?.parse::<u32>().ok())
            .max()
            .unwrap_or(1)
            + 1;
        let active = self.fold(&mut st, journal)?;
        let mut drivers = Vec::new();
        for id in active {
            let state = st.tasks[&id].state;
            let state = if matches!(state, S::Parked | S::Waiting | S::Running) {
                self.move_locked(&mut st, id, Event::Restart)
                    .map_err(|e| SupervisorError::Resume(self.move_error(&st, id, "restart", e)))?
            } else {
                state
            };
            match state {
                S::MergeQueue => self.enqueue_locked(&mut st, id),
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
        for (id, state) in drivers {
            let sup = self.clone();
            self.spawn_driver(id, 0, async move { sup.resume_driver(id, state).await });
        }
        Ok(())
    }

    /// Read the existing records without writing new ones. Reopen the marks of
    /// all the tasks that can continue before charging any of their restarts.
    fn fold(
        &self,
        st: &mut State,
        journal: &[JournalRecord],
    ) -> Result<Vec<TaskId>, SupervisorError> {
        let mut marks = BTreeMap::new();
        let mut spend = BTreeMap::new();
        for r in journal {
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
                } => st.synced = (commit.clone(), synced_tree.clone()),
                J::GateRun { n, .. } => st.next_gate = st.next_gate.max(n + 1),
                J::TaskClaimed {
                    task,
                    envelope,
                    brief,
                } => {
                    self.insert_claim(st, envelope.clone(), brief.clone(), None);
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
                } => {
                    moved(st, *task, *from, *to, event, *attempt);
                }
                J::Parked { task, reason } => {
                    st.parked_reasons.insert(*task, reason.clone());
                }
                J::SupervisorStopped { reason } => st.last_stop_reason = Some(reason.clone()),
                J::StepSpend { step, usd } => {
                    spend.insert(*step, *usd);
                }
                J::TaskResult { task, result } => {
                    if let Some(t) = st.tasks.get_mut(task) {
                        t.delivered = true;
                        t.head.clone_from(&result.head_sha);
                        t.head_flags.clone_from(&result.flags);
                        t.flags.clone_from(&result.flags);
                        t.checks.clone_from(&result.checks);
                        t.reviewed = result
                            .head_sha
                            .clone()
                            .map(|head| (result.base_sha.clone(), head));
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
                J::Merged { task, commit } => {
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
        // StepSpend is cumulative. Launch has already charged the lead and all its
        // children to the session, so cancel the parent charge when seeding a step.
        for (step, usd) in spend {
            if let Some(s) = st.steps.get(&step) {
                s.meter.charge(usd);
                self.session_meter.charge(-usd);
            }
        }
        // Keep references to previous attempts for retry notes and takeovers. A
        // restarted sidekick still starts a fresh conversation on the kept checkout.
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
                    t.sessions.push(session);
                    t.session = Some(session);
                }
            }
        }
        let mut active = Vec::new();
        for (&id, task) in &mut st.tasks {
            let state = task.state;
            if state.is_terminal()
                || (state == S::Parked
                    && !matches!(
                        st.parked_reasons.get(&id).map(String::as_str),
                        Some("orphaned" | "user_quit")
                    ))
            {
                continue;
            }
            let name = format!("{}/{id}", self.session);
            if let Some(&(identity, born)) = marks.get(name.as_str()) {
                let mark = TaskMark::open(&self.root, &task.dir, &name, identity, born)
                    .map_err(SupervisorError::Io)?;
                task.mark = mark.map(Arc::new);
            }
            active.push(id);
        }
        Ok(active)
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
                    && let Err(e) =
                        create_private_dir(&self.root, &self.session_dir, &id.to_string())
                {
                    if let Ok(state) = self.move_task(id, Event::Cancel) {
                        self.failure_event(id, state, "could not be set up", &e.to_string());
                    }
                    return;
                }
                if dir.join("work").is_dir() && lock(&self.state).tasks[&id].mark.is_some() {
                    if state == S::Setup && self.move_task(id, Event::SetupDone).is_err() {
                        return;
                    }
                    self.run_loop(id, String::new(), true).await;
                } else {
                    self.drive(id).await;
                }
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
