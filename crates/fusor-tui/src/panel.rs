//! The task panel: one row per delegated task, always above the input, and the labelled
//! transcript rows the supervisor's journal gives (Ruling T9).
//!
//! The rows come from [`Supervisor::task_rows`], polled beside a cursor over the lead
//! session's journal, which reads only the entries written since the last poll: the journal
//! carries no per-task model or spend, and the supervisor has no event bus.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fusor_protocol::ErrorClass;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::events::state_name;
use fusor_supervisor::{Supervisor, TaskRow};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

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
    /// Ended tasks taken off after a prompt, never shown again.
    gone: BTreeSet<TaskId>,
}

impl Panel {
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

    /// The person sent a message: tasks that had ended come off the panel.
    pub fn prompt_sent(&mut self) {
        let (ended, kept): (Vec<Row>, Vec<Row>) = std::mem::take(&mut self.rows)
            .into_iter()
            .partition(|r| r.task.state.is_terminal());
        self.gone.extend(ended.into_iter().map(|r| r.task.id));
        self.rows = kept;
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

    /// The panel's lines at `width`: a row per task, oldest first, or over [`MAX_ROWS`] the
    /// newest five live ones (then the newest ended) and "+n more".
    pub fn lines(&self, width: u16, now: SystemTime) -> Vec<Line<'static>> {
        let shown: Vec<&Row> = if self.rows.len() <= MAX_ROWS {
            self.rows.iter().collect()
        } else {
            let keep = MAX_ROWS - 1;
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
        let mut out: Vec<Line<'static>> = shown.iter().map(|r| line(r, width, now)).collect();
        if shown.len() < self.rows.len() {
            out.push(Line::styled(
                format!("  +{} more", self.rows.len() - shown.len()),
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
        out
    }
}

/// Whether a task in `s` has stopped and someone may want to know: it ended or was parked.
fn stops(s: TaskState) -> bool {
    s.is_terminal() || s == TaskState::Parked
}

fn elapsed(task: &TaskRow, now: SystemTime) -> Duration {
    now.duration_since(task.since).unwrap_or_default()
}

/// One task's row: id and title on the left, then state, model, spend and time.
fn line(r: &Row, width: u16, now: SystemTime) -> Line<'static> {
    let t = &r.task;
    let took = r.ended.unwrap_or_else(|| elapsed(t, now));
    let spend = match (t.on_plan, t.spent.is_zero()) {
        (true, true) => "plan".to_owned(),
        (true, false) => format!("${:.4} + plan", t.spent.round_dp(4)),
        (false, _) => format!("${}", t.spent.round_dp(4)),
    };
    let right = format!(
        "{}  {}  {spend}  {}",
        state_text(t.state, t.paused.as_ref()),
        t.model.model,
        clock(took)
    );
    let id = t.id.to_string();
    let room = usize::from(width)
        .saturating_sub(id.width() + 2 + 2 + right.width())
        .max(1);
    let title = fit(&t.title, room);
    let pad = room.saturating_sub(title.width());
    let text = format!("{id}  {title}{}  {right}", " ".repeat(pad));
    let style = if t.state.is_terminal() {
        Style::new().add_modifier(Modifier::DIM)
    } else if t.state == TaskState::Parked || t.state == TaskState::Waiting || t.paused.is_some() {
        Style::new().fg(Color::Yellow)
    } else if t.state.awaits_lead() {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new()
    };
    Line::styled(text, style)
}

/// A state as the panel names it, with the provider's pause when there is one.
pub fn state_text(s: TaskState, paused: Option<&ErrorClass>) -> String {
    let name = state_name(s).replace('_', " ");
    match paused {
        Some(c) if s == TaskState::Waiting => format!("{name}: {}", pause_text(c)),
        Some(c) => format!("{name}, paused: {}", pause_text(c)),
        None => name,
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

/// `d` as "42s", "3m05s" or "1h02m".
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// `s` cut to `cols` columns, with an ellipsis when cut.
fn fit(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w + 1 > cols {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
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
    /// last poll.
    pub fn poll(&mut self) -> (Vec<TaskRow>, Vec<String>) {
        let notes = self.cursor.poll();
        (self.sup.task_rows(), notes)
    }
}

/// Reads the lead session's journal from where it last stopped (Ruling T9).
pub struct JournalCursor {
    store: Arc<SessionStore>,
    id: SessionId,
    offset: u64,
    /// Each landing's task, from its `LandingQueued`.
    landings: BTreeMap<LandingId, TaskId>,
}

impl JournalCursor {
    pub fn new(store: Arc<SessionStore>, id: SessionId) -> Self {
        Self {
            store,
            id,
            offset: 0,
            landings: BTreeMap::new(),
        }
    }

    /// The labelled rows for the entries written since the last poll. A journal that cannot
    /// be read now is read again at the next poll.
    pub fn poll(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        if let Ok((records, offset)) = self.store.read_journal_from(&self.id, self.offset) {
            self.offset = offset;
            for r in records {
                if let Some(n) = self.note(&r.entry) {
                    notes.push(n);
                }
            }
        }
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
