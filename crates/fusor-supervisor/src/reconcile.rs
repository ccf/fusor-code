//! Reconcile (Task 19): crash recovery for the sessions of this repo that ended mid-flight.
//!
//! [`run`] covers every lead session of the user's repo whose live lock it can take, so a
//! session still running elsewhere is never touched (Ruling 38). For each, in this order:
//!
//! 1. **Processes** (Rulings 73 and S26): every process carrying the session's mark,
//!    `<session>/`, is killed wherever it runs. A marker is reopened only by the identity
//!    journalled when it was made, with one link, never by its path alone
//!    ([`TaskMark::open`]). Every member of a cgroup journalled for one of the session's marks
//!    is killed too, readable or not, and the cgroup removed ([`TaskCgroup::adopt`]). What is
//!    left in a task directory or a gate run directory is reported and journalled, never
//!    killed: an unmarked process, and one whose files cannot be read at all.
//! 2. **Landings** (Rulings 30, 31 and 38): every landing or revert intent with no terminal
//!    record is settled through [`Landings::settle_interrupted`], which also clears the
//!    landing's own temp files from its stage.
//! 3. **Gate runs** (Ruling 83): every leftover `<session>/.gates/<n>/` and
//!    `.gates/logs/<n>/` is removed and every `refs/fusor/gate/<session>/*` pin dropped, with
//!    the temporary gate-commit refs of processes that are gone, before any queue entry is
//!    finished.
//! 4. **Orphans** (Ruling 80): every non-terminal task outside Merge queue and not already
//!    Parked takes `Orphaned` to Parked with reason `orphaned`, keeping its directory and pin.
//! 5. **The merge queue** (Ruling 70): with `finish_queue`, [`MergeQueue::finish_pending`]
//!    finishes the session's entries, and each merge is recorded in that session as a Held
//!    landing with reason `Reconciled`; without it, the entries are reported and keep their
//!    state.
//!
//! Each session's journal then gets one `Reconciled` record summing it up.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_config::ConfigPaths;
use fusor_git::{HarnessRepo, LandingLock, TasksRoot, UserRepo, snapshot, task_fs};
use fusor_protocol::journal::{BranchState, JournalEntry, LandingId};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{GitSha, Status, StepId, TaskId, TaskKind, TaskState};
use fusor_secrets::Scanner;
use fusor_store::{JournalRecord, LiveLock, SessionId, SessionStore};
use fusor_tools::cgroup::TaskCgroup;
use fusor_tools::reap::{self, TaskMark};

use crate::landing::{Landings, SettledIntent};
use crate::machine::{self, Counters, Cx, Event};
use crate::queue::{MergeQueue, QueueDeps};

/// A mode change during reopen must not extend an interrupted scout's clock
/// across the time the session spent closed.
pub fn has_running_scout(journal: &[JournalRecord]) -> bool {
    fold_tasks(journal.iter().map(|r| &r.entry))
        .values()
        .any(|t| t.scout.is_some() && t.state == TaskState::Running)
}

/// A live query has no checkout or processes for repository recovery. Close it
/// under the reopened lead lock, including when the lead resumes alone. A crash
/// between the two recovery records leaves only the withdrawal to write next time.
pub fn close_interrupted_scouts(
    store: &SessionStore,
    lock: &LiveLock,
    journal: &[JournalRecord],
) -> Result<(), fusor_store::StoreError> {
    for repair in scout_repairs(journal) {
        store.journal_append(lock, &repair)?;
    }
    Ok(())
}

/// The tasks a session's journal leaves to finish or cancel, parked ones included. Scouts
/// are left out: [`close_interrupted_scouts`] withdraws them.
pub fn unfinished_tasks(journal: &[JournalRecord]) -> Vec<TaskId> {
    fold_tasks(journal.iter().map(|r| &r.entry))
        .into_iter()
        .filter(|(_, t)| t.scout.is_none() && !t.state.is_terminal())
        .map(|(id, _)| id)
        .collect()
}

/// Of [`unfinished_tasks`], those a supervisor could still finish or cancel on a later resume.
/// The others have no private work to go back to, or stopped where only recovery can settle
/// them, and it did not. A chat's None leaves those out too.
///
/// This reads only the journal. In a folder without Git history, a resume can still find that a
/// task's private copy holds files excluded since, and leave that task stopped.
pub fn recoverable_tasks(journal: &[JournalRecord]) -> Vec<TaskId> {
    let mut started = false;
    // In the merge queue, or parked from it, with a merge begun and not recorded as done.
    let mut queued = std::collections::BTreeSet::new();
    let mut merging = std::collections::BTreeSet::new();
    for r in journal {
        match &r.entry {
            JournalEntry::SessionInit { .. } => started = true,
            JournalEntry::MergeIntent { task, .. } => {
                merging.insert(*task);
            }
            JournalEntry::Merged { task, .. } => {
                merging.remove(task);
            }
            JournalEntry::TaskMoved { task, to, .. } => match to {
                TaskState::Parked | TaskState::Waiting => {}
                TaskState::MergeQueue => {
                    queued.insert(*task);
                }
                _ => {
                    queued.remove(task);
                }
            },
            _ => {}
        }
    }
    if !started {
        return Vec::new();
    }
    fold_tasks(journal.iter().map(|r| &r.entry))
        .into_iter()
        .filter(|(id, t)| t.scout.is_none() && !(queued.contains(id) && merging.contains(id)))
        .filter(|(_, t)| matches!(t.state, TaskState::Parked | TaskState::MergeQueue))
        .map(|(id, _)| id)
        .collect()
}

/// A completed scout has both a checked final report and a Delivered move.
/// Older writers moved first. A blocked report from an earlier turn is not a
/// final result. Ignore private queries, whose pinned bases survive a restart.
pub(crate) fn scout_repairs(journal: &[JournalRecord]) -> Vec<JournalEntry> {
    // A retract is durable before the withdrawal it triggers. Finish that
    // withdrawal even when the scout had already delivered successfully.
    let retracted: std::collections::BTreeSet<_> = journal
        .iter()
        .filter_map(|r| match r.entry {
            JournalEntry::Plan {
                entry: PlanEntry::Retract { step, .. },
            } => Some(step),
            _ => None,
        })
        .collect();
    let mut repairs = Vec::new();
    for (task, t) in fold_tasks(journal.iter().map(|r| &r.entry)) {
        let Some(scout) = t.scout else {
            continue;
        };
        if t.state == TaskState::Delivered && scout.done {
            if !retracted.contains(&scout.step) {
                continue;
            }
        } else if !t.state.is_terminal() || t.state == TaskState::Delivered {
            // A synthetic recovery move can also correct a premature terminal
            // record. Reconcile(...) stops the old clock at its last live entry.
            repairs.push(JournalEntry::TaskMoved {
                task,
                from: t.state,
                to: TaskState::Cancelled,
                event: "Reconcile(interrupted_scout)".into(),
                attempt: t.attempt,
                elapsed: None,
            });
        }
        if !scout.withdrawn {
            repairs.push(JournalEntry::ScoutChecked {
                task,
                sources: vec![],
                dropped: scout.findings,
                withdrawn: true,
            });
        }
    }
    repairs
}

/// A lead can journal folder trust, modes and plan access without delegating. Any other record
/// requires the supervisor's history, even if its SessionInit is missing.
pub fn has_supervisor_records(journal: &[JournalRecord]) -> bool {
    journal.iter().any(|r| match &r.entry {
        JournalEntry::ModeChanged { .. }
        | JournalEntry::FolderFiles { .. }
        | JournalEntry::PlanAccessAnswer { .. } => false,
        JournalEntry::PlanAccessStopped { tasks, .. } => !tasks.is_empty(),
        _ => true,
    })
}

#[test]
fn a_session_that_only_recorded_its_folder_files_has_no_supervisor_records() {
    let record = |entry| JournalRecord {
        seq: 1,
        ts: fusor_protocol::Timestamp::now(),
        schema: fusor_store::SCHEMA_VERSION,
        entry,
    };
    let folder = record(JournalEntry::FolderFiles { loaded: false });
    assert!(!has_supervisor_records(std::slice::from_ref(&folder)));
    assert!(has_supervisor_records(&[
        folder,
        record(JournalEntry::ReconcileStarted)
    ]));
}

/// A process reconcile found, killed or left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// The task whose directory or mark it was in; `None` for a gate run or an unreadable one.
    pub task: Option<TaskId>,
    pub pid: i32,
    pub cmd: String,
    /// Whether it carried a mark.
    pub marked: bool,
}

/// What reconcile did in one session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionReconciled {
    pub session: String,
    /// The marked processes it killed.
    pub killed: Vec<Leftover>,
    /// Processes it left alone: unmarked ones in a task or gate run directory, marked ones it
    /// could not kill, and ones whose files cannot be read.
    pub spared: Vec<Leftover>,
    /// The interrupted landings and reverts it settled.
    pub landings: Vec<SettledIntent>,
    /// The gate runs whose directories it removed.
    pub gate_runs: Vec<u32>,
    /// The refs it dropped.
    pub refs: Vec<String>,
    /// The tasks it parked as orphaned.
    pub orphaned: Vec<TaskId>,
    /// The merges it finished, each with the Held landing that records it.
    pub merged: Vec<(TaskId, LandingId)>,
    /// Of those, the ones its repair recorded, each with why its run did not land it, when
    /// the journal says (re-review N2).
    pub repaired: Vec<(
        TaskId,
        LandingId,
        Option<fusor_protocol::journal::NotLanded>,
    )>,
    /// The tasks left in Merge queue: no queue was finished, or an entry was parked.
    pub queued: Vec<TaskId>,
    /// What failed, each in the runtime's words.
    pub errors: Vec<String>,
    /// Processes of the user whose files cannot be read, so whether they are in the session's
    /// directories is unknown: reported here, never journalled (review M2), never killed.
    pub unreadable: Vec<i32>,
    /// Process scans made for the session.
    pub scans: usize,
}

impl SessionReconciled {
    /// Whether reconcile did anything to the session, or found anything in it.
    fn did_something(&self) -> bool {
        !self.killed.is_empty()
            || !self.spared.is_empty()
            || !self.landings.is_empty()
            || !self.gate_runs.is_empty()
            || !self.refs.is_empty()
            || !self.orphaned.is_empty()
            || !self.merged.is_empty()
            || !self.errors.is_empty()
    }
}

/// What [`run`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// The effective permission mode and its reason, filled only for the lead being resumed.
    pub resumed_mode: Option<(fusor_policy::PermissionMode, &'static str)>,
    pub sessions: Vec<SessionReconciled>,
    /// Sessions of this repo whose lock another process holds: live, so left alone.
    pub live: Vec<String>,
    /// Sessions that could not be read or locked, with why.
    pub errors: Vec<(String, String)>,
    /// Process scans made in all, for every session covered: none for a run whose sessions
    /// are all settled (review M2).
    pub scans: usize,
}

impl ReconcileReport {
    /// The session `id`'s part, if reconcile covered it.
    pub fn session(&self, id: &str) -> Option<&SessionReconciled> {
        self.sessions.iter().find(|s| s.session == id)
    }

    /// Failures during this session's recovery, or the error that prevented it
    /// from being read or locked in the first place.
    pub fn session_error(&self, id: &str) -> Option<String> {
        if let Some(s) = self.session(id) {
            return (!s.errors.is_empty()).then(|| s.errors.join("; "));
        }
        self.errors
            .iter()
            .find(|(session, _)| session == id)
            .map(|(_, error)| error.clone())
    }
}

/// The root is the first device/inode pair, before any Git directories.
/// A checkout can change while the trusted folder itself stays put.
pub(crate) fn root_id(root: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(root).ok()?;
    m.is_dir().then(|| format!("{}:{}", m.dev(), m.ino()))
}

pub(crate) fn saved_root<'a>(
    mut entries: impl Iterator<Item = &'a JournalEntry>,
) -> Option<&'a str> {
    entries.find_map(|entry| match entry {
        JournalEntry::ScoutInit {
            identity: Some(id), ..
        }
        | JournalEntry::SessionInit {
            branch: BranchState::Folder { identity: id, .. },
            ..
        } => id.lines().next(),
        _ => None,
    })
}

/// Listing and reading a saved diff may use the original location or the
/// same directory under a new name. Writes require both to agree.
pub fn can_inspect(root: &Path, entries: &[JournalEntry]) -> bool {
    let Some(original) = entries.iter().find_map(|entry| match entry {
        JournalEntry::SessionInit { repo, .. } => Some(repo),
        _ => None,
    }) else {
        return false;
    };
    root == original
        || saved_root(entries.iter()).is_some_and(|id| root_id(root).as_deref() == Some(id))
}

pub(crate) fn matches_start<'a>(
    mut entries: impl Iterator<Item = &'a JournalEntry>,
    identity: Option<&str>,
    branch: Option<&BranchState>,
) -> bool {
    entries.all(|entry| match entry {
        JournalEntry::ScoutInit {
            identity: Some(saved),
            branch: original,
            ..
        } => Some(saved.as_str()) == identity && original.as_ref() == branch,
        JournalEntry::SessionInit {
            branch: original, ..
        } => Some(original) == branch,
        _ => true,
    })
}

/// Check the recorded directories, including the Git metadata. An unborn
/// branch is part of a private folder's identity. A checkout may be on a
/// different branch during recovery, so check its branch at the write.
pub fn check_identity(user: &UserRepo, entries: &[JournalEntry]) -> Result<(), String> {
    let changed =
        "The folder or its Git history changed. Inspect the saved diff in a fresh session.";
    let identity = user.identity().map_err(|_| changed)?;
    let private = user
        .is_private()
        .then(|| user.branch())
        .transpose()
        .map_err(|_| changed)?;
    let matches = |branch: &BranchState| match branch {
        BranchState::Folder { .. } => private.as_ref() == Some(branch),
        BranchState::Branch(_) | BranchState::Detached(_) => private.is_none(),
    };
    let mut recorded = false;
    for e in entries {
        let valid = match e {
            JournalEntry::ScoutInit {
                identity: Some(saved),
                branch,
                ..
            } => {
                recorded = true;
                *saved == identity && branch.as_ref().is_some_and(matches)
            }
            JournalEntry::SessionInit { repo, branch, .. } => {
                recorded = true;
                repo == user.root() && matches(branch)
            }
            _ => true,
        };
        if !valid {
            return Err(changed.into());
        }
    }
    if !recorded && user.is_private() {
        return Err(changed.into());
    }
    Ok(())
}

/// A parked checkout can contain files newly excluded while the session was
/// closed. Refresh the omissions under the root lock before running any old
/// driver or gate. This is a safety check only, never a sync of the live tree.
pub(crate) async fn retired_copies<'a>(
    entries: impl Iterator<Item = &'a JournalEntry>,
    user: &UserRepo,
    h: &Arc<HarnessRepo>,
    paths: &ConfigPaths,
    session: &str,
    caps: fusor_git::Caps,
    progress: impl FnMut(snapshot::Progress) -> bool + Send + 'static,
) -> BTreeSet<TaskId> {
    if !user.is_private() {
        return BTreeSet::new();
    }
    let mut pending = BTreeMap::<TaskId, (GitSha, Option<GitSha>)>::new();
    for entry in entries {
        match entry {
            JournalEntry::TaskClaimed { task, envelope, .. } => {
                if let Some(base) = &envelope.base_sha {
                    pending.insert(*task, (base.clone(), None));
                }
            }
            JournalEntry::CriticPending { task, result, .. }
            | JournalEntry::TaskResult { task, result } => {
                if let Some((_, head)) = pending.get_mut(task) {
                    head.clone_from(&result.head_sha);
                }
            }
            JournalEntry::TaskMoved { task, to, .. } if to.is_terminal() => {
                pending.remove(task);
            }
            _ => {}
        }
    }
    let all: BTreeSet<_> = pending.keys().copied().collect();
    if all.is_empty() {
        return all;
    }
    let Ok(held) = LandingLock::acquire(&paths.fusor_dir, user, || {}).await else {
        return all;
    };
    let (user, h, storage, session) = (
        user.clone(),
        h.clone(),
        paths.fusor_dir.clone(),
        session.to_owned(),
    );
    crate::supervisor::blocking(move || {
        let ignore = fusor_git::fusorignore::SessionIgnore::load(
            user.root(),
            &storage,
            None,
            Some(&session),
        )
        .ok()?;
        let pin = format!("refs/fusor/live/{session}/{:032x}", fastrand::u128(..));
        snapshot::take_with_progress(&h, &user, &held, &pin, caps, &ignore, progress).ok()?;
        h.unpin(&pin).ok()?;
        let mut checked = BTreeMap::new();
        let mut retired = BTreeSet::new();
        for (task, (base, head)) in pending {
            for sha in std::iter::once(base).chain(head) {
                if !*checked
                    .entry(sha.clone())
                    .or_insert_with(|| user.check_base(&h, &sha).is_ok())
                {
                    retired.insert(task);
                    break;
                }
            }
        }
        Some(retired)
    })
    .await
    .flatten()
    .unwrap_or(all)
}

/// Reconciles every lead session of `user`'s repo whose live lock is free (Ruling 38), as
/// the module docs describe. `paths` names the Fusor directory and the tasks root;
/// `finish_queue` finishes merge-queue entries (`fusor -p`), and `None` only reports them
/// (`fusor land apply` and `revert`).
pub async fn run(
    store: &Arc<SessionStore>,
    paths: &ConfigPaths,
    user: &UserRepo,
    finish_queue: Option<&QueueDeps>,
) -> ReconcileReport {
    let mut report = ReconcileReport::default();
    let list = match store.sessions() {
        Ok(l) => l,
        Err(e) => {
            report.errors.push((String::new(), e.to_string()));
            return report;
        }
    };
    let repo = canonical(user.root());
    let scanner = finish_queue
        .map(|d| d.scanner.clone())
        .unwrap_or_else(|| Arc::new(Scanner::empty()));
    for (id, meta) in list.sessions {
        if meta.parent.is_some() {
            continue;
        }
        let name = id.to_string();
        // Only sessions whose SessionInit names this repo.
        let entries: Vec<JournalEntry> = match store.read_journal(&id) {
            Ok(r) => r.into_iter().map(|r| r.entry).collect(),
            Err(e) => {
                report.errors.push((name, e.to_string()));
                continue;
            }
        };
        let Some((branch, path)) = entries.iter().find_map(|e| match e {
            JournalEntry::SessionInit {
                repo: r,
                branch,
                harness_repo,
                ..
            } if canonical(r) == repo => Some((branch, harness_repo)),
            _ => None,
        }) else {
            continue;
        };
        // A private harness belongs to exactly one session. A queue prepared
        // for a different history must never run its gates on these objects.
        let finish_queue = finish_queue.filter(|d| d.harness.path() == path);
        let h = match finish_queue {
            Some(deps) => deps.harness.clone(),
            None => match HarnessRepo::open_saved(&paths.fusor_dir, &repo, &name, branch, path) {
                Ok(h) => Arc::new(h),
                Err(e) => {
                    report
                        .errors
                        .push((name, scanner.redact(&e.to_string()).text));
                    continue;
                }
            },
        };
        // A settled session is left alone: nothing is scanned, locked or written (review M2).
        if settled_journal(&name, &entries) {
            let dir = paths
                .check_tasks_dir(user.root())
                .ok()
                .map(|t| t.join(&name));
            let gates_left = dir.is_some_and(|d| gate_dirs_left(&d));
            let pins_left = pins_left(&h, &name);
            if !gates_left && !pins_left {
                continue;
            }
        }
        let lock = match store.lock_session(&id) {
            Ok(Some(l)) => l,
            Ok(None) => {
                report.live.push(name);
                continue;
            }
            Err(e) => {
                report.errors.push((name, e.to_string()));
                continue;
            }
        };
        let s = Session {
            store: store.clone(),
            lock: &lock,
            id,
            name: name.clone(),
            h,
            user: user.clone(),
            paths,
            scanner: scanner.clone(),
        };
        let r = s.reconcile(finish_queue, &entries).await;
        report.scans += r.scans;
        report.sessions.push(r);
    }
    report
}

/// Whether a session's journal leaves nothing to reconcile (review M2): its last record is
/// a clean `Reconciled` of reconcile's own, and no task is live or in Merge queue (a Parked
/// one is settled: reconcile parked it, and keeps its directory for plan 5), no landing or
/// revert intent is open, and no `Merge` landing is still queued.
fn settled_journal(session: &str, entries: &[JournalEntry]) -> bool {
    let clean = matches!(
        entries.last(),
        Some(JournalEntry::Reconciled { report })
            if report.starts_with(RECONCILE) && !report.contains(ERRORS)
    );
    if !clean {
        return false;
    }
    let _ = session;
    let tasks = fold_tasks(entries);
    if tasks
        .values()
        .any(|t| !t.state.is_terminal() && t.state != TaskState::Parked)
    {
        return false;
    }
    // The last record of each landing: an intent, or a queued `Merge`, is unsettled.
    let mut last: std::collections::BTreeMap<LandingId, bool> = Default::default();
    for e in entries {
        match e {
            JournalEntry::LandingQueued { landing, kind } => {
                last.insert(
                    *landing,
                    !matches!(kind, fusor_protocol::journal::LandingKind::Merge { .. }),
                );
            }
            JournalEntry::LandingIntent { landing, .. } => {
                last.insert(*landing, false);
            }
            JournalEntry::Landed { landing, .. }
            | JournalEntry::LandingHeld { landing, .. }
            | JournalEntry::LandingReverted { landing, .. }
            | JournalEntry::RevertAbandoned { landing, .. } => {
                last.insert(*landing, true);
            }
            _ => {}
        }
    }
    last.values().all(|ok| *ok)
}

/// Whether a gate run directory is left under `<session>/.gates/`.
fn gate_dirs_left(session_dir: &Path) -> bool {
    let gates = session_dir.join(".gates");
    [gates.clone(), gates.join("logs")].iter().any(|d| {
        std::fs::read_dir(d).is_ok_and(|rd| {
            rd.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.parse::<u32>().is_ok())
            })
        })
    })
}

/// Whether a gate or revert pin of the session is left.
fn pins_left(h: &HarnessRepo, session: &str) -> bool {
    ["gate", "revert"].iter().any(|k| {
        h.for_each_ref(&format!("refs/fusor/{k}/{session}/"))
            .map_or(true, |r| !r.is_empty())
    })
}

/// The start of reconcile's own `Reconciled` record, and of its errors.
pub(crate) const RECONCILE: &str = "reconcile: ";
const ERRORS: &str = "; errors: ";

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// One ended session, its lock held.
struct Session<'a> {
    store: Arc<SessionStore>,
    lock: &'a LiveLock,
    id: SessionId,
    name: String,
    h: Arc<HarnessRepo>,
    user: UserRepo,
    paths: &'a ConfigPaths,
    /// Redacts the journal's free text (Ruling S10): the run's scanner when reconcile
    /// finishes the queue (`fusor -p`), the format rules otherwise.
    scanner: Arc<Scanner>,
}

/// A task as the journal leaves it.
struct Folded {
    state: TaskState,
    attempt: u8,
    kind: TaskKind,
    scout: Option<Scout>,
}

struct Scout {
    step: StepId,
    done: bool,
    withdrawn: bool,
    findings: usize,
}

impl Session<'_> {
    fn journal(&self, e: &JournalEntry) -> Result<(), String> {
        let e = crate::redact::journal_entry(&self.scanner, e);
        self.store
            .journal_append(self.lock, &e)
            .map(drop)
            .map_err(|e| format!("writing the journal failed: {e}"))
    }

    fn entries(&self) -> Result<Vec<JournalEntry>, String> {
        Ok(self
            .store
            .read_journal(&self.id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|r| r.entry)
            .collect())
    }

    async fn reconcile(
        mut self,
        finish_queue: Option<&QueueDeps>,
        entries: &[JournalEntry],
    ) -> SessionReconciled {
        let mut rep = SessionReconciled {
            session: self.name.clone(),
            ..SessionReconciled::default()
        };
        if let Err(e) = self.steps(finish_queue, &mut rep).await {
            // A refusal before any recovery work (for example a replaced
            // folder) is reported to the caller. Leave its journal intact.
            let untouched = !rep.did_something();
            rep.errors.push(e);
            if untouched {
                return rep;
            }
        }
        // Nothing is written to a session that needed nothing, except once, to record it
        // settled, so later runs skip it (review M2).
        let marked_settled = settled_journal(&self.name, entries);
        if !rep.did_something() && marked_settled {
            return rep;
        }
        let summary = format!(
            "{RECONCILE}{} process(es) killed, {} left, {} landing(s) settled, {} gate run(s) \
             removed, {} ref(s) dropped, {} task(s) orphaned, {} merge(s) finished and held, \
             {} task(s) left in the merge queue{}",
            rep.killed.len(),
            rep.spared.len(),
            rep.landings.len(),
            rep.gate_runs.len(),
            rep.refs.len(),
            rep.orphaned.len(),
            rep.merged.len(),
            rep.queued.len(),
            if rep.errors.is_empty() {
                String::new()
            } else {
                format!("{ERRORS}{}", rep.errors.join("; "))
            }
        );
        if let Err(e) = self.journal(&JournalEntry::Reconciled { report: summary }) {
            rep.errors.push(e);
        }
        rep
    }

    async fn steps(
        &mut self,
        finish_queue: Option<&QueueDeps>,
        rep: &mut SessionReconciled,
    ) -> Result<(), String> {
        let entries = self.entries()?;
        let tasks_root = self
            .paths
            .check_tasks_dir(self.user.root())
            .ok()
            .and_then(|p| TasksRoot::open(&p).ok());
        let session_dir = tasks_root.as_ref().map(|r| r.path().join(&self.name));
        // 1. Processes, first: nothing runs while the rest is settled.
        let mut cgroups = self.adopt_cgroups(&entries, rep);
        let markers = match &tasks_root {
            Some(root) => self.reopen_markers(root, &entries, rep),
            None => Vec::new(),
        };
        // A reopened marker takes its cgroup; a cgroup whose marker is gone is killed alone.
        let markers: Vec<TaskMark> = markers
            .into_iter()
            .map(|m| match cgroups.iter().position(|(k, _)| k == m.mark()) {
                Some(i) => m.with_cgroup(cgroups.swap_remove(i).1),
                None => m,
            })
            .collect();
        let markers = Arc::new(markers);
        let alone = Arc::new(cgroups.into_iter().map(|(_, c)| c).collect::<Vec<_>>());
        let killed = self
            .kill(&markers, &alone, session_dir.as_deref(), &entries, rep)
            .await;
        // Every adopted cgroup goes once its members are dead; one that cannot is reported.
        // Off the runtime: a removal waits up to seconds on a member still exiting.
        let (m, a) = (markers.clone(), alone.clone());
        let removed = tokio::task::spawn_blocking(move || {
            m.iter()
                .filter_map(|m| m.cgroup())
                .chain(a.iter())
                .filter_map(|cg| {
                    cg.remove()
                        .err()
                        .map(|e| format!("removing the cgroup {}: {e}", cg.dir().display()))
                })
                .collect::<Vec<_>>()
        })
        .await;
        match removed {
            Ok(errors) => rep.errors.extend(errors),
            Err(e) => rep
                .errors
                .push(format!("the cgroup removal task failed: {e}")),
        }
        killed?;
        // Cleanup can journal process and landing records before the first
        // Orphaned move. Mark the boundary while the old tail is still intact.
        let tasks = fold_tasks(&entries);
        if tasks.values().any(|t| {
            matches!(
                t.state,
                TaskState::Running
                    | TaskState::Gates
                    | TaskState::Takeover
                    | TaskState::TakeoverGates
            )
        }) {
            self.journal(&JournalEntry::ReconcileStarted)?;
        }
        for l in rep.killed.iter().chain(rep.spared.iter()) {
            self.journal(&JournalEntry::ProcessLeftover {
                task: l.task,
                pid: l.pid,
                cmd: l.cmd.clone(),
                marked: l.marked,
            })?;
        }
        // 2. A stale destination must not bypass cleanup of marked
        // processes or gate directories. Keep revert pins if we cannot
        // determine which intents are still interrupted.
        let interrupted = self.settle(&entries, rep).await;
        // 3. Gate runs, before any queue entry is finished (Ruling 83).
        if let (Some(root), Some(dir)) = (&tasks_root, &session_dir) {
            self.remove_gate_runs(root, dir, rep);
        }
        drop(markers);
        self.drop_refs(&interrupted?, rep);
        // 4. Orphans, and 5. the merge queue.
        for (id, t) in &tasks {
            if t.state.is_terminal() || matches!(t.state, TaskState::MergeQueue | TaskState::Parked)
            {
                continue;
            }
            self.orphan(*id, t)?;
            rep.orphaned.push(*id);
        }
        // What a crash left between a merge and its landing record (review M1, m8), first:
        // those merges came before any queue entry finished now, and landings are numbered in
        // merge order (PR #54 G-a).
        self.repair(rep)?;
        if let Some(deps) = finish_queue
            && tasks.values().any(|t| t.state == TaskState::MergeQueue)
            && retired_copies(
                entries.iter(),
                &deps.user,
                &self.h,
                self.paths,
                &self.name,
                deps.limits.capture,
                |_| true,
            )
            .await
            .iter()
            .all(|id| tasks[id].state != TaskState::MergeQueue)
        {
            // Each merge is recorded as soon as it is `Merged`, before the next entry
            // starts, so a reconcile cut short leaves none unrecorded (review M1).
            let mut recorded = Vec::new();
            let mut record = |m: &crate::queue::MergedEntry| -> Result<(), String> {
                let l = Landings::open(
                    self.store.clone(),
                    self.lock,
                    self.h.clone(),
                    self.user.clone(),
                    &self.id,
                )
                .map_err(|e| format!("reading the landings: {e}"))?;
                recorded.push((m.task, l.enqueue_reconciled(m)?));
                Ok(())
            };
            let finished = MergeQueue::finish_pending_with(self.lock, deps, &mut record).await;
            rep.merged.extend(recorded);
            finished?;
        }
        // Nothing is left for it now; a merge `on_merged` could not record would be.
        self.repair(rep)?;
        rep.queued = fold_tasks(&self.entries()?)
            .into_iter()
            .filter(|(_, t)| t.state == TaskState::MergeQueue)
            .map(|(id, _)| id)
            .collect();
        Ok(())
    }

    /// Open and settle the session only after its processes have stopped.
    /// Landings::open validates the recorded identity for all destinations.
    async fn settle(
        &mut self,
        entries: &[JournalEntry],
        rep: &mut SessionReconciled,
    ) -> Result<Vec<LandingId>, String> {
        if self.user.is_private() {
            check_identity(&self.user, entries)?;
            self.user = self
                .user
                .for_copy(self.paths, &self.name, &self.scanner)
                .map_err(|e| self.scanner.redact(&e.to_string()).text)?;
        }
        let landings = Landings::open(
            self.store.clone(),
            self.lock,
            self.h.clone(),
            self.user.clone(),
            &self.id,
        )
        .map_err(|e| format!("reading the landings: {e}"))?;
        for r in landings.settle_interrupted().await {
            match r {
                Ok(s) => rep.landings.push(s),
                Err(e) => rep.errors.push(format!("settling a landing: {e}")),
            }
        }
        // A revert pin outlives its revert's record only after a crash between the two
        // (review m7): every one of a landing that is not still Interrupted goes.
        Ok(landings
            .list()
            .into_iter()
            .filter(|l| l.state == crate::landing::LandingState::Interrupted)
            .map(|l| l.id)
            .collect())
    }

    /// Every cgroup the journal names for one of the session's marks, with its mark, adopted
    /// by its journalled directory ([`TaskCgroup::adopt`], Ruling S26). One that is gone is
    /// left out; one that cannot be read is reported.
    fn adopt_cgroups(
        &self,
        entries: &[JournalEntry],
        rep: &mut SessionReconciled,
    ) -> Vec<(String, TaskCgroup)> {
        let prefix = format!("{}/", self.name);
        entries
            .iter()
            .filter_map(|e| match e {
                JournalEntry::MarkCreated {
                    mark,
                    cgroup: Some(dir),
                    ..
                } if mark.starts_with(&prefix) => Some((mark, dir)),
                _ => None,
            })
            .filter_map(
                |(mark, dir)| match TaskCgroup::adopt(Path::new(dir), mark) {
                    Ok(cg) => cg.map(|c| (mark.clone(), c)),
                    Err(e) => {
                        rep.errors
                            .push(format!("adopting the cgroup {dir} of {mark}: {e}"));
                        None
                    }
                },
            )
            .collect()
    }

    /// Every marker of the session the journal names, reopened only while the file at its
    /// path is the very one journalled, with one link (Ruling 73).
    fn reopen_markers(
        &self,
        root: &TasksRoot,
        entries: &[JournalEntry],
        rep: &mut SessionReconciled,
    ) -> Vec<TaskMark> {
        let prefix = format!("{}/", self.name);
        let session_dir = root.path().join(&self.name);
        entries
            .iter()
            .filter_map(|e| match e {
                JournalEntry::MarkCreated {
                    mark,
                    dev,
                    ino,
                    born,
                    ..
                } => Some((mark, (*dev, *ino), *born)),
                _ => None,
            })
            .filter_map(|(mark, id, born)| {
                let rest = mark.strip_prefix(&prefix)?;
                let run_dir = match rest.strip_prefix('g') {
                    Some(n) if n.parse::<u32>().is_ok() => session_dir.join(".gates").join(n),
                    _ if rest.parse::<TaskId>().is_ok() => session_dir.join(rest),
                    _ => return None,
                };
                // With no birth time journalled (a journal from before), nothing is adopted:
                // its processes are reported, never killed.
                match TaskMark::open(root, &run_dir, mark, id, born) {
                    Ok(m) => m,
                    // Reported, never swallowed (review m6): its processes are not killed.
                    Err(e) => {
                        rep.errors.push(format!(
                            "reopening the marker of {mark} in {}: {e}",
                            run_dir.display()
                        ));
                        None
                    }
                }
            })
            .collect()
    }

    /// Kills every process marked for the session, and every member of `alone` (cgroups
    /// whose markers could not be reopened), then reports what is left in its task and gate
    /// run directories for the caller to journal as `ProcessLeftover`.
    async fn kill(
        &self,
        markers: &Arc<Vec<TaskMark>>,
        alone: &Arc<Vec<TaskCgroup>>,
        session_dir: Option<&Path>,
        entries: &[JournalEntry],
        rep: &mut SessionReconciled,
    ) -> Result<(), String> {
        let prefix = format!("{}/", self.name);
        let task_of = |mark: &Option<String>| -> Option<TaskId> {
            mark.as_deref()?.strip_prefix(&prefix)?.parse().ok()
        };
        let (m, p, a) = (markers.clone(), prefix.clone(), alone.clone());
        rep.scans += 1;
        let (mut kills, errors) = tokio::task::spawn_blocking(move || {
            let refs: Vec<&TaskMark> = m.iter().collect();
            let mut kills = reap::kill_marked(&p, &refs);
            let cgs: Vec<&TaskCgroup> = a.iter().collect();
            let (alone, errors) = reap::kill_cgroups(&cgs);
            kills.killed.extend(alone.killed);
            kills.failed.extend(alone.failed);
            (kills, errors)
        })
        .await
        .map_err(|e| format!("the kill task failed: {e}"))?;
        rep.errors.extend(errors);
        let mut seen = std::collections::HashSet::new();
        kills.killed.retain(|f| seen.insert(f.pid));
        for f in &kills.killed {
            rep.killed.push(Leftover {
                task: task_of(&f.marked),
                pid: f.pid.as_raw_nonzero().get(),
                cmd: f.cmd.clone(),
                marked: true,
            });
        }
        for (f, why) in &kills.failed {
            rep.spared.push(Leftover {
                task: task_of(&f.marked),
                pid: f.pid.as_raw_nonzero().get(),
                cmd: f.cmd.clone(),
                marked: true,
            });
            rep.errors.push(format!(
                "killing pid {}: {why}",
                f.pid.as_raw_nonzero().get()
            ));
        }
        let mut unreadable: Vec<i32> = kills
            .unreadable
            .iter()
            .map(|u| u.pid.as_raw_nonzero().get())
            .collect();
        // What is left in each task directory and gate run directory: never killed. One scan
        // of the session's directory first; only when it finds something is each directory
        // scanned, to say whose it is.
        let anything = match session_dir.filter(|d| d.is_dir()) {
            Some(d) => {
                let (m, d) = (markers.clone(), d.to_path_buf());
                rep.scans += 1;
                let found = tokio::task::spawn_blocking(move || {
                    let refs: Vec<&TaskMark> = m.iter().collect();
                    reap::processes_in(&d, &refs)
                })
                .await
                .map_err(|e| format!("the scan task failed: {e}"))?;
                !found.found.is_empty()
            }
            None => false,
        };
        if let Some(dir) = session_dir.filter(|_| anything) {
            let mut dirs: Vec<(Option<TaskId>, PathBuf)> = entries
                .iter()
                .filter_map(|e| match e {
                    JournalEntry::TaskClaimed { task, .. } => Some(*task),
                    _ => None,
                })
                .map(|t| (Some(t), dir.join(t.to_string())))
                .collect();
            dirs.push((None, dir.join(".gates")));
            for (task, d) in dirs.into_iter().filter(|(_, d)| d.is_dir()) {
                let m = markers.clone();
                rep.scans += 1;
                let found = tokio::task::spawn_blocking(move || {
                    let refs: Vec<&TaskMark> = m.iter().collect();
                    reap::processes_in(&d, &refs)
                })
                .await
                .map_err(|e| format!("the scan task failed: {e}"))?;
                for f in found.found {
                    rep.spared.push(Leftover {
                        task,
                        pid: f.pid.as_raw_nonzero().get(),
                        cmd: f.cmd,
                        marked: f.marked.is_some(),
                    });
                }
                for u in found.unreadable {
                    let pid = u.pid.as_raw_nonzero().get();
                    if !unreadable.contains(&pid) {
                        unreadable.push(pid);
                    }
                }
            }
        }
        // Unreadable processes cannot be placed in the session's directories: reported,
        // never journalled into every session (review M2). All of them, whether or not they
        // may be a task's: this Fusor's tree says nothing about a crashed session's orphans,
        // and nothing here parks or refuses on them.
        rep.unreadable = unreadable;
        Ok(())
    }

    /// Repairs the session's landing records (review M1, m8; re-review N2), in merge order.
    fn repair(&self, rep: &mut SessionReconciled) -> Result<(), String> {
        let l = Landings::open(
            self.store.clone(),
            self.lock,
            self.h.clone(),
            self.user.clone(),
            &self.id,
        )
        .map_err(|e| format!("reading the landings: {e}"))?;
        for (task, id, why) in l.repair()? {
            rep.merged.push((task, id));
            rep.repaired.push((task, id, why));
        }
        Ok(())
    }

    /// Removes every leftover gate run directory and staging directory under `.gates/`
    /// (Ruling 83). Only numbered entries, which only gate runs make. Each directory is listed
    /// and removed by walking from the tasks root's descriptor (Ruling S29): a link from the
    /// root down to `.gates/logs` refuses the listing, and is reported with what is under it
    /// left; a link below is unlinked, never followed.
    fn remove_gate_runs(&self, root: &TasksRoot, session_dir: &Path, rep: &mut SessionReconciled) {
        let gates = session_dir.join(".gates");
        for d in [gates.clone(), gates.join("logs")] {
            let names = match task_fs::read_dir_names(root, &d) {
                Ok(names) => names,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    rep.errors.push(format!(
                        "listing {}: {e}, so the gate runs under it are not cleaned up",
                        d.display()
                    ));
                    continue;
                }
            };
            for name in names {
                let Some((name, n)) = name
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok().map(|n| (s, n)))
                else {
                    continue;
                };
                match task_fs::remove_tree(root, &d, name) {
                    Ok(()) => {
                        if !rep.gate_runs.contains(&n) {
                            rep.gate_runs.push(n);
                        }
                    }
                    Err(e) => rep
                        .errors
                        .push(format!("remove {}: {e}", d.join(name).display())),
                }
            }
        }
        rep.gate_runs.sort_unstable();
    }

    /// Drops every `refs/fusor/gate/<session>/*` pin, with the `refs/fusor/filtered/<session>/g*`
    /// pin of its run's filtered checkout (Ruling S13), and every temporary gate-commit ref
    /// whose process is gone (Ruling 83).
    fn drop_refs(&self, interrupted: &[LandingId], rep: &mut SessionReconciled) {
        let drop_ref = |name: String, rep: &mut SessionReconciled| match self.h.unpin(&name) {
            Ok(()) => rep.refs.push(name),
            Err(e) => rep.errors.push(format!("drop {name}: {e}")),
        };
        match self
            .h
            .for_each_ref(&format!("refs/fusor/gate/{}/", self.name))
        {
            Ok(refs) => {
                for (name, _) in refs {
                    drop_ref(name, rep);
                }
            }
            Err(e) => rep.errors.push(format!("listing the gate pins: {e}")),
        }
        let filtered = format!("refs/fusor/filtered/{}/", self.name);
        match self.h.for_each_ref(&filtered) {
            Ok(refs) => {
                for (name, _) in refs {
                    if name
                        .strip_prefix(&filtered)
                        .and_then(|n| n.strip_prefix('g'))
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                    {
                        drop_ref(name, rep);
                    }
                }
            }
            Err(e) => rep
                .errors
                .push(format!("listing the filtered gate pins: {e}")),
        }
        let revert = format!("refs/fusor/revert/{}/", self.name);
        match self.h.for_each_ref(&revert) {
            Ok(refs) => {
                for (name, _) in refs {
                    let id = name
                        .strip_prefix(&revert)
                        .and_then(|l| l.strip_prefix('L'))
                        .and_then(|n| n.parse::<u32>().ok())
                        .map(LandingId);
                    if id.is_some_and(|id| !interrupted.contains(&id)) {
                        drop_ref(name, rep);
                    }
                }
            }
            Err(e) => rep.errors.push(format!("listing the revert pins: {e}")),
        }
        // `refs/fusor/tmp/gate-commit-<pid>-<random>`: another live run's is kept.
        if let Ok(refs) = self.h.for_each_ref("refs/fusor/tmp/gate-commit-") {
            let me = std::process::id();
            for (name, _) in refs {
                let pid = name
                    .strip_prefix("refs/fusor/tmp/gate-commit-")
                    .and_then(|r| r.split('-').next())
                    .and_then(|p| p.parse::<u32>().ok());
                let gone = pid.is_some_and(|p| {
                    p != me
                        && i32::try_from(p).is_ok_and(|p| {
                            // SAFETY: signal 0 sends nothing; it only checks the pid exists.
                            let r = unsafe { libc::kill(p, 0) };
                            r == -1
                                && std::io::Error::last_os_error().raw_os_error()
                                    == Some(libc::ESRCH)
                        })
                });
                if gone {
                    drop_ref(name, rep);
                }
            }
        }
    }

    /// Task `id` takes the machine's `Orphaned` event (Ruling 80), journalled as a move and a
    /// park with reason `orphaned`. Its directory and pin are kept.
    fn orphan(&self, id: TaskId, t: &Folded) -> Result<(), String> {
        let mut c = Counters::default();
        c.task.attempt = t.attempt;
        let step = machine::next(
            t.state,
            &Event::Orphaned,
            &mut c,
            &Cx::new(t.kind),
            &crate::Limits::default(),
        )
        .map_err(|e| format!("{id} cannot be orphaned: {e:?}"))?;
        self.journal(&JournalEntry::TaskMoved {
            task: id,
            from: t.state,
            to: step.to,
            event: format!("{:?}", Event::Orphaned),
            attempt: t.attempt,
            elapsed: None,
        })?;
        self.journal(&JournalEntry::Parked {
            task: id,
            reason: "orphaned".into(),
        })
    }
}

/// Each claimed task's state, attempt and kind, as the journal leaves them.
fn fold_tasks<'a>(
    entries: impl IntoIterator<Item = &'a JournalEntry>,
) -> std::collections::BTreeMap<TaskId, Folded> {
    let mut out = std::collections::BTreeMap::new();
    for e in entries {
        match e {
            JournalEntry::TaskClaimed {
                task,
                brief,
                envelope,
                ..
            } => {
                out.insert(
                    *task,
                    Folded {
                        state: TaskState::Queued,
                        attempt: 0,
                        kind: brief.kind,
                        scout: (brief.kind == TaskKind::Query && envelope.base_sha.is_none())
                            .then_some(Scout {
                                step: envelope.plan_ref.step,
                                done: false,
                                withdrawn: false,
                                findings: 0,
                            }),
                    },
                );
            }
            JournalEntry::TaskMoved {
                task, to, attempt, ..
            } => {
                if let Some(t) = out.get_mut(task) {
                    t.state = *to;
                    t.attempt = *attempt;
                    if *to == TaskState::Running
                        && let Some(s) = &mut t.scout
                    {
                        s.done = false;
                    }
                }
            }
            JournalEntry::TaskResult { task, result } => {
                if let Some(s) = out.get_mut(task).and_then(|t| t.scout.as_mut()) {
                    s.done = result.base_sha.is_none() && result.status == Status::Done;
                    s.findings = result.report.findings.len();
                }
            }
            JournalEntry::ScoutChecked {
                task,
                withdrawn: true,
                ..
            } => {
                if let Some(s) = out.get_mut(task).and_then(|t| t.scout.as_mut()) {
                    s.withdrawn = true;
                }
            }
            _ => {}
        }
    }
    out
}
