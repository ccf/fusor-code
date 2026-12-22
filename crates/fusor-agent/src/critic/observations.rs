//! Commands and direct edits, seen live or read back from the session log.
//! Both take the same path here, except that a resume has no output.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use fusor_protocol::critic::{Call, LandingMark, Ran, Work};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{Decision, LogEvent, Timestamp};
use fusor_store::{LogRecord, SessionId, SessionStore};
use fusor_tools::review::{BashInvocation, RecordedCommand};

use super::{Book, Gaps, Rounds};
use crate::changes::Recovery;

/// Local evidence for one lead request or one takeover. Cloning the command
/// handles for a review leaves the originals available for a marked fix.
#[derive(Default)]
pub(crate) struct Observations {
    pub(crate) commands: Vec<Arc<RecordedCommand>>,
    pub(crate) gaps: Gaps,
    landed: Option<LandingMark>,
}

impl Observations {
    pub(crate) fn command(&mut self, record: RecordedCommand, ran: &Ran) {
        // A landing in the project leaves the checkout of a takeover alone.
        if ran.task.is_none() {
            self.landed(ran.landed);
        }
        if ran.writes {
            self.edited();
        }
        self.commands.push(Arc::new(record));
    }

    /// A landing changes the project without any call by the lead.
    pub(crate) fn landed(&mut self, mark: Option<LandingMark>) {
        if mark.is_some() && mark != self.landed {
            self.edited();
            self.landed = mark;
        }
    }

    pub(crate) fn edited(&self) {
        for earlier in self.commands.iter().rev() {
            if earlier.invocation.predates_edits() {
                break;
            }
            earlier.invocation.mark_predates_edits();
        }
    }
}

/// The task a checkout such as `t1/work` belongs to.
pub(crate) fn task_of(root: &Path) -> Option<TaskId> {
    root.parent()?.file_name()?.to_str()?.parse().ok()
}

/// Whether a task moved here has left its takeover. Failed gates return it to
/// the same one, and so does a task that was only waiting or parked.
fn ends_takeover(to: TaskState) -> bool {
    use TaskState::{Parked, Takeover, TakeoverGates, Waiting};
    !matches!(to, Takeover | TakeoverGates | Parked | Waiting)
}

impl Rounds {
    pub(crate) fn observe_command(&self, task: TaskId, record: RecordedCommand, ran: &Ran) {
        self.book()
            .observed
            .entry(task)
            .or_default()
            .command(record, ran);
    }

    pub(crate) fn observe_unmatched(&self, tasks: &[TaskId]) {
        let mut book = self.book();
        for task in tasks {
            book.observed.entry(*task).or_default().gaps.unmatched = true;
        }
    }

    pub(crate) fn takeover_unseen(&self, tasks: impl Iterator<Item = TaskId>) {
        let mut book = self.book();
        for task in tasks {
            book.observed.entry(task).or_default().gaps.critic_off = true;
        }
    }

    pub(crate) fn takeover_edited(&self, task: TaskId) {
        if let Some(observed) = self.book().observed.get(&task) {
            observed.edited();
        }
    }

    pub fn takeover_commands(&self, task: TaskId) -> (Vec<Arc<RecordedCommand>>, Gaps) {
        self.book()
            .observed
            .get(&task)
            .map(|o| (o.commands.clone(), o.gaps))
            .unwrap_or_default()
    }

    /// Forget a takeover's commands once a move ends it.
    pub fn task_moved(&self, task: TaskId, to: TaskState) {
        if ends_takeover(to) {
            self.book().observed.remove(&task);
        }
    }
}

impl Book {
    /// Only the open request needs its earlier commands. A takeover can
    /// outlive a request or be suspended between runs. Its journal entries say
    /// which records belong to the current one.
    pub(crate) fn restore_calls(
        &mut self,
        store: &SessionStore,
        id: &SessionId,
        log: &[LogRecord],
        mut active: Option<&mut Recovery>,
    ) {
        let mut starts = HashMap::new();
        for entry in store.read_journal(id).unwrap_or_default() {
            if let JournalEntry::TaskMoved { task, to, .. } = entry.entry {
                if ends_takeover(to) {
                    starts.remove(&task);
                } else if to == TaskState::Takeover {
                    starts.entry(task).or_insert(entry.ts);
                }
            }
        }
        let mut open = HashMap::new();
        for record in log {
            match &record.event {
                LogEvent::ToolCall {
                    id,
                    name,
                    input,
                    decision,
                } if !matches!(decision, Decision::Deny { .. })
                    && matches!(name.as_str(), "Bash" | "Write" | "Edit" | "apply_patch") =>
                {
                    open.insert(id, (record, input["command"].as_str()));
                }
                LogEvent::CriticCall { id, call } => {
                    let Some((_, command)) = open.remove(id) else {
                        continue;
                    };
                    let current =
                        |task: &TaskId| starts.get(task).is_some_and(|start| *start <= record.ts);
                    let request = active.as_deref_mut().filter(|r| in_request(r, record));
                    match call {
                        Call::Unrelated => {}
                        Call::Edited(None) => {
                            if let Some(request) = request {
                                request.observations.edited();
                            }
                        }
                        Call::Edited(Some(task)) => {
                            if current(task)
                                && let Some(observed) = self.observed.get(task)
                            {
                                observed.edited();
                            }
                        }
                        Call::Command(ran) => {
                            let recorded = RecordedCommand {
                                invocation: BashInvocation::recovered(
                                    command.unwrap_or_default().to_owned(),
                                    ran.cwd.clone(),
                                ),
                                status: ran.status,
                                output: String::new(),
                            };
                            for task in ran.unmatched.iter().filter(|t| current(t)) {
                                self.observed.entry(*task).or_default().gaps.unmatched = true;
                            }
                            if let Some(task) = &ran.task {
                                if current(task) {
                                    self.observed
                                        .entry(*task)
                                        .or_default()
                                        .command(recorded, ran);
                                }
                            } else if let Some(request) = request {
                                request.observations.command(recorded, ran);
                            }
                        }
                    }
                }
                // An old log has no records of this kind. A failed edit
                // changed nothing.
                LogEvent::ToolResult { id, is_error, .. } => {
                    if let Some((call, command)) = open.remove(id)
                        && (command.is_some() || !is_error)
                    {
                        self.lost(active.as_deref_mut(), &starts, call, command.is_some());
                    }
                }
                // A call that never returned may still have written its file.
                LogEvent::SessionResumed { .. } => {
                    for (_, (call, command)) in open.drain() {
                        self.lost(active.as_deref_mut(), &starts, call, command.is_some());
                    }
                }
                _ => {}
            }
        }
        for (call, command) in open.into_values() {
            self.lost(active.as_deref_mut(), &starts, call, command.is_some());
        }
    }

    /// Nothing says what this call did, or which work it belonged to. A
    /// command is missing. After an edit every earlier check may be out of
    /// date, and saying so is safer than calling it current.
    fn lost(
        &mut self,
        active: Option<&mut Recovery>,
        starts: &HashMap<TaskId, Timestamp>,
        call: &LogRecord,
        command: bool,
    ) {
        let request = active.filter(|r| in_request(r, call));
        if command {
            if let Some(request) = request {
                request.observations.gaps.before_resume = true;
            }
            for (task, start) in starts {
                if call.ts >= *start {
                    self.observed.entry(*task).or_default().gaps.before_resume = true;
                }
            }
        } else {
            for observed in request
                .map(|r| &r.observations)
                .into_iter()
                .chain(self.observed.values())
            {
                observed.edited();
            }
        }
    }
}

fn in_request(request: &Recovery, record: &LogRecord) -> bool {
    matches!(request.work, Work::Request { seq, .. } if record.seq >= seq)
}
