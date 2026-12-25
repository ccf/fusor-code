//! Tool calls as rows: one per call with what it acts on, a running or done mark and how long
//! it took, then its output collapsed to a few lines, or the diff of a file it changed.
//! Delegation has its own event rows, including the ones from the journal.

use std::path::Path;
use std::time::{Duration, Instant};

use fusor_protocol::Decision;
use fusor_secrets::Scanner;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::delegation::redacted;
use crate::diff;
use crate::models;
use crate::palette::Palette;
use crate::transcript::{Kind, Row, quiet, tool_argument};
use crate::words;

mod delegation;
mod errors;

/// A preview saves space only once the two ends and a count beat the original.
const END_LINES: usize = 2;
const EDIT_LINES: usize = 12;

/// A call still running.
struct Running {
    id: String,
    name: String,
    argument: String,
    input: Value,
    before: Option<String>,
    /// The file existed before the call, whether or not `before` holds it.
    existing: bool,
    /// An approval was requested, even if the tool has no diff.
    asked: bool,
    /// A policy denial, as distinct from a program printing "permission denied".
    denied: Option<String>,
    started: Instant,
}

impl Running {
    /// Keep the argument in its own span so a resize can shorten just that part.
    fn header(&self, mark: char, style: Style) -> Line<'static> {
        Line::from(vec![
            Span::styled(mark.to_string(), style),
            Span::raw(" "),
            Span::styled(
                header_text(&self.name),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::raw(self.argument.clone()),
        ])
    }

    /// The log has the new file or replacement fragment, but no snapshot
    /// of the old file. Don't imply that an entire overwrite was an addition.
    fn describe_edit(
        &self,
        header: &mut Line<'static>,
        lines: &mut [diff::DiffLine],
        logged: bool,
        colours: &Palette,
    ) {
        if logged && self.before.is_none() {
            let op = self.input["type"].as_str();
            if self.name == "Write" || op == Some("create_file") {
                let unit = if lines.len() == 1 { "line" } else { "lines" };
                header.push_span(format!("  {} {unit} written", lines.len()));
                for line in lines {
                    line.change = diff::Change::Context;
                }
                return;
            }
            if op == Some("delete_file") {
                header.push_span("  deleted");
                return;
            }
        }
        diff::counts(header, lines, colours);
        if logged && self.before.is_none() && self.input["replace_all"] == true && !lines.is_empty()
        {
            header.push_span(" per match");
        }
    }
}

/// Headers bypass normal line wrapping. Apply its tab and control-character
/// handling before measuring, while keeping the original name for tool dispatch.
fn header_text(text: &str) -> String {
    words::drawn(text).collect()
}

/// Fit a running or finished header to one row, reserving room for the duration.
pub fn fit(line: &Line<'static>, width: u16) -> Line<'static> {
    let width = usize::from(width);
    let mut line = line.clone();
    let cells = |span: &Span<'_>| words::width(&span.content);
    if line.spans.iter().map(cells).sum::<usize>() <= width {
        return line;
    }
    if width <= 3 {
        return models::fit(line, width);
    }
    let [_, _, name, argument, suffix] = line.spans.as_mut_slice() else {
        return models::fit(line, width);
    };
    let mut room = width - 2;
    // At very narrow widths even a one-character name and the time may not fit.
    if suffix.width() >= room {
        suffix.content = "".into();
    }
    room = room.saturating_sub(suffix.width());
    if let Some(arg) = argument.content.strip_prefix(' ') {
        let inside = room.saturating_sub(cells(name) + 1);
        if inside > 0 {
            argument.content = format!(" {}", models::shorten(arg, inside)).into();
        } else {
            // No room for an argument. Mark the omission only on the name.
            argument.content = "".into();
            name.content = models::marked(&name.content, room).into();
        }
    } else if cells(name) > room {
        name.content = models::shorten(&name.content, room).into();
    }
    line
}

pub(crate) fn header_lines(line: &Line<'static>, width: u16) -> Vec<Line<'static>> {
    // A plain header has four spans and the time. Wrap extra counts and
    // error states with their subject so neither is lost in a narrow window.
    if line.spans.len() != 5 {
        let indent = usize::from(width).saturating_sub(2).min(2);
        words::wrap_indented(line, width, indent)
    } else {
        vec![fit(line, width)]
    }
}

/// The rows the last call that hid output did not show, for Ctrl+O.
struct Hidden {
    label: String,
    rows: Vec<Row>,
}

/// The tool calls running, and what the last finished one left out.
#[derive(Default)]
pub struct ToolRows {
    running: Vec<Running>,
    last: Option<Hidden>,
    /// Ctrl+O was pressed: output is shown in full until it is pressed again.
    expanded: bool,
    colours: Palette,
    scanner: Option<Scanner>,
}

impl ToolRows {
    pub(crate) fn new(colours: Palette, scanner: Option<&Scanner>) -> Self {
        Self {
            colours,
            scanner: scanner.cloned(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn call(
        &mut self,
        id: &str,
        name: &str,
        input: Value,
        file: (Option<String>, bool),
        asked: bool,
        cwd: &Path,
    ) {
        let decision = if asked {
            Decision::Ask {
                reason: String::new(),
                class: fusor_protocol::AskClass::Person,
            }
        } else {
            Decision::Allow
        };
        self.start(id, name, input, file, &decision, cwd);
    }

    pub fn output_rows(&self, content: &str) -> Vec<Row> {
        let (mut rows, cut) = self.output(content);
        rows.extend(cut);
        rows
    }

    /// The output, and the sentence that follows it if it was cut.
    fn output(&self, content: &str) -> (Vec<Row>, Option<Row>) {
        let content = redacted(content, self.scanner.as_ref());
        let (content, cut) = match cut(&content) {
            Some((kept, bytes)) => (kept, Some(cut_row(bytes))),
            None => (content.as_str(), None),
        };
        (output_rows(content, self.scanner.as_ref(), false), cut)
    }

    /// A tool name, argument and suffix can form a new match when joined.
    fn checked(&self, header: Line<'static>) -> Line<'static> {
        match self.scanner.as_ref() {
            Some(scanner) => words::redact_line(header, scanner),
            None => header,
        }
    }

    /// A call started: shown running in the live region until its result.
    pub fn start(
        &mut self,
        id: &str,
        name: &str,
        mut input: Value,
        (before, existing): (Option<String>, bool),
        decision: &Decision,
        cwd: &Path,
    ) {
        // Check paths and arguments before shortening them. Keep source text
        // intact until the diff has matched and numbered the original lines.
        let scanner = self.scanner.as_ref();
        if let Some(scanner) = scanner
            && !Self::is_delegation(name, &input)
        {
            if diff::has_diff(name) {
                for key in ["file_path", "path"] {
                    if let Some(path) = input.get_mut(key) {
                        fusor_agent::scanning::redact_json(scanner, path);
                    }
                }
            } else {
                fusor_agent::scanning::redact_json(scanner, &mut input);
            }
        }
        let shown = |s: &str| redacted(&header_text(s), scanner);
        self.running.push(Running {
            id: id.to_owned(),
            name: name.to_owned(),
            argument: tool_argument(name, &input, cwd)
                .map(|arg| shown(&arg))
                .filter(|arg| !arg.trim().is_empty())
                .map_or_else(String::new, |arg| format!(" {arg}")),
            input,
            before,
            existing,
            asked: matches!(decision, Decision::Ask { .. }),
            denied: match decision {
                Decision::Deny { reason } => Some(redacted(reason, scanner)),
                _ => None,
            },
            started: Instant::now(),
        });
    }

    pub(crate) fn delegate_input(&self, id: &str) -> Option<&Value> {
        self.running
            .iter()
            .find(|c| c.id == id && c.name == "Delegate")
            .map(|c| &c.input)
    }

    pub fn delegation(&self, id: &str) -> bool {
        self.running
            .iter()
            .find(|call| call.id == id)
            .is_some_and(|call| call.request().is_some())
    }

    pub(crate) fn is_delegation(name: &str, input: &Value) -> bool {
        delegation::Request::new(name, input).is_some()
    }

    fn draw(&self, notice: crate::delegation::Notice) -> Row {
        notice.draw(&self.colours, self.scanner.as_ref())
    }

    pub fn permission(
        &self,
        req: &fusor_agent::ApprovalRequest,
        note: &str,
        scanner: &Scanner,
    ) -> Option<Row> {
        delegation::Request::new(&req.tool, &req.input)
            .map(|r| r.permission(note).draw(&self.colours, Some(scanner)))
    }

    pub fn unasked_name(&self, id: &str) -> Option<&str> {
        self.running
            .iter()
            .find(|c| c.id == id)
            .filter(|c| !c.asked)
            .map(|c| c.name.as_str())
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    /// A call's result, as the rows to commit: its row with a mark and the time it took,
    /// then the diff of a file it changed, or the two ends of its output. A
    /// result for no running call commits nothing.
    #[cfg(test)]
    fn result(&mut self, id: &str, is_error: bool, content: &str) -> Vec<Row> {
        self.result_took(id, is_error, content, None)
    }

    /// Return the header and visible output. Only live calls can leave hidden
    /// rows for Ctrl+O to reveal. Replays use the logged duration.
    pub fn result_took(
        &mut self,
        id: &str,
        is_error: bool,
        content: &str,
        logged_duration: Option<Duration>,
    ) -> Vec<Row> {
        let Some(n) = self.running.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        let call = self.running.remove(n);
        if let Some(request) = call.request() {
            if !is_error && request.plan_add() {
                return vec![crate::delegation::planned(1, &self.colours)];
            }
            return request
                .result(is_error, content, logged_duration.is_some())
                .into_iter()
                .map(|notice| self.draw(notice))
                .collect();
        }
        let logged = logged_duration.is_some();
        let took = duration_suffix(logged_duration.unwrap_or_else(|| call.started.elapsed()));
        if is_error {
            return self.error(&call, content, &took);
        }
        let ink = diff::colours(diff::Change::Added, self.colours.background).0;
        let mut header = call.header('✓', ink);
        let mut rows = if !logged && call.asked && diff::has_diff(&call.name) {
            // A live approval card already showed the change and its counts.
            vec![]
        } else if let Some(row) = diff::too_large(
            &call.name,
            &call.input,
            call.before.as_deref(),
            call.existing,
        ) {
            vec![row]
        } else if let Some((path, lines)) = diff::for_call(
            &call.name,
            &call.input,
            call.before.as_deref(),
            self.scanner.as_ref(),
        ) {
            let mut lines = diff::compact(lines);
            call.describe_edit(&mut header, &mut lines, logged, &self.colours);
            for line in &mut lines {
                line.text = redacted(&crate::ask::shown_code(&line.text), self.scanner.as_ref());
            }
            let mut rows = diff::all_rows(&path, &lines, &self.colours);
            let mut source = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.change != diff::Change::Gap);
            if !self.expanded
                && let Some((last, _)) = source.nth(EDIT_LINES - 1)
            {
                let count = source.count();
                if count > 0 {
                    let hidden = rows.split_off(last + 1);
                    rows.push(self.omitted(&call, hidden, count, "", logged));
                }
            }
            rows
        } else if call.name == "ReadStored"
            || diff::has_diff(&call.name)
            || (!self.expanded && quiet(&call.name))
        {
            vec![]
        } else {
            let (mut rows, cut) = self.output(content);
            if !self.expanded && rows.len() > END_LINES * 2 + 1 {
                let hidden: Vec<_> = rows.drain(END_LINES..rows.len() - END_LINES).collect();
                let count = hidden.len();
                let place = if cut.is_some() { " before the cut" } else { "" };
                rows.insert(END_LINES, self.omitted(&call, hidden, count, place, logged));
            }
            rows.extend(cut);
            rows
        };
        header.push_span(Span::styled(took, self.colours.muted()));
        rows.insert(0, Row::styled(Kind::ToolOk, self.checked(header)));
        rows
    }

    /// Only a live call can leave a new promise for Ctrl+O. A short result
    /// leaves an earlier call's hidden lines available.
    fn omitted(
        &mut self,
        call: &Running,
        hidden: Vec<Row>,
        count: usize,
        place: &str,
        logged: bool,
    ) -> Row {
        // The count shares the output's bar, or the diff's plain margin.
        let kind = if diff::has_diff(&call.name) {
            Kind::Output
        } else {
            Kind::ToolDetail(count)
        };
        let unit = if count == 1 { "line" } else { "lines" };
        let hint = if logged {
            "in the session log"
        } else {
            self.last = Some(Hidden {
                label: format!("{}{}", header_text(&call.name), call.argument),
                rows: hidden,
            });
            "(Ctrl+O)"
        };
        Row::new(kind, format!("    … {count} more {unit}{place} {hint}"))
    }

    /// Ctrl+O: switches between collapsed and full output. Expanding also shows, once, what
    /// the last call that hid output left out. Lines already in the scrollback stay as they are.
    pub fn toggle(&mut self) -> Vec<Row> {
        self.expanded = !self.expanded;
        if !self.expanded {
            return vec![Row::note("tool output collapsed (Ctrl+O shows it in full)")];
        }
        let mut rows = vec![Row::note("tool output shown in full (Ctrl+O collapses it)")];
        if let Some(h) = self.last.take() {
            rows.push(Row::note(redacted(
                &format!("the rest of {}:", h.label),
                self.scanner.as_ref(),
            )));
            rows.extend(h.rows);
        }
        rows
    }

    /// Delegation rows share a block, including while a call is running.
    pub fn running_calls(
        &self,
        spark: char,
        style: Style,
    ) -> impl Iterator<Item = (Line<'static>, bool)> + '_ {
        self.running.iter().map(move |c| {
            if let Some(request) = c.request() {
                return (
                    request.running(spark, style, &self.colours, self.scanner.as_ref()),
                    true,
                );
            }
            let took = duration_suffix(c.started.elapsed());
            (
                self.checked(c.header(spark, style) + Span::styled(took, self.colours.muted())),
                false,
            )
        })
    }

    #[cfg(test)]
    pub fn running(&self, spark: char, style: Style) -> impl Iterator<Item = Line<'static>> + '_ {
        self.running_calls(spark, style).map(|(line, _)| line)
    }

    pub fn is_running(&self) -> bool {
        !self.running.is_empty()
    }

    /// Without the pulse, refresh only the elapsed times that fit. Keep
    /// the usual cadence for tenths, then wake at whole seconds.
    pub fn next_clock(&self, visible: usize, width: u16, now: Instant) -> Option<Instant> {
        self.running
            .iter()
            .rev()
            .take(visible)
            .filter_map(|call| {
                if call.request().is_some() {
                    return None;
                }
                let elapsed = now.saturating_duration_since(call.started);
                let seconds = elapsed.as_secs();
                let next = call.started + Duration::from_secs(seconds + 1);
                let fits = |time| words::width(&duration_suffix(time)) + 2 < usize::from(width);
                if !fits(next - call.started) {
                    // Whole seconds need less room than tenths. Minutes
                    // need more, so repaint once when that suffix disappears.
                    let ten = Duration::from_secs(10);
                    if seconds < 10 && fits(ten) {
                        return Some(call.started + ten);
                    }
                    if seconds > 0 && fits(elapsed) {
                        return Some(next);
                    }
                    return None;
                }
                Some(if (1..10).contains(&seconds) {
                    next.min(now + crate::banner::SPARK_STEP)
                } else {
                    next
                })
            })
            .min()
    }

    /// Every call still running, as unfinished rows.
    pub fn finish(&mut self) -> Vec<Row> {
        std::mem::take(&mut self.running)
            .into_iter()
            .map(|c| {
                if let Some(request) = c.request() {
                    return self.draw(request.unfinished());
                }
                Row::styled(
                    Kind::ToolErr,
                    self.checked(
                        c.header('·', Style::new().fg(Color::Red))
                            + Span::styled(" (did not finish)", self.colours.muted()),
                    ),
                )
            })
            .collect()
    }
}

/// The part of a successful output that was kept and the size of the whole, if
/// it ends with one of the marker lines that the tools write when they cut it.
fn cut(content: &str) -> Option<(&str, u64)> {
    let (kept, marker) = content.rsplit_once('\n')?;
    let marker = marker
        .strip_prefix("[output truncated: ")?
        .strip_suffix(']')?;
    let (bytes, rest) = marker.split_once(" bytes; ")?;
    let number = |s: &str| s.parse::<u64>().ok();
    let blob = |s: &str| {
        s.strip_prefix("fusor://blob/")
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let stored = |s: &str| {
        if let Some(at) = s.strip_prefix("full output at ") {
            return Some(blob(at));
        }
        let (first, s) = s.strip_prefix("the first ")?.split_once(" bytes at ")?;
        let (at, dropped) = s.split_once(", ")?;
        let dropped = dropped.strip_suffix(" bytes past the storage limit dropped")?;
        Some(blob(at) && number(first).is_some() && number(dropped).is_some())
    };
    let known = rest.starts_with("storing the full output failed: ")
        || rest.strip_suffix("; use ReadStored").and_then(stored) == Some(true);
    number(bytes).filter(|_| known).map(|bytes| (kept, bytes))
}

fn cut_row(bytes: u64) -> Row {
    let size = match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    };
    Row::new(
        Kind::ToolDetail(0),
        format!("    The output was cut here. In full it was {size}."),
    )
}

/// Trim blank lines before counting the preview, keeping indentation and internal blanks.
fn output_rows(content: &str, scanner: Option<&Scanner>, error: bool) -> Vec<Row> {
    let mut rows: Vec<_> = content
        .trim_end()
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .map(|line| {
            let shown: String = words::drawn(line).collect();
            let text = redacted(&format!("    {shown}"), scanner);
            Row::new(Kind::ToolDetail(1), text)
        })
        .collect();
    // A styled row with no foreground uses the terminal's normal text colour.
    let len = rows.len();
    for (i, row) in rows.iter_mut().enumerate() {
        if error || i + 1 == len {
            row.line = Some(Line::raw(row.text.clone()));
        }
    }
    rows
}

fn duration_suffix(took: Duration) -> String {
    if took.as_secs() == 0 {
        return String::new();
    }
    format!(" · {}", elapsed(took))
}

/// How long something took, for a person: `0.4s`, `12s`, `3m 05s`.
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s < 10 {
        format!("{:.1}s", d.as_secs_f64())
    } else if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use serde_json::json;

    use super::*;
    use crate::render::{draw_lines, row_lines};

    fn texts(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.text.clone()).collect()
    }

    fn rendered(rows: &[Row], width: u16) -> Vec<Line<'static>> {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.colour_enabled = true;
        row_lines(rows, width, &app)
    }

    fn bash(t: &mut ToolRows, id: &str) {
        t.call(
            id,
            "Bash",
            json!({"command": "seq 12"}),
            (None, false),
            false,
            Path::new("/r"),
        );
    }

    fn finished(name: &str, input: Value, error: bool, output: &str) -> Vec<Row> {
        let mut tools = ToolRows::default();
        tools.call("call", name, input, (None, false), false, Path::new("/r"));
        tools.result_took("call", error, output, Some(Duration::from_millis(1200)))
    }

    #[test]
    fn motion_off_still_refreshes_the_visible_elapsed_time() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        let start = tools.running[0].started;
        assert_eq!(tools.next_clock(0, 100, start), None);
        assert_eq!(tools.next_clock(1, 5, start), None);
        // Only the whole-second suffix fits in nine columns.
        assert_eq!(
            tools.next_clock(1, 9, start),
            Some(start + Duration::from_secs(10))
        );
        assert_eq!(
            tools.next_clock(1, 9, start + Duration::from_secs(59)),
            Some(start + Duration::from_secs(60))
        );
        assert_eq!(
            tools.next_clock(1, 9, start + Duration::from_secs(60)),
            None
        );
        for (ms, next) in [(0, 1000), (500, 1000), (12100, 13000)] {
            assert_eq!(
                tools.next_clock(1, 100, start + Duration::from_millis(ms)),
                Some(start + Duration::from_millis(next))
            );
        }
    }

    #[test]
    fn a_running_call_shows_its_own_dim_elapsed_time() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        tools.running[0].started -= Duration::from_secs(12);
        let line = tools.running('⋅', Style::new()).next().unwrap();
        assert_eq!(line.to_string(), "⋅ Bash seq 12 · 12s");
        let suffix = line.spans.last().unwrap();
        assert_eq!(suffix.content, " · 12s");
        assert!(suffix.style.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn only_the_mark_and_failure_state_are_coloured_on_a_tool_row() {
        for (error, colour) in [(false, Color::Green), (true, Color::Red)] {
            let rows = finished("Bash", json!({"command":"echo"}), error, "");
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 1));
            draw_lines(&rendered(&rows, 80), &mut buf);
            assert_eq!(buf[(0, 0)].fg, colour);
            for x in 1..rows[0].text.chars().count() as u16 {
                let state = error && (14..20).contains(&x);
                let ink = if state { Color::Red } else { Color::Reset };
                assert_eq!(buf[(x, 0)].fg, ink, "column {x}");
                let expected = match x {
                    2..=5 => Modifier::BOLD,
                    11.. if !state => Modifier::DIM,
                    _ => Modifier::empty(),
                };
                assert_eq!(buf[(x, 0)].modifier, expected, "column {x}");
            }
        }
    }

    #[test]
    fn a_tool_row_is_name_argument_duration() {
        for (error, mark) in [(false, "✓"), (true, "✗")] {
            for (name, input, expected) in [
                (
                    "Bash",
                    json!({"command":"cargo test\necho ok"}),
                    "Bash cargo test",
                ),
                (
                    "Edit",
                    json!({"file_path":"/r/src/lib.rs"}),
                    "Edit src/lib.rs",
                ),
                ("Bash", json!({"command":"a\tb\u{7}"}), "Bash a    b"),
                ("Bash", json!({"command":""}), "Bash"),
                ("Odd\nTool", json!({}), "OddTool"),
                ("Task", json!({}), "Task"),
            ] {
                let rows = finished(name, input, error, "");
                let state = if error { " · failed" } else { "" };
                assert_eq!(texts(&rows), [format!("{mark} {expected}{state} · 1.2s")]);
            }
        }
    }

    #[test]
    fn tool_names_and_arguments_stop_at_a_word_end_and_keep_the_time() {
        for (name, arg, width, expected) in [
            ("Bash", "cargo test --all", 24, "✓ Bash cargo… · 1.2s"),
            ("Bash", "cargo test --all", 26, "✓ Bash cargo test… · 1.2s"),
            ("Bash", "cargo… test --all", 24, "✓ Bash cargo… · 1.2s"),
            ("Long Tool Name", "", 17, "✓ Long… · 1.2s"),
        ] {
            let rows = finished(name, json!({"command":arg}), false, "");
            let header = rows[0].line.as_ref().unwrap();
            let line = fit(header, width);
            assert_eq!(line.to_string(), expected);
            assert_eq!(line.spans[2].style, header.spans[2].style);
            assert_eq!(line.spans[4], header.spans[4]);
            for width in 0..=width {
                assert!(fit(header, width).width() <= usize::from(width), "{width}");
            }
        }
    }

    #[test]
    fn one_cell_for_the_name_keeps_the_time() {
        let rows = finished("Bash", json!({"command":"cargo test"}), false, "");
        let header = rows[0].line.as_ref().unwrap();
        assert_eq!(fit(header, 10).to_string(), "✓ … · 1.2s");
    }

    #[test]
    fn one_cell_for_the_name_keeps_the_unfinished_suffix() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "call");
        let rows = tools.finish();
        let header = rows[0].line.as_ref().unwrap();
        assert_eq!(fit(header, 20).to_string(), "· … (did not finish)");
    }

    #[test]
    fn a_narrow_tool_header_marks_the_cut_only_once() {
        let rows = finished("Bash", json!({"command":"cargo test --all"}), false, "");
        let header = rows[0].line.as_ref().unwrap();
        for width in 1..=19 {
            let text = fit(header, width).to_string();
            assert_eq!(text.matches('…').count(), 1, "{width}: {text}");
            // At ten columns the mark fills the name field by itself.
            assert_eq!(text.starts_with("✓ …"), width == 10, "{width}: {text}");
        }
    }

    #[test]
    fn a_long_argument_is_shortened_on_success_and_wraps_on_failure() {
        let input = json!({"command":"日本語の長いコマンド"});
        let rows = finished("Bash", input.clone(), false, "");
        let lines = rendered(&rows, 23);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].to_string(), "✓ Bash 日本語の… · 1.2s");
        assert_eq!(lines[0].width(), 23);
        assert_eq!(rendered(&rows, 80)[0].to_string(), rows[0].text);
        let rows = finished("Bash", input, true, "");
        let lines = rendered(&rows, 24);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].to_string(), "✗ Bash 日本語の長いコマ");
        assert_eq!(lines[1].to_string(), "  ンド · failed · 1.2s");
        assert_eq!(rendered(&rows, 80)[0].to_string(), rows[0].text);
    }

    #[test]
    fn output_hangs_under_the_call() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        let out: String = (1..=17).map(|i| format!("{i}\n")).collect();
        let rows = tools.result("t1", false, &out);
        assert_eq!(
            texts(&rows)[1..],
            [
                "    1",
                "    2",
                "    … 13 more lines (Ctrl+O)",
                "    16",
                "    17",
            ]
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 7));
        draw_lines(&rendered(&rows, 80), &mut buf);
        for y in 1..=4 {
            assert!(buf[(4, y)].modifier.contains(Modifier::DIM));
        }
        assert!(buf[(2, 1)].modifier.contains(Modifier::DIM));
        assert_eq!(buf[(4, 5)].modifier, Modifier::empty());
        assert_eq!(buf[(4, 5)].fg, Color::Reset);
    }

    #[test]
    fn a_diff_takes_the_same_indent_and_keeps_its_colours() {
        let input = json!({"file_path":"x.txt", "old_string":"old", "new_string":"new"});
        let rows = finished("Edit", input, false, "");
        assert_eq!(texts(&rows)[1..], ["  1 -old", "  1 +new"]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 3));
        draw_lines(&rendered(&rows, 80), &mut buf);
        assert_eq!(buf[(4, 1)].fg, Color::Red);
        assert_eq!(buf[(4, 2)].fg, Color::Green);
        assert_eq!(buf[(2, 1)].symbol(), "1");
        assert_eq!(buf[(2, 2)].symbol(), "1");
    }

    #[test]
    fn a_long_diff_has_a_twelve_line_preview_and_expands_in_full() {
        let input = json!({"file_path":"x.txt","content":"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\ntwelve\nthirteen\n"});
        let mut tools = ToolRows::default();
        tools.call(
            "write",
            "Write",
            input,
            (None, false),
            false,
            Path::new("/r"),
        );
        let rows = tools.result("write", false, "file written");
        assert_eq!(
            texts(&rows)[1..],
            [
                "   1 +one",
                "   2 +two",
                "   3 +three",
                "   4 +four",
                "   5 +five",
                "   6 +six",
                "   7 +seven",
                "   8 +eight",
                "   9 +nine",
                "  10 +ten",
                "  11 +eleven",
                "  12 +twelve",
                "    … 1 more line (Ctrl+O)",
            ]
        );
        assert!(
            rendered(&rows, 60)
                .iter()
                .all(|r| !r.to_string().contains('│'))
        );
        assert_eq!(tools.toggle().last().unwrap().text, "  13 +thirteen");
    }

    #[test]
    fn wide_output_keeps_its_text_as_the_bar_contracts() {
        let rows = finished("Bash", json!({"command":"echo"}), false, "  日本語 output");
        for width in [100, 60, 9, 6, 5, 4, 3, 2, 60] {
            let lines = rendered(&rows[1..], width);
            assert!(lines.iter().all(|l| l.width() <= usize::from(width)));
            let mut text = String::new();
            for line in lines {
                let row = line.to_string();
                if width >= 6 {
                    assert!(row.starts_with("  │ "), "{row:?}");
                } else if width > 2 {
                    assert!(row.contains('│'), "{row:?}");
                }
                text.push_str(&row.replace([' ', '│'], ""));
            }
            assert_eq!(text, "日本語output");
        }
    }

    #[test]
    fn long_output_collapses_to_five_lines() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=12).map(|i| format!("{i}\n")).collect();
        let rows = texts(&t.result("t1", false, &out));
        assert_eq!(rows[0], "✓ Bash seq 12");
        assert_eq!(
            rows[1..],
            [
                "    1",
                "    2",
                "    … 8 more lines (Ctrl+O)",
                "    11",
                "    12"
            ]
        );
        // Short output is shown whole, with no count.
        bash(&mut t, "t2");
        assert_eq!(texts(&t.result("t2", false, "ok\n"))[1..], ["    ok"]);
    }

    #[test]
    fn a_remainder_never_counts_only_trailing_blanks() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        let rows = tools.result("t1", false, "1\n2\n3\n4\n5\n\n\n");
        assert_eq!(
            texts(&rows)[1..],
            ["    1", "    2", "    3", "    4", "    5"]
        );
        assert_eq!(tools.toggle().len(), 1);
        assert!(tools.output_rows(" \n\t\n").is_empty());
        assert_eq!(
            texts(&tools.output_rows("\n  \n  indented\n")),
            ["      indented"]
        );
    }

    #[test]
    fn a_patch_preview_ignores_only_outer_blank_context() {
        let input = json!({
            "type": "update_file",
            "path": "a.txt",
            "diff": "@@\n \n-old\n+new\n \n context\n+\n \n*** End of File\n"
        });
        let rows = finished("apply_patch", input, false, "");
        assert_eq!(
            texts(&rows)[1..],
            ["  -old", "  +new", "", "   context", "  +"]
        );
    }

    #[test]
    fn blank_output_lines_count_in_the_preview_and_expansion() {
        let mut t = ToolRows::default();
        let out = "one\n\nthree\n  \nfive\n\nseven\n";
        bash(&mut t, "t1");
        let preview = t.result("t1", false, out);
        assert_eq!(
            texts(&preview)[1..],
            [
                "    one",
                "",
                "    … 3 more lines (Ctrl+O)",
                "",
                "    seven"
            ]
        );
        assert_eq!(texts(&t.toggle())[2..], ["    three", "", "    five"]);
        bash(&mut t, "t2");
        assert_eq!(
            texts(&t.result("t2", false, out))[1..],
            ["    one", "", "    three", "", "    five", "", "    seven"]
        );
    }

    #[test]
    fn ctrl_o_expands_the_last_output() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=8).map(|i| format!("{i}\n")).collect();
        t.result("t1", false, &out);
        let rows = texts(&t.toggle());
        assert_eq!(
            rows,
            [
                "  tool output shown in full (Ctrl+O collapses it)",
                "  the rest of Bash seq 12:",
                "    3",
                "    4",
                "    5",
                "    6"
            ]
        );
        // While expanded, the next output shows whole.
        bash(&mut t, "t2");
        assert_eq!(t.result("t2", false, &out).len(), 1 + 8);
        // And collapsed again after a second Ctrl+O.
        assert!(texts(&t.toggle())[0].starts_with("  tool output collapsed"));
        bash(&mut t, "t3");
        assert_eq!(t.result("t3", false, &out).len(), 1 + 5);
    }

    #[test]
    fn failing_command_shows_its_output() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Bash",
            json!({"command": "false"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        let rows = t.result("t1", true, "exit code 1\nboom\n");
        assert_eq!(rows[0].text, "✗ Bash false · failed");
        assert_eq!(rows[0].kind, Kind::ToolErr);
        assert_eq!(texts(&rows)[1..], ["    exit code 1", "    boom"]);
    }

    #[test]
    fn a_read_shows_only_its_row() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Read",
            json!({"file_path": "/r/a.rs"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        assert_eq!(t.result("t1", false, "1\tfn a() {}\n").len(), 1);
    }

    /// An approved command was asked about, but its prompt showed no diff: its output shows
    /// as usual, and Ctrl+O shows the rest.
    #[test]
    fn an_asked_command_shows_its_output() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Bash",
            json!({"command": "seq 12"}),
            (None, false),
            true,
            Path::new("/r"),
        );
        let out: String = (1..=12).map(|i| format!("{i}\n")).collect();
        let rows = texts(&t.result("t1", false, &out));
        assert_eq!(rows.len(), 1 + 5, "{rows:?}");
        assert_eq!(texts(&t.toggle()).len(), 2 + 8);
    }

    /// Output Ctrl+O promised stays until it is shown, though later calls hide nothing.
    #[test]
    fn hidden_output_waits_for_ctrl_o() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=8).map(|i| format!("{i}\n")).collect();
        t.result("t1", false, &out);
        bash(&mut t, "t2");
        t.result("t2", false, "ok\n");
        t.call(
            "t3",
            "Read",
            json!({"file_path": "/r/a.rs"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        t.result("t3", false, "1\tfn a() {}\n");
        assert_eq!(
            texts(&t.toggle())[1..],
            [
                "  the rest of Bash seq 12:",
                "    3",
                "    4",
                "    5",
                "    6"
            ]
        );
    }

    #[test]
    fn elapsed_reads_naturally() {
        assert_eq!(elapsed(Duration::from_millis(400)), "0.4s");
        assert_eq!(elapsed(Duration::from_secs(12)), "12s");
        assert_eq!(elapsed(Duration::from_secs(185)), "3m 05s");
    }
}

#[cfg(test)]
mod chat_tests;
