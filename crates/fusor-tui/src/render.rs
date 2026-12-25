//! Drawing: the live region (the streaming tail, running tool calls, the editor and the
//! status line) and the finished rows written above it into the scrollback.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};
use unicode_width::UnicodeWidthChar;

use crate::app::App;
use crate::card::Layout;
use crate::markdown::wrap_line;
use crate::motion::{Activity, Bar};
use crate::tool_rows;
use crate::transcript::{Kind, Row};
use crate::words;

/// Eight rows for the chat, editor and status, plus the two input rules.
pub const LIVE_HEIGHT: u16 = 10;

/// A gap, two rules, the empty editor and two status rows.
pub const START_FOOTER: u16 = 6;

fn input_border(app: &App, area: Rect) -> u16 {
    let height = if app.start_rows > 0 && app.rows >= START_FOOTER + 2 {
        START_FOOTER
    } else {
        LIVE_HEIGHT
    };
    u16::from(!app.showing_card() && area.height >= height + app.panel.height())
}

/// Size the whole footer once. The editor (or approval) and both status
/// rows take priority over tasks. The optional update comes last.
fn render_status(
    app: &App,
    frame: &mut Frame,
    input: usize,
    controls: usize,
    chat: usize,
    activity: &mut Activity,
) -> (Rect, u16) {
    let area = frame.area();
    let height = usize::from(area.height);
    let prompt = app.showing_card();
    let border = input_border(app, area);
    let reserved = input + usize::from(2 * border);
    let limit = height.saturating_sub(reserved + controls).max(1);
    let mut rows = app.status_lines(area.width);
    let truncated = rows.len() > limit;
    if truncated {
        rows.truncate(limit);
        let last = &mut rows[limit - 1];
        if words::line_width(last) < usize::from(area.width)
            && !last.spans.last().is_some_and(|s| s.content.ends_with('…'))
        {
            last.push_span("…");
        }
    }
    if let Some(scanner) = &app.scanner {
        for row in &mut rows {
            words::mask_line(row, scanner);
        }
    }
    if !truncated {
        // Keep the controls and the tail of a live response above the editor.
        let capacity = panel_capacity(
            area.height - rows.len() as u16,
            u16::try_from(reserved + controls).unwrap_or(u16::MAX),
            prompt,
        );
        let capacity = capacity - u16::from(chat > 0 && capacity > 1);
        let c = app.palette();
        // The input rule separates the list from the draft. A card
        // needs a blank instead. Keep a row for the hidden count.
        let gaps = capacity.saturating_sub(1).min(1 + u16::from(prompt));
        let tasks = app.panel.lines(
            area.width,
            capacity - gaps,
            std::time::SystemTime::now(),
            app,
        );
        *activity = app.panel.activity.get();
        if !tasks.is_empty() {
            let above = (prompt && gaps > 0).then(Line::default);
            let below = (gaps > u16::from(prompt)).then(Line::default);
            rows.splice(..0, above.into_iter().chain(tasks).chain(below));
        }
        if let Some(notice) = &app.update_notice
            && rows.len() + reserved + controls + chat + 1 < height
            && words::width(notice) + 2 <= usize::from(area.width)
        {
            rows.push(Line::styled(format!("  {notice}"), c.muted()));
        }
    }
    activity.spark |= app.motion && rows.iter().any(|row| Activity::has_spark(row, app.spark.0));
    let height = u16::try_from(rows.len()).unwrap_or(1);
    let status = Rect {
        y: area.bottom() - height,
        height,
        ..area
    };
    Paragraph::new(rows).render(status, frame.buffer_mut());
    (status, border)
}

const PROMPT: &str = "› ";
const INPUT_HINT: &str = "Ask for a change, or type / for commands";

/// The most rows the editor takes; a longer message scrolls to keep the cursor's line shown.
const EDITOR_ROWS: usize = 3;
const FILE_ROWS: usize = 4;
// Heading, command, scrollback pointer and choices.
const COMPACT_PROMPT_ROWS: u16 = 4;

fn panel_capacity(available: u16, editor_height: u16, has_prompt: bool) -> u16 {
    // Leave the heading, command, scrollback pointer and choices in view on short screens.
    let reserved = if has_prompt {
        editor_height.max(COMPACT_PROMPT_ROWS)
    } else {
        editor_height
    };
    available.saturating_sub(reserved)
}

/// A notice can appear either above the editor or inside an approval.
fn notice_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let Some(text) = &app.notice else {
        return Vec::new();
    };
    if let Some(line) = crate::commands::typo_line(text, app.palette()) {
        return wrap_line(&line, width, 2);
    }
    let style = app.palette().err;
    wrap(text, width.saturating_sub(2))
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Line::styled(format!("  {}", l.trim_end()), style))
        .collect()
}

/// Chat rows above the editor, in display order, wrapped before sizing the update notice.
fn chat_lines(app: &App, width: u16) -> (Vec<Line<'static>>, Vec<usize>) {
    let live = app.transcript.live_rows();
    let mut lines = row_lines(&live, width, app);
    let mut starts_delegation = live.first().is_some_and(|r| r.kind == Kind::Planned);
    let mut previous = starts_delegation;
    let mut calls = Vec::new();
    for (header, delegation) in app.tools.running_calls(app.spark.0, app.palette().spark) {
        if lines.is_empty() {
            starts_delegation = delegation;
        } else if !delegation || !previous {
            lines.push(Line::default());
        }
        calls.push(lines.len());
        let fitted = tool_rows::fit(&header, width);
        if let Some(scanner) = &app.scanner {
            lines.push(crate::models::fit(
                words::redact_line(fitted, scanner),
                usize::from(width),
            ));
        } else {
            lines.push(fitted);
        }
        previous = delegation;
    }
    let mut block = |rows: Vec<Line<'static>>| {
        if !rows.is_empty() {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.extend(rows);
        }
    };
    // Sent while the lead works, and not yet taken by it.
    for q in app.queued() {
        block(row_lines(&[app.queued_row(&q)], width, app));
    }
    block(notice_lines(app, width));
    if !lines.is_empty() && app.transcript.live_starts_block(starts_delegation) {
        lines.insert(0, Line::default());
        for index in &mut calls {
            *index += 1;
        }
    }
    (lines, calls)
}

/// Draws the live region into `frame`'s whole area.
#[cfg(test)]
pub fn render(app: &App, frame: &mut Frame) {
    render_cursor(app, frame);
}

pub fn can_draw(area: Rect) -> bool {
    area.height >= 2 && area.width >= 4
}

fn plan_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let Some(row) = app
        .plan_prompt
        .row_with_offer(crate::plan_prompt::offers_key(app))
    else {
        return Vec::new();
    };
    // Only the first sentence names a cause. The usage step is all hints.
    let (cause, hints) = row.split_at(row.find(". ").map_or(0, |i| i + 1));
    let c = app.palette();
    let line = Line::from(vec![
        Span::styled(cause, c.need),
        Span::styled(hints, c.act),
    ]);
    wrap_line(&line, width, 0)
}

/// The menu, the usual footer (including a gap above the top rule),
/// and any live text or controls already above or below the editor.
pub(super) fn slash_height(app: &App, area: Rect) -> u16 {
    let menu = crate::slash::Menu::new(app).rows_wanted();
    if menu == 0 {
        return 0;
    }
    let tasks = usize::from(app.panel.height());
    let plan = plan_lines(app, area.width).len();
    let held = app.reminder_in(area.width, usize::from(area.height)).len();
    // Ask for the gap outside the menu. The bottom-aligned list can
    // then use that row before packing any commands in a short window.
    let height = menu + usize::from(START_FOOTER) + tasks + usize::from(tasks > 0) + plan + held;
    let height = height + chat_lines(app, area.width).0.len();
    u16::try_from(height).unwrap_or(u16::MAX)
}

#[cfg(test)]
pub fn render_cursor(app: &App, frame: &mut Frame) -> Option<u16> {
    live_frame(app, frame, &mut Bar::default(), &mut Activity::default())
}

/// Draws the live region, and returns the row where the frame places the cursor: in the
/// editor or in a prompt's comment.
pub fn live_frame(
    app: &App,
    frame: &mut Frame,
    bar: &mut Bar,
    activity: &mut Activity,
) -> Option<u16> {
    *activity = Activity::default();
    app.dimmed.borrow_mut().clear();
    let area = frame.area();
    let c = app.palette();
    app.landings.before_draw();
    if !can_draw(area) {
        return None;
    }
    if app.approvals.current().is_none() && app.overlay_rows().is_some() {
        crate::models::render(app, frame);
        *activity = app.panel.activity.get();
        return None;
    }
    let draft = app.editor.display();
    let text_lines: Vec<&str> = draft.text().split('\n').collect();
    let editor_rows = text_lines.len().min(EDITOR_ROWS);
    let prompt = prompt_body(app, area);
    let dialog = app
        .quit_dialog
        .as_ref()
        .map(|d| (d.selected_row(), d.lines()));
    let slash = crate::slash::Menu::new(app);
    let wanted = slash.rows_wanted();
    // Protect the mark and, on a long list, the hidden count. Use
    // spare rows for descriptions without evicting the task list.
    let compact = wanted.min(2);
    let confirm = confirm_lines(app, area);
    let mut lines = if prompt.is_none() && dialog.is_none() && !app.plan_prompt.confirming() {
        plan_lines(app, area.width)
    } else {
        Vec::new()
    };

    let (input, (mut chat, calls)) = match &prompt {
        Some(body) => {
            app.approvals.scope_clipped.set(body.scope_clipped);
            (body.lines.len(), Default::default())
        }
        None => (editor_rows, chat_lines(app, area.width)),
    };
    let landing = if prompt.is_none() && dialog.is_none() {
        // Keep the task rows, draft and the tail of live output. Fold
        // the reminder first on a crowded screen.
        let tasks = app.panel.height();
        let fixed = 2
            + usize::from(tasks + u16::from(tasks > 0) + 2 * input_border(app, area))
            + input
            + lines.len()
            + confirm.len()
            + usize::from(!chat.is_empty());
        let room = usize::from(area.height).saturating_sub(fixed).max(1);
        app.reminder_in(area.width, room)
    } else {
        Vec::new()
    };
    // An approval replaces both the editor and its controls.
    let extra = if prompt.is_some() {
        0
    } else if let Some((_, rows)) = &dialog {
        rows.len()
    } else if app.files.open() {
        app.files.paths.len().clamp(1, FILE_ROWS)
    } else if compact > 0 {
        compact
    } else {
        landing.len()
    };
    // Optional rows must leave room for the unpacked list and its landing hint.
    let mut chat_rows = chat.len();
    let menu = compact > 0 || app.files.open();
    if menu {
        chat_rows += landing.len() + wanted.saturating_sub(compact);
    }
    // Keep the prompt and every control below it ahead of the task list.
    let (reserved, controls) = if lines.is_empty() && confirm.is_empty() {
        (input, extra)
    } else {
        let held = if menu { landing.len() } else { 0 };
        chat_rows -= held;
        (input + lines.len() + confirm.len() + extra + held, 0)
    };
    let (status, border) = render_status(app, frame, reserved, controls, chat_rows, activity);
    let mut available = area.height - status.height - 2 * border;
    if let Some(mut body) = prompt {
        if app.landings.open() {
            // As before, a clipped confirmation can only be closed. A long
            // first card can put the facts above the complete live controls.
            let keys_fit = words::width("▌ v a r l Esc") <= usize::from(area.width);
            let answerable =
                body.fits || (app.landings.shown_above() && keys_fit && body.lines.len() >= 3);
            app.landings.rendered(answerable);
            if !answerable {
                let hint = [
                    "window too small to confirm · Esc",
                    "too small · Esc",
                    "too small",
                    "Esc",
                ]
                .into_iter()
                .find(|s| words::width(s) <= area.width.into())
                .unwrap_or("Esc");
                body.lines = vec![Line::styled(hint, c.need)];
            }
        }
        if let Some(scanner) = &app.scanner {
            for row in &mut body.lines {
                crate::card::mask_row(row, scanner);
            }
        }
        if bar.active() {
            bar.paint(&mut body.lines, std::time::Instant::now());
        }
        let top = render_bottom(
            frame,
            Rect {
                height: available,
                ..area
            },
            body.lines,
        );
        if let Some((x, y)) = body.cursor {
            let pos = Position::new((area.x + x).min(area.right() - 1), top + y);
            frame.set_cursor_position(pos);
            return Some(pos.y);
        }
        return None;
    }
    // The hint is paint only. Live output, questions and their controls take
    // precedence, including while a sidekick works after the lead has stopped.
    let show_hint = draft.is_empty()
        && !app.busy
        && !app.quitting
        && !app.ending
        && !app.asking()
        && chat.is_empty()
        && lines.is_empty()
        && extra == 0
        && app.panel.live() == 0
        && app.panel.scouts == 0
        && 2 + words::width(INPUT_HINT) <= usize::from(area.width)
        && app
            .scanner
            .as_ref()
            .is_none_or(|scanner| scanner.scan(&format!("{PROMPT}{INPUT_HINT}")).is_empty());
    // A confirmation keeps the draft and has priority over other controls.
    let confirm_height = confirm.len() as u16;
    available -= confirm_height;
    if extra > 0 && confirm.is_empty() {
        available -= 1;
    }
    let editor_rows = editor_rows.min(usize::from(available));
    let editor = Rect {
        y: status.y - border - u16::try_from(editor_rows).unwrap_or(1),
        height: u16::try_from(editor_rows).unwrap_or(1),
        ..area
    };
    // Keep the visible controls directly above the draft, inside the same frame.
    let first = area.y + border;
    let above = editor.y - confirm_height;
    if !confirm.is_empty() {
        frame.render_widget(
            Paragraph::new(confirm),
            Rect {
                y: above,
                height: confirm_height,
                ..area
            },
        );
    }
    let content = Rect {
        y: first,
        height: above - first,
        ..area
    };
    let popup_room = usize::from(content.height).saturating_sub(lines.len() + landing.len());
    let mut before_rule = 0;
    // The quit dialog takes the place of the landing row and the popup (Ruling T13).
    if let Some((selected, mut rows)) = dialog {
        let room = usize::from(content.height);
        if rows.len() > room {
            // Drop the key hint first. Bottom alignment drops the heading next, so
            // leave fewer than a screenful of rows after the highlighted choice.
            rows.pop();
            rows.truncate(selected + room);
        }
        for (i, row) in rows.into_iter().enumerate() {
            let style = match i {
                0 => c.need,
                _ if i == selected => c.act.add_modifier(Modifier::BOLD),
                _ => Style::new(),
            };
            lines.push(Line::styled(row, style));
        }
    } else {
        // A held landing's prompt row, under the rest and above the command popup.
        if !landing.is_empty() {
            lines.extend(landing);
            before_rule = lines.len();
        }
    }
    // The commands that complete what is typed, nearest the editor.
    let dim = c.muted();
    lines.extend(slash.lines(app, usize::from(area.width), popup_room));
    if app.quit_dialog.is_none() && app.files.open() {
        let files = &app.files;
        if files.waiting() {
            lines.push(Line::styled("Finding files…", c.muted()));
        }
        // Keep the selected path in view even on a three-line draft.
        let room = usize::from(content.height).min(FILE_ROWS);
        let start = (files.selected + 1).saturating_sub(room);
        for (i, path) in files.paths.iter().enumerate().skip(start).take(room) {
            let (mark, style) = if i == files.selected {
                ("› ", c.act.add_modifier(Modifier::BOLD))
            } else {
                ("  ", Style::new())
            };
            lines.push(Line::styled(format!("{mark}{path}"), style));
        }
    }
    // A full slash menu puts its spare row immediately above the rule.
    // Otherwise leave a gap above the reminder before adding one below.
    let slash_gap = border > 0 && wanted > 0 && wanted + chat.len() < popup_room;
    if before_rule > 0
        && (slash_gap
            || (app.landings.offers_actions()
                && chat.len() + lines.len() + 2 <= usize::from(content.height)))
    {
        lines.insert(before_rule, Line::default());
        before_rule += 1;
    }
    // The reminder is outside the draft. Its last line and the
    // completion popup retain priority when only a few lines fit.
    let cut = lines.len().saturating_sub(usize::from(content.height));
    let before_rule = before_rule.saturating_sub(cut) as u16;
    let top = if border > 0 && before_rule > 0 {
        let first = content.bottom() - (lines.len() - cut) as u16 - border;
        let rule = first + before_rule;
        lines.insert(cut + usize::from(before_rule), Line::default());
        render_bottom(
            frame,
            Rect {
                y: content.y - border,
                height: content.height + border,
                ..content
            },
            lines,
        );
        rule
    } else {
        render_bottom(frame, content, lines) - border
    };
    if border > 0 {
        let block = Block::new()
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(c.input_rule());
        frame.render_widget(
            block,
            Rect {
                y: top,
                height: status.y - top,
                ..area
            },
        );
    }

    // The streaming tail follows scrollback directly.
    let room = usize::from(top - area.y - before_rule * border);
    let skip = chat.len().saturating_sub(room);
    // A secret match can cover the mark. Track the actual fitted rows
    // so the time still advances and ordinary chat text cannot wake us.
    let visible = &calls[calls.partition_point(|&row| row < skip)..];
    if !visible.is_empty() {
        if app.motion {
            activity.spark |= visible
                .iter()
                .any(|&row| Activity::has_spark(&chat[row], app.spark.0));
        }
        if !activity.spark {
            activity.refresh_at(app.tools.next_clock(
                visible.len(),
                area.width,
                std::time::Instant::now(),
            ));
        }
    }
    chat.drain(..skip);
    frame.render_widget(
        Paragraph::new(chat),
        Rect {
            height: top - area.y,
            ..area
        },
    );

    // The editor: a row per line, up to a few, scrolled to keep the cursor's line in view
    // and that line scrolled sideways to keep the cursor in view.
    let (at_line, at_col) = draft.line_col();
    let first = (at_line + 1).saturating_sub(editor_rows);
    let mut placed = None;
    for (row, i) in (first..first + editor_rows).enumerate() {
        let text: Vec<char> = text_lines[i].chars().collect();
        let col = if i == at_line { at_col } else { 0 };
        let (visible, before) = scrolled(&text, col, editor.width, PROMPT.len());
        let label = if i == 0 { PROMPT } else { "  " };
        let y = editor.y + u16::try_from(row).unwrap_or(0);
        frame.render_widget(
            Line::from(vec![
                Span::styled(label, c.act.add_modifier(Modifier::BOLD)),
                if show_hint {
                    Span::styled(INPUT_HINT, dim)
                } else {
                    Span::raw(visible)
                },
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
            placed = Some(y);
        }
    }
    placed
}

/// Bottom-align the last rows that fit and return the first occupied row.
fn render_bottom(frame: &mut Frame, area: Rect, mut lines: Vec<Line<'_>>) -> u16 {
    let skip = lines.len().saturating_sub(usize::from(area.height));
    lines.drain(..skip);
    let height = u16::try_from(lines.len()).unwrap_or(area.height);
    let y = area.bottom() - height;
    frame.render_widget(Paragraph::new(lines), Rect { y, height, ..area });
    y
}

/// One row's text after a `label` columns wide, scrolled sideways to keep `cursor` in view in
/// `width` columns: the text shown, and the cursor's column within it. Measured in display
/// columns, so wide text scrolls as far as it must.
pub(crate) fn scrolled(text: &[char], cursor: usize, width: u16, label: usize) -> (String, usize) {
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

/// Status and task rows accompany the question. Preserve the compact
/// card even if that means the task list has to shrink.
fn footer(app: &App, area: Rect, card: &crate::card::Card) -> u16 {
    let minimum = if app.landings.confirming_revert() {
        1
    } else {
        COMPACT_PROMPT_ROWS
    };
    let status = 2_u16.min(area.height.saturating_sub(minimum).max(1));
    if app.panel.height() == 0 {
        return status;
    }
    let room = area.height.saturating_sub(status);
    let min = u16::try_from(card.packed(app, area.width)).unwrap_or(u16::MAX);
    let reserve = if min <= room {
        min.max(COMPACT_PROMPT_ROWS)
    } else {
        COMPACT_PROMPT_ROWS
    };
    status + (app.panel.height() + 2).min(room.saturating_sub(reserve))
}

/// As with the model screen, lend the question the rows it needs. Leave a
/// few lines of the preceding conversation visible on a short terminal
/// when packing the answers can do so without losing any of the question.
pub fn approval_height(app: &App, area: Rect) -> Option<u16> {
    let card = app.live_card()?;
    let below = footer(app, area, &card);
    let room = usize::from(area.height.saturating_sub(below));
    let full = card.full_height(app, area.width);
    let height = if full <= room {
        // Only add the invocation if the entire uncompressed card still fits.
        if full + 2 <= room && app.approvals.typed().is_some() {
            full + 2
        } else {
            full
        }
    } else {
        // The confirmation must be readable in place. Use any spare
        // rows for the full answers before leaving space for scrollback.
        let budget = if app.landings.confirming_revert() {
            room
        } else {
            room.saturating_sub(4)
                .max(card.packed(app, area.width))
                .min(room)
        };
        prompt_layout(app, &card, area.width, budget).lines.len()
    };
    Some(below.saturating_add(height as u16).min(area.height))
}

fn prompt_body(app: &App, area: Rect) -> Option<Layout> {
    let card = app.live_card()?;
    let room = area.height.saturating_sub(footer(app, area, &card));
    Some(prompt_layout(app, &card, area.width, usize::from(room)))
}

fn prompt_layout(app: &App, card: &crate::card::Card, width: u16, room: usize) -> Layout {
    let mut body = card.layout(app, width, room);
    if !body.fits
        && let Some(lines) = app.compact_revert(width)
        && lines.len() <= room
    {
        body.lines = lines;
        body.fits = true;
    }
    body
}

/// Whether the full prompt fits in the live region. True without a prompt.
pub fn prompt_fits(app: &App, area: Rect) -> bool {
    prompt_body(app, area).is_none_or(|body| body.fits)
}

/// Reserve the entire question or none of it. Even the shortest frame
/// needs one status row and one row for the cursor in the draft.
fn confirm_lines(app: &App, area: Rect) -> Vec<Line<'static>> {
    let Some(row) = app.plan_prompt.confirm_row() else {
        return Vec::new();
    };
    if area.width < 4
        || app.approvals.current().is_some()
        || app.overlay_rows().is_some()
        || app.quit_dialog.is_some()
    {
        return Vec::new();
    }
    let line = Line::styled(row, app.palette().need);
    let lines = wrap_line(&line, area.width, 0);
    if lines.len() + usize::from(2 + 2 * input_border(app, area)) > usize::from(area.height) {
        return Vec::new();
    }
    lines
}

pub fn confirm_fits(app: &App, area: Rect) -> bool {
    !confirm_lines(app, area).is_empty()
}

/// Keep a muted bar beside every physical row, including empty ones.
/// On the narrowest screens leave room for a two-cell character.
fn tool_detail(row: &Row, width: u16, app: &App) -> Vec<Line<'static>> {
    let muted = app.palette().muted();
    let style = if row.line.is_some() {
        Style::new()
    } else {
        muted
    };
    let prefix = match width {
        0..=2 => "",
        3 => "│",
        4 => "│ ",
        5 => " │ ",
        _ => "  │ ",
    };
    let text = crate::delegation::redacted(&row.text, app.scanner.as_deref());
    let body = Line::styled(text.strip_prefix("    ").unwrap_or(&text), style);
    let room = width - prefix.chars().count() as u16;
    let indent = lead(&body).min(usize::from(room.saturating_sub(2)));
    let mut lines = wrap_line(&body, room, indent);
    for line in &mut lines {
        let bar = if line.spans.is_empty() {
            prefix.trim_end()
        } else {
            prefix
        };
        line.spans.insert(0, Span::styled(bar, muted));
    }
    lines
}

/// One logical chat line, or a group of diff lines with a shared right edge.
fn chat_block(block: &[Row], width: u16, app: &App) -> Vec<Line<'static>> {
    let row = &block[0];
    if matches!(row.kind, Kind::ToolDetail(_)) {
        return tool_detail(row, width, app);
    }
    // Expansion and resize can bring back rows from before the scanner
    // learned a value. Check before splitting a match over several lines.
    if let Some(scanner) = &app.scanner
        && block.iter().any(|r| !scanner.scan(&r.text).is_empty())
    {
        return block
            .iter()
            .flat_map(|r| {
                let shown = scanner.redact(&r.text).text;
                if r.kind == Kind::Code {
                    words::wrap_code(&Line::raw(shown), width)
                } else {
                    wrap_line(&Line::raw(shown), width, 2)
                }
            })
            .collect();
    }
    if row.diff.is_some() {
        return crate::diff::drawn(block, width);
    }
    let Some(line) = &row.line else {
        let line = Line::styled(row.text.as_str(), app.palette().muted());
        return wrap_line(&line, width, lead(&line).max(4));
    };
    match row.kind {
        Kind::ToolOk | Kind::ToolErr => tool_rows::header_lines(line, width),
        Kind::Code if row.text.trim().is_empty() => vec![Line::default()],
        Kind::Code => words::wrap_code(line, width),
        Kind::Output => wrap_line(line, width, lead(line).max(4)),
        _ => wrap_line(line, width, lead(line).max(2)),
    }
}

/// `rows` as the terminal lines they take at `width`, each wrapped to fit.
pub fn row_lines(rows: &[Row], width: u16, app: &App) -> Vec<Line<'static>> {
    let c = app.palette();
    let mut out = Vec::new();
    for block in rows.chunk_by(|a, b| a.diff.is_some() && b.diff.is_some_and(|d| !d.first)) {
        let row = &block[0];
        if matches!(
            row.kind,
            Kind::StartRole
                | Kind::StartRoute
                | Kind::StartNote
                | Kind::StartDiagnostic
                | Kind::StartPreview
                | Kind::StartTitle { .. }
                | Kind::NewChat
        ) {
            out.extend(crate::start::lines(row, width, c, app.scanner.as_deref()));
            continue;
        }
        if matches!(
            row.kind,
            Kind::Assistant
                | Kind::Code
                | Kind::ToolOk
                | Kind::ToolErr
                | Kind::ToolDetail(_)
                | Kind::Output
        ) {
            let lines = chat_block(block, width, app);
            for line in lines {
                // A shorter argument or a hanging indent can create a match.
                if let Some(scanner) = &app.scanner {
                    let checked = words::redact_line(line, scanner);
                    if words::line_width(&checked) > usize::from(width) {
                        if row.kind == Kind::Code {
                            out.extend(words::wrap_code(&checked, width));
                        } else {
                            out.extend(words::wrap_indented(&checked, width, 2));
                        }
                    } else {
                        out.push(checked);
                    }
                } else {
                    out.push(line);
                }
            }
            continue;
        }
        let indent = 2;
        if let Some(line) = &row.line {
            if matches!(row.kind, Kind::Delegation(_)) {
                let prefix = line.spans.iter().take(2).map(Span::width).sum();
                out.extend(words::wrap_indented(line, width, prefix));
                continue;
            }
            if row.kind == Kind::Report {
                let prefix = &line.spans[0];
                let column = words::width(&prefix.content);
                // Give up indentation before splitting a dollar figure, even
                // for a price with many decimal places on a narrow screen.
                let amount = row
                    .text
                    .split_whitespace()
                    .filter(|word| word.contains('$'))
                    .map(words::width)
                    .max()
                    .unwrap_or(0);
                let room = usize::from(width).saturating_sub(amount);
                if column <= usize::from(width) / 2 && column <= room {
                    out.extend(words::wrap_indented(line, width, column));
                } else {
                    // Stack the label and value when the label would occupy
                    // most of the window. Never clip a route, reason or price.
                    let indent = words::hang(2, usize::from(width)).min(room);
                    let pad = " ".repeat(indent);
                    let label = prefix.content.trim();
                    if !label.is_empty() {
                        let label = Line::styled(format!("{pad}{label}"), prefix.style);
                        out.extend(words::wrap_indented(&label, width, indent));
                    }
                    let mut value = line.clone();
                    value.spans[0] = Span::raw(pad);
                    out.extend(words::wrap_indented(&value, width, indent));
                }
                continue;
            }
            if row.kind == Kind::Prompt {
                let mut line = line.clone();
                if let Some(scanner) = &app.scanner {
                    crate::card::mask_row(&mut line, scanner);
                }
                if words::line_width(&line) <= usize::from(width) {
                    out.push(line);
                } else {
                    let mut wrapped = words::wrap_line(&line, width);
                    if let Some(scanner) = &app.scanner {
                        for row in &mut wrapped {
                            words::mask_line(row, scanner);
                        }
                    }
                    out.extend(wrapped);
                }
                continue;
            }
            out.extend(wrap_line(line, width, lead(line).max(indent)));
            continue;
        }
        if row.kind == Kind::Under {
            let dim = c.muted();
            let rows = crate::models::words(&row.text, usize::from(width.saturating_sub(2)));
            out.extend(rows.iter().map(|r| Line::styled(format!("  {r}"), dim)));
            continue;
        }
        let line = match row.kind {
            Kind::User | Kind::Command | Kind::Prompt => {
                let mark = "›";
                let body = Style::new().add_modifier(Modifier::BOLD);
                let colour = if row.kind == Kind::Prompt {
                    c.act.add_modifier(Modifier::BOLD)
                } else {
                    c.act
                };
                if let Some(text) = row.text.strip_prefix(mark) {
                    let text = text.strip_prefix(' ').unwrap_or(text);
                    let mark = Span::styled(mark, colour);
                    if row.kind != Kind::User && width <= 2 {
                        out.push(Line::from(mark));
                        continue;
                    }
                    let prefix = Line::from(vec![mark, Span::raw(" ")]);
                    if row.kind != Kind::User {
                        let shown = crate::models::shorten(text, usize::from(width - 2));
                        let mut shown = prefix + Span::styled(shown, body);
                        if row.kind == Kind::Prompt
                            && let Some(scanner) = &app.scanner
                        {
                            words::mask_line(&mut shown, scanner);
                        }
                        out.push(shown);
                        continue;
                    }
                    prefix + Span::styled(text, body)
                } else {
                    Line::styled(row.text.as_str(), body)
                }
            }
            Kind::Note => Line::styled(row.text.as_str(), c.muted()),
            _ => Line::raw(row.text.as_str()),
        };
        out.extend(wrap_line(&line, width, lead(&line).max(indent)));
    }
    if !app.colour_enabled {
        for line in &mut out {
            for span in &mut line.spans {
                span.style.fg = None;
                span.style.bg = None;
            }
        }
    }
    c.resolve(out)
}

/// The columns before the first word of `line`.
fn lead(line: &Line<'_>) -> usize {
    let text: Vec<char> = words::drawn(&line.to_string()).collect();
    words::lead(&text)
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
        if line.alignment.is_some() {
            line.render(row, buf);
        } else {
            // Line::render advances by each span's string width even when
            // its graphemes occupy more cells. Keep padding off the text.
            buf.set_style(row, line.style);
            buf.set_line(row.x, row.y, line, row.width);
        }
    }
}

/// `text` broken between words into rows of at most `width` columns, keeping each line's
/// indent; a tab is four spaces and other control characters are dropped. Empty text is no
/// rows.
pub fn wrap(text: &str, width: u16) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let width = usize::from(width.max(1));
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line: Vec<char> = words::drawn(line).collect();
        let lead = line.iter().take_while(|c| **c == ' ').count();
        let rows = words::rows(&line, width, lead);
        if rows.is_empty() {
            out.push(String::new());
        }
        for (i, row) in rows.into_iter().enumerate() {
            let indent = if i == 0 { 0 } else { words::hang(lead, width) };
            let mut drawn = " ".repeat(indent);
            drawn.extend(&line[row]);
            out.push(drawn);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PromptInput;
    use crate::tests::{app, chat, env, has, launch, rows};
    use fusor_agent::FakeProvider;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use std::sync::Arc;
    use unicode_width::UnicodeWidthStr;

    const UPDATE: &str = "fusor 0.2.0 is out (you have 0.1.0) · cargo install fusor-code";

    fn draw(app: &App, height: u16) -> ratatui::Terminal<TestBackend> {
        draw_at(app, 80, height)
    }

    fn draw_at(app: &App, width: u16, height: u16) -> ratatui::Terminal<TestBackend> {
        let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| render(app, frame)).unwrap();
        term
    }

    fn confirming(tasks: u32, held: bool) -> App {
        use crate::panel::tests::row;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use fusor_protocol::journal::{HoldReason, LandingId, LandingKind, PlanCause};
        use fusor_protocol::task::{GitSha, TaskId, TaskState};
        use fusor_supervisor::landing::{LandingInfo, LandingState};

        let (mut a, _rx) = app(&env());
        a.delegating = true;
        a.on_tasks(
            (1..=tasks).map(|id| row(id, TaskState::Running)).collect(),
            vec![],
        );
        if held {
            a.on_landings(vec![LandingInfo {
                id: LandingId(1),
                kind: LandingKind::Merge {
                    task: TaskId(1),
                    commit: GitSha::try_from("ab".repeat(20)).unwrap(),
                },
                state: LandingState::Held(HoldReason::Requested),
                flags: vec![],
                landed: vec![],
            }]);
        }
        a.plan_prompt.on_lead_stop(PlanCause::PlanLimit, None);
        for code in [KeyCode::Tab, KeyCode::Char('k')] {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            if let (_, Some(act)) = a.plan_prompt.on_key(key, true, true) {
                crate::plan_prompt::run(&mut a, act);
            }
        }
        a
    }

    #[tokio::test]
    async fn a_failed_draw_or_a_resize_during_draw_disarms_the_confirmation() {
        use ratatui::backend::{Backend, ClearType, WindowSize};
        use ratatui::layout::Size;
        use std::{cell::Cell, io, ops::Range};

        // The ordinary TestBackend is infallible and always reports one size.
        #[derive(Clone)]
        struct Screen {
            fail: bool,
            size: Size,
            once: Cell<Option<Size>>,
        }
        impl Backend for Screen {
            type Error = io::Error;
            fn size(&self) -> io::Result<Size> {
                Ok(self.once.take().unwrap_or(self.size))
            }
            fn draw<'a, I>(&mut self, _: I) -> io::Result<()>
            where
                I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
            {
                if self.fail {
                    return Err(io::Error::other("draw failed"));
                }
                Ok(())
            }
            fn get_cursor_position(&mut self) -> io::Result<Position> {
                Ok(Position::ORIGIN)
            }
            fn set_cursor_position<P: Into<Position>>(&mut self, _: P) -> io::Result<()> {
                Ok(())
            }
            fn clear(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn clear_region(&mut self, _: ClearType) -> io::Result<()> {
                Ok(())
            }
            fn scroll_region_up(&mut self, _: Range<u16>, _: u16) -> io::Result<()> {
                Ok(())
            }
            fn scroll_region_down(&mut self, _: Range<u16>, _: u16) -> io::Result<()> {
                Ok(())
            }
            fn show_cursor(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn hide_cursor(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn window_size(&mut self) -> io::Result<WindowSize> {
                unreachable!()
            }
        }

        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.plan_hooks = Some(crate::PlanHooks::new(
            Arc::new(|| None),
            Some(Arc::new(|| Err("unused".into()))),
        ));
        let backend = Screen {
            fail: false,
            size: Size::new(80, 30),
            once: Cell::new(None),
        };
        let mut c = crate::Chat::for_test(l, backend);
        c.app.plan_prompt = confirming(0, false).plan_prompt;
        c.draw().unwrap();
        assert!(c.app.plan_prompt.confirm_drawn);
        c.term.backend_mut().fail = true;
        assert_eq!(c.draw().unwrap_err().to_string(), "draw failed");
        assert!(!c.app.plan_prompt.confirm_drawn);
        c.term.backend_mut().fail = false;
        c.draw().unwrap();
        assert!(c.app.plan_prompt.confirm_drawn);

        // The preflight sees the old size. Ratatui's automatic resize inside
        // draw sees the smaller terminal, too late to withdraw the question.
        let screen = c.term.backend_mut();
        screen.once.set(Some(screen.size));
        screen.size = Size::new(20, 2);
        c.draw().unwrap();
        assert_eq!(c.term.get_frame().area().as_size(), Size::new(20, 2));
        assert!(c.app.plan_prompt.confirming());
        assert!(!c.app.plan_prompt.confirm_drawn);
        c.cancel.cancel();
    }

    #[test]
    fn an_approval_or_quit_dialog_owns_the_room_even_with_a_confirmation_open() {
        use crate::panel::tests::sidekick_req;
        use crate::quit::{self, After};

        // Normal key handling drops the confirmation. Force both states to
        // check that sizing itself yields to the dialog or approval.
        let area = Rect::new(0, 0, 80, LIVE_HEIGHT);
        let mut a = confirming(1, false);
        assert!(confirm_fits(&a, area));
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let req = sidekick_req(
            "/repo".as_ref(),
            "Bash",
            serde_json::json!({"command": "true"}),
        );
        a.approvals.push(req, tx);
        assert!(!confirm_fits(&a, area));
        a.approvals.clear();
        quit::request(&mut a, After::Quit);
        assert!(a.quit_dialog.is_some());
        a.plan_prompt = confirming(0, false).plan_prompt;
        assert!(!confirm_fits(&a, area));
    }

    #[test]
    fn the_confirmation_is_whole_on_a_narrow_and_on_a_short_terminal() {
        let mut a = confirming(8, true);
        a.editor.set("one\ntwo\nthree");
        assert_eq!(a.folder_reminder(40).len(), 5);
        let question = a.plan_prompt.row().unwrap();
        assert_eq!(question, "Use metered API key? [y] then Enter [n]o");
        assert!(question.width() <= 40 && question.contains("metered"));
        for h in 3..=16 {
            let screen = rows(draw_at(&a, 40, h).backend().buffer());
            assert!(confirm_fits(&a, Rect::new(0, 0, 40, h)));
            assert!(screen.contains(&question), "{screen:?}");
            if h == LIVE_HEIGHT {
                let draft = screen.iter().position(|r| r == "› one").unwrap();
                assert_eq!(screen[draft - 1], question);
                assert_eq!(&screen[draft..draft + 3], ["› one", "  two", "  three"]);
            }
        }
        let note = crate::plan_prompt::CONFIRM_NOTE;
        let pending = a.transcript.take_pending();
        assert!(pending.iter().any(|r| r.text.trim() == note));
        let wrapped: String = row_lines(&pending, 40, &a)
            .iter()
            .map(ToString::to_string)
            .collect();
        let letters = |s: &str| s.split_whitespace().collect::<String>();
        assert!(letters(&wrapped).contains(&letters(note)));
        a.plan_prompt.leave_front();
        assert!(
            !draw_at(&a, 40, LIVE_HEIGHT)
                .backend()
                .to_string()
                .contains("[y] then Enter")
        );
    }

    #[test]
    fn confirm_fits_says_what_the_draw_does() {
        let mut results = [false; 2];
        for tasks in [0, 3, 8] {
            for held in [false, true] {
                let mut a = confirming(tasks, held);
                for draft in ["one", "one\ntwo\nthree"] {
                    a.editor.set(draft);
                    for w in [3, 4, 20, 30, 38, 40, 80] {
                        let row = a.plan_prompt.row().unwrap();
                        let expected: Vec<_> = wrap(&row, w)
                            .into_iter()
                            .map(|s| s.trim_end().to_owned())
                            .collect();
                        if w == 20 {
                            assert_eq!(expected.len(), 2);
                        }
                        for h in 1..=16 {
                            let screen = rows(draw_at(&a, w, h).backend().buffer());
                            let shown = screen.windows(expected.len()).any(|s| s == expected);
                            assert_eq!(
                                confirm_fits(&a, Rect::new(0, 0, w, h)),
                                shown,
                                "{w}x{h} {screen:?}"
                            );
                            results[usize::from(shown)] = true;
                        }
                    }
                }
            }
        }
        assert_eq!(results, [true, true]);
    }

    #[test]
    fn a_wrapped_plan_prompt_displaces_tasks_and_keeps_the_draft() {
        use crate::panel::tests::row;
        use fusor_protocol::{journal::PlanCause, task::TaskState};

        let (mut a, _rx) = app(&env());
        a.editor.set("draft");
        a.colour_enabled = true;
        let tasks = (1..=6).map(|id| row(id, TaskState::Running)).collect();
        a.on_tasks(tasks, vec![]);
        a.plan_prompt.on_lead_stop(PlanCause::PlanLimit, None);
        let mut term = ratatui::Terminal::new(TestBackend::new(41, 6)).unwrap();
        term.draw(|f| render(&a, f)).unwrap();
        let buf = term.backend().buffer();
        let screen = rows(buf);
        assert_eq!(
            screen[..2],
            [
                "ChatGPT plan limit reached.  Tab: [b]uy",
                "more usage [n]ot now"
            ]
        );
        assert_eq!(screen[2], "› draft");
        assert_eq!(screen[3], "… 6 more");
        assert_eq!(screen[4..], a.status_rows(41));
        for (x, style) in [(0, a.palette().need), (29, a.palette().act)] {
            assert_eq!(Some(buf[(x, 0)].fg), style.fg);
            assert!(!buf[(x, 0)].modifier.contains(Modifier::DIM));
        }
        assert_eq!(rows(draw(&a, 2).backend().buffer())[0], "› draft");
    }

    const HINT_ROW: &str = "› Ask for a change, or type / for commands";

    #[test]
    fn the_empty_editor_hint_is_quiet_and_keeps_the_cursor_on_its_first_cell() {
        use crate::palette::Background::{Dark, Light, Unknown};

        let (mut a, _rx) = app(&env());
        let mut term = draw_at(&a, 100, 14);
        for (bg, enabled, rgb, fg, modifier) in [
            (
                Dark,
                true,
                true,
                Color::Rgb(139, 148, 158),
                Modifier::empty(),
            ),
            (
                Light,
                true,
                true,
                Color::Rgb(89, 99, 110),
                Modifier::empty(),
            ),
            (Unknown, true, true, Color::Reset, Modifier::DIM),
            (Dark, true, false, Color::Reset, Modifier::DIM),
            (Light, false, false, Color::Reset, Modifier::DIM),
        ] {
            a.background = bg;
            a.set_colours(enabled, rgb, false);
            let fit = HINT_ROW.width() as u16;
            for width in [100, 60, fit, fit - 1, 4, 60] {
                term.backend_mut().resize(width, 14);
                term.draw(|f| render(&a, f)).unwrap();
                let pos = term.backend().cursor_position();
                assert_eq!(pos.x, 2);
                let buf = term.backend().buffer();
                let row = &rows(buf)[usize::from(pos.y)];
                if width < fit {
                    assert_eq!(row, "›");
                    continue;
                }
                assert_eq!(row, HINT_ROW);
                for x in 2..fit {
                    assert_eq!(buf[(x, pos.y)].fg, fg);
                    assert_eq!(buf[(x, pos.y)].modifier, modifier);
                }
            }
        }
    }

    #[test]
    fn the_empty_editor_hint_never_enters_the_draft_history_or_message() {
        use crate::chat_inbox::UserInput;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use fusor_agent::{LiveEvent, Pause};

        let e = env();
        let (mut a, mut rx) = app(&e);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut term = draw_at(&a, 60, 14);
        let mut editor = |a: &App| {
            // The test backend can retain an old symbol in the covered
            // half of a wide glyph. Read the complete rendered frame.
            let screen = rows(term.draw(|f| render(a, f)).unwrap().buffer);
            let pos = term.backend().cursor_position();
            (screen[usize::from(pos.y)].clone(), pos.x)
        };
        assert_eq!(editor(&a), (HINT_ROW.into(), 2));
        a.on_key(key(KeyCode::Enter));
        a.on_key(key(KeyCode::Up));
        assert!(rx.try_recv().is_err());
        assert!(a.editor.is_empty());
        a.on_key(key(KeyCode::Char(' ')));
        assert_eq!(editor(&a), ("›".into(), 3));
        a.on_key(key(KeyCode::Backspace));
        assert_eq!(editor(&a), (HINT_ROW.into(), 2));
        a.on_key(key(KeyCode::Char('界')));
        assert_eq!(editor(&a), ("› 界".into(), 4));
        a.on_key(key(KeyCode::Enter));
        assert_eq!(rx.try_recv().unwrap(), UserInput::Message("界".into()));
        assert_eq!(editor(&a), ("›".into(), 2));
        a.on_live(LiveEvent::Paused(Pause::EndTurn));
        assert_eq!(editor(&a), (HINT_ROW.into(), 2));
        a.on_key(key(KeyCode::Up));
        assert_eq!(a.editor.text(), "界");
        a.on_key(key(KeyCode::Down));
        assert!(a.editor.is_empty());
    }

    #[test]
    fn the_empty_editor_hint_checks_the_whole_displayed_row() {
        let (mut a, _rx) = app(&env());
        let scanner = Arc::new(fusor_secrets::Scanner::empty());
        a.scanner = Some(scanner.clone());
        let mut term = draw_at(&a, 60, 14);
        let pos = term.backend().cursor_position();
        assert_eq!(rows(term.backend().buffer())[usize::from(pos.y)], HINT_ROW);
        scanner.learn("TOKEN", "› Ask for a change");
        term.draw(|f| render(&a, f)).unwrap();
        assert_eq!(rows(term.backend().buffer())[usize::from(pos.y)], "›");
        assert_eq!(term.backend().cursor_position(), pos);
    }

    #[test]
    fn the_empty_editor_hint_yields_to_work_and_questions() {
        use crate::panel::tests::full_panel;
        use fusor_protocol::journal::PlanCause;

        let hint = |app: &App| has(&rows(draw_at(app, 60, 14).backend().buffer()), HINT_ROW);
        let (mut a, _rx) = app(&env());
        assert!(hint(&a));
        a.on_tasks(full_panel(), vec![]);
        assert!(!hint(&a));
        a.on_tasks(vec![], vec![]);
        a.plan_prompt.on_lead_stop(PlanCause::PlanLimit, None);
        assert!(!hint(&a));
        assert!(!hint(&confirming(0, false)));
    }

    #[test]
    fn the_editor_is_framed_by_two_rules() {
        let (mut a, _rx) = app(&env());
        for busy in [false, true] {
            a.busy = busy;
            let term = draw(&a, LIVE_HEIGHT);
            let screen = rows(term.backend().buffer());
            let expected = if busy { "›" } else { HINT_ROW };
            let i = screen.iter().position(|r| r == expected).unwrap();
            assert_eq!(screen[i - 1], "─".repeat(80));
            assert_eq!(screen[i + 1], "─".repeat(80));
            assert_eq!(screen[i + 2..], a.status_rows(80));
            assert_eq!(term.backend().cursor_position(), Position::new(2, i as u16));
        }
    }

    #[test]
    fn the_frame_grows_with_a_multi_row_draft() {
        let (mut a, _rx) = app(&env());
        let mut term = draw(&a, LIVE_HEIGHT);
        let rule = "─".repeat(80);
        for (draft, visible) in [
            ("one\ntwo", &["› one", "  two"][..]),
            ("one\ntwo\nthree\nfour", &["  two", "  three", "  four"]),
            ("short", &["› short"]),
            ("", &["› [pasted 11 lines]"]),
        ] {
            a.editor.set(draft);
            if draft.is_empty() {
                a.editor.paste(&"line\n".repeat(11));
            }
            term.draw(|f| render(&a, f)).unwrap();
            let screen = rows(term.backend().buffer());
            let bottom = screen.len() - a.status_rows(80).len() - 1;
            let first = bottom - visible.len();
            assert_eq!(screen[first - 1], rule);
            assert_eq!(screen[first..bottom], *visible);
            assert_eq!(screen[bottom], rule);
            assert_eq!(screen.iter().filter(|row| **row == rule).count(), 2);
            term.backend_mut().assert_cursor_position((
                visible.last().unwrap().width() as u16,
                (bottom - 1) as u16,
            ));
        }
    }

    #[test]
    fn the_input_rules_use_quieter_greys_only_on_known_true_colour_backgrounds() {
        use crate::palette::Background::{Dark, Light, Unknown};

        let (mut a, _rx) = app(&env());
        let plain = Modifier::empty();
        for (bg, enabled, rgb, fg, modifier) in [
            (Dark, true, true, Color::Rgb(75, 83, 93), plain),
            (Light, true, true, Color::Rgb(175, 184, 193), plain),
            (Unknown, true, true, Color::Reset, Modifier::DIM),
            (Dark, true, false, Color::Reset, Modifier::DIM),
            (Light, false, true, Color::Reset, plain),
        ] {
            a.background = bg;
            a.set_colours(enabled, rgb, true);
            let term = draw(&a, LIVE_HEIGHT);
            let buf = term.backend().buffer();
            let editor = term.backend().cursor_position().y;
            for y in [editor - 1, editor + 1] {
                for x in 0..buf.area.width {
                    let cell = &buf[(x, y)];
                    assert_eq!(cell.symbol(), "─");
                    assert_eq!(cell.fg, fg);
                    assert_eq!(cell.bg, Color::Reset);
                    assert_eq!(cell.modifier, modifier);
                }
            }
        }
    }

    #[test]
    fn the_rules_are_dim_and_carry_no_colour() {
        let (mut a, _rx) = app(&env());
        a.true_colour = false;
        for (enabled, modifier) in [(true, Modifier::DIM), (false, Modifier::empty())] {
            a.colour_enabled = enabled;
            let term = draw(&a, LIVE_HEIGHT);
            let buf = term.backend().buffer();
            let editor = term.backend().cursor_position().y;
            for y in [editor - 1, editor + 1] {
                for x in 0..buf.area.width {
                    let cell = &buf[(x, y)];
                    assert_eq!(cell.symbol(), "─");
                    assert_eq!(cell.modifier, modifier);
                    assert_eq!(cell.fg, Color::Reset);
                    assert_eq!(cell.bg, Color::Reset);
                }
            }
        }
    }

    #[test]
    fn a_short_live_region_drops_the_frame_before_the_editor() {
        let (mut a, _rx) = app(&env());
        a.editor.set("one\ntwo\nthree");
        for height in 2..=10 {
            let term = draw(&a, height);
            let screen = rows(term.backend().buffer());
            assert!(
                screen[screen.len() - 2..]
                    .iter()
                    .any(|r| r.starts_with("Ready  "))
            );
            let cursor = term.backend().cursor_position();
            assert_eq!(screen[usize::from(cursor.y)], "  three");
            assert_eq!(cursor.x, 7);
            let rules = screen.iter().filter(|row| row.contains('─')).count();
            assert_eq!(rules, if height < 10 { 0 } else { 2 }, "{screen:?}");
        }
    }

    #[test]
    fn a_two_row_region_keeps_the_selection_over_the_editor() {
        use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
        use fusor_protocol::task::{GitSha, TaskId};
        use fusor_supervisor::landing::{LandingInfo, LandingState};

        let (mut a, _rx) = app(&env());
        a.delegating = true;
        a.editor.set("@");
        a.files.paths = vec!["a.rs".into(), "b.rs".into()];
        a.files.selected = 1;
        let screen = rows(draw(&a, 2).backend().buffer());
        assert_eq!(screen[0], "› b.rs");
        a.files.close();

        a.editor.set("/sta");
        let screen = rows(draw(&a, 2).backend().buffer());
        assert_eq!(screen[0], "❯ /status    /stats");
        assert!(screen[1].starts_with("Ready  "));

        a.editor.set("draft");
        a.on_landings(vec![LandingInfo {
            id: LandingId(1),
            kind: LandingKind::Merge {
                task: TaskId(1),
                commit: GitSha::try_from("ab".repeat(20)).unwrap(),
            },
            state: LandingState::Held(HoldReason::Requested),
            flags: vec![],
            landed: vec![],
        }]);
        let screen = rows(draw(&a, 2).backend().buffer());
        assert!(
            screen[0].starts_with("│ Held as L1") && screen[0].ends_with("Tab to answer"),
            "{screen:?}"
        );

        crate::quit::request(&mut a, crate::quit::After::Quit);
        let screen = rows(draw(&a, 2).backend().buffer());
        assert!(screen[0].starts_with("› Park and quit"), "{screen:?}");
    }

    #[test]
    fn the_slash_menu_gap_yields_to_live_output_and_keeps_tasks_visible() {
        use crate::panel::tests::row;
        use fusor_protocol::task::TaskState;

        let (mut a, _rx) = app(&env());
        a.editor.set("/");
        a.transcript.delta("Still working");
        a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
        let height = slash_height(&a, Rect::new(0, 0, 80, 30));
        let roomy = rows(draw(&a, height).backend().buffer());
        assert!(roomy[0].contains("Still working"), "{roomy:?}");
        assert!(roomy[1].is_empty(), "{roomy:?}");
        assert_eq!(roomy[2], "─".repeat(80));
        assert_eq!(roomy[3], "  Fusor");
        assert!(
            roomy.iter().any(|line| line.contains("running")),
            "{roomy:?}"
        );
        let exact = rows(draw(&a, height - 1).backend().buffer());
        assert_eq!(exact[0], roomy[0]);
        assert_eq!(exact[1..height as usize - 5], roomy[2..height as usize - 4]);
        assert!(
            exact.iter().any(|line| line.contains("running")),
            "{exact:?}"
        );
    }

    #[test]
    fn the_frame_leaves_the_chat_lines_their_rows() {
        let (mut a, _rx) = app(&env());
        // Eight rows used to leave five for the streaming reply after editor and status.
        let lines: Vec<_> = (1..=6).map(|i| i.to_string().repeat(78)).collect();
        a.transcript.delta(&lines.concat());
        let term = draw(&a, LIVE_HEIGHT);
        let screen = rows(term.backend().buffer());
        assert_eq!(
            screen[..5],
            lines[1..]
                .iter()
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(screen[5], "─".repeat(80));
    }

    #[test]
    fn an_approval_uses_the_frame_rows_and_restores_the_framed_draft() {
        let (mut a, _rx) = app(&env());
        a.editor.set("draft");
        let (tx, rx) = tokio::sync::oneshot::channel();
        a.on_request(
            fusor_agent::ApprovalRequest {
                details: Default::default(),
                tool: "Bash".into(),
                input: serde_json::json!({"command": "one\ntwo\nthree\nfour\nfive"}),
                cwd: "/repo".into(),
                reason: "check".into(),
                asker: fusor_agent::Asker::Lead,
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        // Title, five lines of command, two facts, packed keys and two status rows.
        let mut term = draw(&a, 11);
        assert!(prompt_fits(&a, term.get_frame().area()));
        let screen = rows(term.backend().buffer()).join("\n");
        assert!(
            !screen.contains('─') && !screen.contains("draft"),
            "{screen}"
        );
        for text in [
            "▌ The lead wants to run a command",
            "▌   one\n▌   two\n▌   three\n▌   four\n▌   five",
            "▌ Why     check",
            "▌ Folder  /repo",
            "▌ y yes, once",
        ] {
            assert!(screen.contains(text), "{screen}");
        }
        drop(rx);
        a.withdraw();
        term.draw(|f| render(&a, f)).unwrap();
        let screen = rows(term.backend().buffer()).join("\n");
        let rule = "─".repeat(80);
        assert!(
            screen.contains(&format!("{rule}\n› draft\n{rule}")),
            "{screen}"
        );
    }

    #[test]
    fn task_approval_reserves_choices_and_status_before_six_task_rows() {
        use crate::panel::tests::{row, sidekick_req};
        use fusor_protocol::task::TaskState;
        use std::path::Path;

        let (mut a, _rx) = app(&env());
        a.on_tasks(
            (1..=6).map(|id| row(id, TaskState::Running)).collect(),
            vec![],
        );
        let (tx, _answer) = tokio::sync::oneshot::channel();
        a.on_request(
            sidekick_req(
                Path::new("/repo"),
                "Bash",
                serde_json::json!({"command": "one\ntwo\nthree\nfour"}),
            ),
            tx,
        );
        // Keep the question in full and the count of tasks that no longer fit.
        for width in [80, 41, 40] {
            let mut term = ratatui::Terminal::new(TestBackend::new(width, 17)).unwrap();
            term.draw(|f| render(&a, f)).unwrap();
            let screen = rows(term.backend().buffer());
            let mode = screen
                .iter()
                .position(|l| l.starts_with("Default mode"))
                .unwrap();
            assert_eq!(mode, screen.len() - 1, "{screen:?}");
            assert_eq!(screen[mode - 1..], a.status_rows(width), "{screen:?}");
            assert!(
                !has(&screen, "Task approvals") && !has(&screen, "y allow"),
                "{screen:?}"
            );
            for text in [
                "▌ The sidekick on t1",
                "▌   four",
                "▌ Task    t1",
                "▌ Folder  /repo",
                "y yes, once",
                "a yes, choose where",
                "n no",
                "Tab no, and why",
            ] {
                assert!(
                    screen[..mode - 1].iter().any(|s| s.contains(text)),
                    "missing {text} in {screen:?}"
                );
            }
            assert_eq!(screen[mode - 2], "", "{screen:?}");
            assert!(screen[mode - 3].ends_with(" more"), "{screen:?}");
            if width == 80 {
                assert!(has(&screen, "⋅ t"), "{screen:?}");
                assert_eq!(screen[mode - 3], "… 3 more", "{screen:?}");
            }
        }
        // On a short screen the compact card and answer keys use all the
        // available space, even if that leaves no room for the list.
        let short = rows(draw(&a, 7).backend().buffer());
        assert!(short[0].contains("The sidekick on t1"), "{short:?}");
        assert_eq!(short[1], "▌   one");
        assert_eq!(short[2], "▌ (shown in full above)");
        assert!(short[3].contains("n no"), "{short:?}");
        assert_eq!(short[5..], a.status_rows(80));
        assert!(!has(&short, "Task approvals"));

        a.prompt = PromptInput::Lasting { session: false };
        let mut term = ratatui::Terminal::new(TestBackend::new(40, 16)).unwrap();
        term.draw(|f| render(&a, f)).unwrap();
        let screen = rows(term.backend().buffer()).join("\n");
        for text in [
            "▌ ❯ in t1 only",
            "▌   everywhere in this session",
            "Tab switches",
            "Enter says yes",
        ] {
            assert!(screen.contains(text), "{screen}");
        }
        assert!(!screen.contains("Esc deny"), "{screen}");
    }

    #[test]
    fn wrapped_scope_choices_announce_a_command_that_no_longer_fits() {
        use crate::panel::tests::{row, sidekick_req};
        use fusor_protocol::task::TaskState;
        use std::path::Path;

        let (mut a, _rx) = app(&env());
        a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
        let (tx, _answer) = tokio::sync::oneshot::channel();
        let mut req = sidekick_req(
            Path::new("/repo"),
            "Bash",
            serde_json::json!({"command": "make"}),
        );
        req.asker = fusor_agent::Asker::Runtime {
            task: fusor_protocol::task::TaskId(1),
        };
        a.on_request(req, tx);
        a.prompt = PromptInput::Lasting { session: false };
        let mut term = ratatui::Terminal::new(TestBackend::new(40, 7)).unwrap();
        term.draw(|f| render(&a, f)).unwrap();
        let screen = rows(term.backend().buffer()).join("\n");
        assert!(screen.contains("(shown in full above)"), "{screen}");
        assert!(!prompt_fits(&a, term.get_frame().area()), "{screen}");
    }

    #[test]
    fn the_completion_list_shares_the_editors_frame() {
        let (mut a, _rx) = app(&env());
        a.editor.set("/sta");
        let term = draw(&a, LIVE_HEIGHT);
        let screen = rows(term.backend().buffer());
        let i = screen.iter().position(|r| r == "› /sta").unwrap();
        assert_eq!(screen[i - 5], "─".repeat(80));
        assert_eq!(screen[i - 4], "  Fusor");
        assert!(screen[i - 3].starts_with("❯ /status "));
        assert!(screen[i - 2].starts_with("  /stats "));
        assert_eq!(screen[i - 1], "");
        assert_eq!(screen[i + 1], "─".repeat(80));
    }

    #[tokio::test]
    async fn a_newer_version_shows_one_dim_line() {
        let e = env();
        let mut launch = launch(&e, Arc::new(FakeProvider::default()), None);
        launch.update_notice = Some(UPDATE.into());
        let mut c = chat(launch);
        c.draw().unwrap();
        let live = c.live_region();
        assert_eq!(live.matches(UPDATE).count(), 1, "{live}");
        assert_eq!(
            live.trim_end().lines().next_back().unwrap(),
            format!("  {UPDATE}")
        );
        let y = c.term.get_frame().area().bottom() - 1;
        let buf = c.term.backend().buffer();
        for x in 0..UPDATE.width() as u16 + 2 {
            assert!(buf[(x, y)].modifier.contains(Modifier::DIM));
        }
        c.quit().await;
    }

    #[tokio::test]
    async fn the_notice_is_dropped_first_on_a_narrow_terminal() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        let fit = UPDATE.width() as u16 + 2;
        // Check the exact width, one column less, and a list that needs the last row.
        for (width, height, draft) in [
            (fit, LIVE_HEIGHT, ""),
            (fit - 1, LIVE_HEIGHT, ""),
            (80, 4, "/"),
            // The two command descriptions fit until a notice takes a row.
            (120, 6, "/c"),
        ] {
            let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
            c.app.editor.set(draft);
            c.app.update_notice = None;
            term.draw(|frame| render(&c.app, frame)).unwrap();
            let without = term.backend().buffer().clone();
            c.app.update_notice = Some(UPDATE.into());
            term.draw(|frame| render(&c.app, frame)).unwrap();
            let with = term.backend().buffer();
            if width == fit {
                let last: String = (0..width).map(|x| with[(x, height - 1)].symbol()).collect();
                assert_eq!(last, format!("  {UPDATE}"));
            } else {
                assert_eq!(with, &without);
            }
        }
        c.app.editor.take();
        c.quit().await;
    }

    fn narrow_screen_with_notice(app: &mut App, height: u16) -> String {
        app.update_notice = Some(UPDATE.into());
        let mut term =
            ratatui::Terminal::new(TestBackend::new(UPDATE.width() as u16 + 2, height)).unwrap();
        term.draw(|frame| render(app, frame)).unwrap();
        term.backend().to_string()
    }

    #[tokio::test]
    async fn the_update_notice_never_hides_a_chat_notice() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        c.app
            .on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let screen = narrow_screen_with_notice(&mut c.app, 5);
        assert!(screen.contains("press Ctrl+C again to quit"), "{screen}");
        assert!(!screen.contains(UPDATE), "{screen}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_update_notice_leaves_room_for_every_wrapped_notice_row() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        c.app.notice = Some(format!("not sent: {}try again", "x".repeat(53)));
        for height in [6, 7] {
            let screen = narrow_screen_with_notice(&mut c.app, height);
            assert!(screen.contains("not sent:"), "{screen}");
            assert!(screen.contains("try again"), "{screen}");
            assert_eq!(screen.contains(UPDATE), height == 7, "{screen}");
        }
        c.quit().await;
    }

    #[tokio::test]
    async fn the_update_notice_never_hides_a_running_tool() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        c.app.on_live(fusor_agent::LiveEvent::ToolCall {
            ts: fusor_protocol::Timestamp::now(),
            id: "r1".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "a.txt"}),
            decision: fusor_protocol::Decision::Allow,
            before: None,
            existing: false,
        });
        let screen = narrow_screen_with_notice(&mut c.app, 5);
        assert!(screen.contains("⋅ Read a.txt"), "{screen}");
        assert!(!screen.contains(UPDATE), "{screen}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_update_notice_never_hides_a_streaming_reply() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        c.app.transcript.delta("Still working");
        let screen = narrow_screen_with_notice(&mut c.app, 5);
        assert!(screen.contains("Still working"), "{screen}");
        assert!(!screen.contains(UPDATE), "{screen}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_update_notice_never_hides_a_queued_message() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        c.app.busy = true;
        c.send("check this too");
        let screen = narrow_screen_with_notice(&mut c.app, 5);
        assert!(screen.contains("queued: check this too"), "{screen}");
        assert!(!screen.contains(UPDATE), "{screen}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_notice_never_displaces_a_running_task() {
        let e = env();
        let launch = launch(&e, Arc::new(FakeProvider::default()), None);
        let task = fusor_supervisor::TaskRow {
            id: fusor_protocol::task::TaskId(1),
            title: "task number 1".into(),
            state: fusor_protocol::task::TaskState::Running,
            model: launch.cfg.model.clone(),
            usage: None,
            spent: Default::default(),
            since: std::time::SystemTime::now(),
            on_plan: false,
            paused: None,
        };
        let mut c = chat(launch);
        c.app.on_tasks(vec![task], vec![]);
        let screen = narrow_screen_with_notice(&mut c.app, 5);
        assert!(screen.contains("task number 1"), "{screen}");
        assert!(!screen.contains(UPDATE), "{screen}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_notice_never_shortens_an_approval_prompt() {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        let (tx, rx) = tokio::sync::oneshot::channel();
        c.app.on_request(
            fusor_agent::ApprovalRequest {
                details: Default::default(),
                tool: "Bash".into(),
                input: serde_json::json!({"command": "cargo doc"}),
                cwd: "/repo".into(),
                reason: "build docs".into(),
                asker: fusor_agent::Asker::Lead,
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        // Five prompt rows and two status rows leave no spare line beyond the notice.
        let screen = narrow_screen_with_notice(&mut c.app, 8);
        for text in [
            "▌ The lead wants to run a command",
            "▌   cargo doc",
            "▌ Why     build docs",
            "▌ Folder  /repo",
            "▌ y yes, once",
        ] {
            assert!(screen.contains(text), "missing {text} in {screen}");
        }
        assert!(!screen.contains(UPDATE), "{screen}");
        drop(rx);
        c.app.withdraw();
        c.quit().await;
    }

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
    fn wrap_breaks_between_words_and_inside_one_only_when_it_is_too_long() {
        assert_eq!(wrap("no, with a comment", 12), ["no, with a", "comment"]);
        // The space at the edge is dropped, and a word that just fits stays.
        assert_eq!(wrap("one two", 3), ["one", "two"]);
        assert_eq!(wrap("one   two", 4), ["one", "two"]);
        assert_eq!(wrap("a abcdefgh", 4), ["a", "abcd", "efgh"]);
        // The next row starts under the first word.
        assert_eq!(wrap("  one two", 6), ["  one", "  two"]);
        // Wide text has no spaces and breaks between any two characters.
        assert_eq!(
            wrap("ab \u{6f22}\u{5b57}\u{6f22}", 6),
            ["ab \u{6f22}", "\u{5b57}\u{6f22}"]
        );
        for width in 1..=40 {
            let text = "Push this branch, then deploy it to the staging region.";
            let rows = wrap(text, width);
            assert!(rows.iter().all(|r| r.width() <= usize::from(width)));
            let letters = |s: &str| s.split_whitespace().collect::<String>();
            assert_eq!(letters(&rows.concat()), letters(text), "{width}");
            // No word that fits is cut.
            for word in text.split(' ').filter(|w| w.width() <= usize::from(width)) {
                assert!(rows.iter().any(|r| r.contains(word)), "{word} at {width}");
            }
        }
    }

    #[test]
    fn wrapped_rows_start_under_the_first_word() {
        let (a, _rx) = app(&env());
        let shown = |row: Row, width| -> Vec<String> {
            row_lines(&[row], width, &a)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        let row = |kind, text: &str| Row::styled(kind, Line::raw(text.to_owned()));
        assert_eq!(
            shown(row(Kind::Assistant, "● \u{2022} one two three"), 12),
            ["● \u{2022} one two", "    three"]
        );
        assert_eq!(
            shown(row(Kind::Assistant, "  10. one two three"), 13),
            ["  10. one two", "      three"]
        );
        assert_eq!(
            shown(Row::new(Kind::User, "› one two three"), 10),
            ["› one two", "  three"]
        );
        assert_eq!(
            shown(Row::new(Kind::Output, "  └ one two three"), 12),
            ["  └ one two", "    three"]
        );
        // The mark never stands alone on a row.
        assert_eq!(
            shown(row(Kind::Assistant, "● abcdefghij"), 8),
            ["● abcdef", "  ghij"]
        );
        // In a very narrow window the indent leaves half the row for the text.
        assert_eq!(
            shown(Row::new(Kind::Output, "        abcdef"), 10),
            ["        ab", "     cdef"]
        );
    }
    #[test]
    fn styled_rows_wrap_and_keep_their_styles() {
        let red = Style::new().fg(Color::Red);
        let line = Line::from(vec![Span::styled("abc", red), Span::raw("def")]);
        let lines = wrap_line(&line, 4, 0);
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

    #[test]
    fn live_delegation_calls_join_the_last_committed_event() {
        let (mut a, _rx) = crate::tests::app(&crate::tests::env());
        a.transcript
            .block([crate::delegation::row('→', "t1", "Title", &a.palette())]);
        a.transcript.take_pending();
        for (id, name) in [("1", "Delegate"), ("2", "TaskReview"), ("3", "Bash")] {
            a.tools.call(
                id,
                name,
                serde_json::json!({"action":"status","task":"t1"}),
                (None, false),
                false,
                std::path::Path::new("/"),
            );
        }
        let (rows, calls) = chat_lines(&a, 60);
        assert_eq!(calls, [0, 1, 3]);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[0].to_string().contains("Checking task status"));
        assert!(rows[1].to_string().contains("Reviewing the task"));
        assert_eq!(rows[2].to_string(), "");
        assert!(rows[3].to_string().contains("Bash"));
    }
}

#[cfg(test)]
mod folder_screens;
