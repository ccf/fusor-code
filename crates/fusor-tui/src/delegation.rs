//! One row for each handover and decision. Journal facts are independent of
//! the current task snapshot. In particular a merge may already be in the
//! folder by the time its approval and merge are first drawn.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Display;
use std::time::{Duration, Instant};

use fusor_protocol::Timestamp;
use fusor_protocol::journal::{
    AnswerSource, HoldReason, JournalEntry, LandingId, LandingKind, RecordedAnswer,
};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_secrets::Scanner;
use fusor_store::JournalRecord;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::landings::Reported;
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

pub(crate) fn row(mark: char, id: impl Display, text: impl AsRef<str>, c: &Palette) -> Row {
    Notice::new(mark, id, text).draw(c, None)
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

/// Decoding a diagnostic can reveal a secret absent from the raw event.
/// Scan the final text once, including outcomes printed as the chat closes.
pub(crate) fn redacted(text: &str, scanner: Option<&Scanner>) -> String {
    scanner.map_or_else(|| text.to_owned(), |s| s.redact(text).text)
}

/// Scan a display copy before quoting can split a known value.
pub(crate) fn shown_json(mut value: serde_json::Value, scanner: Option<&Scanner>) -> String {
    if let Some(scanner) = scanner {
        fusor_agent::scanning::redact_json(scanner, &mut value);
    }
    shown_text(&value.to_string(), scanner)
}

/// A valid id can still contain a known secret. Keep the original for
/// matching the request to its result, and scan only the displayed label.
pub(crate) fn id_label(id: &str, scanner: Option<&Scanner>) -> String {
    if id.is_empty() {
        return String::new();
    }
    format!("{}  ", redacted(id, scanner))
}

/// Formatting a literal can both break a match and create a new one.
fn literal(text: &str, scanner: Option<&Scanner>, format: impl FnOnce(&str) -> String) -> String {
    let raw = redacted(text, scanner);
    let drawn = format(&raw);
    if drawn != raw {
        redacted(&drawn, scanner)
    } else {
        drawn
    }
}

/// Task titles and plan reasons keep their spaces and punctuation.
pub(crate) fn task_title(title: &str, scanner: Option<&Scanner>) -> String {
    literal(title, scanner, |text| {
        // Titles normally come from the first line of the goal. If given
        // multiple lines, mark controls visibly rather than joining words.
        if text.contains(['\n', '\r']) {
            return crate::shown_safely(text);
        }
        crate::words::drawn(text.trim())
            .filter(|&ch| !fusor_config::direction_mark(ch))
            .collect()
    })
}

/// File names can contain terminal controls. Escape them only after scanning.
pub(crate) fn shown_text(text: &str, scanner: Option<&Scanner>) -> String {
    literal(text, scanner, crate::shown_safely)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Message,
    Label,
    Evidence(TaskId),
    Restart(TaskId),
    Waiting(LandingId),
    Settled(LandingId),
}

/// Keep the task id separate from free text until after redaction.
#[derive(Debug)]
pub(crate) struct Notice {
    kind: NoticeKind,
    mark: char,
    id: String,
    text: String,
    resolution: Option<(LandingId, Reported)>,
    hold: Option<Box<HoldReason>>,
}

impl Notice {
    pub(crate) fn new(mark: char, id: impl Display, text: impl AsRef<str>) -> Self {
        Self::literal(mark, id, plain(text.as_ref()))
    }

    /// Quotes and file names keep their spaces, brackets and punctuation,
    /// even when they look like JSON. Escape controls when drawing.
    pub(crate) fn literal(mark: char, id: impl Display, text: impl Into<String>) -> Self {
        Self {
            kind: NoticeKind::Message,
            mark,
            id: id.to_string(),
            text: text.into(),
            resolution: None,
            hold: None,
        }
    }

    /// Use the task list's formatter for a goal or a plan reason.
    pub(crate) fn label(mark: char, id: impl Display, text: impl Into<String>) -> Self {
        Self {
            kind: NoticeKind::Label,
            ..Self::literal(mark, id, text)
        }
    }

    pub fn withdrawn(&self, tasks: &BTreeSet<TaskId>) -> bool {
        matches!(self.kind, NoticeKind::Evidence(id) if tasks.contains(&id))
    }

    /// Apply a landing outcome once, even when its row must wait.
    pub fn register(&mut self, landings: &mut crate::landings::LandingView) -> bool {
        self.resolution
            .take()
            .is_none_or(|(id, what)| landings.show_report(id, what, self.hold.as_deref()))
    }

    /// The journal can be one poll ahead of the landing list.
    pub(crate) fn awaiting_reminder(&self, view: &crate::landings::LandingView) -> bool {
        !self.id.is_empty()
            && matches!(self.resolution, Some((id, Reported::Held)) if view.awaiting_hold(id))
    }

    pub(crate) fn restart(task: TaskId, state: TaskState) -> Self {
        let mut note = Self::new('→', task, moves::restart(state));
        note.kind = NoticeKind::Restart(task);
        note
    }

    pub(crate) fn parked(task: TaskId, reason: &str) -> Self {
        Self::new('→', task, format!("Parked: {}", pause_reason(reason)))
    }

    pub(crate) fn stopped(reason: &str) -> Self {
        Self::new('✗', "", format!("Delegation stopped: {reason}"))
    }

    pub(crate) fn draw(&self, c: &Palette, scanner: Option<&Scanner>) -> Row {
        let text = if let Some(reason) = self.hold.as_deref() {
            let why = hold_text(reason, scanner);
            shown_text(&format!("{}: {why}", self.text), scanner)
        } else if matches!(self.kind, NoticeKind::Label) {
            let title = task_title(&self.text, scanner);
            if title.is_empty() {
                "Task queued".into()
            } else {
                title
            }
        } else {
            shown_text(&self.text, scanner)
        };
        let mark = self.mark;
        let style = match mark {
            '✓' if c.err.fg.is_some() => Style::new().fg(Color::Green),
            '✓' => c.plain,
            '✗' => c.err,
            '?' => c.plain.bold(),
            _ => c.muted(),
        };
        let label = id_label(&self.id, scanner);
        let body = if mark == ' ' { c.muted() } else { c.plain };
        Row::styled(
            Kind::Delegation(self.kind),
            Line::from(vec![
                Span::styled(format!("{mark} "), style),
                Span::styled(label, c.muted()),
                Span::styled(text, body),
            ]),
        )
    }
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::literal(' ', "", text)
    }
}

/// Interleave the journal with the lead's log, preserving each stream's
/// own order. At equal times show the journal first. A missing boundary
/// means the lead has no more recorded rows waiting for display.
#[derive(Default)]
pub(crate) struct Timeline(VecDeque<(Timestamp, Notice)>);

impl Timeline {
    pub fn new(notes: Vec<(Timestamp, Notice)>) -> Self {
        Self(notes.into())
    }

    pub fn push(&mut self, at: Timestamp, note: Notice) {
        self.0.push_back((at, note));
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn through(&mut self, until: Option<Timestamp>) -> impl Iterator<Item = Notice> {
        std::iter::from_fn(move || {
            self.0
                .pop_front_if(|(at, _)| until.is_none_or(|t| *at <= t))
                .map(|(_, n)| n)
        })
    }
}

enum Checks {
    Passed(u8),
    // PatchChanged copies the old outcomes into the new review packet.
    Inherited,
}

/// How long a queue may stand still before the chat says so. A sound write
/// can take seconds on a busy machine, and a failure is told at once.
pub(crate) struct Patience(pub(crate) Duration);

impl Default for Patience {
    fn default() -> Self {
        Self(Duration::from_secs(5))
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
    checks: BTreeMap<TaskId, Checks>,
    landings: BTreeMap<LandingId, String>,
    // A queued change usually gets its own outcome on the next safe point.
    // Keep its place only while the queue is making progress.
    queued: BTreeMap<LandingId, (u64, Timestamp, Notice)>,
    waiting_since: Option<Instant>,
    pub(crate) patience: Patience,
    files: BTreeMap<LandingId, Vec<std::path::PathBuf>>,
    held: BTreeSet<LandingId>,
}

impl Progress {
    pub(crate) fn notes(
        &mut self,
        records: &[JournalRecord],
        replay: bool,
    ) -> Vec<(Timestamp, Notice)> {
        self.notes_at(records, replay, Instant::now(), || None)
    }

    pub(crate) fn notes_at(
        &mut self,
        records: &[JournalRecord],
        replay: bool,
        now: Instant,
        failed_head: impl FnOnce() -> Option<LandingId>,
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
            } else if let Some(mut note) = self.note(&r.entry) {
                if let JournalEntry::TaskResult { task, result } = &r.entry
                    && result.base_sha.is_none()
                {
                    note.kind = NoticeKind::Evidence(*task);
                }
                if let JournalEntry::LandingQueued { landing, kind } = &r.entry
                    && !matches!(kind, LandingKind::Revert { .. })
                {
                    self.queued.insert(*landing, (r.seq, r.ts, note));
                } else {
                    if let Some((id, Reported::Held | Reported::Landed | Reported::Reverted)) =
                        note.resolution
                    {
                        self.queued.remove(&id);
                        self.waiting_since = None;
                    }
                    notes.push((r.seq, r.ts, note));
                }
            }
            for line in evidence {
                let mut note = Notice::literal(' ', "", line);
                // Checked rows can be released by Delivered on a later poll.
                if let JournalEntry::ScoutChecked {
                    task,
                    withdrawn: false,
                    ..
                }
                | JournalEntry::TaskMoved { task, .. }
                | JournalEntry::TaskResult { task, .. } = &r.entry
                {
                    note.kind = NoticeKind::Evidence(*task);
                }
                notes.push((r.seq, r.ts, note));
            }
        });
        self.queries = queries;
        if replay {
            pending.append(&mut self.cancelled);
        }
        let blocked = self.held.first().copied();
        let flush = replay
            || self.queued.first_key_value().is_some_and(|(&next, _)| {
                let since = *self.waiting_since.get_or_insert(now);
                now.duration_since(since) >= self.patience.0
                    || failed_head().is_some_and(|id| id <= next)
            });
        if !pending.is_empty() || (!self.queued.is_empty() && (flush || blocked.is_some())) {
            notes.extend(
                self.queued
                    .extract_if(.., |id, _| flush || blocked.is_some_and(|b| b < *id))
                    .map(|(_, n)| n),
            );
            notes.extend(
                pending
                    .into_iter()
                    .map(|(id, (seq, ts))| (seq, ts, Notice::new('✗', id, "Cancelled"))),
            );
            notes.sort_by_key(|(seq, ..)| *seq);
        }
        if self.queued.is_empty() {
            self.waiting_since = None;
        }
        notes.into_iter().map(|(_, ts, n)| (ts, n)).collect()
    }

    fn landing(&self, mark: char, landing: LandingId, text: impl Into<String>) -> Notice {
        let id = self.landings.get(&landing).map_or("", String::as_str);
        Notice::literal(mark, id, text)
    }

    pub(crate) fn note(&mut self, e: &JournalEntry) -> Option<Notice> {
        use JournalEntry::*;
        let mut note = match e {
            TaskClaimed { task, brief, .. } => {
                Notice::label('→', task, brief.goal.lines().next().unwrap_or(""))
            }
            TaskMoved {
                task,
                from,
                to,
                event,
                attempt,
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
                match (event.as_str(), *from, *to) {
                    ("GatesPassed", TaskState::Gates, TaskState::Review) => {
                        self.checks.insert(*task, Checks::Passed(*attempt));
                    }
                    ("PatchChanged", TaskState::MergeQueue, TaskState::Review) => {
                        self.checks.insert(*task, Checks::Inherited);
                    }
                    ("GatesOverridden", _, _)
                    | (_, _, TaskState::Running | TaskState::Takeover) => {
                        self.checks.remove(task);
                    }
                    _ => {}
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
                if event == "Accept"
                    && let Some(Checks::Passed(n)) = self.checks.remove(task)
                    && n == *attempt
                {
                    text = "Done, checked and accepted by the lead";
                }
                let mut note = Notice::new(mark, task, text);
                if event == "Restart" {
                    note.kind = NoticeKind::Restart(*task);
                }
                note
            }
            TaskResult { task, result } => {
                use fusor_protocol::task::{CheckOutcome, Status};
                if matches!(self.checks.get(task), Some(Checks::Inherited)) {
                    return None;
                }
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
                    let text = format!("{who}{why}");
                    if answer.source == AnswerSource::User {
                        Notice::literal('✗', task, text)
                    } else {
                        Notice::new('✗', task, text)
                    }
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
            GateOverride {
                task,
                reason,
                checks,
            } => {
                self.checks.remove(task);
                use fusor_protocol::task::CheckOutcome::{Fail, Flaky, Timeout};
                let what = if checks
                    .values()
                    .any(|outcome| matches!(outcome, Fail | Flaky | Timeout))
                {
                    "failing checks"
                } else {
                    "the gate"
                };
                Notice::new('→', task, format!("The lead overrode {what}: {reason}"))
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
            SyncSkipped { paths: changed } => Notice::literal(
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
                let mut note =
                    self.landing('→', *landing, format!("Queued {landing} for your folder"));
                note.kind = NoticeKind::Waiting(*landing);
                note
            }
            LandingIntent { landing, files, .. } => {
                if self.queued.contains_key(landing) {
                    self.waiting_since = None;
                }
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
                let mut note = self.landing('?', *landing, format!("{landing} {state}"));
                note.hold = Some(Box::new(reason.clone()));
                note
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
                self.held.remove(landing);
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
                self.held.remove(landing);
                let mut text = format!("{landing} reverted in Fusor's private copy");
                if let Some(e) = error {
                    text.push_str(&format!(", restore failed: {}", file_error(e, unrestored)));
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
                    format!("Could not revert {landing}: {}", plain(reason)),
                )
            }
            FinalRefused { reason, .. } => {
                Notice::new('✗', "", format!("Could not apply the changes: {reason}"))
            }
            _ => return None,
        };
        note.resolution = match e {
            LandingHeld { landing, .. } => Some((*landing, Reported::Held)),
            Landed { landing, .. } => Some((*landing, Reported::Landed)),
            LandingReverted { landing, .. } => Some((*landing, Reported::Reverted)),
            RevertAbandoned { landing, .. } => Some((*landing, Reported::Abandoned)),
            _ => None,
        };
        match note.resolution {
            Some((id, Reported::Held)) => note.kind = NoticeKind::Waiting(id),
            Some((id, Reported::Landed | Reported::Reverted)) => {
                note.kind = NoticeKind::Settled(id)
            }
            _ => {}
        }
        Some(note)
    }
}

pub(crate) fn paths(list: &[std::path::PathBuf]) -> String {
    list.iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A write error can name one of the affected files in its explanation.
/// Keep that name outside diagnostic cleanup, including when another path
/// is a prefix of it. The full line is still scanned before display.
pub(crate) fn file_error(error: &str, files: &[std::path::PathBuf]) -> String {
    let Some((before, name, after)) = files
        .iter()
        .filter_map(|path| path.to_str())
        .filter(|name| !name.is_empty())
        .filter_map(|name| {
            let (before, after) = error.split_once(name)?;
            // The writer names the file before the underlying diagnostic.
            // Never split a payload just because it mentions a file.
            (!before.contains(['[', '{'])
                && (before.is_empty() || before.ends_with(char::is_whitespace)))
            .then_some((before, name, after))
        })
        // A different file can be named like part of the error message.
        // Prefer the full filename immediately before the cause.
        .max_by_key(|(_, name, after)| (after.starts_with(": "), name.len()))
    else {
        return plain(error);
    };
    let mut out = plain(before);
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(name);
    if after.starts_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(&plain(after));
    out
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

fn hold_text(r: &HoldReason, scanner: Option<&Scanner>) -> String {
    match r {
        HoldReason::Flagged(_) | HoldReason::Reconciled { .. } => {
            crate::landings::shown_reason(r, scanner)
        }
        HoldReason::GateOverride => "its checks were overridden".into(),
        HoldReason::TreeMoved { paths: changed, .. } => {
            format!("files changed in your folder: {}", paths(changed))
        }
        HoldReason::WriteFailed { error, paths, .. } => {
            format!("a write failed: {}", file_error(error, paths))
        }
        HoldReason::SnapshotFailed { reason } => format!("the snapshot failed: {}", plain(reason)),
        HoldReason::BranchChanged { .. } => "your branch changed".into(),
        HoldReason::Requested => "held as requested".into(),
    }
}

pub(crate) fn critic(line: &str) -> Option<Notice> {
    if line == "The lead skipped critic review for this request." {
        return Some(Notice::new(' ', "", line));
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
    Some(Notice::new(mark, task, text))
}

/// The supervisor appends the public critic notice after the task packet.
/// Skip entire nonce-delimited fields, including any lookalike lines in a
/// quote, diff or report. A takeover can instead have a standalone notice.
pub(crate) fn review_notice(text: &str) -> Option<Notice> {
    let Some(header) = text.strip_prefix(r#"<fusor_event kind="task" task=""#) else {
        return (!text.contains('\n') && text.contains(" · Critic ")).then(|| critic(text))?;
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
                return critic(line);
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
