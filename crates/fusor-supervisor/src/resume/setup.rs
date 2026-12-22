//! Recover a checkout interrupted before the task ever ran.

use super::{Event, GitSha, J, JournalRecord, S, Supervisor, TaskId, lock};
use crate::task::Task;
use fusor_git::{GitError, TasksRoot, fusorignore, task_fs};
use fusor_tools::reap::MARK_FILE;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "setup/cgroup.rs"]
mod cgroup;

/// How long cleanup competes with a checkout process that outlived Fusor.
const SETTLE: Duration = Duration::from_secs(10);

struct Setup {
    base: GitSha,
    started: bool,
    /// Proves the identity of the task, not the completion of a checkout: the
    /// marker survives a failed setup and its retry.
    marked: bool,
}

/// Recognize only the part of the task's history before its first run.
/// Any child session, result or unexpected transition rules out discarding work.
fn before_run(task: &Task, session: &str, journal: &[JournalRecord]) -> Option<Setup> {
    if !matches!(task.state, S::Setup | S::Queued) || !task.sessions.is_empty() || task.delivered {
        return None;
    }
    let name = format!("{session}/{}", task.id);
    let mut base = None;
    let mut started = false;
    let mut marked = false;
    for record in journal {
        match &record.entry {
            J::TaskClaimed {
                task: id, envelope, ..
            } if *id == task.id => {
                if base.is_some() || envelope != &task.envelope {
                    return None;
                }
                base = envelope.base_sha.clone();
            }
            J::TaskResult { task: id, .. }
            | J::CriticPending { task: id, .. }
            | J::MergeIntent { task: id, .. }
            | J::Merged { task: id, .. }
                if *id == task.id =>
            {
                return None;
            }
            J::MarkCreated {
                mark,
                dev,
                ino,
                born,
                ..
            } if *mark == name => {
                let reopened = task.mark.as_ref()?;
                if marked || reopened.id() != (*dev, *ino) || Some(reopened.born()) != *born {
                    return None;
                }
                marked = true;
            }
            J::TaskMoved {
                task: id,
                from,
                to,
                event,
                ..
            } if *id == task.id => match (from, to) {
                (S::Queued, S::Setup) if base.is_some() && event == "SetupNeeded" => {
                    started = true;
                }
                (S::Setup, S::Queued) if event == "SetupDone" => {}
                (S::Setup, S::LeadDecision) if event == "SetupFailed" => {}
                (S::LeadDecision, S::Queued)
                    if matches!(event.as_str(), "Answer" | "RaiseBudget") => {}
                (S::Parked, S::Setup) if started => {}
                (S::Queued | S::Setup | S::LeadDecision, S::Parked)
                | (S::Parked, S::Queued | S::LeadDecision) => (),
                _ => return None,
            },
            _ => (),
        }
    }
    if marked != task.mark.is_some() {
        return None;
    }
    Some(Setup {
        base: base?,
        started,
        marked,
    })
}

/// A `git checkout` started by a killed Fusor can still be writing into the
/// tree, so a folder just emptied may have gained a file. Its writes stop
/// when it finishes or when its folder is gone.
fn remove_settled(root: &TasksRoot, parent: &Path, name: &str) -> io::Result<()> {
    let end = Instant::now() + SETTLE;
    loop {
        match task_fs::remove_tree(root, parent, name) {
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

impl Supervisor {
    /// Set up a queued task that has never run, after a restart or a failed
    /// setup, clearing what an earlier setup left. A failure leaves the task
    /// with the lead, and an answer comes back here to try again.
    pub(crate) async fn resume_checkout(self: Arc<Self>, id: TaskId) {
        let sup = self.clone();
        let ready = crate::supervisor::blocking(move || sup.recover_checkout(id))
            .await
            .unwrap_or_else(|| Err("checking the unfinished checkout failed".to_owned()));
        if let Err(e) = ready {
            if self.task_state(id) == Some(S::Queued)
                && self.move_task(id, Event::SetupNeeded).is_err()
            {
                return;
            }
            if let Ok(state) = self.move_task(id, Event::SetupFailed) {
                self.failure_event(id, state, "could not be set up", &e);
            }
            return;
        }
        self.drive(id).await;
    }

    /// Check the locked journal itself. A stale view could omit a recorded
    /// marker, an earlier sidekick or the start of another checkout.
    ///
    /// Even a checkout recorded as done is built again. SetupDone is synced to
    /// disk but the files are not, so a power loss can keep the record and lose
    /// files, and older versions could record it merely because work/ existed.
    /// No sidekick has run here, so there is no work to lose.
    fn recover_checkout(&self, id: TaskId) -> Result<(), String> {
        let records = self
            .store
            .read_journal(self.lead.id())
            .map_err(|e| e.to_string())?;
        let setup = before_run(&lock(&self.state).tasks[&id], &self.session, &records)
            .ok_or_else(|| format!("cannot verify an unfinished checkout for {id}"))?;
        if !setup.started {
            return Ok(());
        }
        self.discard_setup(id, &setup).map_err(|e| e.to_string())
    }

    fn discard_setup(&self, id: TaskId, setup: &Setup) -> Result<(), GitError> {
        let base = &setup.base;
        let copy = self.private();
        let h = &copy.harness;
        let pin = self.base_pin(id);
        let filtered = fusorignore::filtered_pin(&pin);
        for name in [&pin, &filtered] {
            h.clear_stale_lock(name)?;
        }
        let pinned = h.direct_ref(&pin)?;
        let checkout = h.direct_ref(&filtered)?;
        if pinned.as_ref().is_some_and(|old| old != base) {
            return Err(GitError::Refused(format!("unexpected base pin for {id}")));
        }
        if let Some(sha) = &checkout {
            // The old filter could only delete paths. Rules and link targets
            // may have changed, so apply today's exclusions only when rebuilding.
            let changes = h.diff_tree(base, sha)?;
            if pinned.is_none()
                || (!copy.user.is_private() && changes.is_empty())
                || !h.is_filtered_checkout(sha)?
                || changes.iter().any(|change| change.status != 'D')
            {
                return Err(GitError::Refused(format!(
                    "unexpected filtered pin for {id}"
                )));
            }
        }
        // Retrying a failed setup keeps its verified marker and directories.
        // A first setup must create them again, including the marker's cgroup.
        if !setup.marked {
            cgroup::remove_empty(&format!("{}/{id}", self.session))?;
        }
        let dir = self.task_dir(id);
        remove_settled(&copy.root, &dir, "work")?;
        if !setup.marked {
            for name in [MARK_FILE, "notes", "cache", "tmp"] {
                task_fs::remove_tree(&copy.root, &dir, name)?;
            }
        }
        // A second crash during cleanup must not strand a filtered pin alone.
        if let Some(sha) = checkout {
            h.unpin_if(&filtered, &sha)?;
        }
        if let Some(sha) = pinned {
            h.unpin_if(&pin, &sha)?;
        }
        Ok(())
    }
}
