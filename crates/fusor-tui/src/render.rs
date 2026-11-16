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
use crate::transcript::{Kind, Row};

/// The live region's height, in rows.
pub const LIVE_HEIGHT: u16 = 7;

const PROMPT: &str = "› ";

/// Draws the live region into `frame`'s whole area.
pub fn render(app: &App, frame: &mut Frame) {
    let area = frame.area();
    if area.height < 2 || area.width < 4 {
        return;
    }
    let status = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    let editor = Rect {
        y: status.y - 1,
        height: 1,
        ..area
    };
    let content = Rect {
        height: area.height - 2,
        ..area
    };
    if app.approvals.current().is_some() {
        render_prompt(
            app,
            frame,
            Rect {
                height: area.height - 1,
                ..area
            },
        );
        frame.render_widget(
            Line::styled(app.status_line(), Style::new().add_modifier(Modifier::DIM)),
            status,
        );
        return;
    }

    // Above the editor: the running tool calls, the tail of the answer, then any notice,
    // bottom-aligned so the newest is nearest the editor.
    let mut lines: Vec<Line> = Vec::new();
    for label in app.transcript.running() {
        lines.push(Line::styled(
            format!("⋯ {label}"),
            Style::new().fg(Color::Yellow),
        ));
    }
    for l in wrap(app.transcript.tail(), content.width) {
        lines.push(Line::raw(l));
    }
    if let Some(n) = &app.notice {
        for l in wrap(n, content.width) {
            lines.push(Line::styled(l, Style::new().fg(Color::Red)));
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

    // The editor, scrolled sideways to keep the cursor in view.
    // A newline in the editor (from a paste) shows as a mark, keeping the editor on one row.
    let text: Vec<char> = app
        .editor
        .text()
        .chars()
        .map(|c| if c == '\n' { '↵' } else { c })
        .collect();
    let (visible, before) = scrolled(&text, app.editor.cursor(), editor.width, PROMPT.len());
    let line = Line::from(vec![
        Span::styled(
            PROMPT,
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::raw(visible),
    ]);
    frame.render_widget(line, editor);
    let x = editor.x + u16::try_from(2 + before).unwrap_or(editor.width - 1);
    frame.set_cursor_position(Position::new(x.min(editor.right() - 1), editor.y));

    frame.render_widget(
        Line::styled(app.status_line(), Style::new().add_modifier(Modifier::DIM)),
        status,
    );
}

/// One row's text after a `label` columns wide, scrolled sideways to keep `cursor` in view in
/// `width` columns: the text shown, and the cursor's column within it.
fn scrolled(text: &[char], cursor: usize, width: u16, label: usize) -> (String, usize) {
    let room = usize::from(width).saturating_sub(label + 1).max(1);
    let start = cursor.saturating_sub(room);
    let visible = text[start..].iter().take(room + 1).collect();
    let before = text[start..cursor]
        .iter()
        .map(|c| c.width().unwrap_or(0))
        .sum();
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
    Some(out)
}

/// Whether the prompt on screen, with its answer line, fits in `rows` rows at `width`. True
/// without a prompt.
pub fn prompt_fits(app: &App, width: u16, rows: u16) -> bool {
    prompt_body(app, width).is_none_or(|b| b.len() < usize::from(rows))
}

/// The prompt on screen in `area`, bottom-aligned, its answer line last. One too tall for it
/// shows its heading and a pointer to the full prompt written above.
fn render_prompt(app: &App, frame: &mut Frame, area: Rect) {
    let Some(mut lines) = prompt_body(app, area.width) else {
        return;
    };
    if lines.len() >= usize::from(area.height) {
        lines.truncate(1);
        lines.push(Line::styled(
            "  (shown in full above)",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    // Why the comment was not sent, while the prompt stays open.
    if let Some(n) = &app.notice {
        for l in wrap(n, area.width) {
            lines.push(Line::styled(l, Style::new().fg(Color::Red)));
        }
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
        Kind::Note => Style::new().add_modifier(Modifier::DIM),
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
    fn wrap_breaks_at_the_width() {
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("", 4), Vec::<String>::new());
        assert_eq!(wrap("a\nb", 4), ["a", "b"]);
        assert_eq!(wrap("\tx", 8), ["    x"]);
    }
}
