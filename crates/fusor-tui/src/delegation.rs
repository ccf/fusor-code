//! One row for each handover and decision. Journal facts are independent of
//! the current task snapshot. In particular a merge may already be in the
//! folder by the time its approval and merge are first drawn.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use fusor_protocol::Timestamp;
use fusor_protocol::journal::{
    AnswerSource, HoldReason, JournalEntry, LandingId, LandingKind, RecordedAnswer,
};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_secrets::Scanner;
use fusor_store::JournalRecord;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::palette::Palette;
use crate::transcript::{Kind, Row};

mod moves;
#[cfg(test)]
mod tests;

/// Adjacent successful additions form a single plan, including across frames.
pub(crate) fn planned(steps: usize, c: &Palette) -> Row {
    let noun = if steps == 1 { "step" } else { "steps" };
    let mut summary = row(' ', "", format!("Planned {steps} {noun}"), c);
    summary.kind = Kind::Planned;
    summary
}

pub(crate) fn row(mark: char, id: impl Display, text: impl Display, c: &Palette) -> Row {
    let style = match mark {
        '✓' if c.err.fg.is_some() => Style::new().fg(Color::Green),
        '✓' => c.plain,
        '✗' => c.err,
        '?' => c.plain.bold(),
        _ => c.muted(),
    };
    let id = id.to_string();
    let label = if id.is_empty() {
        String::new()
    } else {
        format!("{id}  ")
    };
    let body = if mark == ' ' { c.muted() } else { c.plain };
    Row::styled(
        Kind::Delegation,
        Line::from(vec![
            Span::styled(format!("{mark} "), style),
            Span::styled(label, c.muted()),
            Span::styled(plain(&text.to_string()), body),
        ]),
    )
}

/// Keep a reason on one logical row, even when it quotes multiline diagnostics.
/// The session retains the object names and transfer sizes.
pub(crate) fn plain(text: &str) -> String {
    let cleaned = without_payloads(text);
    let mut words = cleaned
        .split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|s| !s.is_empty())
        .peekable();
    let mut kept = vec![];
    while let Some(word) = words.next() {
        let value = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if value.parse::<u64>().is_ok()
            && words
                .next_if(|s| {
                    matches!(
                        s.trim_matches(|c: char| !c.is_ascii_alphabetic()),
                        "bytes" | "byte" | "KiB" | "MiB"
                    )
                })
                .is_some()
        {
            continue;
        }
        kept.push(word);
    }
    kept.join(" ")
}

/// Keep the task id separate from free text until after redaction.
#[derive(Debug)]
pub(crate) struct Notice {
    mark: char,
    id: String,
    text: String,
    pub resolution: Option<LandingId>,
}

impl Notice {
    pub(crate) fn new(mark: char, id: impl Display, text: impl Into<String>) -> Self {
        Self {
            mark,
            id: id.to_string(),
            text: text.into(),
            resolution: None,
        }
    }

    pub(crate) fn parked(task: TaskId, reason: &str) -> Self {
        Self::new('→', task, format!("Parked: {}", pause_reason(reason)))
    }

    pub(crate) fn stopped(reason: &str) -> Self {
        Self::new('✗', "", format!("Delegation stopped: {reason}"))
    }

    fn resolved(mut self, landing: LandingId) -> Self {
        self.resolution = Some(landing);
        self
    }

    pub(crate) fn draw(&self, c: &Palette, scanner: Option<&Scanner>) -> Row {
        let clean = scanner.map(|s| s.redact(&self.text).text);
        let text = clean.as_ref().unwrap_or(&self.text);
        if self.mark == ' ' {
            // Public scout evidence is already escaped. A quote must keep
            // its literal whitespace, brackets and punctuation.
            return Row::styled(
                Kind::Delegation,
                Line::from(vec![
                    Span::styled("  ", c.muted()),
                    Span::raw(""),
                    Span::styled(text.clone(), c.muted()),
                ]),
            );
        }
        row(self.mark, &self.id, text, c)
    }
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::new(' ', "", text)
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub queries: crate::QueryProgress,
    // A poll can end between the move and its reason or replacement id.
    cancelled: BTreeMap<TaskId, (u64, Timestamp)>,
    refused: BTreeSet<TaskId>,
    /// Only keyed merge answers count. A command in the same task has no key.
    approved: BTreeMap<TaskId, AnswerSource>,
    overridden: BTreeSet<TaskId>,
    rebased: BTreeSet<TaskId>,
    landings: BTreeMap<LandingId, String>,
    files: BTreeMap<LandingId, Vec<std::path::PathBuf>>,
    held: BTreeSet<LandingId>,
}

impl Progress {
    pub(crate) fn notes(
        &mut self,
        records: &[JournalRecord],
        replay: bool,
    ) -> Vec<(Timestamp, Notice)> {
        let mut notes = Vec::new();
        let mut pending = std::mem::take(&mut self.cancelled);
        let mut queries = std::mem::take(&mut self.queries);
        queries.visit(records, false, replay, |r, evidence| {
            match &r.entry {
                JournalEntry::TaskMoved {
                    task,
                    event,
                    to: TaskState::Cancelled,
                    ..
                } if event == "Cancel" => {
                    self.cancelled.insert(*task, (r.seq, r.ts));
                }
                JournalEntry::Cancelled { task, .. } | JournalEntry::TaskRestarted { task, .. } => {
                    pending.remove(task);
                    self.cancelled.remove(task);
                }
                _ => {}
            }
            if let JournalEntry::Reconciled { report } = &r.entry
                && let Some((id, reason)) =
                    report.split_once(" policy rebuild: its sidekick policy could not be built ")
                && let Ok(id) = id.parse::<TaskId>()
            {
                pending.remove(&id);
                self.cancelled.remove(&id);
                notes.push((
                    r.seq,
                    r.ts,
                    Notice::new(
                        '✗',
                        id,
                        format!("Could not rebuild the sidekick policy {reason}"),
                    ),
                ));
            } else if let Some(note) = self.note(&r.entry) {
                notes.push((r.seq, r.ts, note));
            }
            notes.extend(
                evidence
                    .into_iter()
                    .map(|line| (r.seq, r.ts, Notice::new(' ', "", line))),
            );
        });
        self.queries = queries;
        if replay {
            pending.append(&mut self.cancelled);
        }
        if !pending.is_empty() {
            notes.extend(
                pending
                    .into_iter()
                    .map(|(id, (seq, ts))| (seq, ts, Notice::new('✗', id, "Cancelled"))),
            );
            notes.sort_by_key(|(seq, ..)| *seq);
        }
        notes.into_iter().map(|(_, ts, n)| (ts, n)).collect()
    }

    fn landing(&self, mark: char, landing: LandingId, text: impl Into<String>) -> Notice {
        let id = self.landings.get(&landing).map_or("", String::as_str);
        Notice::new(mark, id, text)
    }

    pub(crate) fn note(&mut self, e: &JournalEntry) -> Option<Notice> {
        use JournalEntry::*;
        let note = match e {
            TaskClaimed { task, brief, .. } => {
                let title = brief.goal.lines().next().unwrap_or("").trim();
                Notice::new(
                    '→',
                    task,
                    if title.is_empty() {
                        "Task queued"
                    } else {
                        title
                    },
                )
            }
            TaskMoved {
                task,
                from,
                to,
                event,
                ..
            } => {
                if self.refused.remove(task) && event == "ExecutableConfigRefused" {
                    return None;
                }
                let answer = if *to != TaskState::MergeQueue || *from != TaskState::MergeQueue {
                    self.approved.remove(task)
                } else {
                    None
                };
                if *to == TaskState::Running {
                    self.overridden.remove(task);
                    self.rebased.remove(task);
                } else if event == "PatchChanged"
                    && *from == TaskState::MergeQueue
                    && *to == TaskState::Review
                {
                    // The rebased packet can carry checks from the old patch.
                    self.rebased.insert(*task);
                }
                let (mark, mut text) = moves::describe(*from, *to, event)?;
                if answer == Some(AnswerSource::User) && *from == TaskState::MergeQueue {
                    text = match event.as_str() {
                        "MergeConflict" => "You said yes, but the merge has a conflict",
                        "MergeFlaky" => "You said yes, but the merge failed again",
                        "MergeGatesFailed" => {
                            "You said yes, but checks failed on the combined changes"
                        }
                        "PatchChanged" => {
                            "You said yes, but the change differs after rebase and needs review"
                        }
                        _ => text,
                    };
                }
                if event == "Accept" && self.rebased.contains(task) {
                    text = "The lead accepted the rebased change";
                } else if event == "Accept" && self.overridden.contains(task) {
                    text = "Accepted by the lead after overriding checks";
                }
                Notice::new(mark, task, text)
            }
            TaskResult { task, result } => {
                use fusor_protocol::task::{CheckOutcome, Status};
                let failures = result
                    .checks
                    .iter()
                    .filter_map(|(cmd, outcome)| {
                        let why = match outcome {
                            CheckOutcome::Pass => return None,
                            CheckOutcome::Fail => "failed",
                            CheckOutcome::Timeout => "timed out",
                            CheckOutcome::Infra => "could not run",
                            CheckOutcome::Flaky => "inconsistent results",
                        };
                        Some(format!("{cmd} ({why})"))
                    })
                    .collect::<Vec<_>>();
                if !failures.is_empty() {
                    Notice::new('✗', task, format!("Check results: {}", failures.join(", ")))
                } else if matches!(
                    result.status,
                    Status::Blocked | Status::Failed | Status::OverBudget
                ) && !result.report.notes.trim().is_empty()
                {
                    Notice::new(
                        '✗',
                        task,
                        format!("Sidekick report: {}", result.report.notes),
                    )
                } else {
                    return None;
                }
            }
            Approval {
                task: Some(task),
                answer,
                exec_key: Some(_),
                ..
            } => {
                self.approved.remove(task);
                self.refused.remove(task);
                if let RecordedAnswer::No { comment } = &answer.answer {
                    self.refused.insert(*task);
                    let who = match answer.source {
                        AnswerSource::User => "You declined the merge",
                        AnswerSource::Reviewer => "The reviewer declined the merge",
                        _ => "The merge was not approved",
                    };
                    let why = comment.as_ref().map_or(String::new(), |s| format!(": {s}"));
                    Notice::new('✗', task, format!("{who}{why}"))
                } else {
                    self.approved.insert(*task, answer.source);
                    return None;
                }
            }
            Merged { task, .. } => {
                let what = match self.approved.remove(task) {
                    Some(AnswerSource::User) => "You said yes: merged",
                    Some(AnswerSource::Reviewer) => "The reviewer approved: merged",
                    Some(AnswerSource::UpFront) => "A rule allowed it: merged",
                    Some(AnswerSource::Unavailable) | None => "Merged",
                };
                Notice::new('✓', task, format!("{what} in Fusor's private copy"))
            }
            GateOverride { task, reason, .. } => {
                self.overridden.insert(*task);
                Notice::new(
                    '→',
                    task,
                    format!("The lead overrode failing checks: {reason}"),
                )
            }
            RouterOverride {
                step,
                advice,
                reason,
            } => Notice::new(
                '→',
                step,
                format!("The lead chose to delegate: {reason} (the router said: {advice})"),
            ),
            Parked { task, reason } => Notice::parked(*task, reason),
            SyncSkipped { paths: changed } => Notice::new(
                '✗',
                "",
                format!(
                    "Sync skipped, your changes conflict with merged work: {}",
                    paths(changed)
                ),
            ),
            Cancelled { task, reason } => Notice::new('✗', task, format!("Cancelled: {reason}")),
            TaskRestarted { task, new_task, .. } => {
                Notice::new('→', task, format!("Restarted as {new_task}"))
            }
            SupervisorStopped { reason } => Notice::stopped(reason),
            LandingQueued { landing, kind } => {
                let ids = match kind {
                    LandingKind::Merge { task, .. } => task.to_string(),
                    LandingKind::Final { tasks, .. } => tasks
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    LandingKind::Revert { of, .. } => {
                        return Some(self.landing('→', *of, format!("Queued a revert of {of}")));
                    }
                };
                self.landings.insert(*landing, ids);
                self.landing('→', *landing, format!("Queued {landing} for your folder"))
            }
            LandingIntent { landing, files, .. } => {
                self.files
                    .insert(*landing, files.iter().map(|f| f.path.clone()).collect());
                return None;
            }
            LandingHeld {
                landing, reason, ..
            } => {
                self.files.remove(landing);
                let again = !self.held.insert(*landing);
                let state = match reason {
                    HoldReason::TreeMoved { landed_paths, .. }
                    | HoldReason::WriteFailed { landed_paths, .. }
                    | HoldReason::BranchChanged { landed_paths }
                        if !landed_paths.is_empty() =>
                    {
                        "partly written, held"
                    }
                    _ if again => "still held",
                    _ => "held",
                };
                self.landing(
                    '?',
                    *landing,
                    format!("{landing} {state}: {}", hold_text(reason)),
                )
            }
            LandingApproved { landing, .. } => self.landing(
                '→',
                *landing,
                format!("You approved {landing} for your folder"),
            ),
            Landed {
                landing,
                not_landed,
                ..
            } => {
                let files = self.files.remove(landing).unwrap_or_default();
                let mut text = if !files.is_empty() {
                    format!("{landing} applied in your folder: {}", paths(&files))
                } else if not_landed.is_empty() {
                    format!("{landing} applied in your folder")
                } else {
                    format!("{landing} finished")
                };
                if !not_landed.is_empty() {
                    text.push_str(&format!(", not written: {}", paths(not_landed)));
                }
                self.landing(
                    if not_landed.is_empty() { '✓' } else { '✗' },
                    *landing,
                    text,
                )
            }
            LandingReverted {
                landing,
                unrestored,
                error,
                ..
            } => {
                let mut text = format!("{landing} reverted in Fusor's private copy");
                if let Some(e) = error {
                    text.push_str(&format!(", restore failed: {e}"));
                }
                let restored = self.files.remove(landing);
                if !unrestored.is_empty() {
                    if error.is_none() {
                        text.push_str(", your folder or branch changed");
                    }
                    text.push_str(&format!(", not restored: {}", paths(unrestored)));
                } else if let Some(files) = restored
                    && !files.is_empty()
                    && error.is_none()
                {
                    text.push_str(&format!(", restored {}", paths(&files)));
                }
                self.landing(
                    if error.is_none() && unrestored.is_empty() {
                        '✓'
                    } else {
                        '✗'
                    },
                    *landing,
                    text,
                )
            }
            RevertAbandoned { landing, reason } => {
                self.files.remove(landing);
                self.landing(
                    '✗',
                    *landing,
                    format!("Could not revert {landing}: {reason}"),
                )
            }
            FinalRefused { reason, .. } => {
                Notice::new('✗', "", format!("Could not apply the changes: {reason}"))
            }
            _ => return None,
        };
        Some(match e {
            LandingHeld { landing, .. }
            | Landed { landing, .. }
            | LandingReverted { landing, .. }
            | RevertAbandoned { landing, .. } => note.resolved(*landing),
            _ => note,
        })
    }
}

fn paths(list: &[std::path::PathBuf]) -> String {
    list.iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(", ")
}

fn pause_reason(reason: &str) -> &str {
    match reason {
        "user_quit" => "you ended the session",
        "run_limit" => "run limit reached",
        "run_ended" => "the run ended",
        "lead_ended_turn" => "the lead ended its turn",
        "orphaned" => "the session was interrupted",
        "denials" => "too many requests refused",
        "gate_override" => "the lead overrode a check",
        "foreign_process" => "could not confirm all processes had stopped",
        "flags" => "could not verify the change",
        "built_on_superseded" => "an earlier step it depends on changed",
        "exec_config" => "files that can run commands need approval",
        "merge_conflict" => "merge conflict",
        "patch_changed" => "the change differs after rebase",
        "merge_gates_failed" => "checks failed on the combined changes",
        "merge_flaky" => "the merge could not finish",
        "merge_queue" => "waiting to merge",
        "gates" => "checks could not finish",
        "superseded" => "the plan changed",
        _ => reason,
    }
}

fn hold_text(r: &HoldReason) -> String {
    match r {
        HoldReason::Flagged(f) => format!(
            "{} {} to review",
            f.len(),
            if f.len() == 1 { "flag" } else { "flags" }
        ),
        HoldReason::GateOverride => "its checks were overridden".into(),
        HoldReason::TreeMoved { paths: changed, .. } => {
            format!("files changed in your folder: {}", paths(changed))
        }
        HoldReason::WriteFailed { error, .. } => format!("a write failed: {error}"),
        HoldReason::SnapshotFailed { reason } => format!("the snapshot failed: {reason}"),
        HoldReason::BranchChanged { .. } => "your branch changed".into(),
        HoldReason::Requested => "held as requested".into(),
        HoldReason::Reconciled { not_landed, .. } => format!(
            "recovered after {}",
            fusor_supervisor::events::not_landed(*not_landed)
        ),
    }
}

pub(crate) fn critic(line: &str, c: &Palette) -> Option<Row> {
    if line == "The lead skipped critic review for this request." {
        return Some(row(' ', "", line, c));
    }
    let (id, text) = line.split_once(" · ")?;
    let task: TaskId = id.parse().ok()?;
    let mark = if text.starts_with("Critic found no issues.") {
        '✓'
    } else if text.starts_with("Critic review failed")
        || text.starts_with("Critic review timed out")
    {
        '✗'
    } else {
        '→'
    };
    Some(row(mark, task, text, c))
}

/// The supervisor appends the public critic notice after the task packet.
/// Skip entire nonce-delimited fields, including any lookalike lines in a
/// quote, diff or report. A takeover can instead have a standalone notice.
pub(crate) fn review_notice(text: &str, c: &Palette) -> Option<Row> {
    let Some(header) = text.strip_prefix(r#"<fusor_event kind="task" task=""#) else {
        return (!text.contains('\n') && text.contains(" · Critic ")).then(|| critic(text, c))?;
    };
    let (id, _) = header.split_once('"')?;
    let mut rest = text.split_once("</fusor_event>")?.1;
    while let Some(next) = rest.strip_prefix('\n') {
        if let Some(field) = next.strip_prefix(r#"<untrusted-data id=""#) {
            let (nonce, body) = field.split_once('"')?;
            rest = body
                .split_once(&format!(r#"</untrusted-data id="{nonce}">"#))?
                .1;
        } else {
            let (line, tail) = next.split_once('\n').unwrap_or((next, ""));
            if line.starts_with(&format!("{id} · Critic ")) {
                return critic(line, c);
            }
            if !line.starts_with("[fusor: ") {
                break;
            }
            rest = &next[line.len()..];
            if tail.is_empty() {
                break;
            }
        }
    }
    None
}

/// A diagnostic can embed a structured response. Retain its explanation
/// without echoing request fields, identifiers or storage metadata.
fn without_payloads(mut text: &str) -> String {
    let mut out = String::new();
    while let Some(at) = text.find(['{', '[']) {
        out.push_str(&text[..at]);
        if at > 0
            && text[..at]
                .ends_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '/' | '_' | '.'))
        {
            out.push_str(&text[at..at + 1]);
            text = &text[at + 1..];
            continue;
        }
        text = &text[at..];
        let mut stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
        if let Some(Ok(payload)) = stream.next() {
            fn detail(value: &serde_json::Value) -> Option<&str> {
                value.as_str().or_else(|| {
                    ["error", "message", "reason", "detail"]
                        .iter()
                        .find_map(|k| detail(value.get(k)?))
                })
            }
            out.push_str(detail(&payload).unwrap_or("…"));
            text = &text[stream.byte_offset()..];
        } else {
            out.push_str(&text[..1]);
            text = &text[1..];
        }
    }
    out.push_str(text);
    out
}
