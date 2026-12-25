//! Finished blocks waiting for scrollback, and the part of the conversation still
//! changing in the live region (streaming markdown or a run of quiet calls).

use std::path::Path;
use std::time::Duration;

use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::delegation::NoticeKind;
use crate::keys;
use crate::markdown::{AnswerLine, Markdown, trim_end};
use crate::palette::{Code, Palette};
use crate::tool_rows::ToolRows;

/// What a row is, which sets how it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    User,
    /// A local command, drawn like a sent message but kept on one line.
    Command,
    Assistant,
    Code,
    /// A successful addition, folded into its neighbours before commitment.
    Planned,
    Delegation(NoticeKind),
    ToolOk,
    ToolErr,
    /// Output behind the bar and how many source lines the row represents.
    ToolDetail(usize),
    /// Diff rows and preview notices have their own gutter.
    Output,
    Note,
    /// Startup text, with the preferred hanging indent in cells.
    Start(usize),
    /// A diagnostic can quote a rejected project value. Mark every line.
    StartDiagnostic,
    /// One row of a longer list available in /status.
    StartPreview,
    /// Repeated on a changed clear, without reserving space for a logo.
    StartTitle {
        version: &'static str,
        plain: bool,
    },
    NewChat,
    /// A command result with a separate label column in its first span.
    Report,
    /// A note that breaks between words, under the row it belongs to.
    Under,
    /// An approval prompt written out in full.
    Prompt,
    Blank,
}

/// A logical row, including its marker or indent. Only wrapping and shortening
/// tool arguments depend on the current terminal width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub text: String,
    /// Styled pieces for markdown, tool headers and diffs. `text` is their plain text.
    pub line: Option<Line<'static>>,
    /// Diff rows share a right edge, measured after wrapping at the current width.
    pub diff: Option<crate::diff::Gutter>,
}

impl Row {
    pub fn new(kind: Kind, text: impl Into<String>) -> Self {
        let mut text = text.into();
        text.truncate(text.trim_end().len());
        Self {
            kind,
            text,
            line: None,
            diff: None,
        }
    }

    pub fn is_evidence(&self) -> bool {
        matches!(self.kind, Kind::Delegation(NoticeKind::Evidence(_)))
    }

    pub fn note(text: impl std::fmt::Display) -> Self {
        Self::new(Kind::Note, format!("  {text}"))
    }

    /// Keep the label separate so a resize before scrollback can move the value
    /// below it. An empty label starts a continuation or an unlabelled line.
    pub(crate) fn report(
        label: &str,
        column: usize,
        value: impl Into<Line<'static>>,
        dim: Style,
    ) -> Self {
        let mut value = value.into();
        for span in &mut value.spans {
            if span.content.contains(char::is_control) {
                span.content = crate::words::drawn(&span.content)
                    .collect::<String>()
                    .into();
            }
        }
        let mut prefix = format!("  {label}");
        prefix.push_str(&" ".repeat(column.saturating_sub(crate::words::width(&prefix))));
        value.spans.insert(0, Span::styled(prefix, dim));
        Self::styled(Kind::Report, value)
    }

    pub fn styled(kind: Kind, line: impl Into<Line<'static>>) -> Self {
        let line = line.into();
        Self {
            kind,
            text: line.to_string(),
            line: Some(line),
            diff: None,
        }
    }
}

/// First-seen order matters, including when a later call adds to an earlier count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Read,
    Search,
    Fetch,
}

impl Activity {
    fn of(name: &str) -> Option<Self> {
        match name {
            "Read" | "NotebookRead" => Some(Self::Read),
            "Grep" | "Glob" => Some(Self::Search),
            "WebFetch" => Some(Self::Fetch),
            _ => None,
        }
    }

    fn phrase(self, count: usize) -> String {
        let (verb, noun) = match self {
            Self::Read => ("read", "file"),
            Self::Search => ("searched", "pattern"),
            Self::Fetch => ("fetched", "page"),
        };
        let plural = if count == 1 { "" } else { "s" };
        format!("{verb} {count} {noun}{plural}")
    }
}

pub fn quiet(name: &str) -> bool {
    Activity::of(name).is_some()
}

#[derive(Debug, Default)]
struct QuietRun {
    counts: Vec<(Activity, usize)>,
    /// The latest live run, including after its summary was committed. Keep the
    /// original output compact until Ctrl+O actually asks for the rows.
    calls: Vec<(Row, String)>,
    /// The summary in scrollback that these calls will expand.
    committed: Option<String>,
}

impl QuietRun {
    fn add(&mut self, activity: Activity) {
        if self.counts.is_empty() {
            self.calls.clear();
            self.committed = None;
        }
        if let Some((_, count)) = self.counts.iter_mut().find(|(a, _)| *a == activity) {
            *count += 1;
        } else {
            self.counts.push((activity, 1));
        }
    }

    fn summary(&self) -> Option<Row> {
        if self.counts.is_empty() {
            return None;
        }
        let mut text = self
            .counts
            .iter()
            .map(|(a, n)| a.phrase(*n))
            .collect::<Vec<_>>()
            .join(", ");
        text[..1].make_ascii_uppercase();
        Some(Row::note(text))
    }
}

/// A preview uses a copy of this state so that the first visible line, including a
/// held table header, gets exactly the mark it will have when committed.
#[derive(Debug, Default, Clone)]
struct Answer {
    marked: bool,
    /// Rendered rows that might start a multiline match.
    held: Vec<Row>,
    /// Prose blanks wait for another line. Code blanks commit immediately.
    blanks: usize,
}

/// The scanner can safely commit through this newline, even if more follows.
fn through_newline(scanner: &Scanner, source: &str) -> Option<String> {
    let mut stream = scanner.stream_without_hits();
    let mut safe = stream.push(source.as_bytes());
    safe.extend(stream.finish_cut());
    let safe = String::from_utf8(safe).ok()?;
    (safe.ends_with('\n') && (safe == source || safe == scanner.redact(source).text))
        .then_some(safe)
}

impl Answer {
    fn rows(&mut self, lines: Vec<AnswerLine>, scanner: &Scanner, end: bool) -> Vec<Row> {
        let mut out = std::mem::take(&mut self.held);
        for AnswerLine { mut line, code } in lines {
            let marked = self.marked || !out.is_empty();
            if !code {
                trim_end(&mut line);
            }
            if !code && line.spans.is_empty() {
                if marked {
                    self.blanks += 1;
                }
                continue;
            }
            for _ in 0..std::mem::take(&mut self.blanks) {
                out.push(Row::new(Kind::Blank, ""));
            }
            // A block starting with code gets its mark above the source.
            if code && !marked {
                out.push(Row::styled(Kind::Assistant, Line::raw("●")));
            }
            if marked || code {
                line.spans.insert(0, Span::raw("  "));
            } else {
                line.spans.splice(..0, [Span::raw("●"), Span::raw(" ")]);
            }
            out.push(Row::styled(
                if code { Kind::Code } else { Kind::Assistant },
                crate::words::drawn_line(line),
            ));
        }
        // Removing markup and adding indentation can create a match across
        // rows even after the source scan. Preserve styles on unchanged rows.
        let count = out.len();
        let mut checked = Vec::new();
        let mut text = String::new();
        for (i, row) in out.into_iter().enumerate() {
            text.push_str(&row.text);
            text.push('\n');
            self.held.push(row);
            let shown = if end && i + 1 == count {
                keys::redact(scanner, &text)
            } else if let Some(safe) = through_newline(scanner, &text) {
                safe
            } else {
                continue;
            };
            if shown == text {
                checked.append(&mut self.held);
            } else {
                let kind = self.held[0].kind;
                checked.extend(
                    shown
                        .lines()
                        .map(|s| Row::styled(kind, Line::raw(s.to_owned()))),
                );
                self.held.clear();
            }
            text.clear();
        }
        self.marked |= !checked.is_empty();
        checked
    }
}

#[derive(Debug, Default)]
pub struct Transcript {
    pending: Vec<Row>,
    tail: String,
    md: Markdown,
    scanner: Option<Scanner>,
    answer: Answer,
    quiet: QuietRun,
    colours: Palette,
    steps: usize,
    /// The last committed row can already be in terminal scrollback.
    delegation: bool,
    /// Separators belong before blocks, never at the end of the transcript.
    started: bool,
    /// Rows of the answer committed since the current request was sent.
    attempt_rows: usize,
}

impl Transcript {
    pub(crate) fn new(colours: Palette) -> Self {
        Self {
            colours,
            md: Markdown::new(colours),
            ..Self::default()
        }
    }

    pub(crate) fn with_scanner(colours: Palette, scanner: Option<&Scanner>) -> Self {
        Self {
            scanner: scanner.cloned(),
            ..Self::new(colours)
        }
    }

    fn scanner(&self) -> Scanner {
        self.scanner.clone().unwrap_or_else(Scanner::empty)
    }

    pub fn user(&mut self, text: &str) {
        self.finish();
        self.attempt_rows = 0;
        self.block(text.lines().enumerate().map(|(i, line)| {
            let mark = if i == 0 { "› " } else { "  " };
            Row::new(Kind::User, format!("{mark}{line}"))
        }));
    }

    /// A piece of the lead's answer.
    pub fn delta(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.close_plan();
            self.close_run();
        }
        let from = self.tail.len();
        self.tail.push_str(text);
        if !text.contains('\n') {
            return;
        }
        // A known value (or a private key) can cross a newline. Only commit
        // complete lines whose redaction cannot change with the next piece.
        // Newlines from earlier pieces were already found to be undecided.
        let scanner = self.scanner();
        let mut consumed = 0;
        let mut lines = Vec::new();
        for (end, _) in text.match_indices('\n') {
            let end = from + end;
            let source = &self.tail[consumed..=end];
            let Some(safe) = through_newline(&scanner, source) else {
                continue;
            };
            consumed = end + 1;
            for line in safe.lines() {
                lines.extend(self.md.line(line));
            }
        }
        self.tail.drain(..consumed);
        self.push_answer(lines, false);
    }

    pub fn retrying(&mut self, class: &fusor_protocol::ErrorClass) {
        use fusor_protocol::ErrorClass;
        self.end_attempt(match class {
            ErrorClass::Dropped => "connection dropped, retrying",
            ErrorClass::Overloaded => "the provider is overloaded, retrying",
            ErrorClass::RateLimited { .. } => "rate limited, retrying",
            _ => "the request failed, retrying",
        });
    }

    pub fn rate_limit_wait(&mut self, wait_line: &str) {
        self.end_attempt("rate limited");
        self.aside_note(wait_line);
    }

    /// Drops the failed attempt's unfinished tail and marks the lines it committed.
    fn end_attempt(&mut self, why: &str) {
        self.close_run();
        self.tail.clear();
        self.md.reset();
        self.answer = Answer::default();
        let n = std::mem::take(&mut self.attempt_rows);
        let above = match n {
            0 => return,
            1 => "the line above is".to_owned(),
            n => format!("the {n} lines above are"),
        };
        self.aside_note(&format!("{why}: {above} from the failed attempt"));
    }

    pub fn attempt_done(&mut self) {
        self.attempt_rows = 0;
    }

    /// A content block ended. Tool-use blocks also send this event, even when
    /// there was no prose between consecutive calls.
    pub fn block_done(&mut self) {
        let mut rows = Vec::new();
        if !self.tail.is_empty() {
            let tail = keys::redact(&self.scanner(), &self.tail);
            self.tail.clear();
            for line in tail.lines() {
                rows.extend(self.md.line(line));
            }
        }
        rows.extend(self.md.finish());
        self.push_answer(rows, true);
        self.answer = Answer::default();
    }

    pub fn tool_started(&mut self, name: &str, asked: bool) {
        self.block_done();
        if name != "Plan" {
            self.close_plan();
        }
        if asked || !quiet(name) {
            self.close_run();
        }
    }

    /// Both live and replayed calls pass here. Replays only need counts: there
    /// is no Ctrl+O promise for output from an earlier session.
    pub fn tool_result(
        &mut self,
        tools: &mut ToolRows,
        id: &str,
        is_error: bool,
        content: String,
        logged: Option<Duration>,
    ) {
        let activity = tools.unasked_name(id).and_then(Activity::of);
        let rows = tools.result_took(id, is_error, &content, logged);
        if !is_error
            && !tools.expanded()
            && let Some(activity) = activity
        {
            self.quiet.add(activity);
            if logged.is_none()
                && let Some(header) = rows.into_iter().next()
            {
                self.quiet.calls.push((header, content));
            }
        } else {
            if !matches!(rows.as_slice(), [r] if r.kind == Kind::Planned) {
                self.finish();
            }
            self.block(rows);
        }
    }

    fn close_plan(&mut self) {
        let steps = std::mem::take(&mut self.steps);
        if steps > 0 {
            let mut summary = crate::delegation::planned(steps, &self.colours);
            summary.kind = Kind::Delegation(NoticeKind::Message);
            self.block([summary]);
        }
    }

    pub fn close_run(&mut self) {
        if let Some(summary) = self.quiet.summary() {
            self.quiet.counts.clear();
            if !self.quiet.calls.is_empty() {
                self.quiet.committed = Some(summary.text.trim_start().to_owned());
            }
            self.block([summary]);
        }
    }

    /// An open summary can still be replaced. For an already committed summary
    /// the individual calls are appended once, like the last hidden output.
    pub fn toggle(&mut self, tools: &mut ToolRows) {
        let mut rows = tools.toggle().into_iter();
        self.quiet.counts.clear();
        // The mode notice is one block, the optional heading and hidden rows another.
        self.block(rows.next());
        self.block(rows);
        if let Some(summary) = self.quiet.committed.take() {
            self.block([Row::note(format!("the calls in \"{summary}\":"))]);
        }
        for (header, content) in std::mem::take(&mut self.quiet.calls) {
            self.block(std::iter::once(header).chain(tools.output_rows(&content)));
        }
    }

    /// End of a turn, replay or chat.
    pub fn finish(&mut self) {
        self.close_plan();
        self.block_done();
        self.close_run();
    }

    /// Only a successful stop closes the person's turn. A provider's own
    /// duration covers just one request, possibly one of many.
    pub fn completed(&mut self, times: Option<(Timestamp, Timestamp)>) {
        self.finish();
        self.attempt_done();
        let Some((start, end)) = times else { return };
        let seconds = (end - start).whole_seconds();
        // A busy test host must not change which rows fit in the PTY.
        #[cfg(all(feature = "test-rig", debug_assertions))]
        let seconds = std::env::var("FUSOR_RIG_TURN_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(seconds);
        let label = match seconds {
            ..=0 => return,
            1..60 => format!("Done in {seconds}s"),
            _ => format!("Done in {}m {:02}s", seconds / 60, seconds % 60),
        };
        let dim = self.colours.muted();
        let star = if self.colours.code == Code::Dark {
            Style::new().fg(crate::banner::spark(Duration::ZERO).1)
        } else {
            dim
        };
        let line = Line::from(vec![
            Span::styled("✦", star),
            Span::styled(format!(" {label}"), dim),
        ]);
        self.block([Row::styled(Kind::Note, line)]);
    }

    pub fn unfinished(&mut self, tools: &mut ToolRows) {
        self.finish();
        for row in tools.finish() {
            self.block([row]);
        }
    }

    /// Live-only notes go above any open summary or streaming answer.
    pub fn aside_note(&mut self, text: &str) {
        self.block(text.lines().map(Row::note));
    }

    /// A note that belongs to the message or call just above it.
    pub fn under(&mut self, text: impl std::fmt::Display) {
        self.delegation = false;
        self.pending.push(Row::new(Kind::Under, text.to_string()));
    }

    pub fn streaming(&self) -> bool {
        !self.tail.is_empty()
            || self.md.holding()
            || !self.answer.held.is_empty()
            || self.attempt_rows > 0
    }

    pub fn interrupted(&mut self) {
        let cut = self.streaming();
        // The calls that ran before the interrupt are committed above its notice, so they
        // do not read as if they ran after it.
        self.finish();
        self.attempt_rows = 0;
        self.aside_note(if cut {
            "interrupted · the lead does not see the unfinished answer above"
        } else {
            "interrupted"
        });
    }

    /// A note at a session boundary, such as compaction or resume.
    pub fn note(&mut self, text: &str) {
        self.finish();
        self.aside_note(text);
    }

    /// Keep a question that did not fit together, including blank bar rows.
    /// A sidekick's question must not close an unfinished answer or quiet run.
    pub fn prompt_card(&mut self, typed: Option<Row>, lines: Vec<Line<'static>>) {
        // Keep the redacted invocation at its original length for a resize.
        let card = lines
            .into_iter()
            .map(|line| Row::styled(Kind::Prompt, line));
        self.block(typed.into_iter().chain(card));
    }

    /// Separate this chat from a banner or earlier chat already in scrollback.
    /// Replay may already have queued rows for the first draw.
    pub fn after_scrollback(&mut self) {
        if !self.pending.is_empty() {
            self.pending.insert(0, Row::new(Kind::Blank, ""));
        }
        self.started = true;
    }

    pub fn has_evidence(&self) -> bool {
        self.pending.iter().any(Row::is_evidence)
    }

    pub fn prepend(&mut self, rows: &mut Vec<Row>) {
        self.pending.splice(..0, rows.drain(..));
    }

    /// Keep only unverified scout reports waiting for the next journal check.
    pub fn take_without_evidence(&mut self) -> Vec<Row> {
        self.pending
            .extract_if(.., |row| !row.is_evidence())
            .collect()
    }

    pub fn take_pending(&mut self) -> Vec<Row> {
        std::mem::take(&mut self.pending)
    }

    pub(crate) fn pending(&self) -> &[Row] {
        &self.pending
    }

    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Keep the result's leading separator before the command. Unlike a user
    /// message this must leave a streaming answer or quiet run open.
    pub(crate) fn prefix_command(&mut self, start: usize, command: Row) {
        // A report can commit pending plan steps. Keep those steps above
        // the command, which belongs directly with its own report.
        let at = start
            + self.pending[start..]
                .iter()
                .take_while(|r| matches!(r.kind, Kind::Blank | Kind::Delegation(_)))
                .count();
        self.pending
            .splice(at..at, [command, Row::new(Kind::Blank, "")]);
    }

    #[cfg(test)]
    pub fn tail(&self) -> &str {
        &self.tail
    }

    pub fn live_starts_block(&self, delegation: bool) -> bool {
        self.started && !self.answer.marked && !(delegation && self.delegation)
    }

    pub fn live_rows(&self) -> Vec<Row> {
        if self.steps > 0 {
            return vec![crate::delegation::planned(self.steps, &self.colours)];
        }
        if let Some(row) = self.quiet.summary() {
            return vec![row];
        }
        let mut preview = self.answer.clone();
        let scanner = self.scanner();
        // A retained newline means the scanner is still deciding a match.
        let tail = if self.tail.contains('\n') {
            String::new()
        } else {
            scanner.redact(&self.tail).text
        };
        preview.rows(self.md.preview(&tail), &scanner, false)
    }

    fn push_answer(&mut self, lines: Vec<AnswerLine>, end: bool) {
        let first = !self.answer.marked;
        let rows = self.answer.rows(lines, &self.scanner(), end);
        self.attempt_rows += rows.len();
        if !rows.is_empty() {
            if first {
                self.separate();
            }
            self.delegation = false;
        }
        self.pending.extend(rows);
    }

    /// Append a block without closing a quiet run or flushing the lead's answer.
    pub fn block(&mut self, rows: impl IntoIterator<Item = Row>) {
        let mut rows: Vec<_> = rows.into_iter().collect();
        while rows.last().is_some_and(|row| row.text.is_empty()) {
            rows.pop();
        }
        let lead = rows.iter().take_while(|row| row.text.is_empty()).count();
        rows.drain(..lead);
        if !rows.is_empty() {
            if matches!(rows.as_slice(), [r] if r.kind == Kind::Planned) {
                self.steps += 1;
                return;
            }
            self.close_plan();
            if !self.delegation || !matches!(rows[0].kind, Kind::Delegation(_)) {
                self.separate();
            }
            self.delegation = rows
                .last()
                .is_some_and(|r| matches!(r.kind, Kind::Delegation(_)));
            self.pending.extend(rows);
            // If this was an aside, resume the same answer after a separator.
            self.answer.blanks = usize::from(self.answer.marked);
        }
    }

    fn separate(&mut self) {
        if self.started {
            self.pending.push(Row::new(Kind::Blank, ""));
        }
        self.started = true;
    }
}

/// What a tool acts on. A path under `cwd` is shown relative to it.
pub fn tool_argument(name: &str, input: &Value, cwd: &Path) -> Option<String> {
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    match name {
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookRead" | "NotebookEdit" => {
            field("file_path")
                .or_else(|| field("notebook_path"))
                .map(|p| relative(p, cwd))
        }
        "apply_patch" => field("path").map(|p| relative(p, cwd)),
        "Bash" => field("command")
            .and_then(|c| c.lines().next())
            .map(str::to_owned),
        "Glob" | "Grep" => field("pattern").map(str::to_owned),
        "WebFetch" => field("url").map(str::to_owned),
        _ => None,
    }
}

fn relative(p: &str, cwd: &Path) -> String {
    Path::new(p)
        .strip_prefix(cwd)
        .map_or_else(|_| p.to_owned(), |r| r.display().to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn texts(t: &mut Transcript) -> Vec<String> {
        t.take_pending().into_iter().map(|r| r.text).collect()
    }

    #[test]
    fn markup_cannot_create_a_multiline_secret_in_the_answer() {
        let scanner = Scanner::empty();
        scanner.learn("LINES", "silver\n  birch");
        let colours = Palette::new(
            true,
            true,
            false,
            crate::palette::Background::Light,
            ratatui::style::Color::Reset,
        );
        for first in ["silver", "sil**ver**"] {
            let mut t = Transcript::with_scanner(colours, Some(&scanner));
            t.delta(&format!("{first}\n"));
            assert!(t.take_pending().is_empty());
            assert!(t.live_rows().is_empty());
            t.delta("`birch`");
            if first == "silver" {
                // The source scanner still has a partial match.
                assert!(t.live_rows().is_empty());
            } else {
                assert_eq!(t.live_rows()[0].text, "● [redacted: LINES]");
            }
            t.block_done();
            assert_eq!(texts(&mut t), ["● [redacted: LINES]"]);

            let mut t = Transcript::with_scanner(colours, Some(&scanner));
            t.delta(&format!("{first}\n`birch`\nkept\n"));
            assert_eq!(texts(&mut t), ["● [redacted: LINES]", "  kept"]);
            t.block_done();
            assert!(t.take_pending().is_empty());
        }
        let mut t = Transcript::with_scanner(colours, Some(&scanner));
        t.delta("sil**ver**\n");
        t.delta("unrelated\n");
        assert_eq!(texts(&mut t), ["● silver", "  unrelated"]);
        t.delta("sil**ver**\n");
        t.block_done();
        assert_eq!(texts(&mut t), ["  silver"]);
    }

    #[test]
    fn text_commits_by_complete_lines() {
        let mut t = Transcript::default();
        t.delta("one\ntw");
        assert_eq!(texts(&mut t), ["● one"]);
        assert_eq!(t.tail(), "tw");
        t.delta("o\nthr");
        assert_eq!(texts(&mut t), ["  two"]);
        t.block_done();
        assert_eq!(texts(&mut t), ["  thr"]);
        assert_eq!(t.tail(), "");
    }

    #[test]
    fn answer_rows_are_rendered_markdown_and_tables_wait() {
        let mut t = Transcript::default();
        t.delta("# Title\nsee `x`\n| a | b |\n|---|---|\n| 1 |");
        let rows = t.take_pending();
        let shown: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(shown, ["● Title", "  see `x`"]);
        assert!(rows.iter().all(|r| r.line.is_some()));
        // The table and the half-typed row are live, not committed.
        let live: Vec<String> = t
            .live_rows()
            .iter()
            .map(|r| r.line.as_ref().unwrap().to_string())
            .collect();
        assert_eq!(live, ["  a │ b", "  ──┼──", "  | 1 |"]);
        // The block's end commits the whole table.
        t.block_done();
        assert_eq!(texts(&mut t), ["  a │ b", "  ──┼──", "  1"]);
        assert!(t.live_rows().is_empty());
    }

    #[test]
    fn tool_rows_name_what_they_act_on() {
        let cwd = Path::new("/repo");
        let tool_label = |name: &str, input: &Value, cwd: &Path| {
            let mut tools = ToolRows::default();
            tools.call("a", name, input.clone(), (None, false), false, cwd);
            tools
                .running('⋅', ratatui::style::Style::new())
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            tool_label("Read", &json!({"file_path": "/repo/src/lib.rs"}), cwd),
            "⋅ Read src/lib.rs"
        );
        assert_eq!(
            tool_label("Bash", &json!({"command": "cargo test\necho"}), cwd),
            "⋅ Bash cargo test"
        );
        assert_eq!(tool_label("Task", &json!({}), cwd), "⋅ Task");
    }

    /// Everything the chat drew: what it committed and the live region.
    fn drawn(t: &mut Transcript) -> Vec<String> {
        let live: Vec<_> = t.live_rows().into_iter().map(|r| r.text).collect();
        [texts(t), live].concat()
    }

    #[test]
    fn what_follows_a_quoted_key_header_shows_when_the_block_ends() {
        let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let mut t = Transcript::default();
        t.delta(&format!(
            "It checks this:\n\n```rust\nif pem.starts_with(\"{header}\") {{\n"
        ));
        assert_eq!(texts(&mut t), ["● It checks this:"]);
        t.delta("    return parse(pem);\n}\n```\n");
        for n in 0..50 {
            t.delta(&format!("Line {n} of the answer.\n"));
            assert!(drawn(&mut t).is_empty());
        }
        // The paragraph break after a header at the end of a line stays.
        t.delta(&format!("It starts with {header}\n\nThe rest is base64."));
        assert!(drawn(&mut t).is_empty());
        t.block_done();
        let mut expected = vec![
            "".to_owned(),
            "  if pem.starts_with(\"[redacted: private_key]".into(),
            "      return parse(pem);".into(),
            "  }".into(),
        ];
        expected.extend((0..50).map(|n| format!("  Line {n} of the answer.")));
        expected.extend([
            "  It starts with [redacted: private_key]".into(),
            "".into(),
            "  The rest is base64.".into(),
        ]);
        assert_eq!(texts(&mut t), expected);
    }

    #[test]
    fn a_key_broken_by_other_lines_stays_hidden() {
        for key in crate::keys::tests::broken() {
            for footer in ["", &format!("-----END {}-----\n", "PRIVATE KEY")] {
                let source = format!("{key}{footer}");
                for size in [1, 7, 90] {
                    let mut t = Transcript::default();
                    let mut shown = Vec::new();
                    for piece in source.as_bytes().chunks(size) {
                        t.delta(std::str::from_utf8(piece).unwrap());
                        shown.extend(drawn(&mut t));
                    }
                    t.delta("Keep it out of the repository.\n");
                    if footer.is_empty() {
                        assert!(drawn(&mut t).is_empty(), "{source}");
                    }
                    t.block_done();
                    shown.extend(drawn(&mut t));
                    let shown = shown.join("\n");
                    assert!(!shown.contains("Qk3x"), "{size}: {shown}");
                    assert!(footer.is_empty() || !shown.contains("c2hv"), "{shown}");
                    assert!(shown.contains("[redacted: private_key]"), "{shown}");
                    assert!(shown.contains("Keep it out of the repository."), "{shown}");
                }
            }
        }
    }

    #[test]
    fn a_key_arriving_in_pieces_stays_hidden() {
        for (style, wrap) in crate::keys::tests::STYLES {
            for closed in [true, false] {
                let mut lines = crate::keys::tests::key();
                if closed {
                    lines.push(format!("-----END {}-----", "PRIVATE KEY"));
                }
                let source: String = lines.iter().map(|l| wrap(l) + "\n").collect();
                for size in [1, 7, 90] {
                    let mut t = Transcript::default();
                    let mut shown = Vec::new();
                    for piece in source.as_bytes().chunks(size) {
                        t.delta(std::str::from_utf8(piece).unwrap());
                        shown.extend(drawn(&mut t));
                    }
                    t.delta("Keep it out of the repository.\n");
                    if !closed {
                        assert!(drawn(&mut t).is_empty(), "{style} {size}");
                    }
                    t.block_done();
                    shown.extend(drawn(&mut t));
                    let shown = shown.join("\n");
                    for secret in ["Qk3x", "c2hv", "ENCRYPTED", "00FF"] {
                        assert!(!shown.contains(secret), "{style} {size}: {shown}");
                    }
                    assert!(shown.contains("[redacted: private_key]"), "{style}");
                    assert!(
                        shown.contains("Keep it out of the repository."),
                        "{style} {size}: {shown}"
                    );
                }
            }
        }
    }
}
