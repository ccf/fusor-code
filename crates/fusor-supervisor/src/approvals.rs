//! Approvals and policy changes (Task 16).
//!
//! **Approver wrapping.** The lead's session asks through [`Supervisor::lead_approver`],
//! which counts the ask as pending while the person answers, so every takeover clock stops
//! (Ruling 44). Each sidekick session asks through a [`SidekickApprover`], which
//! counts the ask as pending on its task while it waits, so the step clock stops (Ruling
//! 44), and sends it to the stub reviewer in front of the session approver when there is
//! one (Ruling 12). A `No` from [`AnswerSource::Reviewer`] counts toward the task's denial
//! limits and a reviewer's `Yes` ends a run of them; nothing else counts, and a `No` from
//! [`AnswerSource::Unavailable`] is never journalled (Ruling 70). At a limit an unattended
//! task is parked (`DenialLimit`); an attended task's asks go to the session approver, the
//! user, from then on.
//!
//! **Policy changes (Ruling 87, amended 2026-11-13).** The policy files' hashes are checked
//! before each tool call (`Inbox::before_call`), at each safe point, before a session's first
//! request and before each brief is admitted.
//! A change rebuilds the base policy through `SupervisorDeps.reload_policy`, and it applies
//! live, as Claude Code applies settings edits from the next tool call: every session, the
//! lead's included, reads it through its overlay from its next call. Nothing is parked. The
//! lead is told which files changed and, attended, that it may restart a task claimed before
//! the change. A rebuild that fails leaves the last good policy in force and refuses every
//! admission and restart until the files are fixed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use fusor_agent::approval::nobody_can_answer;
use fusor_agent::{Answer, Answered, ApprovalRequest, Approver, LeadEvent};
use fusor_policy::{GrantScope, PermissionMode, Policy, PolicyOverlay, hash_policy_files};
use fusor_protocol::journal::{AnswerSource, JournalEntry};
use fusor_protocol::task::{TaskId, TaskState};

use crate::machine::Event;
use crate::supervisor::{State, Supervisor, blocking, lock};

/// Rebuilds a refresh tries before files that keep changing refuse it.
const REBUILD_TRIES: usize = 3;

/// The policy files' hashes, by path (`hash_policy_files`).
pub(crate) type PolicyHashes = BTreeMap<PathBuf, String>;

/// The order used both when resuming and when a live switch cannot be saved.
/// Plan forbids writes, dontAsk denies prompts, and auto currently asks like default.
pub fn mode_is_stricter(mode: PermissionMode, than: PermissionMode) -> bool {
    use PermissionMode::*;
    let strictness = |mode| match mode {
        Plan => 4,
        DontAsk => 3,
        Default | Auto => 2,
        AcceptEdits => 1,
        BypassPermissions => 0,
    };
    strictness(mode) > strictness(than)
}

/// Whether a permission switch took effect and will be available on resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeSwitch {
    Saved,
    Unsaved,
    Refused,
}

impl ModeSwitch {
    /// After attempting the journal write, apply the same rule with or without
    /// delegation. A failed write must never prevent tightening the live policy.
    pub fn apply(
        base: &mut Policy,
        overlay: &PolicyOverlay,
        mode: PermissionMode,
        saved: bool,
    ) -> Self {
        if !saved && mode_is_stricter(base.mode, mode) {
            return Self::Refused;
        }
        base.mode = mode;
        overlay.set_base(Some(base.clone()));
        if saved { Self::Saved } else { Self::Unsaved }
    }
}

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
    fn lead_policy(&self) -> Option<Policy> {
        let sup = self.sup.upgrade()?;
        Some(sup.lead_overlay.apply(&lock(&sup.base_policy), None))
    }

    async fn ask(&self, req: ApprovalRequest) -> Answered {
        match self.sup.upgrade() {
            Some(sup) => sup.sidekick_ask(self.id, req).await,
            None => nobody_can_answer(),
        }
    }
}

/// The approver the lead's session asks through: it counts each ask as pending while the
/// person answers, so every takeover clock stops (Ruling 44, as the step clock stops for a
/// sidekick's ask), and passes it to the session approver.
struct LeadApprover {
    sup: Weak<Supervisor>,
    inner: Arc<dyn Approver>,
}

#[async_trait]
impl Approver for LeadApprover {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        let Some(sup) = self.sup.upgrade() else {
            return self.inner.ask(req).await;
        };
        let _pending = sup.lead_ask_pending();
        self.inner.ask(req).await
    }
}

/// A lead ask pending at the approver: every takeover clock stays stopped until it is
/// dropped, which happens also when the session drops the ask on a cancel.
pub(crate) struct LeadPending<'a> {
    sup: &'a Supervisor,
}

impl Drop for LeadPending<'_> {
    fn drop(&mut self) {
        let mut st = lock(&self.sup.state);
        st.lead_asks = st.lead_asks.saturating_sub(1);
        self.sup.sync_takeover_clocks(&mut st);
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
    /// `inner`, the session approver, as the lead's session asks through it: while a lead
    /// ask waits for its answer every takeover clock is stopped, so a slow answer spends none
    /// of a takeover's wall-clock budget.
    pub fn lead_approver(self: &Arc<Self>, inner: Arc<dyn Approver>) -> Arc<dyn Approver> {
        Arc::new(LeadApprover {
            sup: Arc::downgrade(self),
            inner,
        })
    }

    /// Counts a lead ask as pending until the guard drops, stopping every takeover clock.
    pub(crate) fn lead_ask_pending(&self) -> LeadPending<'_> {
        let mut st = lock(&self.state);
        st.lead_asks += 1;
        self.sync_takeover_clocks(&mut st);
        LeadPending { sup: self }
    }

    /// One ask of task `id`'s sidekick: pending (the step clock stops) until answered, by
    /// the reviewer unless the task's asks have gone to the user, and counted.
    pub(crate) async fn sidekick_ask(&self, id: TaskId, mut req: ApprovalRequest) -> Answered {
        let to_user = {
            let mut st = lock(&self.state);
            let Some(t) = st.tasks.get_mut(&id) else {
                return nobody_can_answer();
            };
            if t.scout() {
                req.reason = format!("Live scout {id} in {}. {}", req.cwd.display(), req.reason);
                // The prefix can contain the only known value in the card's reason.
                req.details.policy_reason = Some(self.scanner.redact(&req.reason).text);
            }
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
        let command = (req.tool == "Bash")
            .then(|| req.input.get("command").and_then(|c| c.as_str()))
            .flatten()
            .map(str::to_owned);
        let answered = approver.ask(req).await;
        self.count_answer(id, &answered);
        // "Don't ask again" for the whole session is the lead's grant, which every task's
        // policy takes (Ruling T10); the sidekick's session adds it to its own as well.
        if let (
            Answer::YesRule {
                scope: GrantScope::Session,
            },
            Some(c),
        ) = (&answered.answer, command)
            && let Err(e) = self.lead_overlay.add_exact(&c, GrantScope::Session)
        {
            tracing::warn!(error = %e, "the session grant was not added");
        }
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

    /// Refresh even if the files are unchanged. Mode, roots and grants can all
    /// change during a turn. A failed rebuild must never default to the lead alone.
    pub(crate) async fn refresh_scout(&self, id: TaskId) {
        // The working directory can become a partial clone between calls.
        // Check legacy Git outside the state lock, then install the restrictions
        // alongside any policy changes.
        let legacy = lock(&self.state)
            .tasks
            .get(&id)
            .is_some_and(|t| matches!(t.scout_git, crate::scout_git::ScoutGit::Legacy { .. }));
        if legacy {
            let git = self.scout_git(true).await;
            if let Some(task) = lock(&self.state).tasks.get_mut(&id) {
                task.scout_git = git;
            }
        }
        let st = lock(&self.state);
        if let Some(t) = st.tasks.get(&id).filter(|t| t.scout())
            && let Some(o) = &t.overlay
        {
            let base = lock(&self.base_policy);
            let p = self
                .worker_policy_on(&st, &base, id)
                .unwrap_or_else(|_| deny_all(&base));
            o.set_ignored(self.lead_overlay.ignored());
            o.set_base(Some(p));
        }
    }

    /// The policy files' hashes now, as `SessionInit` records them.
    async fn policy_hashes_now(&self) -> Result<PolicyHashes, String> {
        let (paths, root) = (self.paths.clone(), self.paths.project_root.clone());
        let flag = self.settings_flag.clone();
        blocking(move || hash_policy_files(&paths, &root, flag.as_deref()))
            .await
            .ok_or_else(|| "the policy files could not be read".to_owned())
    }

    /// Re-checks the policy files before a tool call or at a safe point: a change rebuilds the
    /// policy, which every task and the lead use from their next tool call (Ruling 87,
    /// amended 2026-11-13). A rebuild that fails is reported to the lead and leaves the last
    /// good policy in force.
    pub(crate) async fn check_policy(&self) {
        let _ = self.ensure_policy().await;
    }

    /// Whether task `t` may be restarted under a rebuilt policy: the session is attended,
    /// the task is live, and it was claimed before the latest rebuild (Ruling 87).
    pub(crate) fn restartable(&self, st: &State, t: &crate::task::Task) -> bool {
        self.attended && t.live() && t.policy_gen < st.policy_gen
    }

    /// The base policy as the policy files are now: `Ok` when it was built from them, or
    /// once it has been rebuilt from them; the reason when the rebuild failed, which refuses
    /// every admission and restart until the files are fixed. Rebuilds run one at a time.
    pub(crate) async fn ensure_policy(&self) -> Result<(), String> {
        let check = {
            let mut st = lock(&self.state);
            st.policy_checks_started += 1;
            st.policy_checks_started
        };
        let result = self.refresh_policy().await;
        // Concurrent checks can finish out of order. Only a newer completed
        // check supersedes this one, since a pending check may be cancelled.
        let mut st = lock(&self.state);
        if check > st.policy_check_shown {
            st.policy_check_shown = check;
            st.policy_blocked = result.is_err();
        }
        result
    }

    async fn refresh_policy(&self) -> Result<(), String> {
        let now = self.policy_hashes_now().await?;
        if self.settled(&now)? {
            return Ok(());
        }
        let _one = self.rebuilding.lock().await;
        // Another rebuild may have finished while this one waited.
        let now = self.policy_hashes_now().await?;
        if self.settled(&now)? {
            return Ok(());
        }
        match self.rebuild(now.clone()).await {
            Ok(cancelled) => {
                for id in cancelled {
                    self.stop_processes(id).await;
                }
                Ok(())
            }
            // Kept for the files as the rebuild last read them, so the next check over the same
            // files neither rebuilds nor reports again.
            Err((now, reason)) => {
                let mut st = lock(&self.state);
                let text = format!(
                    "<fusor_event kind=\"policy_rebuild_failed\">\nThese policy files changed: \
                     {}. Every task keeps running under the last good policy, and no task can \
                     be delegated or restarted until the files are fixed. Why: {reason}\n\
                     </fusor_event>",
                    changed(&st.policy_hashes, &now)
                );
                st.rebuild_failed = Some((now, reason.clone()));
                self.queue(&mut st, LeadEvent::runtime(text));
                Err(reason)
            }
        }
    }

    /// `Ok(true)` when `now` is what the base policy was built from, `Err` with the reason
    /// when a rebuild from exactly `now` already failed, and `Ok(false)` otherwise.
    fn settled(&self, now: &PolicyHashes) -> Result<bool, String> {
        let st = lock(&self.state);
        if *now == st.policy_hashes {
            return Ok(true);
        }
        match &st.rebuild_failed {
            Some((h, reason)) if h == now => Err(reason.clone()),
            _ => Ok(false),
        }
    }

    /// Rebuilds the base policy from files hashed as `before`. The files are hashed again
    /// after each rebuild, and it is kept only when both agree, so the baseline is always
    /// the files the policy was built from (review m3); files that keep changing fail it. The
    /// session's `unattended` flag and mode are pinned onto the rebuild. A kept
    /// rebuild is journalled as `PolicyRebuilt`, swapped in with its hashes under one lock,
    /// handed to every task's session and the lead through their overlays, and reported to
    /// the lead.
    async fn rebuild(
        &self,
        mut before: PolicyHashes,
    ) -> Result<Vec<TaskId>, (PolicyHashes, String)> {
        let what = "the policy could not be rebuilt from them";
        for _ in 0..REBUILD_TRIES {
            let mut policy = match (self.reload_policy)() {
                Ok(p) => p,
                Err(e) => {
                    // A file read half written fails the reload: if the files changed
                    // meanwhile, the next try reads them whole.
                    let after = self
                        .policy_hashes_now()
                        .await
                        .map_err(|e| (before.clone(), e))?;
                    if after != before {
                        before = after;
                        continue;
                    }
                    return Err((before, self.wrapped_error(what, &e)));
                }
            };
            let after = self
                .policy_hashes_now()
                .await
                .map_err(|e| (before.clone(), e))?;
            if after != before {
                before = after;
                continue;
            }
            let mut st = lock(&self.state);
            // Journalled first, so a resume compares against the files this policy was
            // built from (review m4).
            let e = JournalEntry::PolicyRebuilt {
                policy_hashes: after.clone(),
            };
            self.append(&mut st, &e)
                .map_err(|s| (after.clone(), s.message()))?;
            let files = changed(&st.policy_hashes, &after);
            // /permissions may have changed the mode while the files were hashed.
            {
                let mut base = lock(&self.base_policy);
                Self::pin_approval(&base, &mut policy);
                *base = policy.clone();
                self.lead_overlay.set_base(Some(policy.clone()));
            }
            st.policy_hashes = after;
            st.policy_gen += 1;
            st.rebuild_failed = None;
            // Only a task whose sidekick session runs, paused or not, can go on under the old
            // policy; a merge past its `MergeIntent` finishes whatever happens (Task 17).
            let committing = st.queue.merging.filter(|_| st.queue.committing);
            let sessions: Vec<(TaskId, Arc<PolicyOverlay>)> = st
                .tasks
                .values()
                .filter(|t| !t.state.is_terminal() && t.session_live)
                .filter(|t| committing != Some(t.id))
                .filter_map(|t| Some((t.id, t.overlay.clone()?)))
                .collect();
            // A task whose own policy cannot be built from the rebuild must not go on under
            // the old one: its session denies everything from its next call, and the task is
            // cancelled (re-review m2).
            let (mut cancelled, mut stuck) = (Vec::new(), Vec::new());
            for (id, o) in sessions {
                match self.worker_policy_on(&st, &policy, id) {
                    Ok(p) => o.set_base(Some(p)),
                    Err(e) => {
                        o.set_base(Some(deny_all(&policy)));
                        // Journalled as what happened: cancelled, or, if the move failed, left
                        // denied everything.
                        let moved = self.move_locked(&mut st, id, Event::Cancel).is_ok();
                        let outcome = if moved {
                            "so it is cancelled"
                        } else {
                            "and it could not be cancelled, so its session denies every tool"
                        };
                        let _ = self.append(
                            &mut st,
                            &JournalEntry::Reconciled {
                                report: format!(
                                    "{id} policy rebuild: its sidekick policy could not be \
                                     built ({e}), {outcome}"
                                ),
                            },
                        );
                        if moved {
                            // Its session and gate run stop now, all at once; the caller
                            // reaps after the lock is released.
                            if let Some(t) = st.tasks.get(&id) {
                                t.cancel.cancel();
                            }
                            cancelled.push(id);
                        } else {
                            stuck.push(id);
                        }
                    }
                }
            }
            let mut text = format!(
                "<fusor_event kind=\"policy_changed\">\nThese policy files changed: {files}. \
                 The policy was rebuilt from them, and it applies to every task, and to you, \
                 from its next tool call. Tasks keep their state and their results.\n"
            );
            for id in &stuck {
                text.push_str(&format!(
                    "{id}'s sidekick policy could not be built from the rebuilt policy, and \
                     it could not be cancelled: its session denies every tool. Cancel it with \
                     Delegate cancel.\n"
                ));
            }
            for id in &cancelled {
                text.push_str(&format!(
                    "{id} is cancelled: its sidekick policy could not be built from the \
                     rebuilt policy, so it may not go on under the old one.\n"
                ));
            }
            if self.attended {
                let old: Vec<String> = st
                    .tasks
                    .values()
                    .filter(|t| self.restartable(&st, t))
                    .map(|t| t.id.to_string())
                    .collect();
                text.push_str(&format!(
                    "To redo a task from scratch under the new rules, restart it with \
                     TaskReview rebrief and no brief. A scout checks live sources again. \
                     A private task starts in a new checkout from the integration branch. \
                     Tasks started under the old policy: {}.\n",
                    if old.is_empty() {
                        "none".to_owned()
                    } else {
                        old.join(" ")
                    }
                ));
            }
            text.push_str("</fusor_event>");
            self.queue(&mut st, LeadEvent::runtime(text));
            return Ok(cancelled);
        }
        Err((
            before,
            format!(
                "{what}: the files kept changing while it was rebuilt ({REBUILD_TRIES} tries); \
                 wait until they are saved, then try again"
            ),
        ))
    }

    /// The permission mode the lead and the tasks started next run under.
    pub fn mode(&self) -> PermissionMode {
        lock(&self.base_policy).mode
    }

    /// Switches the permission mode (Ruling T11): the lead's from its next tool call, through
    /// its overlay, and that of tasks started afterwards; tasks already running keep theirs.
    /// Only loosening requires a successful journal write.
    pub fn set_mode(&self, mode: PermissionMode) -> ModeSwitch {
        // Order the policy update and its journal entry with rebuilds and task claims.
        let mut st = lock(&self.state);
        let entry = JournalEntry::ModeChanged {
            mode: mode.name().to_owned(),
        };
        let saved = self.append(&mut st, &entry).is_ok();
        ModeSwitch::apply(
            &mut lock(&self.base_policy),
            &self.lead_overlay,
            mode,
            saved,
        )
    }

    /// A rebuilt policy keeps how the run approves: the session's `unattended` flag and
    /// permission mode overwrite what the files now say, so a settings edit can neither turn
    /// a run unattended nor widen its mode mid-session, and does not stop later rebuilds
    /// either (re-review m1).
    pub(crate) fn pin_approval(base: &fusor_policy::Policy, rebuilt: &mut fusor_policy::Policy) {
        rebuilt.unattended = base.unattended;
        rebuilt.mode = base.mode;
    }
}

/// The policy and its files' hashes, built the way every rebuild is: hashed, rebuilt with
/// `reload`, hashed again until both agree (three tries), with `session`'s `unattended` flag
/// and mode pinned. `Supervisor::start` builds its baseline with it (PR #46).
pub(crate) fn stable_policy(
    paths: &fusor_config::ConfigPaths,
    root: &std::path::Path,
    flag: Option<&std::path::Path>,
    reload: &crate::ReloadPolicy,
    session: &Policy,
) -> Result<(Policy, PolicyHashes), String> {
    let mut before = hash_policy_files(paths, root, flag);
    for _ in 0..REBUILD_TRIES {
        let rebuilt = reload();
        let after = hash_policy_files(paths, root, flag);
        if after != before {
            before = after;
            continue;
        }
        let mut policy = rebuilt?;
        Supervisor::pin_approval(session, &mut policy);
        return Ok((policy, after));
    }
    Err(format!(
        "the policy files kept changing while it was built ({REBUILD_TRIES} tries)"
    ))
}

/// `base` with a deny rule naming every tool, for a session whose own policy cannot be built.
fn deny_all(base: &Policy) -> Policy {
    let mut p = base.clone();
    if let Ok(r) = fusor_policy::parse_rule(
        "*",
        fusor_config::RuleOrigin {
            scope: fusor_config::Scope::Flag,
            base_dir: base.project_root.clone(),
        },
    ) {
        p.deny.insert(0, r);
    }
    p
}

/// The files whose hashes differ between `old` and `new`, quoted.
fn changed(old: &PolicyHashes, new: &PolicyHashes) -> String {
    let mut files: Vec<String> = new
        .iter()
        .filter(|(p, h)| old.get(*p) != Some(*h))
        .map(|(p, _)| format!("{p:?}"))
        .collect();
    files.extend(
        old.keys()
            .filter(|p| !new.contains_key(*p))
            .map(|p| format!("{p:?}")),
    );
    files.join(", ")
}
