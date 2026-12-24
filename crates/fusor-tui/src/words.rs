//! Where text breaks into rows: between words, and inside one only when it is too long.

use std::ops::Range;

use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;

/// The cells Ratatui draws, one grapheme at a time. A whole string can
/// measure differently, for example when neighbouring letters join.
pub fn width(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|g| usize::from(g.symbol.cell_width()))
        .sum()
}

/// `text` as it is drawn: a tab is four spaces and other control characters are dropped.
pub fn drawn(text: &str) -> impl Iterator<Item = char> {
    text.chars()
        .flat_map(|c| {
            let (c, n) = if c == '\t' { (' ', 4) } else { (c, 1) };
            std::iter::repeat_n(c, n)
        })
        .filter(|c| !c.is_control())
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
        for (i, c) in text.iter().enumerate().skip(start) {
            let w = c.width().unwrap_or(0);
            let before = (i > start).then(|| text[i - 1]);
            if used > least
                && *c != ' '
                && before.is_some_and(|b| b == ' ' || (w == 2 && b.width() == Some(2)))
            {
                next = Some(i);
            }
            // Spaces may run past the edge: none is drawn where the row breaks.
            if used + w > room && *c != ' ' && i > start {
                over = i;
                break;
            }
            used += w;
        }
        if over == text.len() {
            // Spaces past the edge at the end are not drawn either.
            while used > room && text[over - 1] == ' ' && over > start + 1 {
                over -= 1;
                used -= 1;
            }
            out.push(start..over);
            break;
        }
        let next = next.unwrap_or_else(|| cut(text, start, room));
        let spaces = text[start..next]
            .iter()
            .rev()
            .take_while(|c| **c == ' ')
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

/// Where a word too long for the row that starts at `start` is cut.
fn cut(text: &[char], start: usize, room: usize) -> usize {
    let mut used = 0;
    for (i, c) in text.iter().enumerate().skip(start) {
        used += c.width().unwrap_or(0);
        if used > room && i > start {
            return i;
        }
    }
    text.len()
}

fn columns(text: &[char]) -> usize {
    text.iter().map(|c| c.width().unwrap_or(0)).sum()
}
