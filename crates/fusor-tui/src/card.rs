//! The rows an approval needs, from the full question down to its scrollback pointer.

use ratatui::buffer::CellWidth;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, PromptInput};
use crate::editor::Editor;
use crate::palette::Palette;
use crate::shown_safely;
use crate::words::{line_width, width as cells, wrap_line};

type Rows = Vec<Line<'static>>;

/// Scan both renderings so the same text stays hidden throughout the
/// reveal. The first span is a fixed-width decoration, never user input.
pub(crate) fn mask_row(row: &mut Line<'static>, scanner: &fusor_secrets::Scanner) {
    let mark = match row.spans.first().map(|s| s.content.as_ref()) {
        Some("▌") => Some(("▌", " ")),
        Some("▌ ") => Some(("▌ ", "  ")),
        _ => None,
    };
    crate::words::mask_line(row, scanner);
    if let Some((bar, space)) = mark {
        row.spans[0].content = space.into();
        crate::words::mask_line(row, scanner);
        row.spans[0].content = bar.into();
    }
}

#[derive(Default)]
pub(crate) struct Card {
    pub title: String,
    /// One line per hard break, with any underlining already applied.
    pub command: Rows,
    pub facts: Vec<(&'static str, Line<'static>)>,
    /// Count every other path covered by the merge. Show whole names as space permits.
    pub other_files: Vec<String>,
    pub answers: Vec<Choice>,
    pub scopes: Option<(String, String)>,
    pub scope_title: Option<String>,
}

pub(crate) struct Choice {
    pub key: &'static str,
    pub text: String,
    pub packed: String,
}

impl Choice {
    pub fn new(key: &'static str, text: impl Into<String>, packed: impl Into<String>) -> Self {
        Self {
            key,
            text: text.into(),
            packed: packed.into(),
        }
    }
}

pub(crate) struct Layout {
    pub lines: Rows,
    /// Relative to the first line, before bottom alignment.
    pub cursor: Option<(u16, u16)>,
    /// A compact card needs its full question in scrollback.
    pub fits: bool,
    /// Part of the selected scope would be missing from the live card.
    pub scope_clipped: bool,
}

struct Page<'a> {
    scanner: Option<&'a fusor_secrets::Scanner>,
    width: u16,
    c: Palette,
}

impl Page<'_> {
    fn bar(&self) -> Line<'static> {
        Line::from(Span::styled("▌", self.c.need))
    }

    fn key(&self, key: &'static str) -> Span<'static> {
        Span::styled(key, self.c.act.add_modifier(Modifier::BOLD))
    }

    /// Wrap only the value, then add its margin. On windows too narrow even
    /// for the label and one wide glyph the label gets its own line.
    fn rows(&self, label: Option<Span<'static>>, column: u16, mut value: Line<'static>) -> Rows {
        let mut rows = Vec::new();
        let mut label = label;
        let mut column = column;
        for span in &mut value.spans {
            span.content = shown_safely(&span.content).into();
        }
        if let Some(scanner) = self.scanner {
            crate::words::mask_line(&mut value, scanner);
        }
        let widest = value
            .styled_graphemes(Style::new())
            .map(|g| g.symbol.cell_width())
            .max()
            .unwrap_or_default()
            .max(2);
        if self.width.saturating_sub(column) < widest {
            if let Some(prefix) = label.take() {
                rows.extend(self.rows(None, 2, Line::from(prefix)));
            }
            column = self.width.saturating_sub(widest).clamp(1, 2);
        }
        for line in wrap_line(&value, self.width - column) {
            let mut row = self.bar();
            if let Some(prefix) = label.take() {
                row.push_span(" ");
                row.push_span(prefix);
            }
            if !line.spans.is_empty() {
                row.push_span(" ".repeat(usize::from(column).saturating_sub(line_width(&row))));
                row.spans.extend(line.spans);
            }
            rows.push(row);
        }
        rows
    }

    fn title(&self, title: &str, position: Option<(usize, usize)>) -> Rows {
        let mark = position
            .filter(|&(at, count)| at < count)
            .map(|(at, count)| Span::styled(format!("{at} of {count}"), self.c.dim));
        // A long title wraps before the count, even in the compact card.
        let width = mark.as_ref().map_or(self.width, |s| {
            self.width.saturating_sub(cells(&s.content) as u16 + 1)
        });
        let header = Page {
            scanner: self.scanner,
            width: if width >= 4 { width } else { self.width },
            c: self.c,
        };
        let value = Span::styled(title.to_owned(), self.c.need.add_modifier(Modifier::BOLD));
        let mut title = header.rows(None, 2, Line::from(value));
        if let Some(mark) = mark {
            if width >= 4 {
                let gap = usize::from(self.width)
                    .saturating_sub(line_width(&title[0]) + cells(&mark.content));
                title[0].push_span(" ".repeat(gap));
                title[0].push_span(mark);
            } else {
                title.extend(self.rows(None, 2, Line::from(mark)));
            }
        }
        title
    }

    fn guide(&self, keys: &[(&'static str, &'static str)]) -> Rows {
        let mut row = Line::default();
        for &(key, action) in keys {
            if !row.spans.is_empty() {
                row.push_span(Span::styled(" · ", self.c.dim));
            }
            row.push_span(self.key(key));
            row.push_span(Span::styled(format!(" {action}"), self.c.dim));
        }
        self.rows(None, 2, row)
    }

    /// Keep a key and its meaning together. An answer too long for one
    /// row rules out this form, leaving the full card above as the fallback.
    fn packed(&self, answers: &[Choice]) -> Option<Rows> {
        let mut lines = Vec::new();
        let mut row = self.bar();
        let width = usize::from(self.width);
        for choice in answers {
            let key = self.key(choice.key);
            let text = Span::raw(format!(" {}", shown_safely(&choice.packed)));
            let len = cells(&key.content) + cells(&text.content);
            if 2 + len > width {
                return None;
            }
            if row.spans.len() > 1 && line_width(&row) + 3 + len > width {
                lines.push(row);
                row = self.bar();
            }
            if row.spans.len() > 1 {
                row.push_span(Span::styled(" · ", self.c.dim));
            } else {
                row.push_span(" ");
            }
            row.push_span(key);
            row.push_span(text);
        }
        if row.spans.len() > 1 {
            lines.push(row);
        }
        Some(lines)
    }

    /// After the full card is in scrollback, leave a reminder of the keys.
    /// Only show a meaning if it fits in full, including any lasting effect.
    fn keys(&self, choices: &[Choice]) -> Line<'static> {
        let width = usize::from(self.width);
        for gap in [" · ", "  ", " "] {
            let mut row = self.bar();
            for choice in choices {
                let key = self.key(choice.key);
                let sep = if row.spans.len() == 1 { " " } else { gap };
                if gap == " " && line_width(&row) + 1 + cells(&key.content) > width {
                    break;
                }
                row.push_span(Span::styled(sep, self.c.dim));
                row.push_span(key);
                if gap != " " && matches!(choice.key, "y" | "n") {
                    row.push_span(format!(" {}", shown_safely(&choice.packed)));
                }
            }
            if line_width(&row) <= width {
                return row;
            }
        }
        self.bar()
    }

    fn comment(&self, editor: &Editor) -> (Line<'static>, u16) {
        let text = Span::raw(shown_safely(editor.text()));
        let glyphs: Vec<_> = text
            .styled_graphemes(Style::new())
            .map(|g| (g.symbol, usize::from(g.symbol.cell_width())))
            .collect();
        let width = usize::from(self.width);
        // Reserve a complete glyph and the cursor, shortening the label
        // before sacrificing any of that room.
        let widest = glyphs.iter().map(|g| g.1).max().unwrap_or_default().max(2);
        let margin = width.saturating_sub(widest + 1).clamp(1, 2);
        let label = ["No, because: ", "No: "]
            .into_iter()
            .find(|s| margin + cells(s) + widest < width)
            .unwrap_or("");
        let start = margin + cells(label);
        let room = width - start;

        // The editor counts characters. Scroll only across whole graphemes.
        let mut cursor = 0;
        let mut chars = 0;
        while chars < editor.cursor() {
            chars += glyphs[cursor].0.chars().count();
            cursor += 1;
        }
        let mut first = cursor;
        let mut before = 0;
        while first > 0 && before + glyphs[first - 1].1 < room {
            first -= 1;
            before += glyphs[first].1;
        }
        // Scroll by glyph, but the editor can stop inside one, as in ｶﾞ.
        if first < cursor && chars > editor.cursor() {
            let (glyph, size) = glyphs[cursor - 1];
            let prefix = glyph.chars().count() - (chars - editor.cursor());
            before = before - size + cells(&glyph.chars().take(prefix).collect::<String>());
        }
        // The editor keeps the original text and cursor. A secret may
        // straddle the edge of the part that fits on this row.
        let hidden = self
            .scanner
            .map(|s| s.scan(&text.content))
            .unwrap_or_default();
        let mut offset = glyphs[..first].iter().map(|(g, _)| g.len()).sum::<usize>();
        let mut field = String::new();
        let mut used = 0;
        for (symbol, size) in &glyphs[first..] {
            used += size;
            if used > room {
                break;
            }
            let end = offset + symbol.len();
            if hidden.iter().any(|h| h.start < end && offset < h.end) {
                field.extend(std::iter::repeat_n('*', *size));
            } else {
                field.push_str(symbol);
            }
            offset = end;
        }
        let mut row = self.bar();
        if margin == 2 {
            row.push_span(" ");
        }
        row.push_span(Span::styled(label, Modifier::BOLD));
        row.push_span(field);
        (row, (start + before) as u16)
    }
}

/// The middle section holds facts, a refusal field, or the scope choices.
/// A subview replaces the answers with its own keys.
struct Sections<'a> {
    page: Page<'a>,
    title: Rows,
    command: Rows,
    facts: Rows,
    /// A notice, when present, starts the facts section.
    notice_rows: usize,
    answers: Rows,
    caret: Option<u16>,
    selection: Option<std::ops::Range<usize>>,
}

impl Card {
    /// The complete question for scrollback. Never copy a comment being edited there.
    pub fn full(&self, app: &App, width: u16) -> Rows {
        let mut parts = self.sections(app, width, &PromptInput::Choosing);
        // A joined question can name more tasks than the scope picker can
        // show in one row. Leave both choices with the complete question.
        if let Some((local, global)) = &self.scopes
            && self.answers.iter().any(|a| a.key == "a")
        {
            parts.answers.push(parts.page.bar());
            parts
                .answers
                .extend(parts.page.rows(None, 2, self.scope_heading()));
            for label in [local, global] {
                parts.answers.extend(parts.page.rows(
                    Some(Span::raw("•")),
                    4,
                    Line::from(Span::raw(label.clone())),
                ));
            }
        }
        parts.join(2, true, true).lines
    }

    fn scope_heading(&self) -> Line<'static> {
        let text = self
            .scope_title
            .clone()
            .unwrap_or_else(|| "Stop asking about this command".into());
        Line::from(Span::raw(text))
    }

    /// Fewest rows without sending the full question to scrollback.
    pub fn packed(&self, app: &App, width: u16) -> usize {
        let mut parts = self.sections(app, width, &app.prompt);
        parts.pack(&self.answers);
        parts.height()
    }

    /// The card with all spacing, before adding an optional typed line.
    pub fn full_height(&self, app: &App, width: u16) -> usize {
        self.sections(app, width, &app.prompt).spaced_height() + Self::outside(app)
    }

    /// The task list supplies the trailing blank. Count it only once,
    /// both when sizing the viewport and when drawing.
    fn outside(app: &App) -> usize {
        1 + usize::from(app.panel.height() == 0)
    }

    pub fn layout(&self, app: &App, width: u16, room: usize) -> Layout {
        let mut parts = self.sections(app, width, &app.prompt);
        if parts.height() <= room {
            let inside = parts.spaced_height();
            let outside = Self::outside(app);
            // Keep both margins and all card rows ahead of the invocation and its gap.
            if inside + outside + 2 <= room
                && let Some(text) = app.approvals.typed()
            {
                let mut prefix = crate::row_lines(&[app.skill_row(text)], width, app);
                prefix.push(Line::default());
                parts.title.splice(..0, prefix);
            }
            let gaps = if inside + outside <= room { outside } else { 0 };
            return parts.join(gaps, inside <= room, true);
        }
        parts.pack(&self.answers);
        let fits = parts.height() <= room;
        if !fits {
            parts.compact(&self.answers, room);
        }
        parts.join(0, false, fits)
    }

    fn sections<'a>(&self, app: &'a App, width: u16, prompt: &PromptInput) -> Sections<'a> {
        let c = app.palette();
        let page = Page {
            scanner: app.scanner.as_deref(),
            width: width.max(4),
            c,
        };
        let title = page.title(&self.title, app.approvals.position());
        let mut command = Vec::new();
        for mut part in self.command.iter().cloned() {
            part.style = part.style.add_modifier(Modifier::BOLD);
            command.extend(page.rows(None, 4, part));
        }
        let mut facts = Vec::new();
        if let Some(notice) = &app.notice {
            facts.extend(page.rows(None, 2, Line::from(Span::styled(notice.clone(), c.err))));
        }
        let notice_rows = facts.len();
        let mut answers = Vec::new();
        let mut caret = None;
        let mut selection = None;
        match prompt {
            PromptInput::Comment(editor) => {
                let (row, column) = page.comment(editor);
                caret = Some(column);
                facts.push(row);
                answers = page.guide(&[("Enter", "sends it"), ("Esc", "goes back")]);
            }
            PromptInput::Lasting { session } => {
                let fixed = app.approvals.session_only();
                let (local, global) = self.scopes.clone().unwrap_or_else(|| {
                    let task = app
                        .approvals
                        .current()
                        .map(|r| crate::approvals::asker_task(&r.asker))
                        .unwrap_or_default();
                    (
                        format!("in {task} only"),
                        "everywhere in this session".into(),
                    )
                });
                facts.extend(page.rows(None, 2, self.scope_heading()));
                for (label, chosen) in [(local, !*session), (global, *session)] {
                    if fixed && !chosen {
                        continue;
                    }
                    let cursor = chosen.then(|| page.key("❯"));
                    let style = if chosen {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    };
                    let first = facts.len();
                    facts.extend(page.rows(cursor, 4, Line::from(Span::styled(label, style))));
                    if chosen {
                        selection = Some(first..facts.len());
                    }
                }
                let keys = [
                    ("Tab", "switches"),
                    ("Enter", "says yes"),
                    ("Esc", "goes back"),
                ];
                answers = page.guide(if fixed { &keys[1..] } else { &keys });
            }
            PromptInput::Choosing => {
                for (name, value) in &self.facts {
                    facts.extend(page.rows(Some(Span::styled(*name, c.dim)), 10, value.clone()));
                }
                if !self.other_files.is_empty() {
                    let text =
                        crate::approvals::other_files(&self.other_files, width.saturating_sub(10));
                    let safe = crate::delegation::shown_text(&text, app.scanner.as_deref());
                    facts.extend(page.rows(
                        Some(Span::styled("Also", c.dim)),
                        10,
                        Line::from(safe),
                    ));
                }
                for answer in &self.answers {
                    let text = if answer.key == "n"
                        && let Some((before, after)) = answer.text.split_once(" Esc ")
                    {
                        Line::from(vec![
                            Span::raw(format!("{before} ")),
                            page.key("Esc"),
                            Span::raw(format!(" {after}")),
                        ])
                    } else {
                        Line::from(Span::raw(answer.text.clone()))
                    };
                    answers.extend(page.rows(Some(page.key(answer.key)), 7, text));
                }
            }
        }

        Sections {
            page,
            title,
            command,
            facts,
            notice_rows,
            answers,
            caret,
            selection,
        }
    }
}

impl Sections<'_> {
    fn height(&self) -> usize {
        self.title.len() + self.command.len() + self.facts.len() + self.answers.len()
    }

    fn spaced_height(&self) -> usize {
        self.height()
            + usize::from(!self.command.is_empty())
            + usize::from(!self.facts.is_empty())
            + usize::from(!self.answers.is_empty())
    }

    fn pack(&mut self, choices: &[Choice]) {
        if self.selection.is_none()
            && self.caret.is_none()
            && let Some(packed) = self.page.packed(choices)
            && packed.len() < self.answers.len()
        {
            self.answers = packed;
        }
    }

    /// The full question is above. Keep the pointer and answer controls
    /// ahead of the heading and the first line of the command. A field or
    /// selected scope must stay visible even when there is only one row.
    fn compact(&mut self, choices: &[Choice], room: usize) {
        let page = &self.page;
        let width = usize::from(page.width);
        let keep = room.saturating_sub(1);
        // The full card preserves indentation. Its one-row reminder starts
        // where there is command text beyond the bar.
        self.command.retain(|row| {
            row.spans
                .iter()
                .skip(1)
                .any(|s| !s.content.trim().is_empty())
        });
        if self.caret.is_some() || self.selection.is_some() {
            if self.facts.len() > keep {
                if let Some(selection) = &self.selection {
                    let notice = self.notice_rows.min(keep.saturating_sub(selection.len()));
                    self.facts.truncate(selection.end);
                    self.facts.drain(notice..selection.start);
                    self.selection = Some(notice..self.facts.len());
                    self.facts.truncate(keep.max(1));
                } else {
                    // Keep the beginning of a rejection notice and its
                    // last row, the field. The whole notice is above.
                    self.facts
                        .drain(keep.saturating_sub(1)..self.facts.len() - 1);
                }
            }
            self.answers.truncate(keep.saturating_sub(self.facts.len()));
        } else {
            let subject = (self.title.len() + self.command.len()).min(2);
            if self.answers.len() > keep.saturating_sub(subject + usize::from(self.notice_rows > 0))
            {
                self.answers.clear();
                if keep > 0 {
                    self.answers.push(page.keys(choices));
                }
            }
            self.facts.truncate(
                self.notice_rows
                    .min(keep.saturating_sub(self.answers.len())),
            );
        }
        let controls = self.facts.len() + self.answers.len();
        let subject = room.saturating_sub(controls + 1);
        // The file path is part of the title and can start on its next row.
        self.title.truncate(if self.command.is_empty() {
            subject
        } else {
            subject.min(1)
        });
        self.command.truncate(usize::from(subject >= 2));
        if controls < room {
            let pointer = ["(shown in full above)", "(see above)", "above", "↑"]
                .into_iter()
                .find(|s| 2 + cells(s) <= width)
                .unwrap_or("↑");
            self.command
                .extend(page.rows(None, 2, Line::styled(pointer, page.c.muted())));
        }
        if room == 0 {
            self.facts.clear();
            self.caret = None;
        }
    }

    fn join(self, outside: usize, inside: bool, fits: bool) -> Layout {
        let scope_clipped = self.selection.is_some_and(|s| s.end > self.facts.len());
        let Self {
            page,
            title,
            command,
            facts,
            answers,
            caret,
            ..
        } = self;
        let mut lines = Vec::new();
        if outside > 0 {
            lines.push(Line::default());
        }
        lines.extend(title);
        let mut append = |rows: Rows| {
            if inside && !rows.is_empty() {
                lines.push(page.bar());
            }
            lines.extend(rows);
            lines.len()
        };
        append(command);
        let end = append(facts);
        let cursor = caret.map(|x| (x, end.saturating_sub(1) as u16));
        append(answers);
        if outside == 2 {
            lines.push(Line::default());
        }
        Layout {
            lines,
            cursor,
            fits,
            scope_clipped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PromptInput;
    use crate::editor::Editor;
    use crate::tests::{app, env};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Stylize};

    fn question() -> Card {
        Card {
            title: "The lead wants to run a command".into(),
            command: vec![
                Line::from(vec!["git push origin retry-backoff".underlined(), " &&".into()]),
                Line::from("./deploy.sh --env staging --region eu-west-1 --wait"),
            ],
            facts: vec![
                ("Why", Line::from(vec![
                    "git push".bold().underlined(),
                    " always asks first. It sends your commits to a remote.".into(),
                ])),
                ("Folder", Line::from("~/src/orbit")),
            ],
            answers: [
                ("y", "Yes, run the whole line once", "yes, once"),
                ("a", "Yes, and stop asking about this ./deploy.sh command this session. git push still asks.", "yes, and allow this ./deploy.sh all session"),
                ("n", "No", "no"),
                ("Tab", "No, and say why", "no, and why"),
            ].into_iter().map(|(key, text, packed)| Choice { key, text: text.into(), packed: packed.into() }).collect(),
            ..Card::default()
        }
    }

    #[test]
    fn a_command_ending_in_a_wide_grapheme_run_keeps_its_last_letter() {
        use ratatui::widgets::{Paragraph, Widget};

        let (a, _rx) = app(&env());
        let mut card = question();
        let command = "git push origin ｶﾞabcdefghijklmnopqZ";
        card.command = vec![Line::from(command.bold().underlined())];
        let layout = card.layout(&a, 40, 24);
        assert!(layout.fits);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 24));
        Paragraph::new(layout.lines).render(buf.area, &mut buf);
        let drawn = crate::tests::rows(&buf);
        let parts: Vec<_> = drawn[3..]
            .iter()
            .map_while(|s| s.strip_prefix("▌   "))
            .collect();
        assert_eq!(
            parts.join(" "),
            "git push origin ｶﾞ  abcdefghijklmnopqZ",
            "{drawn:?}"
        );
        let z = buf.content().iter().find(|c| c.symbol() == "Z").unwrap();
        assert!(z.modifier.contains(Modifier::BOLD | Modifier::UNDERLINED));
    }

    #[test]
    fn card_titles_facts_packed_answers_and_scope_names_use_drawn_cells() {
        let page = Page {
            width: 20,
            c: Palette::default(),
            scanner: None,
        };
        let cells = |line: &Line<'_>| {
            line.spans
                .iter()
                .map(|s| crate::words::width(&s.content))
                .sum::<usize>()
        };
        let title = page.title("aｶﾞ", Some((1, 2)));
        assert_eq!(cells(&title[0]), 20);
        assert!(title[0].to_string().ends_with("1 of 2"));
        let mut c = question();
        c.answers[0].packed = "ｶﾞabcdefghijklmn".into();
        assert!(page.packed(&c.answers[..1]).is_none());
        assert!(cells(&page.keys(&c.answers)) <= 20);
        let (mut a, _rx) = app(&env());
        let text = "ｶﾞabcdefghZ";
        c.facts.push(("From", Line::from(text)));
        c.answers[0].text = text.repeat(4);
        c.scopes = Some((text.repeat(2), "other".into()));
        for prompt in [
            PromptInput::Choosing,
            PromptInput::Lasting { session: false },
        ] {
            a.prompt = prompt;
            for width in 4..=30 {
                for line in c.layout(&a, width, usize::MAX).lines {
                    assert!(cells(&line) <= usize::from(width), "width {width}: {line}");
                }
            }
        }
    }

    #[test]
    fn the_refusal_label_leaves_room_for_a_wide_character_and_its_cursor() {
        let (mut a, _rx) = app(&env());
        let mut editor = Editor::default();
        editor.set("語");
        a.prompt = PromptInput::Comment(editor);
        for width in 5..=18 {
            let layout = question().layout(&a, width, 40);
            let (x, y) = layout.cursor.unwrap();
            let field = layout.lines[usize::from(y)].to_string();
            assert!(field.ends_with('語'), "{width}: {field}");
            assert_eq!(usize::from(x), crate::words::width(&field));
            assert!(x < width);
            assert_eq!(field.contains("No, because:"), width >= 18);
        }
    }

    #[test]
    fn the_refusal_cursor_scrolls_whole_graphemes_by_drawn_cells() {
        let page = Page {
            width: 18,
            c: Palette::default(),
            scanner: None,
        };
        let mut editor = Editor::default();
        editor.set("Xｶﾞ");
        let (field, x) = page.comment(&editor);
        assert!(field.to_string().ends_with("ｶﾞ"));
        assert_eq!(usize::from(x), crate::words::width(&field.to_string()));
        assert!(x < page.width);
    }

    #[test]
    fn a_long_notice_keeps_its_first_words_beside_each_kind_of_control() {
        let (mut a, _rx) = app(&env());
        a.notice = Some(format!("not sent: {}", "message ".repeat(30)));
        let mut card = question();
        card.scopes = Some(("in t1 only".into(), "everywhere in this session".into()));
        for (view, active) in [
            (PromptInput::Choosing, "▌ y"),
            (PromptInput::Comment(Editor::default()), "No, because:"),
            (PromptInput::Lasting { session: false }, "❯ in t1 only"),
        ] {
            a.prompt = view;
            let layout = card.layout(&a, 20, 4);
            assert!(!layout.fits);
            assert!(layout.lines.len() <= 4);
            let text = layout
                .lines
                .into_iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("not sent:") && text.contains(active),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_compact_rejected_comment_keeps_its_first_words_and_writes_the_full_reason_once() {
        use crate::tests::{chat_sized, launch};
        use crossterm::event::{Event, KeyCode};
        use std::sync::Arc;
        let e = env();
        let secret = ["fake-known-", "value-3b9f01aa"].concat();
        let scanner = Arc::new(fusor_secrets::Scanner::new(
            fusor_secrets::KnownSecrets::from_env(
                &std::collections::BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
                &[],
            ),
        ));
        let l = launch(
            &e,
            Arc::new(fusor_agent::FakeProvider::default()),
            Some(scanner),
        );
        let mut c = chat_sized(l, 20, 6);
        let (tx, mut answer) = tokio::sync::oneshot::channel();
        c.app.on_request(
            fusor_agent::ApprovalRequest {
                tool: "Bash".into(),
                input: serde_json::json!({"command":"make"}),
                cwd: "/repo".into(),
                reason: "check".into(),
                details: Default::default(),
                asker: fusor_agent::Asker::Lead,
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        c.draw().unwrap();
        assert!(c.live_region().contains("above"));
        c.app.pause();
        c.on_event(Event::Key(KeyCode::Tab.into()));
        c.draw().unwrap();
        c.on_event(Event::Paste(secret.clone()));
        c.on_event(Event::Key(KeyCode::Enter.into()));
        c.draw().unwrap();
        c.draw().unwrap();
        assert!(answer.try_recv().is_err());
        let live = c.live_region();
        let history = c.committed().join("\n");
        assert!(live.contains("not sent: it holds"), "{live}\n{history}");
        let joined = history
            .replace('▌', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let expected = "not sent: it holds the value of MY_SECRET_TOKEN, a secret; remove the value and send it again";
        assert_eq!(joined.matches(expected).count(), 1, "{history}");
        assert_eq!(history.matches("MY_SECRET_TOKEN").count(), 1, "{history}");
        assert!(!history.contains(&secret));
        c.on_event(Event::Key(KeyCode::Esc.into()));
        c.draw().unwrap();
        c.on_event(Event::Key(KeyCode::Esc.into()));
        c.quit().await;
    }

    #[test]
    fn the_bar_marks_every_inner_row_and_the_values_keep_their_columns() {
        let (mut a, _rx) = app(&env());
        for colour in [true, false] {
            a.set_colours(colour, true, false);
            let c = a.palette();
            for width in [100, 60] {
                let full = question().full(&a, width);
                let n = if width == 100 { 14 } else { 16 };
                assert_eq!(full.len(), n);
                assert!(full[0].spans.is_empty() && full[n - 1].spans.is_empty());
                let mut buf = Buffer::empty(Rect::new(0, 0, width, n as u16));
                crate::render::draw_lines(&full, &mut buf);
                let rows = crate::tests::rows(&buf);
                for y in 1..n as u16 - 1 {
                    assert_eq!(buf[(0, y)].symbol(), "▌");
                    assert_eq!(buf[(0, y)].fg, c.need.fg.unwrap_or(Color::Reset));
                }
                assert_eq!(rows[1], "▌ The lead wants to run a command");
                assert_eq!(rows[2], "▌");
                assert_eq!(rows[3], "▌   git push origin retry-backoff &&");
                assert_eq!(buf[(2, 1)].fg, c.need.fg.unwrap_or(Color::Reset));
                assert!(buf[(2, 1)].modifier.contains(Modifier::BOLD));
                for (x, y) in [(4, 3), (10, 6)] {
                    assert!(
                        buf[(x, y)]
                            .modifier
                            .contains(Modifier::BOLD | Modifier::UNDERLINED)
                    );
                }
                assert_eq!(buf[(34, 3)].modifier, Modifier::BOLD);
                for (x, y) in [(4, 3), (10, 6), (7, n as u16 - 3)] {
                    assert_eq!(buf[(x, y)].fg, Color::Reset);
                }
                assert_eq!(buf[(2, 6)].modifier, c.dim.add_modifier);
                assert_eq!(rows[n - 3], "▌ n    No");
                assert_eq!(rows[n - 2], "▌ Tab  No, and say why");
                let tab = &buf[(2, n as u16 - 2)];
                assert_eq!(tab.fg, c.act.fg.unwrap_or(Color::Reset));
                assert!(tab.modifier.contains(Modifier::BOLD));
                if width == 60 {
                    assert_eq!(rows[7], "▌         to a remote.");
                    assert_eq!(rows[12], "▌      this session. git push still asks.");
                }
            }
        }
    }

    #[test]
    fn blanks_go_before_answers_pack_and_only_then_does_the_card_point_above() {
        let (a, _rx) = app(&env());
        let card = question();
        for (width, full, packed) in [(100, 14, 6), (60, 16, 9)] {
            assert_eq!(card.layout(&a, width, usize::MAX).lines.len(), full);
            assert_eq!(card.packed(&a, width), packed);
            let outside = card.layout(&a, width, full - 2);
            assert_eq!(outside.lines.len(), full - 2);
            assert_eq!(outside.lines[1].to_string(), "▌");
            let inside = card.layout(&a, width, full - 5);
            assert_eq!(inside.lines.len(), full - 5);
            assert!(inside.lines[1].to_string().contains("git push origin"));
            let short = card.layout(&a, width, packed);
            assert!(short.fits);
            let rows = short.lines.iter().map(Line::to_string).collect::<Vec<_>>();
            if width == 100 {
                assert_eq!(
                    rows[5],
                    "▌ y yes, once · a yes, and allow this ./deploy.sh all session · n no · Tab no, and why"
                );
            } else {
                assert_eq!(
                    &rows[6..],
                    [
                        "▌ y yes, once",
                        "▌ a yes, and allow this ./deploy.sh all session · n no",
                        "▌ Tab no, and why"
                    ]
                );
            }
            let compact = card.layout(&a, width, packed - 1);
            assert!(!compact.fits);
            assert!(
                compact
                    .lines
                    .iter()
                    .any(|l| l.to_string().contains("shown in full above"))
            );
        }
    }

    #[test]
    fn subviews_keep_the_subject_and_hide_the_facts_and_answers() {
        let (mut a, _rx) = app(&env());
        let mut card = question();
        card.scopes = Some(("in t1 only".into(), "everywhere in this session".into()));
        a.prompt = PromptInput::Lasting { session: false };
        let scope = card.layout(&a, 60, 20);
        let rows = scope.lines.iter().map(Line::to_string).collect::<Vec<_>>();
        assert_eq!(
            &rows[6..11],
            [
                "▌ Stop asking about this command",
                "▌ ❯ in t1 only",
                "▌   everywhere in this session",
                "▌",
                "▌ Tab switches · Enter says yes · Esc goes back",
            ]
        );
        a.prompt = PromptInput::Lasting { session: true };
        assert_eq!(
            card.layout(&a, 60, 20).lines[8].to_string(),
            "▌ ❯ everywhere in this session"
        );
        let mut edit = Editor::default();
        edit.set("use ./check.sh lint");
        a.prompt = PromptInput::Comment(edit);
        let comment = card.layout(&a, 60, 20);
        assert_eq!(comment.cursor, Some((34, 6)));
        assert_eq!(
            comment.lines[6].to_string(),
            "▌ No, because: use ./check.sh lint"
        );
        assert_eq!(
            comment.lines[8].to_string(),
            "▌ Enter sends it · Esc goes back"
        );
        for layout in [scope, comment] {
            let rows = layout
                .lines
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(rows.contains("git push origin"));
            assert!(!rows.contains("Folder") && !rows.contains("Yes,"));
        }
        let full = card.full(&a, 60);
        assert!(full.iter().any(|l| l.to_string().contains("Folder")));
        assert!(!full.iter().any(|l| l.to_string().contains("./check.sh")));
    }

    #[test]
    fn wide_and_untrusted_text_stays_inside_the_bar_at_every_size() {
        let (mut a, _rx) = app(&env());
        let mut card = question();
        card.title = "hostile\n\x1b[2J\u{202e}title".into();
        assert_eq!(card.full(&a, 80)[1].to_string(), "▌ hostile??[2J?title");
        card.command.push("日本語\r\x1b[31m".into());
        card.facts.push(("From", "a\u{2066}b".into()));
        a.notice = Some("not sent: \x1b[0m".into());
        for width in 4..=60 {
            let full = card.full(&a, width);
            let rows = full
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
                .join("");
            assert!(!rows.contains(['\x1b', '\r', '\u{202e}', '\u{2066}']));
            assert!(rows.contains('語') && rows.contains('本'));
            for room in [1, 2, 5, 9, 14, 20] {
                let layout = card.layout(&a, width, room);
                assert!(layout.lines.len() <= room, "width {width}, room {room}");
                for line in full.iter().chain(&layout.lines) {
                    assert!(line.width() <= usize::from(width), "width {width}: {line}");
                }
            }
        }
    }
    #[test]
    fn too_little_room_never_leaves_only_the_other_scope_in_view() {
        let (mut a, _rx) = app(&env());
        let mut card = question();
        card.scopes = Some(("in t1 only".into(), "everywhere in this session".into()));
        for (session, scope) in [(false, "in t1 only"), (true, "everywhere in this session")] {
            a.prompt = PromptInput::Lasting { session };
            for room in 1..=6 {
                let view = card.layout(&a, 60, room);
                assert!(!view.fits);
                assert!(
                    view.lines
                        .iter()
                        .any(|l| l.to_string() == format!("▌ ❯ {scope}"))
                );
                if room > 1 {
                    assert!(
                        view.lines
                            .iter()
                            .any(|l| l.to_string().contains("shown in full above"))
                    );
                }
            }
        }
    }
    #[test]
    fn a_compact_card_shows_the_first_word_past_blank_command_rows() {
        let (a, _rx) = app(&env());
        let mut card = question();
        for prefix in [vec![], vec![Line::default(), Line::raw("   ")]] {
            card.command = prefix;
            card.command
                .push(Line::raw(format!("{}make lint", " ".repeat(36))));
            let layout = card.layout(&a, 40, 4);
            assert!(!layout.fits);
            assert_eq!(layout.lines[1].to_string(), "▌   make lint");
            let full = card.full(&a, 40);
            assert!(full[3].to_string().trim_end() == "▌");
        }
    }

    #[test]
    fn the_refusal_cursor_moves_between_the_halfwidth_letter_and_its_mark() {
        let page = Page {
            width: 40,
            c: Palette::default(),
            scanner: None,
        };
        let mut editor = Editor::default();
        editor.set("ｶﾞ");
        for prefix in ["ｶﾞ", "ｶ", ""] {
            let (line, x) = page.comment(&editor);
            assert_eq!(line.to_string(), "▌ No, because: ｶﾞ");
            assert_eq!(usize::from(x), cells("▌ No, because: ") + cells(prefix));
            editor.left();
        }
    }

    #[test]
    fn compact_saves_a_row_for_the_command_and_never_shortens_a_lasting_yes_to_once() {
        let (a, _rx) = app(&env());
        let mut card = question();
        card.title = "The sidekick on t1 wants to run a command".into();
        card.command = vec![Line::from("make lint")];
        card.answers[1].packed = "yes, choose where".into();
        for width in [27, 30, 40] {
            let layout = card.layout(&a, width, 4);
            let rows = layout.lines.iter().map(Line::to_string).collect::<Vec<_>>();
            assert!(!layout.fits);
            assert!(rows[0].starts_with("▌ The sidekick on t1"));
            assert_eq!(rows[1], "▌   make lint");
            assert_eq!(rows[2], "▌ (shown in full above)");
            assert!(
                rows[3].starts_with("▌ y yes, once")
                    && rows[3].contains("n no")
                    && rows[3].ends_with("Tab"),
                "{rows:?}"
            );
            assert!(
                layout
                    .lines
                    .iter()
                    .all(|row| row.width() <= usize::from(width))
            );
        }
        card.answers[0].packed = "yes, until that file changes".into();
        let layout = card.layout(&a, 30, 4);
        assert!(!layout.lines[3].to_string().contains("once"));
    }
    #[test]
    fn partial_and_joined_scopes_stay_explicit_even_when_moved_above() {
        let (mut a, _rx) = app(&env());
        a.prompt = PromptInput::Lasting { session: false };
        let mut card = question();
        card.scopes = Some((
            "in t1, t2 and for the lead all session".into(),
            "everywhere in this session".into(),
        ));
        card.scope_title = Some("Stop asking about this ./deploy.sh command".into());
        for lines in [card.full(&a, 80), card.layout(&a, 80, 40).lines] {
            let text = lines
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("Stop asking about this ./deploy.sh command"),
                "{text}"
            );
            assert!(
                text.contains("in t1, t2 and for the lead all session"),
                "{text}"
            );
            assert!(text.contains("everywhere in this session"), "{text}");
        }
    }
    #[test]
    fn only_a_question_with_more_waiting_has_a_count() {
        let page = Page {
            width: 60,
            c: Palette::default(),
            scanner: None,
        };
        let numbered = page.title("Ask", Some((2, 3)));
        assert_eq!(numbered[0].width(), 60);
        assert!(numbered[0].to_string().ends_with("2 of 3"));
        let narrow = Page { width: 40, ..page };
        let wrapped = narrow.title("The sidekick on t1 wants to run a command", Some((1, 2)));
        assert_eq!(wrapped[0].width(), 40);
        assert!(wrapped[0].to_string().ends_with("1 of 2"));
        assert!(wrapped.last().unwrap().to_string().ends_with("command"));
        for position in [Some((1, 1)), Some((3, 3))] {
            assert_eq!(page.title("Ask", position)[0].to_string(), "▌ Ask");
        }
    }

    #[test]
    fn a_short_edit_card_keeps_the_start_of_a_path_on_the_next_row() {
        let (a, _rx) = app(&env());
        let mut card = question();
        card.command.clear();
        card.title = "The lead wants to change /project/long/folder/and/long/name".into();
        let compact = card.layout(&a, 30, 4);
        assert!(!compact.fits);
        assert_eq!(compact.lines[0].to_string(), "▌ The lead wants to change");
        assert!(compact.lines[1].to_string().starts_with("▌ /project/"));
        assert_eq!(compact.lines[2].to_string(), "▌ (shown in full above)");
    }
}
