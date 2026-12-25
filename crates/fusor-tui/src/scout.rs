//! The same journalled questions and checked excerpts in chat, on resume and in -p.
//! No sidekick transcript or live file is needed to reconstruct them.

use std::collections::{BTreeMap, BTreeSet};

use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{Status, TaskId, TaskKind, TaskState};
use fusor_store::JournalRecord;

use crate::shown_safely;

/// Follows one session's journal in order.
#[derive(Default)]
pub struct QueryProgress {
    live: BTreeMap<TaskId, Scout>,
    pub(crate) withdrawn: BTreeSet<TaskId>,
}

enum Scout {
    Active,
    Paused,
    // A journal poll can end after TaskResult but before Delivered. Hold
    // the sources and quotes until the move confirms delivery.
    Checking(Vec<String>),
}

impl QueryProgress {
    pub(crate) fn active(&self) -> usize {
        self.live
            .values()
            .filter(|s| !matches!(s, Scout::Paused))
            .count()
    }

    /// Print runs show the same active count that chat keeps in its status line.
    pub fn print_lines(&mut self, records: &[JournalRecord]) -> Vec<String> {
        let mut lines = Vec::new();
        self.visit(records, true, false, |_, rows| lines.extend(rows));
        lines
    }

    /// Preserve record order when interleaving evidence with task decisions.
    /// Only the print view needs its own claim lines and scout counts.
    pub(crate) fn visit(
        &mut self,
        records: &[JournalRecord],
        print: bool,
        replay: bool,
        mut emit: impl FnMut(&JournalRecord, Vec<String>),
    ) {
        // Chat must also remember earlier withdrawals if a report arrives
        // late. The print view continues to consider just its current read.
        let mut withdrawn = if print {
            BTreeSet::new()
        } else {
            std::mem::take(&mut self.withdrawn)
        };
        withdrawn.extend(records.iter().filter_map(|r| match &r.entry {
            JournalEntry::ScoutChecked {
                task,
                withdrawn: true,
                ..
            } => Some(*task),
            // Chat can redraw between this move and the supervisor's
            // separate ScoutChecked withdrawal. Withhold evidence now.
            JournalEntry::TaskMoved {
                task,
                to: TaskState::Cancelled | TaskState::Abandoned,
                ..
            } if !print => Some(*task),
            _ => None,
        }));
        for r in records {
            let mut out = Vec::new();
            let before = self.active();
            match &r.entry {
                JournalEntry::SnapshotProgress {
                    entries,
                    bytes_read,
                } if !replay => {
                    if !print {
                        out.push(format!("Preparing a private copy · {entries} entries"));
                    } else {
                        out.push(format!(
                            "Preparing a private copy · {entries} entries · {} MiB read",
                            bytes_read >> 20
                        ));
                    }
                }
                JournalEntry::CopyUnavailable { reason } => out.push(shown_safely(reason)),
                JournalEntry::TaskClaimed {
                    task,
                    envelope,
                    brief,
                    ..
                } if brief.kind == TaskKind::Query => {
                    if envelope.base_sha.is_none() {
                        self.live.insert(*task, Scout::Active);
                    }
                    if print {
                        let goal = shown_safely(&brief.goal);
                        if let Some(base) = &envelope.base_sha {
                            out.push(format!("Private query · {task} · {base} · {goal}"));
                        } else {
                            out.push(format!("Scout · {task} · {goal}"));
                        }
                    }
                }
                JournalEntry::TaskMoved {
                    task, to, event, ..
                } => {
                    if to.is_terminal() {
                        if let Some(Scout::Checking(rows)) = self.live.remove(task)
                            && *to == TaskState::Delivered
                            && !withdrawn.contains(task)
                        {
                            out.extend(rows);
                        }
                    } else if let Some(state) = self.live.get_mut(task) {
                        // ProviderPause leaves the state unchanged. Reopening
                        // plan access alone does not restart a paused scout.
                        *state = match to {
                            TaskState::CitationCheck => Scout::Checking(Vec::new()),
                            TaskState::Queued | TaskState::Setup | TaskState::Running
                                if event != "ProviderPause" =>
                            {
                                Scout::Active
                            }
                            _ => Scout::Paused,
                        };
                    }
                }
                JournalEntry::ScoutChecked {
                    task,
                    sources,
                    dropped,
                    withdrawn: retracted,
                } => {
                    if *retracted {
                        self.live.remove(task);
                        let what = if *dropped == 0 {
                            "all findings".into()
                        } else {
                            dropped.to_string()
                        };
                        out.push(format!(
                            "Scout · {task} · result withdrawn · {what} dropped"
                        ));
                    } else if !withdrawn.contains(task) {
                        let out = match self.live.get_mut(task) {
                            Some(Scout::Checking(rows)) => rows,
                            _ => &mut out,
                        };
                        for source in sources {
                            out.push(format!(
                                "Source · {task} · {}",
                                shown_safely(&source.summary())
                            ));
                        }
                        if *dropped > 0 {
                            out.push(format!("Scout · {task} · {dropped} dropped"));
                        }
                    }
                }
                JournalEntry::TaskResult { task, result } if result.base_sha.is_none() => {
                    // The chat visitor can also show notes from a blocked
                    // report. Withdraw the entire packet, including those notes.
                    if withdrawn.contains(task) {
                        continue;
                    }
                    // Older journals moved to Delivered before TaskResult.
                    // A blocked scout can report without ending its task.
                    let out = match self.live.get_mut(task) {
                        Some(Scout::Checking(rows)) if result.status == Status::Done => rows,
                        _ => &mut out,
                    };
                    let findings = &result.report.findings;
                    let count = findings.len();
                    let noun = if count == 1 { "finding" } else { "findings" };
                    out.push(format!(
                        "Checked {count} {noun} · {task} · {}",
                        r.ts.rfc3339_seconds()
                    ));
                    for f in findings {
                        let id = shown_safely(&f.path.to_string_lossy());
                        let quote = shown_safely(&f.quote.replace('\n', "\\n"));
                        out.push(format!(
                            "  {id} lines {}–{} · “{quote}”",
                            f.start_line, f.end_line
                        ));
                    }
                }
                _ => {}
            }
            if print && self.active() != before {
                out.push(format!("Scouts: {}", self.active()));
            }
            emit(r, out);
        }
        if !print {
            self.withdrawn = withdrawn;
        }
        // Interrupted scouts do not run again on resume.
        if replay {
            self.live.clear();
        }
    }
}
