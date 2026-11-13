//! Approvals and policy hazards (Task 16).
//!
//! **Approver wrapping.** Each sidekick session asks through a [`SidekickApprover`], which
//! counts the ask as pending on its task while it waits, so the step clock stops (Ruling
//! 44), and sends it to the stub reviewer in front of the session approver when there is
//! one (Ruling 12). A `No` from [`AnswerSource::Reviewer`] counts toward the task's denial
//! limits and a reviewer's `Yes` ends a run of them; nothing else counts, and a `No` from
//! [`AnswerSource::Unavailable`] is never journalled (Ruling 70). At a limit an unattended
//! task is parked (`DenialLimit`); an attended task's asks go to the session approver, the
//! user, from then on.
//!
//! **Policy hazards (Ruling 87).** The policy files' hashes are checked at each lead safe
//! point and before each sidekick request. A change parks every live task through `Hazard`
//! (a retracted step's are cancelled instead) and tells the lead which files changed. The
//! base policy is rebuilt through `SupervisorDeps.reload_policy` only when a brief is next
//! admitted (a start, a rebrief, a split or a restart), after the tasks still running under
//! the old policy have been parked.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use fusor_agent::approval::nobody_can_answer;
use fusor_agent::{Answer, Answered, ApprovalRequest, Approver, LeadEvent};
use fusor_policy::hash_policy_files;
use fusor_protocol::journal::{AnswerSource, JournalEntry};
use fusor_protocol::task::{TaskId, TaskState};

use crate::machine::Event;
use crate::supervisor::{State, Supervisor, blocking, lock};

/// Rebuilds a refresh tries before files that keep changing refuse it.
const REBUILD_TRIES: usize = 3;

/// The policy files' hashes, by path (`hash_policy_files`).
pub(crate) type PolicyHashes = BTreeMap<PathBuf, String>;

/// A task's reviewer denials (Ruling 12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Denials {
    pub in_a_row: u32,
    pub total: u32,
}

/// The approver a sidekick session of one task asks through.
pub(crate) struct SidekickApprover {
    pub sup: Weak<Supervisor>,
    pub id: TaskId,
}

#[async_trait]
impl Approver for SidekickApprover {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        match self.sup.upgrade() {
            Some(sup) => sup.sidekick_ask(self.id, req).await,
            None => nobody_can_answer(),
        }
    }
}

/// An ask pending on a task: the step clock stays stopped until it is dropped, which
/// happens also when the session drops the ask on a cancel.
struct Pending<'a> {
    sup: &'a Supervisor,
    id: TaskId,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut st = lock(&self.sup.state);
        if let Some(t) = st.tasks.get_mut(&self.id) {
            t.asks_pending = t.asks_pending.saturating_sub(1);
            let step = t.step;
            Supervisor::sync_clock(&st, step);
        }
    }
}

impl Supervisor {
    /// One ask of task `id`'s sidekick: pending (the step clock stops) until answered, by
    /// the reviewer unless the task's asks have gone to the user, and counted.
    pub(crate) async fn sidekick_ask(&self, id: TaskId, req: ApprovalRequest) -> Answered {
        let to_user = {
            let mut st = lock(&self.state);
            let Some(t) = st.tasks.get_mut(&id) else {
                return nobody_can_answer();
            };
            t.asks_pending += 1;
            let (step, to_user) = (t.step, t.user_channel);
            Self::sync_clock(&st, step);
            to_user
        };
        let _pending = Pending { sup: self, id };
        let approver = match (&self.reviewer, to_user) {
            (Some(r), false) => r.clone(),
            _ => self.approver.clone(),
        };
        let answered = approver.ask(req).await;
        self.count_answer(id, &answered);
        answered
    }

    /// Counts a reviewer's answer toward task `id`'s denial limits, and acts on a limit
    /// reached: an unattended task is parked, an attended one's asks go to the user.
    fn count_answer(&self, id: TaskId, answered: &Answered) {
        if answered.source != AnswerSource::Reviewer {
            return;
        }
        let mut st = lock(&self.state);
        let Some(t) = st.tasks.get_mut(&id) else {
            return;
        };
        match answered.answer {
            Answer::No { .. } => {
                t.denials.in_a_row += 1;
                t.denials.total += 1;
            }
            Answer::Yes | Answer::YesRule { .. } => t.denials.in_a_row = 0,
        }
        let d = t.denials;
        let limit = if d.in_a_row >= self.limits.denials_in_a_row {
            format!("{} times in a row", d.in_a_row)
        } else if d.total >= self.limits.denials_total {
            format!("{} times in total", d.total)
        } else {
            return;
        };
        if t.user_channel {
            return;
        }
        if self.attended {
            t.user_channel = true;
            let text = format!(
                "<fusor_event kind=\"denials\" task=\"{id}\">\nthe reviewer denied {id}'s \
                 requests {limit}, so its requests now go to the user\n</fusor_event>"
            );
            self.queue(&mut st, LeadEvent::runtime(text));
            return;
        }
        if !matches!(
            self.move_locked(&mut st, id, Event::DenialLimit),
            Ok(TaskState::Parked)
        ) {
            return;
        }
        let _ = self.append(
            &mut st,
            &JournalEntry::Parked {
                task: id,
                reason: "denials".into(),
            },
        );
        // The session ends at its next step; its driver reaps the task's processes.
        if let Some(t) = st.tasks.get(&id) {
            t.cancel.cancel();
        }
        let text = format!(
            "<fusor_event kind=\"task\" task=\"{id}\" state=\"parked\">\nthe reviewer denied the \
             sidekick's requests {limit}, so the task is parked; its directory is \
             kept\n</fusor_event>"
        );
        self.queue(&mut st, LeadEvent::runtime(text));
    }

    /// The policy files' hashes now, as `SessionInit` records them.
    async fn policy_hashes_now(&self) -> Option<PolicyHashes> {
        let (paths, root) = (self.paths.clone(), self.user.root().to_path_buf());
        blocking(move || hash_policy_files(&paths, &root, None)).await
    }

    /// Re-checks the policy files' hashes (Ruling 87): a change parks every live task and
    /// tells the lead, and the parked tasks' processes are stopped. The moves run in a task of
    /// their own, outside any driver's scope, so the generation of the driver whose safe point
    /// found the change never makes another task's move stale.
    pub(crate) async fn check_policy(self: &Arc<Self>) {
        let Some(now) = self.policy_hashes_now().await else {
            return;
        };
        if now == lock(&self.state).policy_hashes {
            return;
        }
        let sup = self.clone();
        let _ = tokio::spawn(async move { sup.apply_hazard(&now).await }).await;
    }

    /// Applies `Hazard` for hashes `now`, which cancels every task it moved under the lock,
    /// then reaps each one's processes.
    async fn apply_hazard(&self, now: &PolicyHashes) {
        let moved = {
            let mut st = lock(&self.state);
            self.hazard_locked(&mut st, now)
        };
        for id in moved {
            self.stop_processes(id).await;
        }
    }

    /// When `now` differs from the hashes the policy was built from: every live task takes
    /// `Hazard` to Parked (reason `policy_changed`), or `Cancel` if its step is retracted,
    /// and the lead is told which files changed, once per change. Returns the tasks moved.
    fn hazard_locked(&self, st: &mut State, now: &PolicyHashes) -> Vec<TaskId> {
        if st.stopped.is_some() || *now == st.policy_hashes {
            return Vec::new();
        }
        let live: Vec<(TaskId, bool)> = st
            .tasks
            .values()
            .filter(|t| t.live())
            .map(|t| (t.id, Self::step_retracted(st, t.id)))
            .collect();
        let (mut parked, mut cancelled) = (Vec::new(), Vec::new());
        for (id, retracted) in live {
            // A retracted step spends nothing more: its tasks are cancelled, not parked.
            if retracted {
                if self.move_locked(st, id, Event::Cancel).is_ok() {
                    cancelled.push(id);
                }
                continue;
            }
            if matches!(
                self.move_locked(st, id, Event::Hazard),
                Ok(TaskState::Parked)
            ) {
                let _ = self.append(
                    st,
                    &JournalEntry::Parked {
                        task: id,
                        reason: "policy_changed".into(),
                    },
                );
                parked.push(id);
            }
        }
        let moved: Vec<TaskId> = parked.iter().chain(&cancelled).copied().collect();
        // Every moved task's session and gate run stop now, all at once; the reaps that
        // follow, one task at a time, find nothing still running (review m5).
        for id in &moved {
            if let Some(t) = st.tasks.get(id) {
                t.cancel.cancel();
            }
        }
        if moved.is_empty() && st.hazard_seen.as_ref() == Some(now) {
            return moved;
        }
        st.hazard_seen = Some(now.clone());
        let text = self.hazard_event(st, now, &parked, &cancelled);
        self.queue(st, LeadEvent::runtime(text));
        moved
    }

    /// The lead's event for a policy change: the files, by the runtime's own paths, and what
    /// happened to each task.
    fn hazard_event(
        &self,
        st: &State,
        now: &PolicyHashes,
        parked: &[TaskId],
        cancelled: &[TaskId],
    ) -> String {
        let changed: Vec<String> = now
            .iter()
            .filter(|(p, h)| st.policy_hashes.get(*p) != Some(*h))
            .map(|(p, _)| format!("{p:?}"))
            .chain(
                st.policy_hashes
                    .keys()
                    .filter(|p| !now.contains_key(*p))
                    .map(|p| format!("{p:?}")),
            )
            .collect();
        let names = |ids: &[TaskId]| {
            ids.iter()
                .map(TaskId::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut s = format!(
            "<fusor_event kind=\"policy_changed\" tasks=\"{}\">\nThese policy files changed: \
             {}. A sidekick may not run under a policy built from a changed file.\n",
            names(&[parked, cancelled].concat()),
            changed.join(", ")
        );
        if !parked.is_empty() {
            s.push_str(&format!(
                "These tasks are parked, with their directories kept: {}.\n",
                names(parked)
            ));
            if self.attended {
                s.push_str(
                    "For each, cancel it with Delegate cancel, or restart it under the new \
                     policy with TaskReview rebrief and no brief: it runs its own brief again \
                     from the integration branch, in a new checkout, and its work so far is \
                     discarded.\n",
                );
            } else {
                s.push_str("They stay parked for the user.\n");
            }
        }
        if !cancelled.is_empty() {
            s.push_str(&format!(
                "These tasks of retracted steps are cancelled: {}.\n",
                names(cancelled)
            ));
        }
        if parked.is_empty() && cancelled.is_empty() {
            s.push_str("No task was running.\n");
        }
        s.push_str(
            "Tasks delegated from now on run under a policy rebuilt from the changed files.\n",
        );
        s.push_str("</fusor_event>");
        s
    }

    /// A rebuilt policy keeps how the run approves: the same `unattended` flag and permission
    /// mode as the base it replaces. A rebuild that changed either is refused rather than
    /// letting a settings edit turn a run unattended, or widen its mode, mid-session.
    fn same_approval(
        base: &fusor_policy::Policy,
        rebuilt: &fusor_policy::Policy,
    ) -> Result<(), String> {
        if rebuilt.unattended != base.unattended {
            return Err(format!(
                "the rebuilt policy is {} where the session's is {}; unattended may not change \
                 during a session",
                if rebuilt.unattended {
                    "unattended"
                } else {
                    "attended"
                },
                if base.unattended {
                    "unattended"
                } else {
                    "attended"
                }
            ));
        }
        if rebuilt.mode != base.mode {
            return Err(format!(
                "the rebuilt policy's permission mode is {:?} where the session's is {:?}; the \
                 mode may not change during a session",
                rebuilt.mode, base.mode
            ));
        }
        Ok(())
    }

    /// Before a brief is admitted: when the policy files changed, parks the tasks still
    /// under the old policy, then rebuilds the base policy and takes its hashes as the new
    /// baseline, so no second hazard follows (Ruling 87). The files are hashed before and
    /// after each rebuild, and the rebuild is kept only when both agree, so the baseline is
    /// always the files the policy was built from (review m3); files that keep changing
    /// refuse the admission.
    pub(crate) async fn refresh_policy(&self) -> Result<(), String> {
        let read = || async {
            self.policy_hashes_now()
                .await
                .ok_or_else(|| "the policy files could not be read".to_owned())
        };
        let mut before = read().await?;
        if before == lock(&self.state).policy_hashes {
            return Ok(());
        }
        for _ in 0..REBUILD_TRIES {
            self.apply_hazard(&before).await;
            let policy = (self.reload_policy)().map_err(|e| {
                format!("the policy files changed and the policy could not be rebuilt: {e}")
            })?;
            Self::same_approval(&lock(&self.base_policy), &policy)?;
            let after = read().await?;
            if after != before {
                before = after;
                continue;
            }
            let mut st = lock(&self.state);
            // Journalled first, so a resume compares against the files this policy was built
            // from (review m4).
            let e = JournalEntry::PolicyRebuilt {
                policy_hashes: after.clone(),
            };
            self.append(&mut st, &e).map_err(|s| s.message())?;
            *lock(&self.base_policy) = policy;
            st.policy_hashes = after;
            st.hazard_seen = None;
            return Ok(());
        }
        Err(format!(
            "the policy files kept changing while the policy was rebuilt ({REBUILD_TRIES} \
             tries); wait until they are saved, then try again"
        ))
    }
}
