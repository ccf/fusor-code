//! The same journalled questions and checked excerpts in chat, on resume and in -p.
//! No sidekick transcript or live file is needed to reconstruct them.

use std::collections::{BTreeMap, BTreeSet};

use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskId, TaskKind, TaskState};
use fusor_store::JournalRecord;

use crate::shown_safely;

/// Follows one session's journal in order.
#[derive(Default)]
pub struct QueryProgress {
    live: BTreeMap<TaskId, TaskState>,
}

impl QueryProgress {
    pub(crate) fn active(&self) -> usize {
        self.live
            .values()
            .filter(|s| {
                matches!(
                    s,
                    TaskState::Queued
                        | TaskState::Setup
                        | TaskState::Running
                        | TaskState::CitationCheck
                )
            })
            .count()
    }

    /// Print runs show the same active count that chat keeps in its status line.
    pub fn print_lines(&mut self, records: &[JournalRecord]) -> Vec<String> {
        self.lines(records, true)
    }

    /// Interrupted scouts do not run again on resume. A later restart will
    /// have a new claim and its own observation IDs.
    pub(crate) fn restore(&mut self, records: &[JournalRecord]) -> Vec<String> {
        let lines = self.lines(records, false);
        self.live.clear();
        lines
    }

    pub(crate) fn lines(&mut self, records: &[JournalRecord], counts: bool) -> Vec<String> {
        // A withdrawal may follow the result in a saved journal. In particular, never
        // replay withdrawn quotes when resuming a session.
        let withdrawn: BTreeSet<_> = records
            .iter()
            .filter_map(|r| match &r.entry {
                JournalEntry::ScoutChecked {
                    task,
                    withdrawn: true,
                    ..
                } => Some(*task),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        for r in records {
            let before = self.active();
            match &r.entry {
                JournalEntry::CopyUnavailable { reason } => out.push(shown_safely(reason)),
                JournalEntry::TaskClaimed {
                    task,
                    envelope,
                    brief,
                } if brief.kind == TaskKind::Query => {
                    let goal = shown_safely(&brief.goal);
                    if let Some(base) = &envelope.base_sha {
                        out.push(format!("Private query · {task} · {base} · {goal}"));
                    } else {
                        self.live.insert(*task, TaskState::Queued);
                        out.push(format!("Scout · {task} · {goal}"));
                    }
                }
                JournalEntry::TaskMoved { task, to, .. } => {
                    if to.is_terminal() {
                        self.live.remove(task);
                    } else if let Some(state) = self.live.get_mut(task) {
                        *state = *to;
                    }
                }
                JournalEntry::ScoutChecked {
                    task,
                    sources,
                    dropped,
                    withdrawn: retracted,
                } => {
                    if *retracted {
                        let what = if *dropped == 0 {
                            "all findings".into()
                        } else {
                            dropped.to_string()
                        };
                        out.push(format!(
                            "Scout · {task} · result withdrawn · {what} dropped"
                        ));
                    } else if !withdrawn.contains(task) {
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
                JournalEntry::TaskResult { task, result }
                    if result.base_sha.is_none() && !withdrawn.contains(task) =>
                {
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
            if counts && self.active() != before {
                out.push(format!("Scouts: {}", self.active()));
            }
        }
        out
    }
}
