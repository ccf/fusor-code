//! Where text breaks into rows: between words, and inside one only when it is too long.

use std::ops::Range;

use fusor_secrets::Scanner;
use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// The cells Ratatui draws, one grapheme at a time. A whole string can
/// measure differently, for example when neighbouring letters join.
pub fn width(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|g| usize::from(g.symbol.cell_width()))
        .sum()
}

/// A line is drawn as the separate graphemes of its styled spans.
pub fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| width(&s.content)).sum()
}

/// Break a pre-sanitized line at word boundaries, preserving whole
/// graphemes, their styles and even an empty row.
pub fn wrap_line(line: &Line<'_>, width: u16) -> Vec<Line<'static>> {
    wrap_styled(line, width, None, false)
}

/// Keep a report's continuation lines under its value.
pub fn wrap_indented(line: &Line<'_>, width: u16, lead: usize) -> Vec<Line<'static>> {
    wrap_styled(line, width, Some(lead), false)
}

/// Preserve every space in a literal and never insert any at a wrap.
pub fn wrap_code(line: &Line<'_>, width: u16) -> Vec<Line<'static>> {
    wrap_styled(line, width, None, true)
}

fn wrap_styled(
    line: &Line<'_>,
    width: u16,
    indent: Option<usize>,
    code: bool,
) -> Vec<Line<'static>> {
    let lead = indent.unwrap_or_default();
    let glyphs: Vec<_> = line.styled_graphemes(Style::new()).collect();
    let ranges = break_rows(&glyphs, usize::from(width), lead, code, |g| {
        (
            g.symbol == " ",
            usize::from(g.symbol.cell_width()),
            !code && indent.is_some() && g.symbol == "$",
        )
    });
    if ranges.is_empty() {
        return vec![Line::default()];
    }
    ranges
        .into_iter()
        .map(|range| {
            let mut row = Line::default();
            if range.start != 0 && lead > 0 {
                row.push_span(" ".repeat(hang(lead, usize::from(width))));
            }
            for run in glyphs[range].chunk_by(|a, b| a.style == b.style) {
                let text: String = run.iter().map(|g| g.symbol).collect();
                row.push_span(Span::styled(text, run[0].style));
            }
            row
        })
        .collect()
}

/// `text` as it is drawn: a tab is four spaces and other control characters are dropped.
pub fn drawn(text: &str) -> impl Iterator<Item = char> {
    expanded_tabs(text).filter(|c| !c.is_control())
}

pub(crate) fn drawn_line(mut line: Line<'static>) -> Line<'static> {
    for span in &mut line.spans {
        if span.content.contains(char::is_control) {
            span.content = drawn(&span.content).collect::<String>().into();
        }
    }
    line
}

/// The terminal joins adjacent spans and expands tabs before display. Never
/// let styling or dropping a control character split a match for the scanner.
pub(crate) fn redact_line(line: Line<'static>, scanner: &Scanner) -> Line<'static> {
    let line = drawn_line(line);
    let redacted = scanner.redact(&line.to_string());
    if redacted.hits.is_empty() {
        line
    } else {
        Line::raw(redacted.text)
    }
}

/// Scan joined fields before clipping, then check the exact cells left by
/// shortening. A redaction can itself be wider than the original field.
pub(crate) fn menu_line(
    line: Line<'static>,
    width: usize,
    scanner: Option<&Scanner>,
) -> Line<'static> {
    use crate::models::fit;
    let scanner = scanner.cloned().unwrap_or_else(Scanner::empty);
    let line = redact_line(line, &scanner);
    if line_width(&line) <= width {
        return line;
    }
    fit(redact_line(fit(line, width), &scanner), width)
}

/// Keep the positions of keys, the cursor and the other columns intact
/// when a match crosses styled spans or includes a changing mark.
pub(crate) fn mask_line(line: &mut Line<'_>, scanner: &Scanner) {
    let hits = scanner.scan(&line.to_string());
    if hits.is_empty() {
        return;
    }
    let mut offset = 0;
    for span in &mut line.spans {
        let mut text = String::new();
        for glyph in span.styled_graphemes(Style::new()) {
            let end = offset + glyph.symbol.len();
            if hits.iter().any(|h| h.start < end && offset < h.end) {
                text.extend(std::iter::repeat_n(
                    '*',
                    usize::from(glyph.symbol.cell_width()),
                ));
            } else {
                text.push_str(glyph.symbol);
            }
            offset = end;
        }
        span.content = text.into();
    }
}

fn expanded_tabs(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(|c| {
        let (c, n) = if c == '\t' { (' ', 4) } else { (c, 1) };
        std::iter::repeat_n(c, n)
    })
}

/// The same input can appear in several forms, each with its own spacing.
pub(crate) enum Typed {
    Command,
    Sent,
    Queued,
    Resume,
}

impl Typed {
    /// Changing whitespace can both break a match and create one. Scan before
    /// formatting and again on the exact text that will be drawn.
    pub(crate) fn show(self, text: &str, scanner: Option<&Scanner>) -> String {
        let scanner = scanner.cloned().unwrap_or_else(Scanner::empty);
        let typed = scanner.redact(text).text;
        let shown = match self {
            Self::Command => crate::shown_safely(&typed.replace(['\n', '\r', '\t'], " ")),
            Self::Sent => expanded_tabs(&typed)
                .filter(|c| *c == '\n' || !c.is_control())
                .collect(),
            Self::Queued => drawn(&typed.replace('\n', " ↵ ")).collect(),
            Self::Resume => {
                crate::shown_safely(&typed.split_whitespace().collect::<Vec<_>>().join(" "))
            }
        };
        if shown == text {
            return shown;
        }
        let redacted = scanner.redact(&shown).text;
        match self {
            Self::Command | Self::Resume => crate::shown_safely(&redacted),
            Self::Sent | Self::Queued => redacted,
        }
    }
}

/// The columns before the first word of `text`: its indent, and marks such as `●`, a bullet
/// or a number. Wrapped rows start under that word.
pub fn lead(text: &[char]) -> usize {
    let mut at = 0;
    let mut numbered = false;
    loop {
        at += text[at..].iter().take_while(|c| **c == ' ').count();
        let word = text[at..].iter().take_while(|c| **c != ' ').count();
        let end = at + word;
        let mark = match &text[at..end] {
            ['›' | '?' | '●' | '•' | '└' | '✓' | '✗' | '│' | '-' | '*' | '+'] => true,
            [digits @ .., '.' | ')'] if !numbered && (1..=9).contains(&digits.len()) => {
                numbered = digits.iter().all(char::is_ascii_digit);
                numbered
            }
            hashes => (1..=6).contains(&hashes.len()) && hashes.iter().all(|c| *c == '#'),
        };
        // A mark with nothing after it is the text.
        if !mark || end == text.len() {
            return columns(&text[..at]);
        }
        at = end;
    }
}

/// How far wrapped rows are indented for a `lead`: at most half of `width`, so that the
/// text keeps the other half.
pub fn hang(lead: usize, width: usize) -> usize {
    lead.min(width / 2)
}

/// The rows of `text` in `width` columns, as ranges of it, without the spaces where it
/// breaks. Rows after the first have [`hang`] fewer columns. The first row never ends
/// inside its `lead`, which would leave a mark alone on it.
pub fn rows(text: &[char], width: usize, lead: usize) -> Vec<Range<usize>> {
    break_rows(text, width, lead, false, |c| {
        (*c == ' ', c.width().unwrap_or(0), false)
    })
}

/// Each item supplies whether it is a space, its width and whether to
/// prefer breaking here to splitting a long word.
fn break_rows<T>(
    text: &[T],
    width: usize,
    lead: usize,
    keep_spaces: bool,
    measure: impl Fn(&T) -> (bool, usize, bool),
) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let room = if out.is_empty() {
            width
        } else {
            width - hang(lead, width)
        };
        let least = if out.is_empty() { lead } else { 0 };
        let mut used = 0;
        // Where the next row could start: after a space, or between two wide characters,
        // which are written without spaces.
        let mut next = None;
        let mut over = text.len();
        let mut cut = None;
        let mut previous = None;
        for (i, c) in text.iter().enumerate().skip(start) {
            let (space, w, fallback) = measure(c);
            if !keep_spaces
                && used > least
                && !space
                && previous.is_some_and(|(gap, cols)| gap || (w == 2 && cols == 2))
            {
                next = Some(i);
            }
            // On the narrowest reports the amount alone might fit but its
            // opening parenthesis might not. Prefer a normal word break.
            if fallback && used > least {
                cut.get_or_insert(i);
            }
            // Spaces may run past the edge: none is drawn where the row breaks.
            if used + w > room && i > start {
                cut.get_or_insert(i);
                if !space || keep_spaces {
                    over = i;
                    break;
                }
            }
            used += w;
            previous = Some((space, w));
        }
        if over == text.len() {
            // Spaces past the edge at the end are not drawn either.
            while used > room && over > start + 1 && measure(&text[over - 1]).0 {
                over -= 1;
                used -= 1;
            }
            out.push(start..over);
            break;
        }
        let next = next.or(cut).unwrap_or(over);
        if keep_spaces {
            out.push(start..next);
            start = next;
            continue;
        }
        let spaces = text[start..next]
            .iter()
            .rev()
            .take_while(|c| measure(c).0)
            .count();
        // A row of nothing but spaces keeps them.
        let end = if start + spaces == next {
            next
        } else {
            next - spaces
        };
        out.push(start..end);
        start = next;
    }
    out
}

fn columns(text: &[char]) -> usize {
    text.iter().map(|c| c.width().unwrap_or(0)).sum()
}
