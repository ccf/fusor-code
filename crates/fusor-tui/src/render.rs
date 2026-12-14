//! Drawing: the live region (the streaming tail, running tool calls, the editor and the
//! status line) and the finished rows written above it into the scrollback.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthChar;

use crate::app::{App, PromptInput};
use crate::approvals::{asker_label, lasting_choice, subject};
use crate::markdown::wrap_line;
use crate::transcript::{Kind, Row};

/// The live region's height, in rows. A narrow status can use more of this space.
pub const LIVE_HEIGHT: u16 = 8;

/// The status wraps between facts first. A single hint may still span several rows.
fn status_rows(app: &App, width: u16) -> Vec<String> {
    app.status_rows(width)
        .into_iter()
        .flat_map(|row| wrap(&row, width))
        .collect()
}

/// How many rows the status line takes at `width`.
pub fn status_height(app: &App, width: u16) -> u16 {
    u16::try_from(status_rows(app, width).len()).unwrap_or(1)
}

/// Draws the status line's rows into `area`, dimmed.
fn render_status(app: &App, frame: &mut Frame, area: Rect) {
    let lines: Vec<Line> = status_rows(app, area.width)
        .into_iter()
        .map(|r| Line::styled(r, Style::new().add_modifier(Modifier::DIM)))
        .collect();
    Paragraph::new(lines).render(area, frame.buffer_mut());
}

const PROMPT: &str = "› ";

/// The most rows the editor takes; a longer message scrolls to keep the cursor's line shown.
const EDITOR_ROWS: usize = 3;

fn panel_capacity(available: u16, editor_height: u16, has_prompt: bool) -> u16 {
    // Leave the heading, command, scrollback pointer and choices in view on short screens.
    let reserved = if has_prompt {
        editor_height.max(4)
    } else {
        editor_height
    };
    available.saturating_sub(reserved)
}

/// Draws the live region into `frame`'s whole area.
pub fn render(app: &App, frame: &mut Frame) {
    let area = frame.area();
    if area.height < 2 || area.width < 4 {
        return;
    }
    // On short terminals reserve a row for the selected choice before sizing the
    // status, editor and panel. An approval prompt takes precedence over the dialog.
    let dialog = app.quit_dialog.is_some() && app.approvals.current().is_none();
    let available = area.height - u16::from(dialog);
    let status_h = status_height(app, area.width).max(1).min(available - 1);
    let status = Rect {
        y: area.bottom() - status_h,
        height: status_h,
        ..area
    };
    let draft = app.editor.display();
    let text_lines: Vec<&str> = draft.text().split('\n').collect();
    let editor_rows = text_lines
        .len()
        .min(EDITOR_ROWS)
        .min(usize::from(available - status_h));
    let editor = Rect {
        y: status.y - u16::try_from(editor_rows).unwrap_or(1),
        height: u16::try_from(editor_rows).unwrap_or(1),
        ..area
    };
    // The task panel, above the input (Ruling T9); never so tall it leaves no room.
    let mut panel = app.panel.lines(area.width, std::time::SystemTime::now());
    panel.truncate(usize::from(panel_capacity(
        available.saturating_sub(status_h),
        editor.height,
        app.approvals.current().is_some(),
    )));
    let panel_rows = u16::try_from(panel.len()).unwrap_or(0);
    let content = Rect {
        height: editor.y.saturating_sub(area.y).saturating_sub(panel_rows),
        ..area
    };
    if app.approvals.current().is_some() {
        // A prompt takes the input's place, with the panel at the top.
        Paragraph::new(panel).render(
            Rect {
                height: panel_rows,
                ..area
            },
            frame.buffer_mut(),
        );
        render_prompt(
            app,
            frame,
            Rect {
                y: area.y + panel_rows,
                height: area.height.saturating_sub(status_h + panel_rows),
                ..area
            },
        );
        render_status(app, frame, status);
        return;
    }

    // Above the editor: the running tool calls, the tail of the answer, then any notice,
    // bottom-aligned so the newest is nearest the editor.
    let mut lines: Vec<Line> = Vec::new();
    for label in app.tools.running() {
        lines.push(Line::styled(
            format!("⋯ {label}"),
            Style::new().fg(Color::Yellow),
        ));
    }
    for l in app.transcript.live_lines() {
        lines.extend(wrap_line(&l, content.width));
    }
    // Sent while the lead works, and not yet taken by it.
    for q in app.queued() {
        for l in wrap(
            &format!("queued: {}", q.replace('\n', " ↵ ")),
            content.width,
        ) {
            lines.push(Line::styled(l, Style::new().add_modifier(Modifier::DIM)));
        }
    }
    if let Some(n) = &app.notice {
        for l in wrap(n, content.width) {
            lines.push(Line::styled(l, Style::new().fg(Color::Red)));
        }
    }
    // The quit dialog takes the place of the landing row and the popup (Ruling T13).
    if let Some(d) = &app.quit_dialog {
        let room = usize::from(content.height);
        let mut rows = d.lines();
        if rows.len() > room {
            // Drop the key hint first. Bottom alignment drops the heading next, so
            // leave fewer than a screenful of rows after the highlighted choice.
            rows.pop();
            rows.truncate(d.selected_row() + room);
        }
        for (i, row) in rows.into_iter().enumerate() {
            let style = match i {
                0 => Style::new().fg(Color::Yellow),
                _ if i == d.selected_row() => Style::new().add_modifier(Modifier::BOLD),
                _ => Style::new(),
            };
            lines.push(Line::styled(row, style));
        }
    }
    // A held landing's prompt row, under the rest and above the command popup.
    if app.quit_dialog.is_none()
        && let Some(r) = app.landings.row()
    {
        for l in wrap(&r, content.width) {
            lines.push(Line::styled(l, Style::new().fg(Color::Yellow)));
        }
    }
    // The commands that complete what is typed, nearest the editor.
    let popup = app.popup();
    let cyan = Style::new().fg(Color::Cyan);
    if popup.len() > usize::from(content.height) {
        let names: Vec<_> = popup.iter().map(|(name, _)| name.to_string()).collect();
        for row in crate::status::pack(&names, usize::from(content.width)) {
            lines.push(Line::styled(row, cyan));
        }
    } else {
        for (name, what) in popup {
            lines.push(Line::from(vec![
                Span::styled(format!("{name:<13}"), cyan),
                Span::styled(format!(" {what}"), Style::new().add_modifier(Modifier::DIM)),
            ]));
        }
    }
    if app.quit_dialog.is_none() && app.files.open() {
        let files = &app.files;
        if files.waiting() {
            lines.push(Line::styled(
                "Finding files…",
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
        // Keep the selected path in view even on a three-line draft.
        let room = usize::from(content.height).min(4);
        let start = (files.selected + 1).saturating_sub(room);
        for (i, path) in files.paths.iter().enumerate().skip(start).take(room) {
            let (mark, style) = if i == files.selected {
                (
                    "› ",
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )
            } else {
                ("  ", Style::new())
            };
            lines.push(Line::styled(format!("{mark}{path}"), style));
        }
    }
    let skip = lines.len().saturating_sub(usize::from(content.height));
    let shown: Vec<Line> = lines.into_iter().skip(skip).collect();
    let top = content.bottom() - u16::try_from(shown.len()).unwrap_or(content.height);
    Paragraph::new(shown).render(
        Rect {
            y: top,
            height: content.bottom() - top,
            ..content
        },
        frame.buffer_mut(),
    );

    Paragraph::new(panel).render(
        Rect {
            y: content.bottom(),
            height: panel_rows,
            ..area
        },
        frame.buffer_mut(),
    );

    // The editor: a row per line, up to a few, scrolled to keep the cursor's line in view
    // and that line scrolled sideways to keep the cursor in view.
    let (at_line, at_col) = draft.line_col();
    let first = (at_line + 1).saturating_sub(editor_rows);
    for (row, i) in (first..first + editor_rows).enumerate() {
        let text: Vec<char> = text_lines[i].chars().collect();
        let col = if i == at_line { at_col } else { 0 };
        let (visible, before) = scrolled(&text, col, editor.width, PROMPT.len());
        let label = if i == 0 { PROMPT } else { "  " };
        let y = editor.y + u16::try_from(row).unwrap_or(0);
        frame.render_widget(
            Line::from(vec![
                Span::styled(
                    label,
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::raw(visible),
            ]),
            Rect {
                y,
                height: 1,
                ..editor
            },
        );
        if i == at_line {
            let x = editor.x + u16::try_from(2 + before).unwrap_or(editor.width - 1);
            frame.set_cursor_position(Position::new(x.min(editor.right() - 1), y));
        }
    }

    render_status(app, frame, status);
}

/// One row's text after a `label` columns wide, scrolled sideways to keep `cursor` in view in
/// `width` columns: the text shown, and the cursor's column within it. Measured in display
/// columns, so wide text scrolls as far as it must.
fn scrolled(text: &[char], cursor: usize, width: u16, label: usize) -> (String, usize) {
    let cols = |c: &char| c.width().unwrap_or(0);
    let avail = usize::from(width).saturating_sub(label).max(1);
    // The cursor's own cell is kept free at the right edge.
    let room = avail.saturating_sub(1).max(1);
    let mut start = cursor;
    let mut before = 0;
    while start > 0 && before + cols(&text[start - 1]) <= room {
        start -= 1;
        before += cols(&text[start]);
    }
    let mut used = 0;
    let visible = text[start..]
        .iter()
        .take_while(|c| {
            used += cols(c);
            used <= avail
        })
        .collect();
    (visible, before)
}

/// The prompt on screen's lines above its answer line: who asks for what, the command (or
/// what the tool acts on) in full, why, and where. `None` without a prompt.
fn prompt_body(app: &App, width: u16) -> Option<Vec<Line<'static>>> {
    let req = app.approvals.current()?;
    let (n, m) = app.approvals.position()?;
    let mut out = Vec::new();
    let head = format!(
        "Allow {}? · {} · {n} of {m}",
        req.tool,
        asker_label(&req.asker)
    );
    for l in wrap(&head, width) {
        out.push(Line::styled(
            l,
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    let inner = width.saturating_sub(2).max(1);
    let indented = |text: &str, style: Style, out: &mut Vec<Line<'static>>| {
        for l in wrap(text, inner) {
            out.push(Line::styled(format!("  {l}"), style));
        }
    };
    indented(
        &subject(req),
        Style::new().add_modifier(Modifier::BOLD),
        &mut out,
    );
    indented(&format!("why: {}", req.reason), Style::new(), &mut out);
    indented(
        &format!("in: {}", req.cwd.display()),
        Style::new().add_modifier(Modifier::DIM),
        &mut out,
    );
    if crate::diff::has_diff(&req.tool) {
        indented(
            "the change is shown above",
            Style::new().add_modifier(Modifier::DIM),
            &mut out,
        );
    }
    Some(out)
}

/// Whether the prompt on screen, with any notice under it and its answer line, fits in `rows`
/// rows at `width`. True without a prompt.
pub fn prompt_fits(app: &App, width: u16, rows: u16) -> bool {
    prompt_body(app, width)
        .is_none_or(|b| b.len() + notice_lines(app, width).len() < usize::from(rows))
}

/// The notice's rows at `width`.
fn notice_lines(app: &App, width: u16) -> Vec<String> {
    app.notice
        .as_deref()
        .map_or_else(Vec::new, |n| wrap(n, width))
}

/// The prompt on screen in `area`, bottom-aligned, its answer line last. One too tall for it
/// shows its heading, the command's first line where there is room, and a pointer to the
/// full prompt written above.
fn render_prompt(app: &App, frame: &mut Frame, area: Rect) {
    let Some(mut lines) = prompt_body(app, area.width) else {
        return;
    };
    // Why the comment was not sent, while the prompt stays open; never so long that it pushes
    // out the heading.
    let mut notice = notice_lines(app, area.width);
    notice.truncate(usize::from(area.height).saturating_sub(3));
    if !prompt_fits(app, area.width, area.height) {
        // The heading and the command's first line, room allowing: the card written above
        // may have scrolled away under a long diff.
        let room = usize::from(area.height).saturating_sub(notice.len() + 2);
        lines.truncate(room.clamp(1, 2));
        lines.push(Line::styled(
            "  (shown in full above)",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    for l in notice {
        lines.push(Line::styled(l, Style::new().fg(Color::Red)));
    }
    let mut cursor = None;
    match &app.prompt {
        PromptInput::Comment(editor) => {
            let label = "no, because: ";
            let text: Vec<char> = editor.text().chars().collect();
            let (visible, before) = scrolled(&text, editor.cursor(), area.width, label.len());
            cursor = Some(label.len() + before);
            lines.push(Line::from(vec![
                Span::styled(label, Style::new().fg(Color::Red)),
                Span::raw(visible),
            ]));
        }
        PromptInput::Lasting { session } => {
            let key = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
            let task = app
                .approvals
                .current()
                .map(|r| crate::approvals::asker_task(&r.asker))
                .unwrap_or_default();
            let on = Style::new()
                .fg(Color::Green)
                .add_modifier(Modifier::REVERSED);
            // The chosen scope is marked, in words as well as in colour.
            let pick = |chosen: bool, text: String| {
                if chosen {
                    Span::styled(format!("● {text}"), on)
                } else {
                    Span::raw(format!("○ {text}"))
                }
            };
            lines.push(Line::from(vec![
                Span::raw("don't ask again: "),
                pick(!*session, format!("in {task}")),
                Span::raw("  "),
                pick(*session, "all tasks this session".into()),
                Span::raw("  "),
                Span::styled("[Tab]", key),
                Span::raw(" switch  "),
                Span::styled("[Enter]", key),
                Span::raw(" yes"),
            ]));
        }
        choice => {
            let key = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
            let mut spans = vec![Span::styled("[y]", key), Span::raw(" yes  ")];
            if let Some(scope) = app.approvals.current().and_then(lasting_choice) {
                let again = match scope {
                    fusor_policy::GrantScope::Session => " yes, don't ask again  ".to_owned(),
                    fusor_policy::GrantScope::Task(t) => {
                        format!(" yes, don't ask again in {t}  ")
                    }
                };
                spans.extend([Span::styled("[a]", key), Span::raw(again)]);
            }
            let no = if *choice == PromptInput::No {
                Style::new().fg(Color::Red).add_modifier(Modifier::REVERSED)
            } else {
                Style::new()
            };
            spans.extend([
                Span::styled("[n]", key),
                Span::styled(" no", no),
                Span::raw("  "),
                Span::styled("[Tab]", key),
                Span::raw(" no, with a comment"),
            ]);
            lines.push(Line::from(spans));
        }
    }
    let height = u16::try_from(lines.len())
        .unwrap_or(area.height)
        .min(area.height);
    let top = area.bottom() - height;
    let skip = lines.len() - usize::from(height);
    Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()).render(
        Rect {
            y: top,
            height,
            ..area
        },
        frame.buffer_mut(),
    );
    if let Some(x) = cursor {
        let x = area.x + u16::try_from(x).unwrap_or(area.width - 1);
        frame.set_cursor_position(Position::new(x.min(area.right() - 1), area.bottom() - 1));
    }
}

/// `rows` as the terminal lines they take at `width`, each wrapped to fit.
pub fn row_lines(rows: &[Row], width: u16) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for r in rows {
        if let Some(line) = &r.line {
            out.extend(wrap_line(line, width));
            continue;
        }
        let style = style(r.kind);
        let wrapped = wrap(&r.text, width);
        if wrapped.is_empty() {
            out.push(Line::default());
        }
        out.extend(wrapped.into_iter().map(|l| Line::styled(l, style)));
    }
    out
}

/// Draws `lines` into `buf`, one per row from the top.
pub fn draw_lines(lines: &[Line<'_>], buf: &mut Buffer) {
    for (i, line) in lines.iter().enumerate() {
        let Ok(dy) = u16::try_from(i) else { break };
        if dy >= buf.area.height {
            break;
        }
        let row = Rect {
            y: buf.area.y + dy,
            height: 1,
            ..buf.area
        };
        line.clone().render(row, buf);
    }
}

fn style(kind: Kind) -> Style {
    match kind {
        Kind::User => Style::new().fg(Color::Cyan),
        Kind::Assistant | Kind::Blank => Style::new(),
        Kind::ToolOk => Style::new().fg(Color::Green),
        Kind::ToolErr => Style::new().fg(Color::Red),
        Kind::Note | Kind::Output => Style::new().add_modifier(Modifier::DIM),
        Kind::Prompt => Style::new().fg(Color::Yellow),
    }
}

/// `text` broken into rows of at most `width` columns, at char boundaries; a tab is four
/// spaces and other control characters are dropped. Empty text is no rows.
pub fn wrap(text: &str, width: u16) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let width = usize::from(width.max(1));
    let mut out = Vec::new();
    for line in text.replace('\t', "    ").split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for c in line.chars().filter(|c| !c.is_control()) {
            let w = c.width().unwrap_or(0);
            if used + w > width && !row.is_empty() {
                out.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(c);
            used += w;
        }
        out.push(row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_leaves_room_for_both_the_prompt_and_a_taller_editor() {
        assert_eq!(panel_capacity(6, 3, false), 3);
        assert_eq!(panel_capacity(6, 3, true), 2);
        assert_eq!(panel_capacity(6, 5, true), 1);
        assert_eq!(panel_capacity(2, 2, true), 0);
    }

    #[test]
    fn wrap_breaks_at_the_width() {
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("", 4), Vec::<String>::new());
        assert_eq!(wrap("a\nb", 4), ["a", "b"]);
        assert_eq!(wrap("\tx", 8), ["    x"]);
    }
    #[test]
    fn styled_rows_wrap_and_keep_their_styles() {
        let red = Style::new().fg(Color::Red);
        let line = Line::from(vec![Span::styled("abc", red), Span::raw("def")]);
        let lines = wrap_line(&line, 4);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["abcd", "ef"]);
        assert_eq!(lines[0].spans[0].style, red);
        assert_eq!(lines[1].spans[0].style, Style::new());
    }

    #[test]
    fn wide_text_scrolls_by_its_width() {
        // 40 wide chars are 80 columns: in 20 columns the cursor at the end stays in view.
        let text: Vec<char> = "漢".repeat(40).chars().collect();
        let (visible, before) = scrolled(&text, 40, 20, 2);
        let cols: usize = visible.chars().map(|c| c.width().unwrap_or(0)).sum();
        assert!(cols <= 18, "{cols} columns: {visible}");
        assert!(before <= 17, "the cursor is at column {before}");
        assert_eq!(before, cols, "the cursor follows the last char");
        // At the start, the text from its first char.
        let (visible, before) = scrolled(&text, 0, 20, 2);
        assert_eq!((visible.chars().count(), before), (9, 0));
    }
}
