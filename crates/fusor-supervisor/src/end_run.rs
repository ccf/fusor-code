//! The end of a run (Task 19): the `-p` end-of-run sequence of Rulings 34 and 54, and
//! [`Supervisor::end_run`], which the CLI calls once the lead's run returns.
//!
//! The sequence runs from the lead's `wait` in `-p` once nothing is live (Ruling 51):
//!
//! 1. **Sync** the lead's edits onto the integration tip (Ruling 33). A conflict is skipped and
//!    journalled as `SyncSkipped`, and never wakes the lead (Ruling 86).
//! 2. **Final gates** (Rulings 19 and 83): the acceptance commands of every task merged in the
//!    session, as one gate run at the tip with the next `<n>`, `task: None`, and its logs
//!    stored as lead blobs labelled `gate_log`. `GateRun` is journalled first, `FinalGates`
//!    after.
//! 3. **On a failure** (Ruling 54), for each of `Limits.final_gate_fix_rounds` fix rounds (one
//!    by default), a lead-owned plan step naming the failing commands, and an event that wakes
//!    the lead; when the lead ends its turn again, the sequence runs once more. A failure
//!    after the last fix round ends the run with nothing landed.
//! 4. **The `Final` landing** of the tip, which runs at once: Held `Requested` under
//!    `--land hold`, and Held on the union of the merged flags (Rulings 53 and 68). The user
//!    settles it, with `fusor land`; the lead is not woken for it. A `Final` refused because
//!    the integration range holds a commit nothing explains is journalled as
//!    `FinalRefused`, and needs the user.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use fusor_agent::{LeadEvent, TurnOutcome};
use fusor_git::task_fs::create_private_dir;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId};
use fusor_protocol::task::{CheckOutcome, GitSha, TaskId, TaskState};
use fusor_protocol::{BlobRef, ErrorClass};

use crate::gates::{
    Baseline, GateMode, GateReport, GateRun, GateSet, LogAt, LogBlobs, LogSink, run_gates,
};
use crate::landing::{LandingInfo, LandingState, RefusedFinal};
use crate::machine::Event;
use crate::supervisor::{MoveError, Supervisor, lock};

/// Why the lead's run ended, as the CLI tells [`Supervisor::end_run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// The lead finished.
    Done,
    /// The lead's session ended on the session ceiling, its wall clock or `--max-turns`
    /// (Ruling 55).
    Limit,
    /// The run was interrupted (`SIGINT` or `SIGTERM`; Ruling 64).
    Interrupted,
    /// The person quit the interactive session and chose to park what is live (Ruling
    /// T13): as `Limit`, but tasks are parked with reason `user_quit`, so a resume can tell
    /// a quit from a limit.
    Quit,
}

impl RunEnd {
    /// How the lead's run ended, from its session's outcome. A lead that did not finish (a
    /// failure, a refusal, a pause) ends as at a limit: live work is stopped, never landed
    /// unfinished.
    pub fn of(o: &TurnOutcome) -> Self {
        match o {
            TurnOutcome::Interrupted => Self::Interrupted,
            TurnOutcome::Completed { .. } | TurnOutcome::Reported { .. } => Self::Done,
            _ => Self::Limit,
        }
    }
}

/// What the run left for the user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunReport {
    /// The session started in a plain folder or on an unborn branch.
    pub private_history: bool,
    /// Tasks left Parked.
    pub parked: Vec<TaskId>,
    /// Landings left Held for any reason but Tree moved, or interrupted, or still queued.
    pub held: Vec<LandingId>,
    /// Landings left Tree moved.
    pub tree_moved: Vec<LandingId>,
    /// The final gates failed after the last fix round (the second failure, by default), or
    /// with no lead to fix them: nothing landed.
    pub final_gates_failed: bool,
    /// The supervisor stopped on a journal failure (Ruling 63): `-p` exits `FAILED`.
    pub stopped: bool,
    /// A session without a live supervisor could not check what its journal left.
    pub journal_unreadable: bool,
    /// Why the `Final` landing was refused before it was queued, when it was (Task 19).
    pub final_refused: Option<String>,
    /// Tasks left in Merge queue: an entry waiting on an approval nobody could give.
    pub queued: Vec<TaskId>,
    /// Tasks the provider paused (spend cap, credits, key, retired model), or left Waiting
    /// on a rate limit as the run ended, each with its error class.
    pub paused: Vec<(TaskId, ErrorClass)>,
    /// Plan stops in this run, even for tasks the lead later cancelled.
    pub plan_access: Option<crate::PlanStopReport>,
    /// Tasks in `paused` whose last sidekick session used the plan.
    pub plan_paused: Vec<TaskId>,
}

impl RunReport {
    /// Whether the run left something for a person: `-p` exits 7 (Rulings 34 and 55). A
    /// stopped supervisor needs one too (review m3), though `-p` exits `FAILED` for it,
    /// which the CLI checks first.
    pub fn needs_you(&self) -> bool {
        self.stopped
            || self.journal_unreadable
            || !self.parked.is_empty()
            || !self.held.is_empty()
            || !self.tree_moved.is_empty()
            || self.final_gates_failed
            || self.final_refused.is_some()
            || !self.queued.is_empty()
            || !self.paused.is_empty()
    }

    fn record_task(
        &mut self,
        id: TaskId,
        state: TaskState,
        paused: Option<&ErrorClass>,
        park_unfinished: bool,
    ) {
        if state.is_terminal() {
            return;
        }
        match state {
            TaskState::MergeQueue => self.queued.push(id),
            TaskState::Waiting if paused.is_none() => {
                // The journal records the wait, but not the provider's reset time.
                self.paused
                    .push((id, ErrorClass::RateLimited { retry_after: None }));
            }
            _ if state == TaskState::Parked || park_unfinished => self.parked.push(id),
            _ => {}
        }
        if let Some(class) = paused {
            self.paused.push((id, class.clone()));
        }
    }

    fn record_landings(&mut self, landings: &[LandingInfo]) {
        for l in landings {
            match l.state {
                LandingState::Held(HoldReason::TreeMoved { .. }) => self.tree_moved.push(l.id),
                LandingState::Held(_) | LandingState::Interrupted | LandingState::Queued => {
                    self.held.push(l.id)
                }
                LandingState::Landed | LandingState::Reverted => {}
            }
        }
    }

    /// What an ended interactive session left, using its journal and the landings
    /// folded from it by [`crate::landing::journal_landings`].
    pub fn from_journal(entries: &[JournalEntry], landings: &[LandingInfo]) -> Self {
        let mut states = BTreeMap::new();
        for entry in entries {
            match entry {
                JournalEntry::TaskClaimed { task, .. } => states.insert(*task, TaskState::Queued),
                JournalEntry::TaskMoved { task, to, .. } => states.insert(*task, *to),
                _ => continue,
            };
        }
        let mut report = Self {
            private_history: entries.iter().any(|entry| {
                matches!(
                    entry,
                    JournalEntry::SessionInit {
                        branch: fusor_protocol::journal::BranchState::Folder { .. },
                        ..
                    }
                )
            }),
            ..Self::default()
        };
        for (id, state) in states {
            // No driver is running. Treat any other unfinished task as parked
            // until the session can be reconciled.
            report.record_task(id, state, None, true);
        }
        report.record_landings(landings);
        report
    }
}

/// Where the end of the run stands, in the supervisor's state.
#[derive(Debug, Default)]
pub(crate) struct EndState {
    /// Final gate runs that failed so far.
    failures: u8,
    gates_failed: bool,
    /// Whether the sequence has finished: it never runs again.
    done: bool,
    /// The `Final` landing it queued.
    final_landing: Option<LandingId>,
    refused: Option<String>,
    /// While the `Final` landing runs: its Tree moved adds no lead step, since the user
    /// settles it (Ruling 86).
    pub landing_final: bool,
    /// The report, once `end_run` has made it: later calls return it.
    report: Option<RunReport>,
    /// Whether the interrupt's `SupervisorStopped` record is journalled.
    pub interrupt_journalled: bool,
    /// Tasks parked by this quit, in case the person switches to Cancel.
    pub quit_parked: Vec<TaskId>,
    /// `end_run` has begun: a provider-limit wait that ends now leaves its task Waiting.
    pub ending: bool,
}

/// What one pass of the sequence came to.
enum EndStep {
    /// The lead is woken with the events queued.
    NeedsLead,
    Done,
}

/// The final gates' logs, stored in the lead session as blobs labelled `gate_log`.
struct LeadLogs(Weak<Supervisor>);

impl LogBlobs for LeadLogs {
    fn store(&self, bytes: &[u8], source: &str) -> std::io::Result<BlobRef> {
        let sup = self
            .0
            .upgrade()
            .ok_or_else(|| std::io::Error::other("the supervisor is gone"))?;
        sup.store_blob(bytes, source)
            .ok_or_else(|| std::io::Error::other("storing the log in the lead session failed"))
    }
}

impl Supervisor {
    /// Runs `f` once the end of the run's final gates pass, before its Final, for tests.
    #[doc(hidden)]
    pub fn set_after_final_gates_for_tests(&self, f: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.after_final_gates) = f;
    }

    /// Ends the run once the lead's `run` has returned, and reports what it left
    /// (Rulings 34, 55 and 64). Idempotent: a later call returns the first report.
    /// A rate-limit wait stops on every exit. Its driver gets up to a minute to close
    /// the child session and journal the final step spend before the report is returned.
    ///
    /// - `Done`: in `-p`, the end-of-run sequence, if the lead's wait has not run it, with no
    ///   lead to wake (a final-gate failure ends the run with nothing landed).
    /// - `Limit`: the running sidekick is cancelled and its task Parked, Merge queue tasks
    ///   finish the queue, every other non-terminal task is Parked but a Waiting one, whose
    ///   wait stops, and in `-p` the sequence follows `--land` with no lead call.
    /// - `Quit`: as `Limit`, with reason `user_quit` (Ruling T13).
    /// - `Interrupted`: every live task is cancelled with reason `interrupted`, its processes
    ///   killed and reaped, and its driver waited for, so each sidekick session logs its end;
    ///   nothing lands.
    pub async fn end_run(self: &Arc<Self>, why: RunEnd) -> RunReport {
        // A sidekick waiting out a rate limit stops waiting; its task stays Waiting, even
        // when its timer has just fired (the driver checks `ending` under this lock).
        {
            let mut st = lock(&self.state);
            st.end.ending = true;
            self.run_end.cancel();
        }
        let _end = self.end_lock.lock().await;
        if let Some(r) = lock(&self.state).end.report.clone() {
            return r;
        }
        let stopped = lock(&self.state).stopped.is_some();
        match why {
            RunEnd::Interrupted => self.interrupt().await,
            RunEnd::Limit | RunEnd::Quit if !stopped => {
                let reason = if why == RunEnd::Quit {
                    "user_quit"
                } else {
                    "run_limit"
                };
                self.run_limit(reason).await;
                if !self.attended {
                    self.end_sequence(false).await;
                }
            }
            RunEnd::Done if !stopped && !self.attended => {
                // In `-p`, whatever is still live is parked and reported, as at a limit, so
                // the Final never lands over a run that had not finished (review m11).
                // Attended, live tasks stay as they are: Task 22 decides that exit (re-review
                // N4).
                self.run_limit("run_ended").await;
                self.end_sequence(false).await;
            }
            _ => {}
        }
        self.wait_for_drivers(why).await;
        let r = self.run_report();
        lock(&self.state).end.report = Some(r.clone());
        r
    }

    /// The person asked, while the run ends after a quit that parks, to cancel the tasks
    /// instead (Ruling T13): every live task and those parked by this quit are cancelled
    /// with reason `interrupted`, and a merge queue the end of the run waits on empties.
    pub async fn cancel_tasks(&self) {
        self.interrupt().await;
    }

    /// The lead's `wait` found nothing live in a `-p` run (Ruling 51): runs the sequence, and
    /// returns the events that need the lead, or `None` once the run is done.
    pub(crate) async fn end_in_wait(self: &Arc<Self>) -> Option<Vec<LeadEvent>> {
        let _end = self.end_lock.lock().await;
        match self.end_sequence(true).await {
            EndStep::NeedsLead => {
                let mut st = lock(&self.state);
                Some(std::mem::take(&mut st.events))
            }
            EndStep::Done => None,
        }
    }

    /// One pass of the end-of-run sequence (module docs); `with_lead` lets a first final-gate
    /// failure wake the lead. Runs under `end_lock`.
    async fn end_sequence(self: &Arc<Self>, with_lead: bool) -> EndStep {
        {
            let st = lock(&self.state);
            if st.end.done || st.stopped.is_some() {
                return EndStep::Done;
            }
        }
        // An interrupted run lands nothing (Ruling 64, review m10).
        if self.cancel.is_cancelled() {
            return EndStep::Done;
        }
        let covered = self.landings.covered();
        let (merged, set) = {
            let st = lock(&self.state);
            let merged: Vec<TaskId> = st
                .queue
                .for_landing
                .iter()
                .map(|m| m.task)
                .filter(|t| !covered.contains(t))
                .collect();
            // Ruling 19's set over every task merged in the session.
            let set = GateSet::new(
                st.queue
                    .merges
                    .iter()
                    .flat_map(|m| m.acceptance.iter().cloned())
                    .collect(),
                Vec::new(),
            );
            (merged, set)
        };
        // Nothing merged since the last landing: there is nothing to land, and the lead's
        // own edits are already in the tree.
        if merged.is_empty() {
            lock(&self.state).end.done = true;
            return EndStep::Done;
        }
        // 1. The sync. A conflict is journalled and skipped, and never wakes the lead
        // (Ruling 86); a failed snapshot leaves the tip as it is, and the Final's plan
        // still meets the tree as it is.
        let sync = self.snapshot_and_sync().await;
        if let Err(e) = &sync {
            tracing::warn!(error = %e, "the end-of-run sync failed; the tip stays as it was");
        }
        if lock(&self.state).stopped.is_some() {
            return EndStep::Done;
        }
        let tip = match self.tip() {
            Ok(t) => t,
            Err(e) => {
                // Journalled with the last tip known, the last merge's (review m4).
                let known = lock(&self.state)
                    .queue
                    .for_landing
                    .last()
                    .map(|m| m.commit.clone());
                self.refuse_final(known, &merged, e);
                return EndStep::Done;
            }
        };
        // Every private path is subject to new exclusions on each walk. A
        // stale copy must never become a gate checkout, even if a sync failed
        // and the older integration tip is still available for inspection.
        let stale = self.private().user.is_private() && sync.is_err();
        let safe = !stale && self.landings.can_check_final(&tip).await;
        if self.cancel.is_cancelled() {
            return EndStep::Done;
        }
        if !safe {
            self.refuse_final(
                Some(tip.clone()),
                &merged,
                "The folder, Git history or exclusions could not be verified. \
                 Review the saved change in a fresh session."
                    .into(),
            );
            if let Err(e) = self.hold_unchecked_final(tip) {
                tracing::error!(error = %e, "could not assign the refused landing an address");
            }
            return EndStep::Done;
        }
        // 2. The final gates, once more on a Flaky, Timeout or Infra verdict (Ruling 22's
        // "gates once more", review m9, PR #54 G-b): a second such verdict is the failure.
        let Some((mut passed, mut failing, retry)) = self.final_gates(&set, &tip).await else {
            // A stop or an interrupt: nothing more runs.
            return EndStep::Done;
        };
        if !passed && retry {
            let Some((p, f, _)) = self.final_gates(&set, &tip).await else {
                return EndStep::Done;
            };
            (passed, failing) = (p, f);
        }
        if !passed {
            // Each failure up to the limit is a fix round for the lead (final review m3).
            let round = {
                let mut st = lock(&self.state);
                fix_round(&mut st.end.failures, self.limits.final_gate_fix_rounds)
            };
            if with_lead && let Some(last) = round {
                self.final_gates_failed_event(&failing, last);
                return EndStep::NeedsLead;
            }
            let mut st = lock(&self.state);
            st.end.gates_failed = true;
            st.end.done = true;
            return EndStep::Done;
        }
        if let Some(f) = lock(&self.after_final_gates).as_ref() {
            f();
        }
        // 3. The Final landing, run at once; the user settles what it leaves. An interrupt
        // since the gates passed lands nothing (review m10).
        if self.cancel.is_cancelled() {
            return EndStep::Done;
        }
        match self.land_final_at(tip.clone()) {
            Ok(id) => {
                {
                    let mut st = lock(&self.state);
                    st.end.final_landing = Some(id);
                    st.end.landing_final = true;
                }
                self.run_landings().await;
                let mut st = lock(&self.state);
                st.end.landing_final = false;
                let mine = format!("<fusor_event kind=\"landing\" landing=\"{id}\"");
                st.events.retain(|e| !e.text.starts_with(&mine));
            }
            Err(e) => self.refuse_final(Some(tip), &merged, e),
        }
        lock(&self.state).end.done = true;
        EndStep::Done
    }

    /// Journals a `Final` that cannot be queued, so `fusor land list` shows it (Task 19).
    fn refuse_final(&self, tip: Option<GitSha>, tasks: &[TaskId], reason: String) {
        tracing::error!(reason = %reason, "the final landing was refused");
        if let Some(tip) = tip {
            let _ = self.journal(&JournalEntry::FinalRefused {
                tip: tip.clone(),
                tasks: tasks.to_vec(),
                reason: reason.clone(),
            });
            self.landings.note_refused(RefusedFinal {
                tip,
                tasks: tasks.to_vec(),
                reason: reason.clone(),
            });
        }
        let mut st = lock(&self.state);
        st.end.refused = Some(reason);
        st.end.done = true;
    }

    /// The final gates (Ruling 83): one gate run at `tip` with the next `<n>` and
    /// `task: None`, journalled `GateRun` first and `FinalGates` after, its logs stored as
    /// lead blobs. Returns whether every command passed, and those that did not; `None`
    /// when nothing could run (a stop or an interrupt).
    async fn final_gates(
        self: &Arc<Self>,
        set: &GateSet,
        tip: &GitSha,
    ) -> Option<(bool, Vec<String>, bool)> {
        let (checks, logs) = if set.acceptance.is_empty() && set.standard.is_empty() {
            (BTreeMap::new(), Vec::new())
        } else {
            let r = self.final_gate_run(set, tip).await?;
            let logs: Vec<BlobRef> = r
                .logs
                .iter()
                .filter_map(|l| match &l.at {
                    LogAt::Blob(b) => Some(b.clone()),
                    LogAt::File(_) => None,
                })
                .collect();
            (r.checks, logs)
        };
        let failing: Vec<String> = set
            .acceptance
            .iter()
            .chain(set.standard.iter())
            .map(|c| c.command.clone())
            .filter(|c| checks.get(c) != Some(&CheckOutcome::Pass))
            .collect();
        let passed = failing.is_empty();
        // Retry, as the task and merge gates judge it (Ruling 22): nothing failed outright,
        // only passed on its re-run (Flaky), timed out or could not run (PR #54 G-b).
        let retry = !passed
            && failing.iter().all(|c| {
                matches!(
                    checks.get(c),
                    Some(CheckOutcome::Flaky | CheckOutcome::Timeout | CheckOutcome::Infra) | None
                )
            });
        self.journal(&JournalEntry::FinalGates {
            tip: tip.clone(),
            passed,
            checks,
            logs: logs.clone(),
        })
        .ok()?;
        Some((passed, failing, retry))
    }

    /// The final gates' one gate run, under the gate slot, cancelled by the supervisor's
    /// token. Its leftovers and cleanup errors are journalled after.
    async fn final_gate_run(self: &Arc<Self>, set: &GateSet, tip: &GitSha) -> Option<GateReport> {
        let token = self.cancel.clone();
        let _slot = tokio::select! {
            biased;
            _ = token.cancelled() => return None,
            p = self.gate_slot.clone().acquire_owned() => p.ok()?,
        };
        let n = {
            let mut st = lock(&self.state);
            let n = st.next_gate;
            st.next_gate += 1;
            n
        };
        self.journal(&JournalEntry::GateRun {
            n,
            task: None,
            commit: tip.clone(),
        })
        .ok()?;
        let gates_dir = self.private().session_dir.join(".gates");
        if !gates_dir.is_dir() {
            let _ = create_private_dir(&self.private().root, &self.private().session_dir, ".gates");
        }
        let run = GateRun {
            n,
            mark: format!("{}/g{n}", self.session),
            parent_env: self.parent_env.clone(),
            keep_remote: self.keep_remote,
            root: self.private().root.clone(),
            run_dir: gates_dir.join(n.to_string()),
            pin: format!("refs/fusor/gate/{}/{n}", self.session),
            logs: LogSink::LeadBlobs(Arc::new(LeadLogs(Arc::downgrade(self)))),
            mode: GateMode::Baseline,
            log_bytes: self.limits.gate_log_bytes,
            cancel: Some(token.clone()),
            scanner: self.scanner.clone(),
            cleanup_hook: self.gate_cleanup_hook(),
        };
        let mut baseline = Baseline::new(tip.clone());
        let r = run_gates(
            set,
            tip,
            &mut baseline,
            self.private().harness.clone(),
            self.private().checkouts.clone(),
            self.exec.as_ref(),
            &run,
            Some(&|m: &fusor_tools::reap::TaskMark| self.journal_mark(m)),
        )
        .await;
        for f in r
            .leftovers
            .iter()
            .chain(r.unreaped.failed.iter().map(|(f, _)| f))
        {
            let _ = self.journal(&JournalEntry::ProcessLeftover {
                task: None,
                pid: f.pid.as_raw_nonzero().get(),
                cmd: f.cmd.clone(),
                marked: f.marked.is_some(),
            });
        }
        for u in r.unreaped.unreadable.iter().filter(|u| u.may_be_task) {
            let _ = self.journal(&JournalEntry::ProcessLeftover {
                task: None,
                pid: u.pid.as_raw_nonzero().get(),
                cmd: "(unreadable)".into(),
                marked: false,
            });
        }
        for e in &r.cleanup_errors {
            let _ = self.journal(&JournalEntry::GateCleanupFailed {
                n,
                error: e.clone(),
            });
        }
        if token.is_cancelled() {
            return None;
        }
        Some(r)
    }

    /// Ruling 54's first final-gate failure: a lead-owned step naming the failing commands
    /// and an event that wakes the lead. The commands are the lead's own acceptance
    /// commands; the logs are named only by their pointers, which read back enveloped.
    /// `last`: this is the last fix round, so another failure ends the run.
    fn final_gates_failed_event(&self, failing: &[String], last: bool) {
        let list = failing
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let then = if last {
            "if they fail again, the run ends with nothing landed"
        } else {
            "if they fail again, you get another fix round"
        };
        let step = self.add_lead_step(&format!(
            "Fix the final gates: these acceptance commands failed at the integration tip: \
             {list}. End your turn when done; the final gates run once more, and {then}."
        ));
        let logs: Vec<String> = self
            .store
            .read_journal(self.lead.id())
            .ok()
            .and_then(|j| {
                j.into_iter().rev().find_map(|r| match r.entry {
                    JournalEntry::FinalGates { logs, .. } => Some(logs),
                    _ => None,
                })
            })
            .unwrap_or_default()
            .iter()
            .map(BlobRef::to_string)
            .collect();
        let mut text = format!(
            "<fusor_event kind=\"final_gates\" state=\"failed\">\nThe final gates failed at the \
             integration tip, so nothing has landed. Failing: {list}."
        );
        if let Some(step) = step {
            text.push_str(&format!(" Lead-owned plan step {step} tracks the fix."));
        }
        text.push_str(&format!(
            " Fix it, then end your turn: the final gates run once more, and {then}."
        ));
        if !logs.is_empty() {
            text.push_str(&format!(
                " The logs are stored; read them with ReadStored: {}.",
                logs.join(", ")
            ));
        }
        text.push_str("\n</fusor_event>");
        let mut st = lock(&self.state);
        self.queue(&mut st, LeadEvent::runtime(text));
    }

    /// Ruling 55: every live task outside Merge queue takes `RunLimit` to Parked, a running
    /// sidekick and a gate run cancelled with it; then the merge queue finishes its entries.
    async fn run_limit(self: &Arc<Self>, reason: &str) {
        if !self.park_live(reason).await {
            return;
        }
        self.wait_queue_drained().await;
        // A task the queue sent back (to Lead decision after a conflict or a failed check, or
        // to Review after its patch changed) is parked too, so the report names it (PR #54
        // G3).
        self.park_live(reason).await;
    }

    /// Every live task outside Merge queue and Waiting takes `RunLimit` to Parked, its
    /// sidekick and gate run cancelled with it; a Waiting task stays Waiting, its wait
    /// stopped by `run_end`, and is reported paused. `false` once the supervisor has stopped.
    async fn park_live(self: &Arc<Self>, reason: &str) -> bool {
        let live: Vec<TaskId> = lock(&self.state)
            .tasks
            .values()
            .filter(|t| t.live() && !matches!(t.state, TaskState::MergeQueue | TaskState::Waiting))
            .map(|t| t.id)
            .collect();
        for id in live {
            let moved = self
                .when_not_committing(id, |st| {
                    // Another reason to park may have won since the snapshot.
                    if !st.tasks.get(&id).is_some_and(|t| t.live()) {
                        return Err(MoveError::NoTask);
                    }
                    let to = self.move_locked(st, id, Event::RunLimit)?;
                    if to == TaskState::Parked {
                        self.parked(st, id, reason);
                        if reason == "user_quit" {
                            st.end.quit_parked.push(id);
                        }
                    }
                    Ok(to)
                })
                .await;
            match moved {
                Ok(TaskState::Parked) => self.stop_processes(id).await,
                Ok(_) | Err(MoveError::Invalid(_)) | Err(MoveError::NoTask) => {}
                Err(MoveError::Stopped(_)) => return false,
            }
        }
        true
    }

    /// Waits until no task is in Merge queue but entries that wait on an approval nobody
    /// could give, and no merge runs.
    async fn wait_queue_drained(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let st = lock(&self.state);
                let waiting = st
                    .tasks
                    .values()
                    .any(|t| t.queue_entry.is_some() && !t.merge_deferred);
                if st.stopped.is_some() || (!waiting && st.queue.merging.is_none()) {
                    return;
                }
            }
            notified.await;
        }
    }

    /// An interrupt cancels every driver (Ruling 64). Otherwise wait only for sessions
    /// held at a rate limit, even if a concurrent cancellation or change of the sidekick
    /// moved them out of Waiting.
    async fn wait_for_drivers(&self, why: RunEnd) {
        let wait = async {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !lock(&self.state).tasks.values().any(|t| {
                    t.busy
                        && (why == RunEnd::Interrupted
                            || t.restart.is_some()
                            || matches!(t.paused, Some(ErrorClass::RateLimited { .. })))
                }) {
                    return;
                }
                notified.await;
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(60), wait)
            .await
            .is_err()
        {
            tracing::warn!(
                ?why,
                "a task's driver did not stop within a minute of shutdown"
            );
        }
    }

    /// What needs attention now. Unlike the cached result of [`Self::end_run`], this
    /// reflects cancellations and landing decisions that finished during shutdown.
    pub fn run_report(&self) -> RunReport {
        let st = lock(&self.state);
        let mut r = RunReport {
            private_history: self.landings.private_history(),
            final_gates_failed: st.end.gates_failed,
            stopped: st.stopped.is_some(),
            final_refused: st.end.refused.clone(),
            plan_access: st.plan_access.report(),
            ..RunReport::default()
        };
        for t in st.tasks.values() {
            r.record_task(t.id, t.state, t.paused.as_ref(), false);
        }
        for &(id, _) in &r.paused {
            if st.tasks[&id].on_plan {
                r.plan_paused.push(id);
            }
        }
        drop(st);
        r.record_landings(&self.landings.list());
        r
    }
}

/// Counts one more final-gate failure in `failures` and says whether it gets a fix round
/// for the lead under a limit of `rounds`: `Some(last)`, with `last` when it is the final
/// one, or `None` when the rounds are used up. It decides from the count before this
/// failure, so a limit at `u8::MAX` still ends, though the count saturates there (PR #61).
fn fix_round(failures: &mut u8, rounds: u8) -> Option<bool> {
    let before = *failures;
    *failures = failures.saturating_add(1);
    (before < rounds).then(|| before + 1 == rounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_entry_or_a_stop_needs_you() {
        // Review m2 and m3.
        assert!(!RunReport::default().needs_you());
        let queued = RunReport {
            queued: vec![TaskId(1)],
            ..RunReport::default()
        };
        assert!(queued.needs_you());
        let stopped = RunReport {
            stopped: true,
            ..RunReport::default()
        };
        assert!(stopped.needs_you());
    }

    #[test]
    fn fix_rounds_end_at_the_limit_for_every_limit() {
        // PR #61 Greptile: a saturating counter at the type's maximum must still end.
        for rounds in [0u8, 1, 2, 254, u8::MAX] {
            let mut failures = 0u8;
            let mut given = Vec::new();
            for _ in 0..300 {
                match fix_round(&mut failures, rounds) {
                    Some(last) => given.push(last),
                    None => break,
                }
            }
            assert_eq!(given.len(), usize::from(rounds), "rounds {rounds}");
            // Only the last round given says so.
            for (i, last) in given.iter().enumerate() {
                assert_eq!(
                    *last,
                    i + 1 == usize::from(rounds),
                    "rounds {rounds}, round {i}"
                );
            }
            // Once used up, they stay used up.
            assert_eq!(fix_round(&mut failures, rounds), None, "rounds {rounds}");
        }
    }
}
