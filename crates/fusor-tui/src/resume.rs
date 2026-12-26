//! Reopening a lead session: the tail of its transcript, rebuilt from its log, and the picker
//! over this folder's sessions that `fusor --resume` and `/resume` open.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{AgentRole, ContentBlock, LogEvent, ModelRef, Role, Timestamp};
use fusor_provider::Destination;
use fusor_provider::pricing::PriceTable;
use fusor_secrets::Scanner;
use fusor_store::{LogRecord, SessionId, SessionStore};
use fusor_supervisor::reconcile::ReconcileReport;
use fusor_supervisor::{Supervisor, TaskRow};
use futures::StreamExt;
use ratatui::backend::{Backend, ClearType};
use ratatui::layout::Size;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use rust_decimal::Decimal;

use crate::delegation::{Notice, Timeline};
use crate::palette::Palette;
use crate::tool_rows::ToolRows;
use crate::transcript::{Kind, Row, Transcript};
use crate::words::{self, Typed};

/// The most transcript lines a resumed session replays into the scrollback.
pub const TAIL_LINES: usize = 200;

/// A session the chat continues rather than starts: `TuiLaunch.deps.session` holds it,
/// reopened.
#[derive(Debug, Clone, Default)]
pub struct Resumed {
    /// What reconcile did before the session was reopened, when it ran (Ruling T16).
    pub reconciled: Option<ReconcileReport>,
    /// Names the tasks left unfinished, when the chat has no supervisor for them.
    pub unfinished: Option<String>,
    /// Why None is not kept for a resume: the tasks a supervisor could still finish, and how.
    pub recoverable: Option<String>,
}

/// The chat's line for a session resumed from another directory. The original environment
/// block remains in the conversation after a resume. The names are drawn as they are, less
/// what a terminal would act on.
pub fn cwd_note(was: &Path, cwd: &Path, scanner: &Scanner) -> Option<String> {
    if was == cwd {
        return None;
    }
    let note = format!(
        "Working directory is now {} (was {})",
        cwd.display(),
        was.display()
    );
    Some(crate::shown_safely(&scanner.redact(&note).text))
}

/// [`cwd_note`] for the lead's system prompt, where it is a block of its own. Both
/// directory names are the folder's to choose, so they are escaped as the environment
/// block's path is: neither can open or close a tag there.
pub fn cwd_system_note(was: &Path, cwd: &Path, scanner: &Scanner) -> Option<String> {
    let shown = cwd_note(was, cwd, scanner)?;
    let escaped = fusor_agent::tag_escaped(&shown);
    // As the first message does: said only when an entity was written.
    let entities = if escaped == shown {
        ""
    } else {
        " (&, \", < and > in these paths are written &amp;, &quot;, &lt; and &gt;)"
    };
    Some(format!("{escaped}{entities}"))
}

/// The last lead that was in effect, as the replay finds it. An undone change logged the
/// way back too, and one that never took effect logged nothing.
pub fn last_lead(records: &[LogRecord]) -> Option<&ModelRef> {
    records.iter().rev().find_map(|r| match &r.event {
        LogEvent::SessionStarted { meta } => Some(&meta.model),
        LogEvent::SessionResumed { model, .. }
        | LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            to: model,
            ..
        } => Some(model),
        _ => None,
    })
}

/// The last sidekick a session's log records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastSidekick {
    /// The one chosen, `None` for no sidekick.
    pub model: Option<ModelRef>,
    /// It could not run at a later launch, and the person went on without it.
    pub unavailable: bool,
    /// No sidekick, as answered before the session began and not in it.
    pub at_start: bool,
}

/// The last sidekick chosen in chat or in answer to a launch question, or `None` when there
/// was no such choice.
pub fn last_sidekick(records: &[LogRecord]) -> Option<LastSidekick> {
    records.iter().rev().find_map(|r| match &r.event {
        LogEvent::ModelSwitch {
            role: AgentRole::Sidekick,
            to,
            ..
        } => Some(LastSidekick {
            model: Some(to.clone()),
            unavailable: false,
            at_start: false,
        }),
        LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from,
            unavailable,
            at_start,
        } => Some(LastSidekick {
            model: from.clone().filter(|_| *unavailable),
            unavailable: *unavailable,
            at_start: *at_start,
        }),
        _ => None,
    })
}

#[cfg(test)]
pub(crate) fn transcript_tail(
    records: &[LogRecord],
    cwd: &Path,
    scanner: &Scanner,
    colours: &Palette,
) -> Vec<Row> {
    replay(records, cwd, scanner, colours, vec![])
}

/// A handoff can be the last thing in the log before the lead says it
/// will wait. Only the runtime's result and event headers identify tasks.
#[derive(Default)]
struct Handoffs(std::collections::BTreeSet<TaskId>);

impl Handoffs {
    /// EndTurn precedes the inbox wait. Even a typed message can have
    /// been queued while the lead was still busy.
    fn settled(&self, after: &[LogRecord]) -> bool {
        if !self.0.is_empty() {
            return false;
        }
        for record in after {
            match &record.event {
                LogEvent::SessionEnded { outcome } => {
                    return *outcome == fusor_protocol::SessionOutcome::Completed;
                }
                LogEvent::HistoryMessage { message, .. } if message.role == Role::User => {
                    return false;
                }
                LogEvent::UndeliveredEvents { .. }
                | LogEvent::SessionResumed { .. }
                | LogEvent::ModelTurn {
                    compaction: None, ..
                } => return false,
                _ => {}
            }
        }
        true
    }

    fn result(&mut self, input: &serde_json::Value, content: &str) {
        match input["action"].as_str() {
            Some("start") => {
                if let Some(first) = content.lines().next()
                    && let Ok(reply) = serde_json::from_str::<serde_json::Value>(first)
                    && let Some(id) = reply["task"].as_str().and_then(|s| s.parse().ok())
                {
                    self.0.insert(id);
                }
            }
            Some("cancel") => {
                if let Some(id) = input["task"]
                    .as_str()
                    .and_then(|s| s.parse::<TaskId>().ok())
                {
                    self.0.remove(&id);
                }
            }
            _ => {}
        }
    }

    fn delivered(&mut self, text: &str) {
        if let Some(rest) = text
            .strip_prefix("<fusor_event kind=\"task\" task=\"")
            .or_else(|| text.strip_prefix("<fusor_event kind=\"withdrawn\" task=\""))
            && let Some((id, _)) = rest.split_once('"')
            && let Ok(id) = id.parse::<TaskId>()
        {
            self.0.remove(&id);
        }
    }
}

/// History records which blocks were typed, but only a progress release
/// explicitly records steering across an answer.
enum NextPrompt {
    Fresh,
    Steering,
    Unknown,
}

/// The results recorded for a call that was stopped, or never ran because of it.
pub(crate) fn interrupted(result: &str) -> bool {
    matches!(
        result,
        "interrupted by the user; the call was stopped"
            | "interrupted by the user before this call ran"
            | "interrupted: the session stopped before this call finished"
    )
}

/// The transcript of a session's log, as the chat showed it, cut to its last
/// [`TAIL_LINES`] rows, with a note above them saying how many were left out.
///
/// The person's messages, the lead's answers and each tool call's row with its output are
/// shown; the runtime's own messages (the environment block, instruction files, events)
/// and a compaction's summary are not.
pub(crate) fn replay(
    records: &[LogRecord],
    cwd: &Path,
    scanner: &Scanner,
    colours: &Palette,
    notes: Vec<(Timestamp, crate::delegation::Notice)>,
) -> Vec<Row> {
    // Use each stream's own order. Timestamps place journal rows among the
    // conversation, never decide who approved or accepted a change.
    let mut notes = Timeline::new(notes);
    let mut t = Transcript::with_scanner(*colours, Some(scanner));
    let mut tools = ToolRows::new(*colours, Some(scanner));
    let mut draft = None;
    let mut started = None;
    let mut handoffs = Handoffs::default();
    let mut checking = false;
    let mut next = NextPrompt::Fresh;
    let legacy_first = legacy_first_user(records);
    for (index, row) in fusor_agent::classify_compactions(records).enumerate() {
        let Ok((record, info)) = row else {
            // Session::resume reports the corrupt link before the first frame.
            return Vec::new();
        };
        if info.summary.is_some() {
            continue;
        }
        for note in notes.through(Some(record.ts)) {
            t.block([note.draw(colours, Some(scanner))]);
        }
        let mut review = |text: &str| {
            if let Some(note) = crate::delegation::review_notice(text) {
                t.block([note.draw(colours, Some(scanner))]);
            }
        };
        match &record.event {
            LogEvent::UndeliveredEvents { events } => {
                for event in events.iter().filter(|e| !e.human) {
                    review(&event.text);
                }
            }
            LogEvent::HistoryMessage {
                message,
                typed,
                instructions,
                review: feedback,
                ..
            } => {
                // Once the lead is checking feedback, releasing this old
                // draft is recovery from a stop, not a finished turn.
                checking |= draft.is_some() && feedback.is_some();
                if let Some(typed) = typed
                    && message.role == Role::User
                {
                    for (i, block) in message.content.iter().enumerate() {
                        if !typed.contains(&i)
                            && !instructions.iter().flatten().any(|p| p.block == i)
                            && let ContentBlock::Text { text, .. } = block
                        {
                            handoffs.delivered(text);
                            review(text);
                        }
                    }
                }
                // A successful result can still be waiting for the history
                // flush when Esc arrives. Only an explicit interruption
                // identifies a replacement beside the results.
                for block in &message.content {
                    let ContentBlock::ToolResult {
                        is_error, content, ..
                    } = block
                    else {
                        continue;
                    };
                    if *is_error && interrupted(content) {
                        started = None;
                        next = NextPrompt::Fresh;
                        break;
                    }
                    next = NextPrompt::Unknown;
                }
                for text in user_text(record, legacy_first) {
                    // Legacy records may show runtime text as a prompt.
                    match next {
                        NextPrompt::Fresh => {
                            started = typed.as_ref().map(|_| record.ts);
                            handoffs = Handoffs::default();
                        }
                        NextPrompt::Steering => {}
                        NextPrompt::Unknown => started = None,
                    }
                    t.user(&Typed::Sent.show(text, Some(scanner)));
                }
                if message.role == Role::User {
                    next = NextPrompt::Fresh;
                }
            }
            LogEvent::CompactionStarted { .. } if !info.background => t.close_run(),
            LogEvent::ProviderError { class, .. } => {
                // A plan stop can wait indefinitely for the person. A
                // retry without a fresh prompt has no recorded start.
                if fusor_protocol::journal::PlanCause::of(class).is_some() {
                    started = None;
                    next = NextPrompt::Fresh;
                }
                t.close_run();
            }
            LogEvent::SessionEnded { .. } | LogEvent::SessionResumed { .. } => {
                started = None;
                handoffs = Handoffs::default();
                draft = None;
                next = NextPrompt::Fresh;
                if matches!(record.event, LogEvent::SessionResumed { .. }) {
                    t.note("resumed");
                } else {
                    t.finish();
                }
            }
            LogEvent::HistoryReplaced { .. } => t.note("Conversation compacted"),
            // Only a release supplies display text. Rebuilding the lead's
            // history may need the private blob, but replay never opens it.
            LogEvent::ModelTurn { draft: Some(_), .. } => {
                draft = Some(record.seq);
                checking = false;
            }
            LogEvent::ReplyReleased {
                turn,
                text,
                progress: more,
            } if draft == Some(*turn) => {
                draft = None;
                next = if *more {
                    NextPrompt::Steering
                } else if checking {
                    NextPrompt::Fresh
                } else {
                    NextPrompt::Unknown
                };
                t.delta(text);
                if !more && !checking && handoffs.settled(&records[index + 1..]) {
                    t.completed(started.take().map(|start| (start, record.ts)));
                } else {
                    t.finish();
                    if checking {
                        started = None;
                    }
                }
            }
            LogEvent::ModelTurn { message, stop, .. } => {
                for b in &message.content {
                    if let ContentBlock::Text { text, .. } = b {
                        t.delta(text);
                        t.block_done();
                    }
                }
                // Tool turns while checking a finding leave the earlier
                // draft available for release if the lead cannot finish.
                if *stop == fusor_protocol::StopReason::EndTurn {
                    draft = None;
                    next = NextPrompt::Unknown;
                    if handoffs.settled(&records[index + 1..]) {
                        t.completed(started.take().map(|start| (start, record.ts)));
                    } else {
                        t.finish();
                    }
                } else if draft.is_some() {
                    checking = true;
                }
            }
            LogEvent::ToolCall {
                id,
                name,
                input,
                decision,
            } => {
                let asked = matches!(decision, fusor_protocol::Decision::Ask { .. });
                t.tool_started(name, asked);
                tools.start(id, name, input.clone(), (None, false), decision, cwd);
            }
            LogEvent::ToolResult {
                id,
                content,
                is_error,
                duration_ms,
                ..
            } => {
                if !is_error && let Some(input) = tools.delegate_input(id) {
                    handoffs.result(input, content);
                }
                let took = Some(Duration::from_millis(*duration_ms));
                let content = if tools.delegation(id) {
                    content.clone()
                } else {
                    scanner.redact(content).text
                };
                t.tool_result(&mut tools, id, *is_error, content, took);
            }
            _ => {}
        }
    }
    for note in notes.through(None) {
        t.block([note.draw(colours, Some(scanner))]);
    }
    t.unfinished(&mut tools);
    let mut rows = t.take_pending();
    // A read-only chat may have no live reminder. Preserve the latest
    // outstanding reason or queue line when the replay window cuts it off.
    let mut waiting = std::collections::BTreeMap::new();
    if rows.len() > TAIL_LINES {
        use crate::delegation::NoticeKind::{Settled, Waiting};
        for (i, row) in rows.iter().enumerate() {
            match row.kind {
                Kind::Delegation(Waiting(id)) => {
                    waiting.insert(id, i);
                }
                Kind::Delegation(Settled(id)) => {
                    waiting.remove(&id);
                }
                _ => {}
            }
        }
    }
    let first = rows.len().saturating_sub(TAIL_LINES);
    let reminders: Vec<_> = waiting
        .into_values()
        .filter(|&i| i < first)
        .map(|i| rows[i].clone())
        .collect();
    let cut = retain_tail(&mut rows);
    if cut > 0 {
        if rows[0].kind != Kind::Blank {
            rows.insert(0, Row::new(Kind::Blank, ""));
        }
        rows.insert(
            0,
            Row::note(format!(
                "… {cut} earlier lines of this session are not shown"
            )),
        );
    }
    rows.extend(reminders);
    rows
}

/// If the replay would start midway through a failure, spend some of
/// that output's rows on its header and first diagnostics. Count the
/// missing middle separately from history before the call.
fn keep_failure_head(rows: &mut Vec<Row>, cut: usize) -> usize {
    let lines = |r: &Row| match r.kind {
        Kind::ToolDetail(n) => Some(n),
        _ => None,
    };
    let Some(header) = rows[..cut].iter().rposition(|r| lines(r).is_none()) else {
        return cut;
    };
    let room = rows[cut..].iter().map_while(lines).count();
    if rows[header].kind != Kind::ToolErr || room == 0 {
        return cut;
    }
    // Reserve a header and a count before keeping up to two diagnostics.
    // Another trim of the resize cache can absorb a previous count.
    let start = header + 1 + room.saturating_sub(2).min(2);
    let end = start + (cut - header) + usize::from(room > 1);
    let omitted = rows[start..end].iter().filter_map(lines).sum::<usize>();
    if room == 1 {
        // Only the header fits. Include the count on it.
        let unit = if omitted == 1 { "line" } else { "lines" };
        let suffix = format!(" · {omitted} {unit} omitted");
        rows[header].text.push_str(&suffix);
        if let Some(line) = &mut rows[header].line {
            line.push_span(suffix);
        }
        rows.drain(start..end);
    } else {
        let note = Row::new(
            Kind::ToolDetail(omitted),
            format!("    … {omitted} more lines in the session log"),
        );
        rows.splice(start..end, [note]);
    }
    header
}

/// Keep the rows for a resume or resize replay and return how many were omitted.
pub(crate) fn retain_tail(rows: &mut Vec<Row>) -> usize {
    let cut = rows.len().saturating_sub(TAIL_LINES);
    if cut == 0 {
        return 0;
    }
    let cut = keep_failure_head(rows, cut);
    rows.drain(..cut);
    // A cut can leave only a continuation of an answer, possibly after a blank.
    if let Some(first) = rows.iter_mut().find(|r| r.kind != Kind::Blank)
        && first.kind == Kind::Assistant
        && let Some(line) = &mut first.line
        && line.spans.first().is_some_and(|s| s.content == "  ")
    {
        line.spans.splice(..1, [Span::raw("●"), Span::raw(" ")]);
        first.text = line.to_string();
    }
    cut
}

/// Reconcile's report covers all sessions in this repo. A live supervisor has already
/// restarted this one's orphans and offers its repaired landings in the chat.
pub fn resume_notes(
    id: &SessionId,
    reconciled: Option<ReconcileReport>,
    reconcile_notes: fn(&ReconcileReport) -> Vec<String>,
    delegating: bool,
) -> Vec<String> {
    let Some(mut report) = reconciled else {
        return Vec::new();
    };
    let id = id.to_string();
    if delegating {
        if let Some(s) = report.sessions.iter_mut().find(|s| s.session == id) {
            s.orphaned.clear();
            s.repaired.clear();
        }
        return reconcile_notes(&report);
    }
    // Explain the fallback even when recovery stopped before it parked any tasks.
    // Keep this session's errors out of the general notes to avoid showing them twice.
    let error = report.session_error(&id);
    if error.is_some() {
        if let Some(s) = report.sessions.iter_mut().find(|s| s.session == id) {
            s.errors.clear();
        }
        report.errors.retain(|(session, _)| *session != id);
    }
    let mut out = reconcile_notes(&report);
    if let Some(error) = error {
        out.push(format!(
            "delegation is off because this session could not be reconciled. {error}"
        ));
    }
    out
}

/// What the supervisor brought back, including tasks that need the lead or remain parked.
pub(crate) fn task_note(sup: &Supervisor, row: &TaskRow) -> Option<Notice> {
    let id = row.id;
    if row.state.is_terminal() {
        return None;
    }
    if sup.unreconciled(id) {
        let state = crate::panel::state_text(row.state, row.paused.as_ref());
        return Some(Notice::new(
            '→',
            id,
            format!("Left in {state} pending reconciliation"),
        ));
    }
    if row.state == TaskState::Parked {
        return Some(match sup.parked_reason(id) {
            Some(why) => Notice::parked(id, &why),
            None => Notice::new('→', id, "Remains parked"),
        });
    }
    Some(Notice::restart(id, row.state))
}

/// The task can have advanced since its restart. Match the actual move
/// that survived the cut, even when the reminder describes a newer state.
pub(crate) fn needs_reminder(row: &Row, tail: &[Row]) -> bool {
    match row.kind {
        Kind::Delegation(crate::delegation::NoticeKind::Restart(_)) => {
            !tail.iter().any(|r| r.kind == row.kind)
        }
        _ => !tail.contains(row),
    }
}

/// A session the picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: SessionId,
    /// The person's first message, on one line.
    pub prompt: String,
    /// When its log was last written.
    pub last: Timestamp,
    /// The lead's own spend in USD, when every billed attempt has a price.
    pub spend: Option<Decimal>,
    /// Label the figure when the lead's log or a sidekick's contains work covered by a plan.
    pub metered: bool,
    /// Why this launch cannot resume the session, such as a lead at another destination.
    pub notice: Option<String>,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Only a log with no recorded origins can use the old first-message layout.
/// A later turn may have been written by a newer version after a resume.
fn legacy_first_user(log: &[LogRecord]) -> Option<u64> {
    let mut first = None;
    for record in log {
        if let LogEvent::HistoryMessage {
            message,
            instructions,
            typed,
            ..
        } = &record.event
        {
            // Before `typed`, an empty placements list said nothing about the environment.
            if typed.is_some() || instructions.as_ref().is_some_and(|p| !p.is_empty()) {
                return None;
            }
            if message.role == Role::User {
                first.get_or_insert(record.seq);
            }
        }
    }
    first
}

/// The runtime tags and closing-tag check used before origins were logged.
fn legacy_runtime_block(text: &str) -> bool {
    const TAGS: [&str; 6] = [
        "environment",
        "instructions",
        "fusor_event",
        "fusor_summary",
        "fusor_plan",
        "untrusted-data",
    ];
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let name = rest
        .split(|c: char| c == '>' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    TAGS.contains(&name) && text.trim_end().contains(&format!("</{name}"))
}

/// The person's text in a history message.
fn user_text(record: &LogRecord, legacy_first: Option<u64>) -> impl Iterator<Item = &str> {
    let (content, placed, typed) = match &record.event {
        LogEvent::HistoryMessage {
            message,
            instructions,
            typed,
            ..
        } if message.role == Role::User => (
            message.content.as_slice(),
            instructions.as_deref().unwrap_or_default(),
            typed.as_deref(),
        ),
        _ => (&[][..], &[][..], None),
    };
    // The first message ended with the prompt, which could itself be a pasted tag.
    let blocks = content.iter().enumerate().skip_while(move |(i, block)| {
        legacy_first == Some(record.seq)
            && matches!(content.get(i + 1), Some(ContentBlock::Text { .. }))
            && matches!(block, ContentBlock::Text { text, .. } if legacy_runtime_block(text))
    });
    blocks.filter_map(move |(i, block)| {
        if placed.iter().any(|p| p.block == i) || typed.is_some_and(|t| !t.contains(&i)) {
            return None;
        }
        match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        }
    })
}

fn first_prompt(log: &[LogRecord]) -> Option<&str> {
    let legacy_first = legacy_first_user(log);
    log.iter().flat_map(|r| user_text(r, legacy_first)).next()
}

/// Shared by the picker and the launch that rechecks its choice. Only an explicit
/// false records a session without project files. Old or unreadable journals count
/// as sessions with the files.
pub fn folder_files_notice(store: &SessionStore, id: &SessionId, loaded: bool) -> Option<String> {
    use fusor_protocol::journal::JournalEntry;

    // Three states, kept apart. A journal that reads and holds the entry is a session
    // without the folder's files. One that reads and holds none, or a session with no
    // journal, is from before the entry existed, and could only start with them. A
    // journal that cannot be read proves neither, so neither kind of launch resumes it:
    // taking it for "with the files" would open a session started without them to a
    // launch that loads them.
    let Ok(journal) = store.read_journal(id) else {
        return Some(format!(
            "session {id}: its journal could not be read, so Fusor cannot tell whether it \
             was started with this folder's files. Start a new session."
        ));
    };
    let without = journal
        .iter()
        .any(|r| matches!(r.entry, JournalEntry::FolderFiles { loaded: false }));
    match (without, loaded) {
        (false, false) => Some(format!(
            "session {id} was started with this folder's files, and this launch is without \
             them. Trust the folder to resume it, or start a new session."
        )),
        (true, true) => Some(format!(
            "session {id} was started without this folder's files. Answer No at the question, \
             or pass --no-trust, to resume it; or start a new session."
        )),
        _ => None,
    }
}

/// A lead that this launch sets whatever the session last used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedLead {
    pub destination: Destination,
    /// Set by managed policy. Otherwise `--model` names it.
    pub managed: bool,
}

/// The lead sessions started in the project at `root`, newest first, each with its first
/// prompt, when it was last active and what the lead spent. Sessions whose log cannot be
/// read, or that never got a prompt, are left out. A session last sent to another
/// destination than the `fixed` lead's is refused.
pub fn choices(
    store: &SessionStore,
    root: &Path,
    scanner: &Scanner,
    prices: &PriceTable,
    fixed: Option<&FixedLead>,
    loaded: bool,
) -> Vec<Choice> {
    let root = canonical(root);
    let Ok(list) = store.sessions() else {
        return Vec::new();
    };
    let mut out: Vec<Choice> = list
        .sessions
        .iter()
        .filter(|(_, m)| m.parent.is_none() && canonical(&m.project_root) == root)
        .filter_map(|(id, meta)| {
            let log = store.read_log(id).ok()?;
            let prompt = Typed::Resume.show(first_prompt(&log)?, Some(scanner));
            // Costs too large to add are unknown, as in `fusor stats`.
            let spend = fusor_agent::billed_costs(&log, prices)
                .try_fold(Decimal::ZERO, |sum, cost| sum.checked_add(cost?));
            // The figure is the lead's own. It is qualified when the run has plan work
            // anywhere, a sidekick's too, as the meter of the resumed session is.
            let lead = id.to_string();
            let metered = fusor_agent::has_plan_records(&log)
                || list.sessions.iter().any(|(child, m)| {
                    m.parent.as_ref().is_some_and(|p| p.session == lead)
                        && store
                            .read_log(child)
                            .is_ok_and(|log| fusor_agent::has_plan_records(&log))
                });
            let last = log.last().map_or(meta.created_at, |r| r.ts);
            let notice = folder_files_notice(store, id, loaded).or_else(|| {
                let lead = last_lead(&log).unwrap_or(&meta.model);
                let fixed = fixed.filter(|f| f.destination != Destination::of(lead))?;
                let why = if fixed.managed {
                    "managed policy sets a lead that sends requests elsewhere"
                } else {
                    "start fusor without --model to resume it"
                };
                Some(format!(
                    "(last on {}; {why})",
                    crate::shown_safely(&scanner.redact(&lead.to_string()).text)
                ))
            });
            Some(Choice {
                id: *id,
                prompt,
                last,
                spend,
                metered,
                notice,
            })
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.last));
    out
}

/// `fusor --continue`'s session: the latest lead session started in the project at `root`
/// that got a message. One opened and left without a message has nothing to continue.
/// A newer unreadable log or metadata file could hide the session the person meant.
pub fn latest(store: &SessionStore, root: &Path) -> Result<Option<SessionId>, String> {
    let root = canonical(root);
    let list = store.sessions().map_err(|e| e.to_string())?;
    let mut latest = None;
    for (id, meta) in list.sessions.into_iter().rev() {
        if meta.parent.is_some() || canonical(&meta.project_root) != root {
            continue;
        }
        let log = store
            .read_log(&id)
            .map_err(|e| format!("cannot read session {id}: {e}"))?;
        if first_prompt(&log).is_some() {
            latest = Some(id);
            break;
        }
    }
    if let Some((name, reason)) = list.unreadable.last()
        && name.parse::<SessionId>().ok() > latest
    {
        return Err(format!("cannot read session {name}: {reason}"));
    }
    Ok(latest)
}

/// How long ago `then` was, for a person: `just now`, `5m ago`, `3h ago`, `2d ago`.
fn ago(then: Timestamp, now: Timestamp) -> String {
    let s = (now - then).whole_seconds().max(0);
    match s {
        0..60 => "just now".into(),
        60..3_600 => format!("{}m ago", s / 60),
        3_600..86_400 => format!("{}h ago", s / 3_600),
        _ => format!("{}d ago", s / 86_400),
    }
}

/// The picker's state: the choices and the one selected.
pub struct Picker {
    choices: Vec<Choice>,
    scanner: Scanner,
    selected: usize,
    notice: Option<String>,
    /// Whether the last frame showed the marked row whole. If not, Enter chooses none.
    whole: bool,
}

/// What a window too small for the picker shows in its place.
const ENLARGE: &str = "Enlarge the window to choose a session.";

// A mark and space, a wide character and an ellipsis, then the column gap.
const BEFORE_COST: usize = 2 + 3 + 2;

impl Choice {
    fn cost(&self) -> String {
        let label = if self.metered { " metered" } else { "" };
        self.spend.map_or_else(
            || "unknown".into(),
            |s| format!("${:.2}{label}", s.round_dp(2)),
        )
    }
}

/// What a key did to the picker.
#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    /// Nothing decided yet.
    Open,
    Chosen(SessionId),
    Cancelled,
}

impl Picker {
    /// The most choices shown at once.
    pub const ROWS: usize = 10;

    pub fn new(choices: Vec<Choice>) -> Self {
        Self {
            choices,
            scanner: Scanner::empty(),
            selected: 0,
            notice: None,
            whole: true,
        }
    }

    /// How many lines the picker needs in a window `width` columns wide, whichever row is
    /// selected and wherever its refusal is shown. Reserve the title, keys, three gaps,
    /// prompts, separate costs, a line for each refusal and the rest of the longest one.
    pub fn height(&self, width: u16) -> u16 {
        let notices = self.choices.iter().filter_map(|c| c.notice.as_ref());
        let count = notices.clone().count().min(Self::ROWS);
        let extra = notices
            .map(|n| self.refusal(n, width, "  ").len())
            .max()
            .unwrap_or(1)
            .saturating_sub(1);
        let rows = self.choices.len().min(Self::ROWS);
        let separate = self
            .choices
            .iter()
            .filter(|choice| choice.cost().len() + BEFORE_COST > usize::from(width))
            .take(rows)
            .count();
        u16::try_from(rows + separate + count + extra + 5).unwrap_or(u16::MAX)
    }

    /// What to draw in a region of this size: as many of the [`Picker::lines`] as fit
    /// around the marked row, and otherwise only the words that ask for a larger window.
    /// A refusal cut off by the window's edge would leave a row that cannot be resumed
    /// looking as if it could, so until the whole row is on screen Enter chooses nothing.
    pub fn frame(&mut self, width: u16, height: u16, now: Timestamp) -> Vec<String> {
        self.styled_frame(width, height, now, Palette::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    fn styled_frame(
        &mut self,
        width: u16,
        height: u16,
        now: Timestamp,
        colours: Palette,
    ) -> Vec<Line<'static>> {
        // Show fewer of the other sessions until the marked one fits with its refusal.
        // Never present a partial price or a metered amount without its label.
        let fits = (1..=Self::ROWS).rev().find_map(|most| {
            let mut costs = self.visible(most).map(|(_, choice)| choice.cost());
            let lines = self.layout(width, usize::from(height), most, now, colours);
            (lines.len() <= usize::from(height) && costs.all(|c| c.len() <= usize::from(width)))
                .then_some(lines)
        });
        self.whole = fits.is_some();
        if let Some(lines) = fits {
            lines
        } else {
            crate::render::wrap(ENLARGE, width)
                .into_iter()
                .take(usize::from(height))
                .map(|s| words::menu_line(Line::from(s), usize::from(width), Some(&self.scanner)))
                .collect()
        }
    }

    /// Up and Down move, Enter chooses, Esc, `q` and Ctrl+C cancel.
    pub fn on_key(&mut self, key: KeyEvent) -> Picked {
        if key.kind == KeyEventKind::Release {
            return Picked::Open;
        }
        if !self.whole && key.code == KeyCode::Enter {
            return Picked::Open;
        }
        self.notice = None;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(self.choices.len().saturating_sub(1));
            }
            KeyCode::Enter => {
                if let Some(c) = self.choices.get(self.selected) {
                    if let Some(notice) = &c.notice {
                        self.notice = Some(notice.clone());
                        return Picked::Open;
                    }
                    return Picked::Chosen(c.id);
                }
                return Picked::Cancelled;
            }
            KeyCode::Esc | KeyCode::Char('q') => return Picked::Cancelled,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Picked::Cancelled;
            }
            _ => {}
        }
        Picked::Open
    }

    /// The same rows as the terminal, without colour or a height limit.
    pub fn lines(&self, width: u16, now: Timestamp) -> Vec<String> {
        self.layout(width, usize::MAX, Self::ROWS, now, Palette::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    fn refusal(&self, text: &str, width: u16, indent: &str) -> Vec<String> {
        let safe = Typed::Command.show(text, Some(&self.scanner));
        crate::render::wrap(&format!("{indent}{safe}"), width)
    }

    fn visible(&self, most: usize) -> impl Iterator<Item = (usize, &Choice)> {
        let first = (self.selected + 1).saturating_sub(most);
        self.choices.iter().enumerate().skip(first).take(most)
    }

    fn prompt(&self, choice: &Choice, room: usize, selected: bool, c: Palette) -> Line<'static> {
        let prompt = words::menu_line(Line::from(choice.prompt.clone()), room, Some(&self.scanner));
        if selected {
            Line::from(vec![
                Span::styled("❯ ", c.act.bold()),
                Span::raw(prompt.to_string()).bold(),
            ])
        } else {
            Line::from(vec![Span::raw("  "), Span::raw(prompt.to_string())])
        }
    }

    fn layout(
        &self,
        width: u16,
        height: usize,
        most: usize,
        now: Timestamp,
        c: Palette,
    ) -> Vec<Line<'static>> {
        let cells = usize::from(width);
        let mut out = Vec::new();
        if let Some(notice) = &self.notice {
            out.extend(self.refusal(notice, width, "").into_iter().map(Line::from));
        } else {
            let mut title = Line::from(Span::raw("Resume a session").bold());
            crate::models::counted(
                &mut title,
                format!("{} in this folder", self.choices.len()),
                cells,
            );
            out.push(title);
        }
        let heading = out.len();
        let rows: Vec<_> = self
            .visible(most)
            .map(|(i, choice)| (i, choice, ago(choice.last, now), choice.cost()))
            .collect();
        // Both columns are ASCII. Drop age before cost. Never split a metered amount
        // from its label, and leave at least three cells for the prompt itself.
        let time = rows.iter().map(|(.., age, _)| age.len()).max().unwrap_or(0);
        let money = rows.iter().map(|(.., cost)| cost.len()).max().unwrap_or(0);
        for (i, choice, age, cost) in rows {
            let selected = i == self.selected;
            let suffix = if cells >= BEFORE_COST + money + 2 + time {
                format!("{age:>time$}  {cost:>money$}")
            } else {
                cost
            };
            if cells < BEFORE_COST + suffix.len() {
                out.push(self.prompt(choice, cells.saturating_sub(2), selected, c));
                if cells >= suffix.len() {
                    out.push(Line::styled(format!("{suffix:>cells$}"), c.muted()));
                }
            } else {
                let mut row = self.prompt(choice, cells - 4 - suffix.len(), selected, c);
                let gap = cells - words::line_width(&row) - suffix.len();
                row.push_span(" ".repeat(gap));
                row.push_span(Span::styled(suffix, c.muted()));
                out.push(row);
            }
            // A long prompt must not hide the hint. Enter moves it to the heading.
            if let Some(notice) = &choice.notice
                && (!selected || self.notice.is_none())
            {
                if selected {
                    out.extend(
                        self.refusal(notice, width, "  ")
                            .into_iter()
                            .map(Line::from),
                    );
                } else {
                    out.push(Line::from(format!(
                        "  {}",
                        Typed::Command.show(notice, Some(&self.scanner))
                    )));
                }
            }
        }
        // Keep room for the keys and both existing gaps before adding space above
        // the title. A refusal that replaces the title stays on the first row.
        let spare = height.saturating_sub(out.len() + 1);
        if spare >= 2 {
            out.insert(heading, Line::default());
            out.push(Line::default());
        }
        if spare >= 3 && self.notice.is_none() {
            out.insert(0, Line::default());
        }
        out.push(Self::keys(cells, c));
        c.resolve(
            out.into_iter()
                .map(|line| words::menu_line(line, cells, Some(&self.scanner)))
                .collect(),
        )
    }

    fn keys(cells: usize, c: Palette) -> Line<'static> {
        let key = |text| Span::styled(text, c.act.bold());
        let hint = |text| Span::styled(text, c.muted());
        if cells >= 35 {
            Line::from(vec![
                key("↑↓"),
                hint(" move · "),
                key("Enter"),
                hint(" resume · "),
                key("Esc"),
                hint(" cancel"),
            ])
        } else if cells >= 12 {
            Line::from(vec![
                key("↑↓"),
                hint(" "),
                key("Enter"),
                hint(" "),
                key("Esc"),
            ])
        } else {
            Line::from(key("Esc"))
        }
    }
}

/// Lets the person choose one of `choices` on this process's terminal. `None` when they
/// cancel, or when there is nothing to choose, which it says.
pub async fn pick(
    choices: Vec<Choice>,
    input: &mut crate::Input,
) -> std::io::Result<Option<SessionId>> {
    pick_with_scanner(choices, input, &Scanner::empty()).await
}

/// Use the launch scanner again after fitting, aligning and wrapping each row.
pub async fn pick_with_scanner(
    choices: Vec<Choice>,
    input: &mut crate::Input,
    scanner: &Scanner,
) -> std::io::Result<Option<SessionId>> {
    if choices.is_empty() {
        eprintln!("fusor: no earlier session in this folder to resume");
        return Ok(None);
    }
    let mut picker = Picker {
        scanner: scanner.clone(),
        ..Picker::new(choices)
    };
    // Room for the selected row's full refusal, including on Enter, at this width; and
    // again at each new width, where the refusal wraps into more or fewer lines.
    let height = |picker: &Picker, size: Size| picker.height(size.width).min(size.height).max(1);
    let picked = async {
        crate::enter()?;
        let mut built: Size = crossterm::terminal::size()?.into();
        let stdout = std::io::stdout();
        let mut term = crate::inline_terminal(input.backend(&stdout), height(&picker, built))?;
        let colours = Palette::terminal();
        let mut events = input.events();
        let picked = 'picker: loop {
            let now = Timestamp::now();
            let size = term.size()?;
            // A window that changed size has moved or rewrapped what was drawn. As the
            // launch's questions do, clear it and build the region again for the new width.
            if size != built {
                crate::tty::rebuild(&mut term, height(&picker, size))?;
                built = size;
            }
            term.draw(|f| {
                let area = f.area();
                let lines = picker.styled_frame(area.width, area.height, now, colours);
                f.render_widget(Paragraph::new(lines), area);
            })?;
            // Give the reader the first chance to consume SIGWINCH. An immediate
            // timer tick can redraw before it does, and on macOS a key typed
            // after that draw can get stuck behind the pending resize.
            // Still check the size independently in case the reader stalls.
            loop {
                tokio::select! {
                    ev = events.next() => match ev.transpose()? {
                        Some(Event::Key(k)) => match picker.on_key(k) {
                            Picked::Open => break,
                            Picked::Chosen(id) => break 'picker Some(id),
                            Picked::Cancelled => break 'picker None,
                        },
                        Some(Event::Resize(..)) => break,
                        // A paste is never a sequence of picker shortcuts.
                        Some(_) => {}
                        None => break 'picker None,
                    },
                    _ = tokio::time::sleep(Duration::from_millis(100)) => if term.size()? != size { break },
                }
            }
        };
        // The picker leaves no trace: the chat starts where it was.
        let top = term.get_frame().area().as_position();
        term.set_cursor_position(top)?;
        term.backend_mut().clear_region(ClearType::AfterCursor)?;
        Backend::flush(term.backend_mut())?;
        std::io::stdout().flush()?;
        Ok(picked)
    }
    .await;
    crate::leave(false);
    picked
}

#[cfg(test)]
mod tests;
