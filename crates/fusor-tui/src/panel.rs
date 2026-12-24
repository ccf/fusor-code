//! The task panel: one row per delegated task, below the status rows, and the labelled
//! transcript rows the supervisor's journal gives (Ruling T9).
//!
//! The rows come from [`Supervisor::task_rows`], polled beside a cursor over the lead
//! session's journal, which reads only the entries written since the last poll: the journal
//! carries no per-task model or spend, and the supervisor has no event bus.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{ContentBlock, ErrorClass, LogEvent, Role, StopReason, Timestamp};
use fusor_store::{JournalRecord, LogRecord, SessionId, SessionStore};
use fusor_supervisor::events::state_name;
use fusor_supervisor::{Supervisor, TaskRow};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::models;
use crate::palette::Palette;
use crate::status::{SEP, capitalized};

/// The most rows the panel takes.
pub const MAX_ROWS: usize = 6;

/// How often the run loop polls the supervisor and the journal.
pub const POLL: Duration = Duration::from_millis(100);

/// One task's row.
struct Row {
    task: TaskRow,
    /// How long it ran, fixed when it ended.
    ended: Option<Duration>,
}

/// The tasks on show.
#[derive(Default)]
pub struct Panel {
    rows: Vec<Row>,
    pub scouts: usize,
    /// Ended tasks taken off after a prompt, never shown again.
    gone: BTreeSet<TaskId>,
}

impl Panel {
    pub(crate) fn title(&self, id: TaskId) -> Option<&str> {
        self.rows
            .iter()
            .find(|r| r.task.id == id)
            .map(|r| r.task.title.as_str())
    }

    /// Takes the supervisor's rows as they are now. Returns whether a task has just ended or
    /// been parked, for the bell.
    pub fn update(&mut self, rows: Vec<TaskRow>, now: SystemTime) -> bool {
        let mut rang = false;
        let mut next = Vec::with_capacity(rows.len());
        for task in rows {
            if self.gone.contains(&task.id) {
                continue;
            }
            let before = self.rows.iter().find(|r| r.task.id == task.id);
            if stops(task.state) && before.is_none_or(|r| !stops(r.task.state)) {
                rang = true;
            }
            let ended = if task.state.is_terminal() {
                before
                    .and_then(|r| r.ended)
                    .or_else(|| Some(elapsed(&task, now)))
            } else {
                None
            };
            next.push(Row { task, ended });
        }
        self.rows = next;
        rang
    }

    /// Prime the landing lookup and recover completion times. HumanMessage
    /// records when the supervisor received text, which can be much later
    /// than the keypress that dismissed the rows.
    pub fn restore(
        &mut self,
        rows: Vec<TaskRow>,
        cursor: &mut JournalCursor,
        log: &[LogRecord],
    ) -> Vec<String> {
        let mut ended = BTreeMap::new();
        let records = cursor.read();
        let queries = cursor.queries.restore(&records);
        self.scouts = cursor.queries.active();
        for record in records {
            cursor.note(&record.entry);
            if let JournalEntry::TaskMoved { task, to, .. } = record.entry
                && to.is_terminal()
            {
                ended.insert(task, record.ts);
            }
        }
        self.update(rows, SystemTime::now());
        if let Some(boundary) = prompt_boundary(log) {
            self.dismiss(|task| {
                ended
                    .get(&task.id)
                    .is_some_and(|at| boundary.includes(task, *at))
            });
        }
        for row in &mut self.rows {
            if let Some(&at) = ended.get(&row.task.id) {
                row.ended = Some(elapsed(&row.task, at.into()));
            }
        }
        queries
    }

    /// The live snapshot was taken just before handing off this prompt.
    pub fn prompt_sent(&mut self) {
        self.dismiss(|_| true);
    }

    /// Only tasks known to have ended before submission leave the list.
    fn dismiss(&mut self, before_prompt: impl Fn(&TaskRow) -> bool) {
        self.rows.retain(|row| {
            if row.task.state.is_terminal() && before_prompt(&row.task) {
                self.gone.insert(row.task.id);
                return false;
            }
            true
        });
    }

    /// The tasks on the panel that have not ended.
    pub fn live(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| !r.task.state.is_terminal())
            .count()
    }

    /// The rows the panel takes on screen.
    pub fn height(&self) -> u16 {
        u16::try_from(self.rows.len().min(MAX_ROWS)).unwrap_or(0)
    }

    /// Keep the newest live tasks first, filling any spare places with ended
    /// ones. Leave a count in the last row whenever the list overflows.
    pub fn lines(
        &self,
        width: u16,
        capacity: u16,
        now: SystemTime,
        c: &Palette,
    ) -> Vec<Line<'static>> {
        let limit = usize::from(capacity.min(self.height()));
        if limit == 0 {
            return Vec::new();
        }
        let shown: Vec<&Row> = if self.rows.len() <= limit {
            self.rows.iter().collect()
        } else {
            let keep = limit - 1;
            let mut pick: Vec<&Row> = self
                .rows
                .iter()
                .rev()
                .filter(|r| !r.task.state.is_terminal())
                .take(keep)
                .collect();
            let rest = keep - pick.len();
            pick.extend(
                self.rows
                    .iter()
                    .rev()
                    .filter(|r| r.task.state.is_terminal())
                    .take(rest),
            );
            pick.sort_by_key(|r| r.task.id);
            pick
        };
        let mut out: Vec<Line<'static>> = shown.iter().map(|r| line(r, width, now, c)).collect();
        if shown.len() < self.rows.len() {
            let count = format!("… {} more", self.rows.len() - shown.len());
            out.push(models::fit(Line::styled(count, c.dim), usize::from(width)));
        }
        out
    }
}

/// What was already complete when the lead last took input before a prompt.
#[derive(Clone, Copy)]
struct PromptBoundary<'a> {
    before: Timestamp,
    wake: Option<(Timestamp, &'a str)>,
}

impl PromptBoundary<'_> {
    fn includes(&self, task: &TaskRow, ended: Timestamp) -> bool {
        if ended < self.before {
            return true;
        }
        // A task can finish while the lead is idle. Only the event that
        // woke the lead is known to precede the next queue drain. A second
        // task could finish before the wake was logged but after that drain.
        let Some((at, header)) = self.wake else {
            return false;
        };
        ended < at
            && header.starts_with(&format!(
                r#"<fusor_event kind="task" task="{}" state="{}""#,
                task.id,
                state_name(task.state)
            ))
    }
}

/// A typed batch can include prompts queued at any point since the
/// preceding inbox drain. Never date them by their own delivery time.
/// Missing or tied evidence leaves the finished row visible.
fn prompt_boundary(log: &[LogRecord]) -> Option<PromptBoundary<'_>> {
    let mut previous = None;
    let mut work = None;
    let mut boundary = None;
    for row in fusor_agent::classify_compactions(log) {
        let (record, info) = row.ok()?;
        if info.summary.is_some() {
            continue;
        }
        match &record.event {
            LogEvent::SessionStarted { .. } | LogEvent::SessionResumed { .. } => {
                previous = Some(PromptBoundary {
                    before: record.ts,
                    wake: None,
                });
                work = None;
            }
            // Tools finish before the next safe point. EndTurn precedes
            // the inbox wait, which can itself take already queued input.
            LogEvent::ToolResult { .. } => work = Some((record.ts, false)),
            LogEvent::ModelTurn {
                stop: StopReason::EndTurn,
                ..
            } => work = Some((record.ts, true)),
            LogEvent::HistoryMessage { message, typed, .. } if message.role == Role::User => {
                if typed.as_ref().is_some_and(|indices| !indices.is_empty()) {
                    boundary = previous.filter(|p| p.before < record.ts);
                }
                if let Some((before, waited)) = work.take() {
                    // Only inspect the first runtime block of a separate,
                    // explicitly untyped wake, never user text or tool output.
                    let wake = match (waited, typed.as_deref(), message.content.first()) {
                        (true, Some([]), Some(ContentBlock::Text { text, .. })) => {
                            Some((record.ts, text.as_str()))
                        }
                        _ => None,
                    };
                    previous = Some(PromptBoundary { before, wake });
                }
            }
            _ => {}
        }
    }
    boundary
}

/// Whether a task in `s` has stopped and someone may want to know: it ended or was parked.
fn stops(s: TaskState) -> bool {
    s.is_terminal() || s == TaskState::Parked
}

fn elapsed(task: &TaskRow, now: SystemTime) -> Duration {
    now.duration_since(task.since).unwrap_or_default()
}

/// The marker carries the distinction even with colour off or the state cut.
fn marker(t: &TaskRow) -> &'static str {
    match t.state {
        TaskState::Delivered | TaskState::Merged => "✓",
        TaskState::Cancelled | TaskState::Abandoned => "×",
        TaskState::Parked => "◆",
        TaskState::Waiting => "◷",
        _ if t.paused.is_some() => "‖",
        s if s.awaits_lead() => "●",
        _ => "○",
    }
}

fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Keep the clock and whole state words. First trade the token unit and
/// spend for title space. Then let the title shrink before hiding the model.
fn facts(t: &TaskRow, time: String, room: usize, title: usize, c: &Palette) -> Vec<Span<'static>> {
    const LABEL: &str = "Sidekick: ";
    let sep = SEP.width();
    let spend = match (t.on_plan, t.spent.is_zero()) {
        (true, true) => "Plan".to_owned(),
        (true, false) => format!("${:.4} + Plan", t.spent.round_dp(4)),
        (false, _) => format!("${:.4}", t.spent.round_dp(4)),
    };
    let mut model = models::name(&t.model);
    model.retain(|ch| !ch.is_control());
    let full = capitalized(&state_text(t.state, t.paused.as_ref()));
    let concise = match t.state {
        TaskState::Waiting => "Waiting",
        TaskState::Running if t.paused.is_some() => "Paused",
        _ => &full,
    };
    let model_width = LABEL.width() + model.width() + sep;
    let mut left = room.saturating_sub(time.width());
    let mut count = t.usage.map(|u| format!("↓ {}", tokens(u.output)));
    let needed = title.min(24) + model_width + full.width() + sep + spend.width() + sep;
    if let Some(s) = &mut count {
        if needed + sep + s.width() + " tokens".width() <= left {
            s.push_str(" tokens");
        }
        if title.min(2) + concise.width() + sep + s.width() + sep <= left {
            left -= s.width() + sep;
        } else {
            count = None;
        }
    }
    let show_spend = needed <= left;
    // Give a longer state up to eight extra cells from the title. A pause
    // reason can go, but never abbreviate the state to fit the model.
    let available = left.saturating_sub(title.min(16));
    let show_model = model_width + concise.width() + sep <= available;
    let details = left.saturating_sub(title.min(24) + if show_model { model_width } else { 0 });
    let state = if full.width() + sep <= details {
        &full
    } else {
        concise
    };
    let mut spans = Vec::new();
    if show_model && !model.is_empty() {
        spans.push(Span::styled(LABEL, c.dim));
        spans.push(Span::raw(model));
        spans.push(Span::styled(SEP, c.dim));
    }
    if state.width() + sep <= left {
        spans.push(Span::raw(state.to_owned()));
        spans.push(Span::styled(SEP, c.dim));
    }
    spans.push(Span::raw(time));
    for value in [count, show_spend.then_some(spend)].into_iter().flatten() {
        spans.push(Span::styled(SEP, c.dim));
        spans.push(Span::raw(value));
    }
    spans
}

fn line(r: &Row, width: u16, now: SystemTime, c: &Palette) -> Line<'static> {
    let width = usize::from(width);
    let t = &r.task;
    let style = if t.state.is_terminal() {
        c.muted()
    } else if t.state.awaits_lead()
        || matches!(t.state, TaskState::Parked | TaskState::Waiting)
        || t.paused.is_some()
    {
        c.plain.add_modifier(Modifier::BOLD)
    } else {
        c.plain
    };
    // Labels recede in a bold row too.
    let c = &Palette {
        dim: c.dim.remove_modifier(Modifier::BOLD),
        ..*c
    };
    let time = clock(r.ended.unwrap_or_else(|| elapsed(t, now)));
    let prefix = format!("{} {}  ", marker(t), t.id);
    let title: String = t.title.chars().filter(|ch| !ch.is_control()).collect();
    let room = width.saturating_sub(prefix.width() + 2);
    let right = facts(t, time, room, title.width(), c);
    let right_width = right.iter().map(Span::width).sum::<usize>();
    if right_width >= width {
        return models::fit(Line::from(right).style(style), width);
    }
    let left = width - right_width;
    // When the task id itself is cut, the mark already covers the title.
    let title_room = left.saturating_sub(prefix.width() + 2);
    let mut row = models::fit(Line::styled(prefix, style), left);
    if title_room > 0 {
        row.push_span(models::shorten(&title, title_room));
    }
    row.push_span(" ".repeat(left - row.width()));
    row.spans.extend(right);
    row
}

/// A state as the panel names it, with the provider's pause when there is one.
pub fn state_text(s: TaskState, paused: Option<&ErrorClass>) -> String {
    let name = state_name(s).replace('_', " ");
    match paused {
        Some(c) if s == TaskState::Waiting => format!("{name}: {}", pause_text(c)),
        Some(c) if s == TaskState::Running => format!("{name}, paused: {}", pause_text(c)),
        _ => name,
    }
}

/// Why a provider stopped a task, in a few words.
fn pause_text(c: &ErrorClass) -> &'static str {
    match c {
        ErrorClass::RateLimited { .. } => "rate limit",
        ErrorClass::SpendCap => "spend cap reached",
        ErrorClass::CreditsExhausted => "out of credits",
        ErrorClass::Auth => "the key was refused",
        ErrorClass::SignInEnded => "ChatGPT sign-in ended",
        ErrorClass::PlanLimit => "ChatGPT plan limit reached",
        ErrorClass::RetiredModel => "the model is retired",
        ErrorClass::Overloaded => "provider overloaded",
        ErrorClass::Dropped => "connection dropped",
        ErrorClass::ContextOverflow => "context full",
        ErrorClass::Invalid => "request refused",
    }
}

/// `d` as "42s", "3m 05s" or "1h 02m".
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// The supervisor's task rows, and its journal read through a cursor.
pub struct Watcher {
    sup: Arc<Supervisor>,
    pub cursor: JournalCursor,
}

impl Watcher {
    pub fn new(sup: Arc<Supervisor>, store: Arc<SessionStore>, id: SessionId) -> Self {
        Self {
            sup,
            cursor: JournalCursor::new(store, id),
        }
    }

    /// The task rows now, and the labelled rows for the journal entries written since the
    /// last poll, and whether the supervisor is accepting new tasks.
    pub fn poll(&mut self) -> (Vec<TaskRow>, Vec<String>, bool) {
        let notes = self.cursor.poll();
        (self.sup.task_rows(), notes, self.sup.accepting_tasks())
    }
}

/// Reads the lead session's journal from where it last stopped (Ruling T9).
pub struct JournalCursor {
    store: Arc<SessionStore>,
    id: SessionId,
    offset: u64,
    /// Each landing's task, from its `LandingQueued`.
    landings: BTreeMap<LandingId, TaskId>,
    pub queries: crate::QueryProgress,
}

impl JournalCursor {
    pub fn new(store: Arc<SessionStore>, id: SessionId) -> Self {
        Self {
            store,
            id,
            offset: 0,
            landings: BTreeMap::new(),
            queries: crate::QueryProgress::default(),
        }
    }

    /// A journal that cannot be read now is read again at the next poll.
    fn read(&mut self) -> Vec<JournalRecord> {
        let Ok((records, offset)) = self.store.read_journal_from(&self.id, self.offset) else {
            return Vec::new();
        };
        self.offset = offset;
        records
    }

    /// The labelled rows for the entries written since the last poll.
    pub fn poll(&mut self) -> Vec<String> {
        let records = self.read();
        let mut notes = self.queries.lines(&records, false);
        notes.extend(records.iter().filter_map(|r| self.note(&r.entry)));
        notes
    }

    /// The labelled row for `e`, for the entries a person watches for.
    fn note(&mut self, e: &JournalEntry) -> Option<String> {
        let of = |l: &LandingId, landings: &BTreeMap<LandingId, TaskId>| match landings.get(l) {
            Some(t) => format!("{l} ({t})"),
            None => l.to_string(),
        };
        Some(match e {
            JournalEntry::GateOverride { task, reason, .. } => {
                format!(
                    "gate override · {task}: the lead accepted it with failing checks: {reason}"
                )
            }
            JournalEntry::Merged { task, .. } => {
                format!("merged · {task} into the integration branch")
            }
            JournalEntry::RouterOverride {
                step,
                advice,
                reason,
            } => format!("router override · {step}: {reason} (the router said: {advice})"),
            JournalEntry::LandingQueued { landing, kind } => {
                if let LandingKind::Merge { task, .. } = kind {
                    self.landings.insert(*landing, *task);
                }
                return None;
            }
            JournalEntry::Landed { landing, .. } => {
                format!(
                    "landed · {} in your working tree",
                    of(landing, &self.landings)
                )
            }
            JournalEntry::LandingHeld {
                landing, reason, ..
            } => format!(
                "held · {}: {}",
                of(landing, &self.landings),
                hold_text(reason)
            ),
            JournalEntry::LandingReverted { landing, .. } => {
                format!("reverted · {}", of(landing, &self.landings))
            }
            JournalEntry::Parked { task, reason } => format!("parked · {task}: {reason}"),
            JournalEntry::Cancelled { task, reason } => format!("cancelled · {task}: {reason}"),
            JournalEntry::TaskRestarted { task, new_task, .. } => {
                format!("restarted · {task} as {new_task}")
            }
            _ => return None,
        })
    }
}

/// Why a landing is held, in a few words.
fn hold_text(r: &HoldReason) -> String {
    match r {
        HoldReason::Flagged(f) => format!("{} flag(s) to review", f.len()),
        HoldReason::GateOverride => "its checks were overridden".into(),
        HoldReason::TreeMoved { paths, .. } => {
            format!("{} file(s) changed in your tree since", paths.len())
        }
        HoldReason::WriteFailed { error, .. } => format!("a write failed: {error}"),
        HoldReason::SnapshotFailed { reason } => format!("the snapshot failed: {reason}"),
        HoldReason::BranchChanged { .. } => "your branch changed".into(),
        HoldReason::Requested => "held as asked".into(),
        HoldReason::Reconciled { .. } => "found by a reconcile".into(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
