//! The task panel: one row per delegated task, above the status rows, and the labelled
//! transcript rows the supervisor's journal gives (Ruling T9).
//!
//! The rows come from [`Supervisor::task_rows`], polled beside a cursor over the lead
//! session's journal, which reads only the entries written since the last poll: the journal
//! carries no per-task model or spend, and the supervisor has no event bus.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fusor_agent::LiveEvent;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{ContentBlock, ErrorClass, LogEvent, Role, StopReason, Timestamp};
use fusor_store::{JournalRecord, LogRecord, SessionId, SessionStore};
use fusor_supervisor::events::state_name;
use fusor_supervisor::{Supervisor, TaskRow};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::delegation::{Notice, Progress, Timeline};
use crate::models;
use crate::palette::Palette;
use crate::status::usd;
use crate::words;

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
    ) -> Vec<(Timestamp, Notice)> {
        let mut ended = BTreeMap::new();
        let records = cursor.read();
        let notes = cursor.progress.notes(&records, true);
        self.scouts = cursor.progress.queries.active();
        for record in records {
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
        notes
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
        app: &App,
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
        let sidekick = app.ctl.as_ref().and_then(|ctl| ctl.sidekick());
        let fields: Vec<_> = shown
            .iter()
            .map(|r| Fields::new(r, now, app, sidekick.as_ref()))
            .collect();
        let c = app.palette();
        let mut out = table(&fields, usize::from(width), &c, app.spark.0);
        if shown.len() < self.rows.len() {
            let count = format!("… {} more", self.rows.len() - shown.len());
            let count = if words::width(&count) > usize::from(width) {
                format!("+{}", self.rows.len() - shown.len())
            } else {
                count
            };
            out.push(models::fit(
                Line::styled(count, c.muted()),
                usize::from(width),
            ));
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

impl App {
    /// A sidekick can keep working after the lead has finished its turn.
    pub(crate) fn task_pulsing(&self) -> bool {
        self.panel
            .rows
            .iter()
            .any(|r| !r.task.state.is_terminal() && state(&r.task, self).0 == self.spark.0)
    }
}

/// The state and its mark are chosen together, including for a question
/// still queued behind another task's question.
fn state(t: &TaskRow, app: &App) -> (char, &'static str) {
    use TaskState::*;
    if app.approvals.task_waiting(t.id) {
        return ('?', "needs your yes");
    }
    if t.state == Merged
        && let Some(held) = app.landings.held_task(t.id)
    {
        return ('?', held);
    }
    let spark = app.spark.0;
    match t.state {
        Queued => ('○', "queued"),
        Setup => (spark, "setting up"),
        Running if t.paused.is_some() => ('‖', "paused"),
        Running => (spark, "running"),
        Gates => (spark, "checking"),
        CitationCheck => (spark, "checking sources"),
        LeadDecision => ('●', "needs the lead"),
        Review => ('●', "in review"),
        MergeQueue => ('○', "merge queued"),
        Merged => ('✓', "merged"),
        Takeover => ('●', "with the lead"),
        TakeoverGates => (spark, "checking lead's work"),
        Waiting => ('◷', "waiting"),
        Parked => ('◆', "parked"),
        Cancelled => ('✗', "cancelled"),
        Abandoned => ('✗', "abandoned"),
        Delivered => ('✓', "delivered"),
    }
}

struct Fields {
    mark: char,
    id: String,
    title: String,
    model: String,
    state: &'static str,
    details: String,
    time: String,
    cost: String,
}

impl Fields {
    fn new(
        row: &Row,
        now: SystemTime,
        app: &App,
        sidekick: Option<&fusor_protocol::ModelRef>,
    ) -> Self {
        let task = &row.task;
        let (mark, state) = state(task, app);
        let details = if matches!(mark, '‖' | '◷')
            && let Some(reason) = &task.paused
        {
            format!("{state}: {}", pause_text(reason))
        } else {
            state.to_owned()
        };
        let model = if Some(&task.model) == sidekick {
            String::new()
        } else {
            words::drawn(&models::name(&task.model)).collect()
        };
        let cost = match (task.on_plan, task.spent.is_zero()) {
            (true, true) => "Plan".into(),
            (true, false) => format!("{} + Plan", usd(task.spent)),
            (false, _) => usd(task.spent),
        };
        Self {
            mark,
            id: task.id.to_string(),
            title: crate::delegation::task_title(&task.title, app.scanner.as_deref()),
            model,
            state,
            details,
            time: clock(row.ended.unwrap_or_else(|| elapsed(task, now))),
            cost,
        }
    }
}

/// Count cells only on the rows in view. Leave a useful title before
/// spending space on a clock, a price or an unusually long model name.
fn table(rows: &[Fields], width: usize, c: &Palette, spark: char) -> Vec<Line<'static>> {
    let widest = |field: fn(&Fields) -> &str| {
        rows.iter()
            .map(|r| words::width(field(r)))
            .max()
            .unwrap_or(0)
    };
    let id = widest(|r| &r.id);
    let title = 2 + id + 2;
    let useful = widest(|r| &r.title).min(16);
    let room = width.saturating_sub(title + useful + 2);
    // Keep pause reasons in full while they still leave a usable title.
    let details = widest(|r| &r.details);
    let state = if details <= room {
        details
    } else {
        widest(|r| r.state)
    };
    let state = state.max(if width >= 60 { 14 } else { 0 });
    let time = widest(|r| &r.time).max(3);
    let cost = widest(|r| &r.cost);
    let timed = state + 2 + time <= room;
    let priced = timed && width > 60 && state + 2 + time + 2 + cost <= room;
    let end_time = width - if priced { cost + 2 } else { 0 };
    let end_state = end_time - if timed { time + 2 } else { 0 };
    let start_state = end_state.saturating_sub(state).max(title);
    let model = widest(|r| &r.model).min(start_state.saturating_sub(title + useful + 4));
    rows.iter()
        .map(|r| {
            let style = match r.mark {
                '?' => c.plain.add_modifier(Modifier::BOLD),
                '✓' if c.err.fg.is_some() => c.plain.fg(Color::Green),
                '✗' => c.err,
                ch if ch == spark => c.spark,
                _ => c.plain,
            };
            let mut line = Line::from(Span::styled(r.mark.to_string(), style));
            let mut put = |col: usize, text: &str, style: Style| {
                if text.is_empty() || col >= width {
                    return;
                }
                line.push_span(" ".repeat(col.saturating_sub(words::line_width(&line))));
                line.push_span(Span::styled(models::shorten(text, width - col), style));
            };
            put(2, &r.id, c.muted());
            let end_title = if r.model.is_empty() || model < 4 {
                start_state
            } else {
                start_state - model - 2
            };
            put(
                title,
                &models::shorten(&r.title, end_title.saturating_sub(title + 2)),
                c.plain,
            );
            if end_title != start_state {
                put(end_title, &models::shorten(&r.model, model), c.plain);
            }
            put(
                start_state,
                if details <= room { &r.details } else { r.state },
                if r.mark == '?' { style } else { c.plain },
            );
            if timed {
                put(end_time - r.time.len(), &r.time, c.muted());
            }
            if priced {
                put(width - r.cost.len(), &r.cost, c.plain);
            }
            line
        })
        .collect()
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

/// The supervisor's task rows and the two streams of delegation events.
pub struct Watcher {
    sup: Arc<Supervisor>,
    pub cursor: JournalCursor,
    pub log_offset: u64,
    // Times of logged prompts, turns and results awaiting their live
    // events. Both streams keep their order even if call ids repeat.
    lead: VecDeque<Timestamp>,
    logged: usize,
    shown: usize,
    timeline: Timeline,
}

impl Watcher {
    pub fn new(sup: Arc<Supervisor>, store: Arc<SessionStore>, id: SessionId) -> Self {
        Self {
            sup,
            cursor: JournalCursor::new(store, id),
            log_offset: 0,
            lead: VecDeque::new(),
            logged: 0,
            shown: 0,
            timeline: Timeline::default(),
        }
    }

    pub fn poll(
        &mut self,
        landings: &mut crate::landings::LandingView,
    ) -> (Vec<TaskRow>, Vec<Notice>, bool) {
        let notes = self.cursor.poll();
        if !notes.is_empty() {
            self.follow_lead();
            // Account for outcomes on receipt, even if an earlier lead
            // result still has to appear above them in the transcript.
            for (ts, mut note) in notes {
                if note.register(landings) {
                    self.timeline.push(ts, note);
                }
            }
        }
        (
            self.sup.task_rows(),
            self.ready(),
            self.sup.accepting_tasks(),
        )
    }

    /// Read the log after the journal. Events preceding a new notice
    /// are already recorded, even if their live copies are in flight.
    fn follow_lead(&mut self) {
        let Ok((log, end)) = self
            .cursor
            .store
            .read_log_from(&self.cursor.id, self.log_offset)
        else {
            return;
        };
        self.log_offset = end;
        for record in log {
            let count = match record.event {
                LogEvent::ToolResult { .. }
                | LogEvent::ModelTurn {
                    compaction: None, ..
                } => 1,
                // Chat itself shows the initial prompt. Thereafter the
                // lead acknowledges typed messages in batches.
                LogEvent::HistoryMessage {
                    typed: Some(typed), ..
                } if self.logged > 0 => typed.len(),
                _ => continue,
            };
            for _ in 0..count {
                self.logged += 1;
                if self.logged > self.shown {
                    self.lead.push_back(record.ts);
                }
            }
        }
    }

    fn ready(&mut self) -> Vec<Notice> {
        // Withdraw queued evidence before it can separate neighbouring
        // additions or start a new block in the transcript.
        self.timeline
            .through(self.lead.front().copied())
            .filter(|n| !n.withdrawn(&self.cursor.progress.queries.withdrawn))
            .collect()
    }

    /// The same boundaries as follow_lead. A quiet journal can leave
    /// display ahead of our next log read.
    pub fn after(&mut self, event: &LiveEvent) -> Vec<Notice> {
        let count = match event {
            LiveEvent::ToolResult { .. } | LiveEvent::TurnDone { .. } => 1,
            LiveEvent::HumanSent(texts) if self.shown > 0 => texts.len(),
            _ => return Vec::new(),
        };
        self.shown += count;
        self.lead.drain(..count.min(self.lead.len()));
        self.ready()
    }
}

/// Reads the lead session's journal from where it last stopped (Ruling T9).
pub struct JournalCursor {
    store: Arc<SessionStore>,
    id: SessionId,
    offset: u64,
    pub progress: Progress,
}

impl JournalCursor {
    pub fn new(store: Arc<SessionStore>, id: SessionId) -> Self {
        Self {
            store,
            id,
            offset: 0,
            progress: Progress::default(),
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

    /// Interpret the whole read before ordering its notices for display.
    pub fn poll(&mut self) -> Vec<(Timestamp, Notice)> {
        let records = self.read();
        self.progress.notes(&records, false)
    }

    pub fn replay(&mut self) -> Vec<(Timestamp, Notice)> {
        let records = self.read();
        self.progress.notes(&records, true)
    }
}

#[cfg(test)]
pub(crate) mod tests;
