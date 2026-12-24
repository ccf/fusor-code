//! Tool calls as rows: one per call with what it acts on, a running or done mark and how long
//! it took, then its output collapsed to a few lines, or the diff of a file it changed.
//! Delegation has its own event rows, including the ones from the journal.

use std::path::Path;
use std::time::{Duration, Instant};

use fusor_secrets::Scanner;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::diff;
use crate::models;
use crate::palette::Palette;
use crate::transcript::{Kind, Row, quiet, tool_argument};
use crate::words;

mod delegation;

/// The output lines a finished call shows before "… n more lines".
pub const PREVIEW: usize = 5;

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
    started: Instant,
}

impl Running {
    /// Keep the argument in its own span so a resize can shorten just that part.
    fn header(&self, mark: char, style: Style, suffix: &str, dim: Style) -> Line<'static> {
        Line::from(vec![
            Span::styled(mark.to_string(), style),
            Span::raw(" "),
            Span::styled(
                header_text(&self.name),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::raw(self.argument.clone()),
            Span::styled(suffix.to_owned(), dim),
        ])
    }
}

/// Headers bypass normal line wrapping. Apply its tab and control-character
/// handling before measuring, while keeping the original name for tool dispatch.
fn header_text(text: &str) -> String {
    let mut text = text.replace('\t', "    ");
    text.retain(|c| !c.is_control());
    text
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
    if let Some(arg) = argument
        .content
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
    {
        let inside = room.saturating_sub(cells(name) + 2);
        if inside > 0 {
            argument.content = format!("({})", models::shorten(arg, inside)).into();
        } else {
            // No space for even (…). Mark the omission only on the name.
            argument.content = "".into();
            name.content = models::marked(&name.content, room).into();
        }
    } else if cells(name) > room {
        name.content = models::shorten(&name.content, room).into();
    }
    line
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

    /// A call started: shown running in the live region until its result. `before` is the
    /// file it acts on as it was before the call, and whether that file existed; `asked` says
    /// it was asked about. Only a file-changing call's prompt showed a diff, which its result
    /// then does not show again.
    pub fn call(
        &mut self,
        id: &str,
        name: &str,
        input: Value,
        (before, existing): (Option<String>, bool),
        asked: bool,
        cwd: &Path,
    ) {
        self.running.push(Running {
            id: id.to_owned(),
            name: name.to_owned(),
            argument: tool_argument(name, &input, cwd)
                .map(|arg| header_text(&arg))
                .filter(|arg| !arg.trim().is_empty())
                .map_or_else(String::new, |arg| format!("({arg})")),
            input,
            before,
            existing,
            asked,
            started: Instant::now(),
        });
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

    pub fn permission(&self, req: &fusor_agent::ApprovalRequest, note: &str) -> Option<Row> {
        delegation::Request::new(&req.tool, &req.input).map(|r| self.draw(r.permission(note)))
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
    /// then the diff of a file it changed, or its output collapsed to [`PREVIEW`] lines. A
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
        let took = elapsed(logged_duration.unwrap_or_else(|| call.started.elapsed()));
        let (mark, colour, kind) = if is_error {
            ('✗', Color::Red, Kind::ToolErr)
        } else {
            ('✓', Color::Green, Kind::ToolOk)
        };
        let header = call.header(
            mark,
            Style::new().fg(colour),
            &format!(" · {took}"),
            self.colours.muted(),
        );
        let mut rows = vec![Row::styled(kind, header)];
        // Only a live approval card already showed the change.
        let showed_diff = logged_duration.is_none() && call.asked && diff::has_diff(&call.name);
        let mut output = if is_error {
            output_rows(content)
        } else if showed_diff {
            return rows;
        } else if let Some(row) = diff::too_large(
            &call.name,
            &call.input,
            call.before.as_deref(),
            call.existing,
        ) {
            vec![row]
        } else if let Some((path, lines)) =
            diff::for_call(&call.name, &call.input, call.before.as_deref())
        {
            diff::all_rows(&path, &lines, &self.colours)
        } else if matches!(
            call.name.as_str(),
            "ReadStored" | "Write" | "Edit" | "apply_patch"
        ) || (!self.expanded && quiet(&call.name))
        {
            return rows;
        } else {
            output_rows(content)
        };
        // Output that hides nothing leaves an earlier call's promise standing. While
        // expanded nothing is held: Ctrl+O showed it.
        if self.expanded || output.len() <= PREVIEW {
            rows.extend(output);
            return rows;
        }
        let hidden = output.split_off(PREVIEW);
        rows.extend(output);
        let count = hidden.len();
        let unit = if count == 1 { "line" } else { "lines" };
        let hint = if logged_duration.is_some() {
            "in the session log"
        } else {
            self.last = Some(Hidden {
                label: format!("{}{}", header_text(&call.name), call.argument),
                rows: hidden,
            });
            "(Ctrl+O)"
        };
        rows.push(Row::new(
            Kind::Output,
            format!("    … {count} more {unit} {hint}"),
        ));
        rows
    }

    /// Ctrl+O: switches between collapsed and full output. Expanding also shows, once, what
    /// the last call that hid output left out. Lines already in the scrollback stay as they are.
    pub fn toggle(&mut self) -> Vec<Row> {
        self.expanded = !self.expanded;
        if !self.expanded {
            return vec![Row::note(format!(
                "tool output collapsed to {PREVIEW} lines (Ctrl+O shows it in full)"
            ))];
        }
        let mut rows = vec![Row::note("tool output shown in full (Ctrl+O collapses it)")];
        if let Some(h) = self.last.take() {
            rows.push(Row::note(format!("the rest of {}:", h.label)));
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
            let took = elapsed(c.started.elapsed());
            (
                c.header(spark, style, &format!(" · {took}"), self.colours.muted()),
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
                    c.header(
                        '·',
                        Style::new().fg(Color::Red),
                        " (did not finish)",
                        self.colours.muted(),
                    ),
                )
            })
            .collect()
    }
}

/// Trim blank lines before counting the preview, keeping indentation and internal blanks.
pub fn output_rows(content: &str) -> Vec<Row> {
    content
        .trim_end()
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .enumerate()
        .map(|(i, line)| {
            let indent = if i == 0 { "  └ " } else { "    " };
            Row::new(Kind::Output, format!("{indent}{line}"))
        })
        .collect()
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
    fn a_running_call_shows_its_own_dim_elapsed_time() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        tools.running[0].started -= Duration::from_secs(12);
        let line = tools.running('⋅', Style::new()).next().unwrap();
        assert_eq!(line.to_string(), "⋅ Bash(seq 12) · 12s");
        let suffix = line.spans.last().unwrap();
        assert_eq!(suffix.content, " · 12s");
        assert!(suffix.style.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn only_the_mark_is_coloured_on_a_tool_row() {
        for (error, colour) in [(false, Color::Green), (true, Color::Red)] {
            let rows = finished("Bash", json!({"command":"echo"}), error, "");
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 1));
            draw_lines(&rendered(&rows, 80), &mut buf);
            assert_eq!(buf[(0, 0)].fg, colour);
            for x in 1..19 {
                assert_eq!(buf[(x, 0)].fg, Color::Reset, "column {x}");
                let expected = match x {
                    2..=5 => Modifier::BOLD,
                    12.. => Modifier::DIM,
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
                    "Bash(cargo test)",
                ),
                (
                    "Edit",
                    json!({"file_path":"/r/src/lib.rs"}),
                    "Edit(src/lib.rs)",
                ),
                ("Bash", json!({"command":"a\tb\u{7}"}), "Bash(a    b)"),
                ("Bash", json!({"command":""}), "Bash"),
                ("Odd\nTool", json!({}), "OddTool"),
                ("Task", json!({}), "Task"),
            ] {
                let rows = finished(name, input, error, "");
                assert_eq!(texts(&rows), [format!("{mark} {expected} · 1.2s")]);
            }
        }
    }

    #[test]
    fn tool_names_and_arguments_stop_at_a_word_end_and_keep_the_time() {
        for (name, arg, width, expected) in [
            ("Bash", "cargo test --all", 24, "✓ Bash(cargo…) · 1.2s"),
            ("Bash", "cargo test --all", 26, "✓ Bash(cargo test…) · 1.2s"),
            ("Bash", "cargo… test --all", 24, "✓ Bash(cargo…) · 1.2s"),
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
    fn a_tool_header_too_narrow_for_parentheses_marks_the_cut_only_once() {
        let rows = finished("Bash", json!({"command":"cargo test --all"}), false, "");
        let header = rows[0].line.as_ref().unwrap();
        for width in 1..=19 {
            let text = fit(header, width).to_string();
            assert_eq!(text.matches('…').count(), 1, "{width}: {text}");
            // At ten columns the mark fills the name field by itself.
            assert_eq!(text.contains(" …"), width == 10, "{width}: {text}");
        }
    }

    #[test]
    fn a_long_argument_is_shortened_inside_the_parentheses() {
        let input = json!({"command":"日本語の長いコマンド"});
        let rows = finished("Bash", input, true, "");
        let lines = rendered(&rows, 24);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].to_string(), "✗ Bash(日本語の…) · 1.2s");
        assert_eq!(lines[0].width(), 24);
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
                "  └ 1",
                "    2",
                "    3",
                "    4",
                "    5",
                "    … 12 more lines (Ctrl+O)",
            ]
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 7));
        draw_lines(&rendered(&rows, 80), &mut buf);
        for y in 1..=6 {
            assert!(buf[(4, y)].modifier.contains(Modifier::DIM));
        }
        assert!(buf[(2, 1)].modifier.contains(Modifier::DIM));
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
    }

    #[test]
    fn a_long_diff_has_a_five_line_preview_and_expands_in_full() {
        let input = json!({"file_path":"x.txt","content":"one\ntwo\nthree\nfour\nfive\nsix\n"});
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
                "  1 +one",
                "  2 +two",
                "  3 +three",
                "  4 +four",
                "  5 +five",
                "    … 1 more line (Ctrl+O)",
            ]
        );
        assert_eq!(tools.toggle().last().unwrap().text, "  6 +six");
    }

    #[test]
    fn long_output_collapses_to_five_lines() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=12).map(|i| format!("{i}\n")).collect();
        let rows = texts(&t.result("t1", false, &out));
        assert!(rows[0].starts_with("✓ Bash(seq 12) · "), "{rows:?}");
        assert_eq!(
            rows[1..],
            [
                "  └ 1",
                "    2",
                "    3",
                "    4",
                "    5",
                "    … 7 more lines (Ctrl+O)"
            ]
        );
        // Short output is shown whole, with no count.
        bash(&mut t, "t2");
        assert_eq!(texts(&t.result("t2", false, "ok\n"))[1..], ["  └ ok"]);
    }

    #[test]
    fn a_remainder_never_counts_only_trailing_blanks() {
        let mut tools = ToolRows::default();
        bash(&mut tools, "t1");
        let rows = tools.result("t1", false, "1\n2\n3\n4\n5\n\n\n");
        assert_eq!(
            texts(&rows)[1..],
            ["  └ 1", "    2", "    3", "    4", "    5"]
        );
        assert_eq!(tools.toggle().len(), 1);
        assert!(output_rows(" \n\t\n").is_empty());
        assert_eq!(
            texts(&output_rows("\n  \n  indented\n")),
            ["  └   indented"]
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
                "  └ one",
                "",
                "    three",
                "",
                "    five",
                "    … 2 more lines (Ctrl+O)"
            ]
        );
        assert_eq!(texts(&t.toggle())[2..], ["", "    seven"]);
        bash(&mut t, "t2");
        assert_eq!(
            texts(&t.result("t2", false, out))[1..],
            ["  └ one", "", "    three", "", "    five", "", "    seven"]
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
                "  the rest of Bash(seq 12):",
                "    6",
                "    7",
                "    8"
            ]
        );
        // While expanded, the next output shows whole.
        bash(&mut t, "t2");
        assert_eq!(t.result("t2", false, &out).len(), 1 + 8);
        // And collapsed again after a second Ctrl+O.
        assert!(texts(&t.toggle())[0].starts_with("  tool output collapsed"));
        bash(&mut t, "t3");
        assert_eq!(t.result("t3", false, &out).len(), 1 + 5 + 1);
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
        assert!(rows[0].text.starts_with("✗ Bash(false) · "));
        assert_eq!(rows[0].kind, Kind::ToolErr);
        assert_eq!(texts(&rows)[1..], ["  └ exit code 1", "    boom"]);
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
        assert_eq!(rows.len(), 1 + 5 + 1, "{rows:?}");
        assert_eq!(texts(&t.toggle()).len(), 2 + 7);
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
            ["  the rest of Bash(seq 12):", "    6", "    7", "    8"]
        );
    }

    #[test]
    fn elapsed_reads_naturally() {
        assert_eq!(elapsed(Duration::from_millis(400)), "0.4s");
        assert_eq!(elapsed(Duration::from_secs(12)), "12s");
        assert_eq!(elapsed(Duration::from_secs(185)), "3m 05s");
    }
}
