//! The lead's answer as markdown, rendered line by line while it streams.
//!
//! Source lines arrive complete, and each becomes styled rows at once from what came before
//! it alone, so a row once committed never changes. The block structure (fences, headings,
//! lists, quotes, tables) is followed here line by line; the text within a line is parsed by
//! `pulldown-cmark`. A table is the one thing held back: its columns need every row, so it
//! stays in the live tail from its header until a blank line or the end of its block.
//!
//! Because a committed row never changes, markup that needs a later line is shown as written:
//! a setext heading (text underlined by `===` or `---` on the next line), and emphasis or a
//! link that spans lines.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highlight::Highlighter;
use crate::palette::Palette;
use crate::words;

/// Keep code distinct through wrapping, even blank lines and uncoloured code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerLine {
    pub line: Line<'static>,
    pub code: bool,
}

impl AnswerLine {
    fn prose(line: Line<'static>) -> Self {
        Self { line, code: false }
    }
}

/// One block of markdown being rendered as it streams.
#[derive(Debug, Default)]
pub struct Markdown {
    colours: Palette,
    /// The fenced code block the next line is in.
    fence: Option<Fence>,
    /// Content columns of the enclosing list items, outermost first.
    list: Vec<usize>,
    /// Lines held back: a line that may be a table's header, or a table's lines so far.
    held: Vec<String>,
    /// Whether the held lines are a table, its header and delimiter row seen.
    table: bool,
}

#[derive(Debug)]
struct Fence {
    ch: char,
    len: usize,
    /// Its language's highlighter, which follows the block line by line.
    hl: Highlighter,
}

impl Markdown {
    pub fn new(colours: Palette) -> Self {
        Self {
            colours,
            ..Self::default()
        }
    }

    /// A complete source line: the rows it commits, which may be none while a table is held,
    /// or several when it ends one.
    pub fn line(&mut self, src: &str) -> Vec<AnswerLine> {
        let src = src.strip_suffix('\r').unwrap_or(src);
        let mut out = Vec::new();
        let column = indentation(src);
        let literal = self.fence.is_none() && !src.trim().is_empty() && self.indented_code(column);
        if !self.held.is_empty() {
            let keep = if self.table {
                // A line that starts another block ends the table, pipe or not.
                src.contains('|') && kind(src) == Block::Paragraph && self.opening(src).is_none()
            } else {
                is_delimiter_row(src, cells(&self.held[0]).len())
            };
            if keep && !literal {
                self.held.push(src.to_owned());
                self.table = true;
                return out;
            }
            out.extend(self.flush());
        }
        if self.fence.is_none() && !src.trim().is_empty() {
            self.list.retain(|&level| level <= column);
            if !literal && let Block::Item { marker, indent, .. } = kind(src) {
                let gap = indentation(&src[indent.len() + marker.len()..]);
                self.list.push(column + marker.len() + gap.max(1));
            }
        }
        let closes = self.closes(src);
        if let Some(f) = &mut self.fence {
            if closes {
                self.fence = None;
            } else {
                out.push(code_line(Some(&mut f.hl), src, &self.colours));
            }
        } else if literal {
            out.push(code_line(None, src, &self.colours));
        } else if let Some((ch, len, lang)) = self.opening(src) {
            out.extend(self.marker_line(src));
            self.fence = Some(Fence {
                ch,
                len,
                hl: Highlighter::for_lang(lang, self.colours.code),
            });
        } else if src.contains('|') && kind(src) == Block::Paragraph {
            // It may be a table's header: the next line says.
            self.held.push(src.to_owned());
        } else {
            out.push(AnswerLine::prose(block_line(src, &self.colours)));
        }
        out
    }

    /// The block ended: what was held, rendered, and any fence left open closed.
    pub fn finish(&mut self) -> Vec<AnswerLine> {
        self.fence = None;
        self.list.clear();
        self.flush()
    }

    /// Starts again, dropping whatever block was open.
    pub fn reset(&mut self) {
        *self = Self::new(self.colours);
    }

    /// Whether lines are held back that the person has not seen committed.
    pub fn holding(&self) -> bool {
        !self.held.is_empty()
    }

    /// Four spaces beyond a list's content start code. Shallower indents
    /// still allow continuation text and nested list markers.
    fn indented_code(&self, column: usize) -> bool {
        let base = self.list.iter().rfind(|&&level| level <= column);
        column >= base.copied().unwrap_or(0) + 4
    }

    /// `src` without its indent, unless that makes it code.
    fn in_item<'a>(&self, src: &'a str) -> Option<&'a str> {
        (!self.indented_code(indentation(src))).then(|| src.trim_start_matches([' ', '\t']))
    }

    /// Where `src` can hold a fence: the text beside its list marker, or its own.
    fn fence_text<'a>(&self, src: &'a str) -> Option<&'a str> {
        match kind(src) {
            Block::Item { text, .. } => Some(text),
            _ => self.in_item(src),
        }
    }

    /// The list marker beside an opening fence, which keeps its row.
    fn marker_line(&self, src: &str) -> Option<AnswerLine> {
        let Block::Item { text, .. } = kind(src) else {
            return None;
        };
        let marker = &src[..src.len() - text.len()];
        Some(AnswerLine::prose(block_line(marker, &self.colours)))
    }

    /// The fence `src` opens: three or more backticks or tildes, then the language. Like
    /// its closing line, it may be up to three spaces beyond the enclosing list item's text.
    fn opening<'a>(&self, src: &'a str) -> Option<(char, usize, &'a str)> {
        let t = self.fence_text(src)?;
        let ch = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
        let len = t.chars().take_while(|c| *c == ch).count();
        let info = t[len..].trim();
        if len < 3 || (ch == '`' && info.contains('`')) {
            return None;
        }
        let lang = info.split_whitespace().next().unwrap_or("");
        Some((ch, len, lang))
    }

    fn closes(&self, src: &str) -> bool {
        self.fence.as_ref().is_some_and(|f| {
            self.in_item(src).is_some_and(|t| {
                let t = t.trim_end_matches([' ', '\t']);
                t.chars().count() >= f.len && t.chars().all(|c| c == f.ch)
            })
        })
    }

    /// Wait for a heading's first word, a definite opening fence, or literal text.
    fn pending_marker(&self, src: &str) -> bool {
        indented(src).is_some_and(|t| {
            let t = t.trim_end_matches([' ', '\t']);
            t.len() <= 6 && t.chars().all(|c| c == '#')
        }) || matches!(self.fence_text(src), Some("`" | "``" | "~" | "~~"))
            || self.opening(src).is_some()
    }

    /// What the live region shows: the held lines, then the unfinished `tail` as it would
    /// render now. Nothing changes; the rows commit when their lines are complete.
    pub fn preview(&self, tail: &str) -> Vec<AnswerLine> {
        let tail = tail.strip_suffix('\r').unwrap_or(tail);
        let mut out = self.held_lines();
        if tail.is_empty() {
            return out;
        }
        // A split delimiter must never put up a row that disappears when the
        // next chunk arrives. Literal lookalikes appear once disambiguated.
        if let Some(f) = &self.fence {
            let mark = self.in_item(tail);
            if !self.closes(tail) && !mark.is_some_and(|t| t.chars().all(|c| c == f.ch)) {
                out.push(code_line(Some(&mut f.hl.clone()), tail, &self.colours));
            }
        } else if !tail.trim().is_empty() && self.indented_code(indentation(tail)) {
            out.push(code_line(None, tail, &self.colours));
        } else if self.pending_marker(tail) {
            out.extend(self.marker_line(tail));
        } else {
            let line = if self.table && kind(tail) == Block::Paragraph && tail.contains('|') {
                Line::raw(tail.to_owned())
            } else {
                let preview = self
                    .colours
                    .code_background()
                    .and_then(|_| preview_code(tail));
                block_line(preview.as_deref().unwrap_or(tail), &self.colours)
            };
            out.push(AnswerLine::prose(line));
        }
        out
    }

    fn held_lines(&self) -> Vec<AnswerLine> {
        let lines = if self.table {
            table(&self.held, &self.colours)
        } else {
            self.held
                .iter()
                .map(|l| block_line(l, &self.colours))
                .collect()
        };
        lines.into_iter().map(AnswerLine::prose).collect()
    }

    fn flush(&mut self) -> Vec<AnswerLine> {
        let lines = self.held_lines();
        self.held.clear();
        self.table = false;
        lines
    }
}

fn indentation(src: &str) -> usize {
    words::drawn(src).take_while(|&c| c == ' ').count()
}

/// A literal code line, highlighted where a fence named the language.
fn code_line(hl: Option<&mut Highlighter>, src: &str, colours: &Palette) -> AnswerLine {
    let mut line = Line::default();
    let mut tint = Style::new();
    if let Some(bg) = colours.code_background() {
        tint = tint.bg(bg);
        line.push_span(Span::styled(" ", tint));
    }
    if let Some(hl) = hl {
        for (style, text) in hl.line(src) {
            line.push_span(Span::styled(text, style.patch(tint)));
        }
    } else {
        line.push_span(Span::styled(src.to_owned(), tint));
    }
    AnswerLine { line, code: true }
}

/// In a tinted sentence, preview an incomplete code span as code. This keeps
/// the same width when its closing backticks arrive. A completed source line
/// always goes through the unmodified parser, preserving unmatched backticks.
fn preview_code(src: &str) -> Option<String> {
    if !src.contains('`') {
        return None;
    }
    for (event, range) in Parser::new_ext(src, Options::ENABLE_STRIKETHROUGH).into_offset_iter() {
        // The parser emits unmatched delimiters as text, distinct from
        // complete code spans, escapes and character references.
        let ticks = &src[range.clone()];
        if matches!(event, Event::Text(_))
            && !ticks.is_empty()
            && ticks.bytes().all(|b| b == b'`')
            && !src[..range.start].ends_with('\\')
        {
            if range.end == src.len() {
                return Some(src[..range.start].to_owned());
            }
            let closing = src.len() - src.trim_end_matches('`').len();
            return (closing < ticks.len()).then(|| format!("{src}{}", &ticks[closing..]));
        }
    }
    None
}

/// `src` without its indent, if that is at most three spaces.
fn indented(src: &str) -> Option<&str> {
    let t = src.trim_start_matches(' ');
    (src.len() - t.len() <= 3).then_some(t)
}

#[derive(Debug, PartialEq, Eq)]
enum Block<'a> {
    Blank,
    Rule,
    Heading(&'a str),
    Quote {
        depth: usize,
        text: &'a str,
    },
    /// A list item: its indent, its marker (`-`, `*`, `+` or `1.`) and its text.
    Item {
        indent: &'a str,
        marker: &'a str,
        text: &'a str,
    },
    Paragraph,
}

fn kind(src: &str) -> Block<'_> {
    if src.trim().is_empty() {
        return Block::Blank;
    }
    if let Some(t) = indented(src) {
        let squeezed: String = t.chars().filter(|c| !c.is_whitespace()).collect();
        if squeezed.len() >= 3
            && ["-", "*", "_"]
                .iter()
                .any(|m| squeezed.chars().all(|c| m.starts_with(c)))
        {
            return Block::Rule;
        }
        let level = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&level) && t[level..].starts_with([' ', '\t']) {
            // A closing run of hashes needs its own space. Keep C#, escapes
            // and hashes in the heading text, including numbered headings.
            let body = t[level..].trim_end_matches([' ', '\t']);
            let before = body.trim_end_matches('#');
            let text = if before.ends_with([' ', '\t']) {
                before
            } else {
                body
            };
            return Block::Heading(text.trim_matches([' ', '\t']));
        }
        if t.starts_with('>') {
            let mut rest = t;
            let mut depth = 0;
            while let Some(r) = rest.strip_prefix('>') {
                depth += 1;
                rest = r.strip_prefix(' ').unwrap_or(r).trim_start_matches(' ');
            }
            return Block::Quote { depth, text: rest };
        }
    }
    let body = src.trim_start();
    let indent = &src[..src.len() - body.len()];
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let marker_len = if body.starts_with(['-', '*', '+']) {
        1
    } else if (1..=9).contains(&digits) && body[digits..].starts_with(['.', ')']) {
        digits + 1
    } else {
        0
    };
    if marker_len > 0 {
        let rest = &body[marker_len..];
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Block::Item {
                indent,
                marker: &body[..marker_len],
                text: rest.trim_start(),
            };
        }
    }
    Block::Paragraph
}

/// One line outside a fence and a table.
fn block_line(src: &str, c: &Palette) -> Line<'static> {
    match kind(src) {
        Block::Blank => Line::default(),
        Block::Rule => styled("─".repeat(24), c.muted()),
        Block::Heading(text) => {
            Line::from(inline(text, Style::new().add_modifier(Modifier::BOLD), c))
        }
        Block::Quote { depth, text } => {
            let mut spans = vec![Span::styled("│ ".repeat(depth), c.muted())];
            spans.extend(inline(text, Style::new().add_modifier(Modifier::ITALIC), c));
            Line::from(spans)
        }
        Block::Item {
            indent,
            marker,
            text,
        } => {
            let marker = if marker.len() == 1 {
                Span::styled("• ", c.muted())
            } else {
                Span::raw(format!("{marker} "))
            };
            let mut spans = vec![Span::raw(indent.to_owned()), marker];
            spans.extend(inline(text, Style::new(), c));
            Line::from(spans)
        }
        Block::Paragraph => {
            let body = src.trim_start();
            let mut spans = vec![Span::raw(src[..src.len() - body.len()].to_owned())];
            spans.extend(inline(body, Style::new(), c));
            Line::from(spans)
        }
    }
}

/// The text of one line with its emphasis and links styled and their markup dropped.
/// A link shows its target after it unless the text is the target.
fn inline(text: &str, base: Style, c: &Palette) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut styles = vec![base];
    // The open links' targets, each with the length of the text before it.
    let mut links: Vec<(String, usize)> = Vec::new();
    let mut shown = String::new();
    let top = |styles: &Vec<Style>| *styles.last().unwrap_or(&base);
    let escaped = escape_block_marker(text);
    for (ev, range) in Parser::new_ext(&escaped, Options::ENABLE_STRIKETHROUGH).into_offset_iter() {
        match ev {
            Event::Start(tag) => {
                let add = match tag {
                    Tag::Strong => Style::new().add_modifier(Modifier::BOLD),
                    Tag::Emphasis => Style::new().add_modifier(Modifier::ITALIC),
                    Tag::Strikethrough => Style::new().add_modifier(Modifier::CROSSED_OUT),
                    Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                        links.push((dest_url.into_string(), shown.len()));
                        c.act.add_modifier(Modifier::UNDERLINED)
                    }
                    _ => continue,
                };
                styles.push(top(&styles).patch(add));
            }
            Event::End(end) => match end {
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                    styles.pop();
                }
                TagEnd::Link | TagEnd::Image => {
                    styles.pop();
                    if let Some((url, from)) = links.pop()
                        && shown[from..].trim_matches('`') != url
                        && !url.is_empty()
                    {
                        push(
                            &mut spans,
                            &mut shown,
                            &format!(" ({url})"),
                            base.patch(c.muted()),
                        );
                    }
                }
                _ => {}
            },
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                push(&mut spans, &mut shown, &t, top(&styles));
            }
            Event::Code(t) => {
                if let Some(bg) = c.code_background() {
                    push(&mut spans, &mut shown, &t, top(&styles).bg(bg));
                } else {
                    // Keep the original delimiters and any padding that
                    // separates them from backticks inside the code.
                    push(&mut spans, &mut shown, &escaped[range], top(&styles));
                }
            }
            Event::SoftBreak | Event::HardBreak => push(&mut spans, &mut shown, " ", top(&styles)),
            _ => {}
        }
    }
    // Markup the parser keeps no text for, such as a link definition, is shown as written.
    if shown.trim().is_empty() && !text.trim().is_empty() {
        return vec![Span::styled(text.to_owned(), base)];
    }
    spans
}

/// `text` with a leading block marker (`#` to `######`, `>`, `-`, `+`, `*` or `1.`) escaped,
/// so the inline parser keeps it as text rather than starting a heading, quote or list and
/// dropping it.
fn escape_block_marker(text: &str) -> std::borrow::Cow<'_, str> {
    let ends = |rest: &str| rest.is_empty() || rest.starts_with([' ', '\t']);
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    let hashes = text.chars().take_while(|c| *c == '#').count();
    let at = if text.starts_with('>')
        || (text.starts_with(['-', '+', '*']) && ends(&text[1..]))
        || ((1..=6).contains(&hashes) && ends(&text[hashes..]))
    {
        Some(0)
    } else if (1..=9).contains(&digits)
        && text[digits..].starts_with(['.', ')'])
        && ends(&text[digits + 1..])
    {
        Some(digits)
    } else {
        None
    };
    match at {
        Some(i) => format!("{}\\{}", &text[..i], &text[i..]).into(),
        None => text.into(),
    }
}

/// One span of `text` in `style`, as a line.
fn styled(text: impl Into<String>, style: Style) -> Line<'static> {
    Line::from(Span::styled(text.into(), style))
}

fn push(spans: &mut Vec<Span<'static>>, shown: &mut String, t: &str, style: Style) {
    shown.push_str(t);
    spans.push(Span::styled(t.to_owned(), style));
}

/// The cells of a table row, without its outer pipes. A cell is split only at an unescaped
/// pipe, and an escaped one is shown without its backslash.
fn cells(src: &str) -> Vec<String> {
    let t = src.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let mut out = vec![String::new()];
    let mut chars = t.chars();
    while let Some(c) = chars.next() {
        let cell = out.last_mut().expect("never empty");
        match c {
            '\\' => match chars.next() {
                Some('|') => cell.push('|'),
                Some(next) => {
                    cell.push('\\');
                    cell.push(next);
                }
                None => cell.push('\\'),
            },
            '|' => out.push(String::new()),
            _ => cell.push(c),
        }
    }
    // The closing pipe leaves an empty last cell.
    if out.len() > 1 && t.ends_with('|') && out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out.iter().map(|c| c.trim().to_owned()).collect()
}

/// Whether `src` is a table's delimiter row for a header of `n` cells, such as `|---|:-:|`.
fn is_delimiter_row(src: &str, n: usize) -> bool {
    let c = cells(src);
    c.len() == n
        && c.iter().all(|cell| {
            let d = cell.trim_start_matches(':').trim_end_matches(':');
            !d.is_empty() && d.chars().all(|ch| ch == '-')
        })
}

/// A table's lines (header, delimiter row, then rows) as rows with their columns lined up;
/// a row's last cell is not padded.
fn table(lines: &[String], colours: &Palette) -> Vec<Line<'static>> {
    let rows: Vec<Vec<Vec<Span<'static>>>> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 1)
        .map(|(i, l)| {
            let base = if i == 0 {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            cells(l).iter().map(|c| inline(c, base, colours)).collect()
        })
        .collect();
    let width = |spans: &[Span<'_>]| {
        spans
            .iter()
            .map(|s| words::width(&words::drawn(&s.content).collect::<String>()))
            .sum::<usize>()
    };
    let ncols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..ncols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|s| width(s))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let sep = Span::styled(" │ ", colours.muted());
    let mut out = Vec::new();
    for (i, row) in rows.into_iter().enumerate() {
        let mut spans = Vec::new();
        let n = row.len();
        for (c, (cell, w)) in row.into_iter().zip(&widths).enumerate() {
            if c > 0 {
                spans.push(sep.clone());
            }
            let pad = w - width(&cell);
            spans.extend(cell);
            if c + 1 < n && pad > 0 {
                spans.push(Span::raw(" ".repeat(pad)));
            }
        }
        out.push(Line::from(spans));
        if i == 0 {
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            out.push(styled(rule.join("─┼─"), colours.muted()));
        }
    }
    out
}

/// Strip only the end of the last non-empty span, keeping spaces between styles.
pub fn trim_end(line: &mut Line<'_>) {
    while let Some(span) = line.spans.last_mut() {
        let bytes = span.content.trim_end().len();
        if bytes != 0 {
            if bytes < span.content.len() {
                span.content.to_mut().truncate(bytes);
            }
            break;
        }
        line.spans.pop();
    }
}

/// `line` broken between words into rows of at most `width` columns, each span keeping its
/// style; a tab is four spaces and other control characters are dropped. An empty line is
/// one empty row. The first row already includes its marker, `lead` columns wide with its
/// indent, and wrapped rows start after as many.
pub fn wrap_line(line: &Line<'_>, width: u16, lead: usize) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let (text, styles): (Vec<char>, Vec<Style>) = line
        .spans
        .iter()
        .flat_map(|span| {
            let style = line.style.patch(span.style);
            words::drawn(&span.content).map(move |c| (c, style))
        })
        .unzip();
    let mut out: Vec<Line<'static>> = Vec::new();
    for range in words::rows(&text, width, lead) {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let indent = words::hang(lead, width);
        if !out.is_empty() && indent > 0 {
            spans.push(Span::raw(" ".repeat(indent)));
        }
        let mut at = range.start;
        for run in styles[range.clone()].chunk_by(|a, b| a == b) {
            let piece: String = text[at..at + run.len()].iter().collect();
            spans.push(Span::styled(piece, run[0]));
            at += run.len();
        }
        let mut row = Line::from(spans);
        trim_end(&mut row);
        if !row.spans.is_empty() {
            out.push(row);
        }
    }
    if out.is_empty() {
        out.push(Line::default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Background;
    use ratatui::style::Color;

    fn dark() -> Markdown {
        Markdown::new(Palette::new(
            true,
            true,
            false,
            Default::default(),
            Color::Reset,
        ))
    }

    fn plain(l: &AnswerLine) -> String {
        l.line.to_string()
    }

    /// The span holding `text` in `l`, which must be there.
    fn span<'a>(l: &'a AnswerLine, text: &str) -> &'a Span<'a> {
        l.line
            .spans
            .iter()
            .find(|s| s.content.contains(text))
            .unwrap_or_else(|| panic!("no span with {text:?} in {l:?}"))
    }

    fn feed(md: &mut Markdown, src: &str) -> Vec<AnswerLine> {
        src.lines().flat_map(|l| md.line(l)).collect()
    }

    #[test]
    fn code_background_requires_true_colour_and_a_measured_background() {
        use Background::{Dark, Light, Unknown};
        for (enabled, rgb, background, tint) in [
            (true, true, Dark, Some(Color::Rgb(23, 29, 38))),
            (true, true, Light, Some(Color::Rgb(243, 245, 248))),
            (true, true, Unknown, None),
            (true, false, Light, None),
            (false, true, Dark, None),
        ] {
            let mut md = Markdown::new(Palette::new(enabled, rgb, false, background, Color::Reset));
            let inline = md.line("Use ``x`` and `` a`b ``.");
            let shown = if tint.is_some() {
                "Use x and a`b."
            } else {
                "Use ``x`` and `` a`b ``."
            };
            assert_eq!(plain(&inline[0]), shown);
            assert_eq!(span(&inline[0], "Use").style.bg, None);
            assert_eq!(span(&inline[0], "a`b").style.bg, tint);
            assert!(md.line("~~~rust").is_empty());
            let code = "    let 計 = \"**literal**\";  ";
            let live = md.preview(code);
            let done = md.line(code);
            assert_eq!(live, done);
            for row in [&live[0], &done[0]] {
                assert_eq!(
                    plain(row),
                    format!("{}{code}", if tint.is_some() { " " } else { "" })
                );
                assert!(row.code && row.line.spans.iter().all(|s| s.style.bg == tint));
            }
            assert!(md.line("~~~").is_empty());
        }
    }

    #[test]
    fn split_delimiters_never_preview_a_row_that_will_disappear() {
        let mut md = Markdown::default();
        for partial in ["#", "##", "## "] {
            assert!(md.preview(partial).is_empty(), "{partial:?}");
        }
        for partial in ["## Name", "## Name #", "## Name ##"] {
            assert_eq!(plain(&md.preview(partial)[0]), "Name");
        }
        assert_eq!(plain(&md.line("## Name ##")[0]), "Name");
        for partial in ["`", "``", "```", "````rust"] {
            assert!(md.preview(partial).is_empty(), "{partial:?}");
        }
        assert!(md.line("````rust").is_empty());
        for partial in ["`", "``", "```", "````", "   ````` "] {
            assert!(md.preview(partial).is_empty(), "{partial:?}");
        }
        for literal in ["```", "```` suffix", "    ````", "~~~", "# text"] {
            assert_eq!(plain(&md.line(literal)[0]), literal);
        }
        assert!(md.line("````").is_empty());
        assert_eq!(plain(&md.line("## End")[0]), "End");
    }

    #[test]
    fn a_heading_with_inline_code_keeps_its_width_as_it_closes() {
        let mut md = Markdown::new(Palette::new(
            true,
            true,
            false,
            Background::Dark,
            Color::Reset,
        ));
        let partial = md.preview("## Last `word");
        assert_eq!(partial, md.preview("## Last `word`"));
        assert_eq!(partial, md.line("## Last `word` ##"));
        assert_eq!(plain(&partial[0]), "Last word");
        assert_eq!(plain(&md.preview(r"A \``")[0]), "A ``");
        assert_eq!(plain(&md.line("A `literal")[0]), "A `literal");
    }

    #[test]
    fn indented_code_keeps_literal_markers_outside_and_inside_lists() {
        let colours = Palette::new(true, true, false, Background::Light, Color::Reset);
        let mut md = Markdown::new(colours);
        for src in [
            "    const s = `hello`;",
            "        **literal** | `x`",
            "    - `still code`",
            "\tconst label = `prefix`;",
        ] {
            let preview = md.preview(src);
            let rows = md.line(src);
            assert_eq!(preview, rows);
            assert_eq!(plain(&rows[0]), format!(" {src}"));
            assert!(rows[0].code);
        }

        let list = feed(&mut md, "- item\n    - `child`\n      continued `text`");
        assert_eq!(
            list.iter().map(plain).collect::<Vec<_>>(),
            ["• item", "    • child", "      continued text"]
        );
        let src = "          const s = `literal`;";
        let preview = md.preview(src);
        assert_eq!(preview, md.line(src));
        assert!(preview[0].code);
        assert_eq!(plain(&preview[0]), format!(" {src}"));
        let list = feed(&mut md, "-   item\n      - `child`");
        assert_eq!(plain(&list[1]), "      • child");
        assert!(md.line("            `literal`")[0].code);
        md.finish();
        assert!(md.line("    `literal`")[0].code);
    }

    #[test]
    fn nested_lists_and_tables_measure_the_visible_code() {
        let colours = Palette::new(true, true, false, Background::Light, Color::Reset);
        let mut md = Markdown::new(colours);
        let start = feed(
            &mut md,
            "1. item\n   - [`file`](https://x.dev)\n     * child",
        );
        assert_eq!(
            start.iter().map(plain).collect::<Vec<_>>(),
            ["1. item", "   • file (https://x.dev)", "     • child"]
        );
        assert_eq!(span(&start[1], "•").style, colours.muted());
        assert_eq!(span(&start[1], "file").style.bg, colours.code_background());
        assert!(feed(&mut md, "| key | value |\n|--|--|\n| `a\t界` | b |").is_empty());
        let table = md.finish();
        assert_eq!(plain(&table[0]), "key     │ value");
        let row = words::drawn(&plain(&table[2])).collect::<String>();
        assert_eq!(row, "a    界 │ b");
        assert_eq!(span(&table[2], "界").style.bg, colours.code_background());
    }

    #[test]
    fn only_heading_syntax_disappears() {
        let mut md = Markdown::default();
        let out = feed(
            &mut md,
            "## C#\n#\tHead\t###\n### A \\#\n    # literal\n##issue\n####### keep\n## 1. [docs](https://x.dev)",
        );
        assert_eq!(
            out.iter().map(plain).collect::<Vec<_>>(),
            [
                "C#",
                "Head",
                "A #",
                "    # literal",
                "##issue",
                "####### keep",
                "1. docs (https://x.dev)"
            ]
        );
        for i in [0, 1, 2, 6] {
            assert!(
                out[i]
                    .line
                    .spans
                    .iter()
                    .all(|s| s.style.add_modifier.contains(Modifier::BOLD)),
                "{:?}",
                out[i]
            );
        }
    }

    #[test]
    fn heading_and_list_render_styled() {
        let mut md = Markdown::default();
        let out = feed(
            &mut md,
            "# Plan\nSome **bold**, *soft* and `code`.\n- first [docs](https://x.dev)\n  2. nested\n> quoted",
        );
        let text: Vec<String> = out.iter().map(plain).collect();
        assert_eq!(
            text,
            [
                "Plan",
                "Some bold, soft and `code`.",
                "• first docs (https://x.dev)",
                "  2. nested",
                "│ quoted",
            ]
        );
        assert!(
            span(&out[0], "Plan")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(span(&out[0], "Plan").style.add_modifier, Modifier::BOLD);
        assert!(
            span(&out[1], "bold")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            span(&out[1], "soft")
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        // Code keeps its backticks, and neither it nor a list's marker takes a colour.
        assert_eq!(span(&out[1], "`code`").style.fg, None);
        assert!(
            span(&out[2], "docs")
                .style
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        assert_eq!(span(&out[3], "2.").style.fg, None);
        // A numbered heading, or a list marker inside a quote, keeps its marker.
        let out = feed(
            &mut md,
            "## 1. Overview\n### 2) Setup\n> - quoted item\n> 1. quoted step\n| a |\n|---|\n| 3. cell |\n",
        );
        let out = [out, md.finish()].concat();
        let text: Vec<String> = out.iter().map(plain).collect();
        assert_eq!(
            text[..4],
            [
                "1. Overview",
                "2) Setup",
                "│ - quoted item",
                "│ 1. quoted step"
            ]
        );
        assert!(text.iter().any(|t| t.contains("3. cell")), "{text:?}");
    }

    #[test]
    fn fenced_code_is_highlighted() {
        let mut md = dark();
        let out = feed(&mut md, "```rust\nlet **x** = 1;\n```\nafter *it*");
        let text: Vec<String> = out.iter().map(plain).collect();
        // The code is shown as written, markdown in it left alone, without fences.
        assert_eq!(text, ["let **x** = 1;", "after it"]);
        // Highlighted by its language, a block over two lines coloured across them.
        assert!(out[0].line.spans.len() > 1, "{:?}", out[0]);
        assert!(
            matches!(span(&out[0], "let").style.fg, Some(Color::Rgb(..))),
            "{:?}",
            out[0]
        );
        assert!(out[0].code && !out[1].code);
        assert!(
            span(&out[1], "it")
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        let mut md = dark();
        let comment = feed(&mut md, "```rust\n/* a\nb */ let x = 1;\n```");
        let fg = |l: usize, t: &str| span(&comment[l], t).style.fg;
        assert_eq!(fg(1, "b"), fg(0, "a"));
        assert_ne!(fg(1, "let"), fg(1, "b"));
        // A language it does not know, or none, is plain.
        let mut md = dark();
        let unknown = feed(&mut md, "```zzqq\nlet x\n```");
        assert_eq!(unknown[0].line.spans.len(), 1);
        assert_eq!(unknown[0].line.spans[0].style, Style::new());

        // Still streaming: inside an unclosed fence, the half-typed line is code too.
        let mut md = Markdown::default();
        assert_eq!(feed(&mut md, "```\nfn a() {").len(), 1);
        let live = md.preview("    *b");
        assert_eq!(plain(&live[0]), "    *b");
        assert_eq!(live[0].line.spans.len(), 1);
        // The block ends with the fence still open: what came is kept, and the next block
        // starts outside it.
        assert!(md.finish().is_empty());
        assert_eq!(plain(&feed(&mut md, "*x*")[0]), "x");
    }

    #[test]
    fn half_typed_table_is_held_back() {
        let mut md = Markdown::default();
        assert_eq!(plain(&feed(&mut md, "Results:")[0]), "Results:");
        // The header, its rule and a row commit nothing: the columns are not known yet.
        assert!(feed(&mut md, "| name | n |\n|---|--:|\n| alpha | 1 |").is_empty());
        assert!(md.holding());
        // The live tail shows the table so far, and the row being typed.
        let live: Vec<String> = md.preview("| be").iter().map(plain).collect();
        assert_eq!(live, ["name  │ n", "──────┼──", "alpha │ 1", "| be"]);
        // The blank line ends it: the whole table commits, its columns fitted to every row.
        let out = feed(&mut md, "| beta-long | 22 |\n\nnext");
        let text: Vec<String> = out.iter().map(plain).collect();
        assert_eq!(
            text,
            [
                "name      │ n",
                "──────────┼───",
                "alpha     │ 1",
                "beta-long │ 22",
                "",
                "next",
            ]
        );
        assert!(
            span(&out[0], "name")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(!md.holding());

        // A line with a pipe that turns out not to start a table is shown as written.
        let mut md = Markdown::default();
        assert!(feed(&mut md, "use a | b").is_empty());
        let text: Vec<String> = feed(&mut md, "here").iter().map(plain).collect();
        assert_eq!(text, ["use a | b", "here"]);

        // The block ending flushes a table cut off without a blank line.
        let mut md = Markdown::default();
        assert!(feed(&mut md, "a | b\n- | -\n1 | 2").is_empty());
        let text: Vec<String> = md.finish().iter().map(plain).collect();
        assert_eq!(text, ["a │ b", "──┼──", "1 │ 2"]);
    }

    /// An escaped pipe stays in its cell, shown without the escape.
    #[test]
    fn escaped_pipes_stay_in_their_cell() {
        let mut md = Markdown::default();
        assert!(
            feed(
                &mut md,
                "| op | means |\n|---|---|\n| `a \\| b` | either \\| or |"
            )
            .is_empty()
        );
        let text: Vec<String> = md.finish().iter().map(plain).collect();
        assert_eq!(
            text,
            [
                "op      │ means",
                "────────┼────────────",
                "`a | b` │ either | or"
            ]
        );
    }

    /// A line that starts a new block ends the table above it, though it has a pipe.
    #[test]
    fn a_new_block_ends_a_table() {
        let mut md = Markdown::default();
        let out = feed(
            &mut md,
            "| a | b |\n|---|---|\n| 1 | 2 |\n# Left | Right\n| c | d |\n|---|---|\n- one | two",
        );
        let text: Vec<String> = [out, md.finish()].concat().iter().map(plain).collect();
        assert_eq!(
            text,
            [
                "a │ b",
                "──┼──",
                "1 │ 2",
                "Left | Right",
                "c │ d",
                "──┼──",
                "• one | two"
            ]
        );
    }

    /// Hashes that would start a heading of any level stay in a cell or a heading's text.
    #[test]
    fn heading_marks_of_every_length_stay_as_text() {
        let mut md = Markdown::default();
        let out = feed(&mut md, "# ## title\n| h |\n|---|\n| ### cell |\n");
        let text: Vec<String> = [out, md.finish()].concat().iter().map(plain).collect();
        assert_eq!(text, ["## title", "h", "────────", "### cell"]);
    }

    #[test]
    fn styled_lines_wrap_keeping_their_style() {
        let line = Line::from(vec![
            Span::raw("ab"),
            Span::styled("cdef", Style::new().fg(Color::Cyan)),
        ]);
        let rows = wrap_line(&line, 3, 0);
        let text: Vec<String> = rows.iter().map(Line::to_string).collect();
        assert_eq!(text, ["abc", "def"]);
        assert_eq!(rows[1].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(wrap_line(&Line::default(), 3, 0).len(), 1);
    }

    #[test]
    fn a_fence_in_a_list_item_is_measured_from_the_item() {
        for (list, indent) in [
            ("1. item", 4),
            ("- a\n  - b", 4),
            ("- a\n  - b\n    - c", 6),
        ] {
            let mut md = Markdown::default();
            feed(&mut md, list);
            let pad = " ".repeat(indent);
            for partial in ["`", "``", "```", "```python"] {
                assert!(md.preview(&format!("{pad}{partial}")).is_empty(), "{list}");
            }
            let open = md.line(&format!("{pad}```python"));
            assert!(open.is_empty(), "{list}: {open:?}");
            let code = md.line(&format!("{pad}def __init__(self):"));
            assert_eq!(plain(&code[0]), format!("{pad}def __init__(self):"));
            assert!(code[0].code);
            // Four spaces beyond the item's text, the marks belong to the code.
            assert_eq!(md.line(&format!("{pad}    ```")).len(), 1);
            assert!(md.preview(&format!("{pad}``")).is_empty());
            assert!(md.line(&format!("{pad}```")).is_empty());
            let after = md.line(&format!("{pad}then *this*"));
            assert_eq!(plain(&after[0]), format!("{pad}then this"));
        }
    }

    #[test]
    fn a_fence_beside_a_list_marker_opens_and_closes() {
        for (item, marker) in [("  - ", "  •"), ("10. ", "10."), ("- ", "•")] {
            let mut md = Markdown::default();
            feed(&mut md, "- Setup:");
            for partial in ["", "`", "``", "```", "```ba"] {
                let rows = md.preview(&format!("{item}{partial}"));
                assert_eq!(rows.len(), 1);
                assert_eq!(plain(&rows[0]).trim_end(), marker, "{partial}");
            }
            let open = md.line(&format!("{item}```bash"));
            assert_eq!(open.len(), 1);
            assert_eq!(plain(&open[0]).trim_end(), marker);
            let pad = " ".repeat(item.len());
            let code = md.line(&format!("{pad}npm i"));
            assert!(code[0].code);
            assert_eq!(md.line(&format!("{pad}    ```")).len(), 1);
            assert!(md.line(&format!("{pad}```")).is_empty(), "{item}");
            assert!(md.line("")[0].line.spans.is_empty());
            assert_eq!(plain(&md.line("## Next")[0]), "Next");
        }
        // A code span in an item is not a fence.
        let mut md = Markdown::default();
        assert_eq!(plain(&md.line("- ```a``` b")[0]), "• ```a``` b");
        assert_eq!(plain(&md.line("## Next")[0]), "Next");
    }
}
