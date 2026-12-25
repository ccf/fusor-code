//! What a file-changing tool call changes, as a unified diff with line numbers: an `Edit`
//! from its old and new strings, a `Write` against the file before the call, and an
//! `apply_patch` from its V4A diff.

use std::collections::HashMap;

use fusor_secrets::Scanner;
use ratatui::buffer::CellWidth;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use similar::{ChangeTag, TextDiff};

use crate::highlight::Highlighter;
use crate::markdown::trim_end;
use crate::palette::{Background, Palette};
use crate::transcript::{Kind, Row};

/// The most diff lines shown before approving a change.
pub const DIFF_CAP: usize = 200;

/// The line a V4A diff may end a hunk with, which the patch tool skips.
const EOF_MARKER: &str = "*** End of File";

/// Lines of context kept around each change.
const CONTEXT: usize = 3;

/// What a diff line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Context,
    Added,
    Removed,
    /// Lines skipped between two hunks.
    Gap,
}

/// One line of a diff. Line numbers count from 1; a line has the number of each side it is
/// on, and a V4A patch line has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub change: Change,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
    ending: &'static str,
    marks: String,
    /// Some of the text is hidden behind a marker.
    masked: bool,
}

/// Scan a whole source, including context outside the preview. A hit that
/// spans several lines gets a marker on each, preserving the line numbers.
fn masks(source: &str, scanner: Option<&Scanner>) -> impl Fn(&str) -> Option<String> {
    let hits = scanner.map_or_else(Vec::new, |s| crate::keys::scan(s, source));
    move |line| {
        if hits.is_empty() {
            return None;
        }
        let range = source.substr_range(line).expect("line from this source");
        let first = hits.partition_point(|h| h.end <= range.start);
        let mut pos = range.start;
        let mut shown = String::new();
        for hit in hits[first..].iter().take_while(|h| h.start < range.end) {
            shown.push_str(&source[pos..hit.start.max(pos)]);
            shown.push_str(&format!("[redacted: {}]", hit.kind));
            pos = hit.end.min(range.end);
        }
        if pos == range.start {
            return None;
        }
        shown.push_str(&source[pos..range.end]);
        shown.truncate(shown.trim_end_matches(['\r', '\n']).len());
        Some(shown)
    }
}

/// Context may have different private fragments on the two sides.
fn combine_masks(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) if a != b => Some("[redacted]".to_owned()),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
pub fn unified(old: &str, new: &str) -> Vec<DiffLine> {
    unified_lines(old, new, None, usize::MAX, None)
}

/// Compare the original lines. Substitute display text only after the
/// comparison, using both sides for context that may be secret in either.
fn unified_lines(
    old: &str,
    new: &str,
    scanner: Option<&Scanner>,
    limit: usize,
    deadline: Option<std::time::Instant>,
) -> Vec<DiffLine> {
    let mask_old = masks(old, scanner);
    let mask_new = masks(new, scanner);
    let old = old.split_inclusive('\n').collect::<Vec<_>>();
    let new = new.split_inclusive('\n').collect::<Vec<_>>();
    let mut config = TextDiff::configure();
    if let Some(deadline) = deadline {
        config.deadline(deadline);
    }
    let diff = config.newline_terminated(true).diff_slices(&old, &new);
    let mut out = Vec::new();
    for (i, group) in diff.grouped_ops(CONTEXT).iter().enumerate() {
        if i > 0 {
            out.push(DiffLine {
                change: Change::Gap,
                old: None,
                new: None,
                text: String::new(),
                ending: "",
                marks: String::new(),
                masked: false,
            });
        }
        for op in group {
            for c in diff.iter_changes(op) {
                if out.len() > limit {
                    return out;
                }
                let (text, ending) = if let Some(s) = c.value().strip_suffix("\r\n") {
                    (s, "CRLF")
                } else if let Some(s) = c.value().strip_suffix('\n') {
                    (s, "LF")
                } else {
                    (c.value(), "no newline")
                };
                let old_mask = c.old_index().and_then(|n| mask_old(old[n]));
                let new_mask = c.new_index().and_then(|n| mask_new(new[n]));
                let mask = combine_masks(old_mask, new_mask);
                let masked = mask.is_some();
                let text = mask.unwrap_or_else(|| text.to_owned());
                out.push(DiffLine {
                    change: match c.tag() {
                        ChangeTag::Equal => Change::Context,
                        ChangeTag::Insert => Change::Added,
                        ChangeTag::Delete => Change::Removed,
                    },
                    old: c.old_index().map(|n| n + 1),
                    new: c.new_index().map(|n| n + 1),
                    text,
                    ending,
                    marks: String::new(),
                    masked,
                });
            }
        }
    }
    mark_whitespace(&mut out);
    out
}

/// Compare whitespace by the space it occupies after rendering.
fn whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.trim_end().chars() {
        match ch {
            '\t' => out.push_str("    "),
            ' ' => out.push(' '),
            c if c.is_whitespace() => {
                let cells = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
                out.extend(std::iter::repeat_n(' ', cells));
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Show tabs, trailing spaces and line endings only where the ordinary
/// layout would make a removed line and an added line look identical.
/// Match by displayed text so an extra insertion cannot shift the pairs.
fn mark_whitespace(lines: &mut [DiffLine]) {
    let changed = |l: &DiffLine| matches!(l.change, Change::Added | Change::Removed);
    let key = |l: &DiffLine| whitespace(&l.text);
    for group in lines.chunk_by_mut(|a, b| changed(a) && changed(b)) {
        if !group.iter().any(|l| l.change == Change::Added)
            || !group.iter().any(|l| l.change == Change::Removed)
        {
            continue;
        }
        let mut seen = HashMap::new();
        for line in group.iter() {
            let (first, ending, both, mixed) =
                seen.entry(key(line))
                    .or_insert((line.change, line.ending, false, false));
            *both |= *first != line.change;
            *mixed |= *ending != line.ending;
        }
        for line in group {
            let (_, _, both, mixed) = seen[&key(line)];
            if !both {
                continue;
            }
            // Put marks before the sign so literal arrows, dots and ending
            // labels in the source stay distinct even without colour.
            let mut marks = Vec::new();
            let body = line.text.trim_end();
            for (i, ch) in body.chars().enumerate() {
                if ch == '\t' {
                    marks.push(format!("→@{}", i + 1));
                } else if ch != ' ' && ch.is_whitespace() {
                    marks.push(format!("{}@{}", ch.escape_unicode(), i + 1));
                }
            }
            let mut tail = String::new();
            for ch in line.text[body.len()..].chars() {
                match ch {
                    '\t' => tail.push('→'),
                    ' ' => tail.push('·'),
                    _ => tail.extend(ch.escape_unicode()),
                }
            }
            if !tail.is_empty() {
                marks.push(tail);
            }
            if mixed {
                marks.push(line.ending.into());
            }
            if !marks.is_empty() {
                line.marks = format!("[{}] ", marks.join(" "));
            }
        }
    }
}

/// The file a call changes and its diff, for `Edit`, `Write` and `apply_patch`; `None` for
/// any other tool or an input without the fields. `before` is the file before the call.
pub fn for_call(
    name: &str,
    input: &Value,
    before: Option<&str>,
    scanner: Option<&Scanner>,
) -> Option<(String, Vec<DiffLine>)> {
    let unified = |old: &str, new: &str| unified_lines(old, new, scanner, usize::MAX, None);
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    match name {
        "Edit" => {
            let path = field("file_path")?;
            let (old, new) = (field("old_string")?, field("new_string")?);
            let all = input.get("replace_all").and_then(Value::as_bool) == Some(true);
            // Against the whole file where it is known, for its real line numbers.
            // Matched as the tool matches, CRLF files included.
            let matched = before.map(|b| (b, fusor_tools::edit_strings(b, old, new)));
            let lines = match matched {
                Some((b, (old, new))) if !old.is_empty() && b.contains(&old) => {
                    let after = if all {
                        b.replace(&old, &new)
                    } else {
                        b.replacen(&old, &new, 1)
                    };
                    unified(b, &after)
                }
                _ => unified(old, new),
            };
            Some((path.to_owned(), lines))
        }
        "Write" => {
            let path = field("file_path")?;
            let content = field("content")?;
            Some((path.to_owned(), unified(before.unwrap_or(""), content)))
        }
        "apply_patch" => {
            let path = field("path")?;
            let diff = field("diff").unwrap_or("");
            let lines = match field("type")? {
                "create_file" => {
                    let content: String = diff
                        .lines()
                        .filter(|l| *l != EOF_MARKER)
                        .map(|l| format!("{}\n", l.strip_prefix('+').unwrap_or(l)))
                        .collect();
                    unified(before.unwrap_or(""), &content)
                }
                "delete_file" => unified(before.unwrap_or(""), ""),
                _ => v4a(diff, scanner),
            };
            Some((path.to_owned(), lines))
        }
        _ => None,
    }
}

/// Keep one line either side of each change in chat. This works for both
/// numbered diffs and patches, where the supplied context can be arbitrary.
/// Overlapping context appears once. Never put a gap at either outer edge.
pub fn compact(lines: Vec<DiffLine>) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let mut gap = false;
    let mut after_change = false;
    let mut lines = lines.into_iter().peekable();
    while let Some(line) = lines.next() {
        let changed = matches!(line.change, Change::Added | Change::Removed);
        let adjacent = after_change
            || lines
                .peek()
                .is_some_and(|l| matches!(l.change, Change::Added | Change::Removed));
        after_change = changed;
        if line.change == Change::Gap || (line.change == Change::Context && !adjacent) {
            gap = !out.is_empty();
            continue;
        }
        if gap {
            out.push(DiffLine {
                change: Change::Gap,
                old: None,
                new: None,
                text: String::new(),
                ending: "",
                marks: String::new(),
                masked: false,
            });
            gap = false;
        }
        out.push(line);
    }
    out
}

pub fn counts(header: &mut Line<'static>, lines: &[DiffLine], c: &Palette) {
    if !lines.is_empty() {
        let count = |change| lines.iter().filter(|l| l.change == change).count();
        header.push_span("  ");
        header.push_span(Span::styled(
            format!("+{}", count(Change::Added)),
            colours(Change::Added, c.background).0,
        ));
        header.push_span(" ");
        header.push_span(Span::styled(
            format!("-{}", count(Change::Removed)),
            colours(Change::Removed, c.background).0,
        ));
    }
}

/// A snapshot taken once as the question is first drawn. Counts
/// cover the whole diff, even when the preview itself reaches its cap.
pub struct Preview {
    pub verb: &'static str,
    pub available: bool,
    /// Every changed line is masked, so the rows do not show the change.
    pub masked: bool,
    pub rows: Vec<Row>,
}

#[cfg(test)]
pub fn for_request(req: &fusor_agent::ApprovalRequest, c: &Palette) -> Preview {
    for_approval(req, None, c)
}

pub fn for_approval(
    req: &fusor_agent::ApprovalRequest,
    scanner: Option<&Scanner>,
    c: &Palette,
) -> Preview {
    let path = crate::approvals::subject(req);
    let file = req.cwd.join(&path);
    let meta = std::fs::symlink_metadata(&file);
    let link = meta.as_ref().is_ok_and(|m| m.is_symlink());
    let missing = meta
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let mut header = Line::from(vec![
        Span::raw("  "),
        Span::styled(crate::shown_safely(&path), ratatui::style::Modifier::BOLD),
    ]);
    let verb = match (req.tool.as_str(), req.input["type"].as_str()) {
        ("apply_patch", Some("delete_file")) if link => {
            let target = file.read_link().map_or_else(
                |_| "[unavailable target]".to_owned(),
                |p| crate::shown_safely(&p.to_string_lossy()),
            );
            header.push_span(format!("  Delete symlink to {target}"));
            return Preview {
                verb: "delete the symlink",
                available: true,
                masked: false,
                rows: vec![Row::styled(Kind::Prompt, header)],
            };
        }
        ("apply_patch", Some("delete_file")) => "delete",
        ("Write", _) | ("apply_patch", Some("create_file")) if missing => "create",
        _ => "change",
    };
    let before = fusor_tools::file_before(&file);
    let existing = meta.is_ok_and(|m| m.is_file()) || link && file.is_file();
    if let Some(row) = too_large(&req.tool, &req.input, before.as_deref(), existing) {
        return Preview {
            verb,
            available: false,
            masked: false,
            rows: vec![Row::styled(
                Kind::Prompt,
                Line::styled(crate::shown_safely(&row.text), c.muted()),
            )],
        };
    }
    let Some((path, mut lines)) = for_call(&req.tool, &req.input, before.as_deref(), scanner)
    else {
        return Preview {
            verb,
            available: false,
            masked: false,
            rows: vec![],
        };
    };
    for line in &mut lines {
        let text = crate::ask::shown_code(&line.text);
        line.text = crate::delegation::redacted(&text, scanner);
        line.masked |= line.text != text;
    }
    let mut changed = lines
        .iter()
        .filter(|l| matches!(l.change, Change::Added | Change::Removed))
        .filter(|l| !l.text.trim().is_empty())
        .peekable();
    let masked = changed.peek().is_some() && changed.all(|l| l.masked);
    // An unreadable or oversized deletion has no original text. The empty
    // diff then tells us nothing about how many lines will be removed.
    counts(&mut header, &lines, c);
    let (mut shown, rest) = rows(&path, &lines, c);
    shown.insert(0, Row::styled(Kind::Prompt, header));
    if !rest.is_empty() {
        shown.push(Row::new(
            Kind::Output,
            format!("    … {} more diff lines", rest.len()),
        ));
    }
    Preview {
        verb,
        available: !lines.is_empty(),
        masked,
        rows: shown,
    }
}

/// Preview only the objects supplied with the request. In particular an absent
/// side is not an invitation to read the path in the person's checkout.
pub fn for_merge<'a>(
    merge: Option<&fusor_agent::approval::MergeDetails>,
    paths: impl Iterator<Item = &'a str>,
    scanner: Option<&fusor_secrets::Scanner>,
    c: &Palette,
) -> Preview {
    use crate::delegation::shown_text;
    let mut rows = Vec::new();
    let mut left = DIFF_CAP;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let header = |path: &str| {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(shown_text(path, scanner), ratatui::style::Modifier::BOLD),
        ])
    };
    if let Some(details) = merge {
        for file in &details.files {
            let mut title = header(&file.path);
            let body = merge_file(file, &mut title, &mut left, deadline, scanner, c);
            rows.push(Row::styled(Kind::Prompt, title));
            rows.extend(body);
        }
    } else {
        for path in paths {
            let mut title = header(path);
            title.push_span("  Fusor could not read the diff.");
            rows.push(Row::styled(Kind::Prompt, title));
        }
    }
    Preview {
        verb: "merge",
        available: merge.is_some(),
        masked: false,
        rows,
    }
}

fn merge_file(
    file: &fusor_agent::approval::MergeFile,
    header: &mut Line<'static>,
    left: &mut usize,
    deadline: std::time::Instant,
    scanner: Option<&fusor_secrets::Scanner>,
    c: &Palette,
) -> Vec<Row> {
    use crate::delegation::{redacted, shown_text};
    use fusor_agent::approval::MergeDiff;

    let mut lines = Vec::new();
    let note = match &file.diff {
        MergeDiff::Unavailable => "Fusor could not read the diff.",
        MergeDiff::Binary => "This file is binary. No text diff is available.",
        MergeDiff::TooLarge => "The diff is too large to show.",
        MergeDiff::Withheld => "Fusor withheld this diff to protect private content.",
        MergeDiff::Text { before, after } => {
            // Avoid building an enormous list of changes for a large file
            // addition or deletion. Keep each file whole or say why we can't.
            if before.lines().count().abs_diff(after.lines().count()) > *left {
                "The diff is too large to show."
            } else {
                lines = unified_lines(before, after, scanner, *left, Some(deadline));
                if lines.len() > *left {
                    lines.clear();
                    "The diff is too large to show."
                } else if lines.is_empty() && file.before_mode == file.after_mode {
                    "The change is hidden by redaction."
                } else {
                    *left -= lines.len();
                    for line in &mut lines {
                        line.text = redacted(&crate::ask::shown_code(&line.text), scanner);
                    }
                    if !before.is_empty()
                        && !after.is_empty()
                        && before.ends_with('\n') != after.ends_with('\n')
                    {
                        if after.ends_with('\n') {
                            "Adds a final newline"
                        } else {
                            "Removes the final newline"
                        }
                    } else {
                        ""
                    }
                }
            }
        }
    };
    let mut gap = "  ";
    for (kind, sign) in [(Change::Added, "+"), (Change::Removed, "-")] {
        let count = lines.iter().filter(|l| l.change == kind).count();
        if count > 0 {
            header.push_span(gap);
            gap = " ";
            header.push_span(Span::styled(
                format!("{sign}{count}"),
                colours(kind, c.background).0,
            ));
        }
    }
    let mode = match (file.before_mode, file.after_mode) {
        (Some(_), None) => "Deletes the file",
        (_, Some(0o120000)) if file.before_mode != file.after_mode => "Creates a symbolic link",
        (_, Some(0o100755)) if file.before_mode != file.after_mode => "Becomes executable",
        (Some(0o100755), Some(0o100644)) => "Stops being executable",
        (Some(0o120000), Some(0o100644)) => "Replaces a symbolic link with a file",
        (None, Some(_)) if lines.is_empty() && note.is_empty() => "Creates an empty file",
        _ => "",
    };
    if !mode.is_empty() {
        header.push_span(format!("  {mode}"));
    }
    if !note.is_empty() {
        header.push_span(Span::styled(format!("  {note}"), c.muted()));
    }
    all_rows(&shown_text(&file.path, scanner), &lines, c)
}

/// For a call that replaces a whole file which exists but is too large (or not text) to
/// read, the row saying so: its diff would show every line as added.
pub fn too_large(name: &str, input: &Value, before: Option<&str>, existing: bool) -> Option<Row> {
    if before.is_some() || !existing {
        return None;
    }
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    let path = match name {
        "Write" => field("file_path")?,
        "apply_patch" if field("type") == Some("create_file") => field("path")?,
        _ => return None,
    };
    Some(Row::new(
        Kind::Output,
        format!("  └ {path}: existing file too large to preview; it will be replaced"),
    ))
}

/// Whether an approval prompt for `tool` shows a diff.
pub fn has_diff(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "apply_patch")
}

/// An `update_file` V4A diff's lines as they are written: hunks of ` `, `-` and `+` lines,
/// each started by an `@@` line. It carries no line numbers.
fn v4a(diff: &str, scanner: Option<&Scanner>) -> Vec<DiffLine> {
    // The patch signs can split a known value. Scan both supplied sides
    // as well as the original patch, keeping context on each side.
    let patch = diff
        .split_inclusive('\n')
        .filter(|raw| raw.lines().next() != Some(EOF_MARKER));
    let side = |omit: char| -> String {
        patch
            .clone()
            .filter(|l| !l.starts_with(omit) && !l.starts_with("@@"))
            .map(|l| l.strip_prefix([' ', '+', '-']).unwrap_or(l))
            .collect()
    };
    let (before, after) = (side('+'), side('-'));
    let mut old = before.split_inclusive('\n').map(masks(&before, scanner));
    let mut new = after.split_inclusive('\n').map(masks(&after, scanner));
    let mask = masks(diff, scanner);
    let mut out = Vec::new();
    for raw in patch {
        // An update preserves the file's line endings. Label the
        // difference in the patch itself when its separators vary.
        let (l, ending) = if let Some(l) = raw.strip_suffix("\r\n") {
            (l, "CRLF in patch")
        } else if let Some(l) = raw.strip_suffix('\n') {
            (l, "LF in patch")
        } else {
            (raw, "no newline in patch")
        };
        let line = |change, text: &str| DiffLine {
            change,
            old: None,
            new: None,
            text: text.to_owned(),
            ending,
            marks: String::new(),
            masked: false,
        };
        if l.starts_with("@@") {
            if !out.is_empty() {
                out.push(line(Change::Gap, ""));
            }
            continue;
        }
        let (change, side_mask) = match l.as_bytes().first() {
            Some(b'+') => (Change::Added, new.next().flatten()),
            Some(b'-') => (Change::Removed, old.next().flatten()),
            _ => (
                Change::Context,
                combine_masks(old.next().flatten(), new.next().flatten()),
            ),
        };
        if change == Change::Context && out.is_empty() && l.trim().is_empty() {
            continue;
        }
        let signed = mask(l).map(|s| s.strip_prefix([' ', '+', '-']).unwrap_or(&s).to_owned());
        let masked = combine_masks(signed, side_mask);
        let body = l.strip_prefix([' ', '+', '-']).unwrap_or(l);
        out.push(DiffLine {
            masked: masked.is_some(),
            ..line(change, masked.as_deref().unwrap_or(body))
        });
    }
    // Blank context has no line number here. Keep it only between visible rows.
    while out
        .last()
        .is_some_and(|l| l.change == Change::Context && l.text.trim().is_empty())
    {
        out.pop();
    }
    mark_whitespace(&mut out);
    out
}

fn rows(path: &str, lines: &[DiffLine], c: &Palette) -> (Vec<Row>, Vec<Row>) {
    let mut shown = all_rows(path, lines, c);
    let rest = shown.split_off(shown.len().min(DIFF_CAP));
    (shown, rest)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gutter {
    pub first: bool,
    tint: Option<Color>,
}

/// The sign's foreground and the row's tint. The terminal's own red and
/// green are the fallback when the background is unknown.
pub(crate) fn colours(change: Change, background: Background) -> (Style, Option<Color>) {
    use Color::Rgb;
    let (ink, tint) = match (change, background) {
        (Change::Added, Background::Dark) => (Rgb(63, 185, 80), Some(Rgb(18, 40, 29))),
        (Change::Removed, Background::Dark) => (Rgb(255, 123, 114), Some(Rgb(51, 26, 29))),
        (Change::Added, Background::Light) => (Rgb(17, 99, 41), Some(Rgb(218, 251, 225))),
        (Change::Removed, Background::Light) => (Rgb(207, 34, 46), Some(Rgb(255, 235, 233))),
        (Change::Added, Background::Unknown) => (Color::Green, None),
        (Change::Removed, Background::Unknown) => (Color::Red, None),
        _ => return (Style::new(), None),
    };
    (Style::new().fg(ink), tint)
}

/// A line number when known, a `+` or `-` gutter, and code highlighted by file extension.
pub fn all_rows(path: &str, lines: &[DiffLine], c: &Palette) -> Vec<Row> {
    let width = lines
        .iter()
        .filter_map(|l| l.new.or(l.old))
        .max()
        .map_or(0, |n| n.to_string().len());
    let mut hl = Highlighter::for_path(path, c.code);
    let dim = c.muted();
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let num = match l.change {
                Change::Removed => l.old,
                _ => l.new,
            }
            .map_or_else(|| " ".repeat(width), |n| format!("{n:>width$}"));
            let (ink, tint) = colours(l.change, c.background);
            let space = if width > 0 { " " } else { "" };
            let mut line = Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{num}{space}{}", l.marks), dim),
            ]);
            match l.change {
                Change::Gap => line.push_span(Span::styled("⋮", dim)),
                Change::Removed => {
                    line.push_span(Span::styled("-", ink));
                    line.push_span(Span::styled(l.text.clone(), ink));
                }
                Change::Added | Change::Context => {
                    let sign = if l.change == Change::Added { "+" } else { " " };
                    line.push_span(Span::styled(sign, ink));
                    for (style, text) in hl.line(&l.text) {
                        line.push_span(Span::styled(text, style));
                    }
                }
            }
            trim_end(&mut line);
            Row {
                diff: Some(Gutter {
                    first: i == 0,
                    tint,
                }),
                ..Row::styled(Kind::Output, line)
            }
        })
        .collect()
}

/// Break between words, but never treat the gutter or the source indentation
/// as a word break. A continuation hangs under the first token as long as
/// that still leaves room for its first grapheme.
fn wrap(line: &Line<'static>, width: u16) -> Vec<(Line<'static>, usize)> {
    let Some((margin, body)) = line.spans.split_first() else {
        return vec![(Line::default(), 0)];
    };
    let width = usize::from(width.max(1));
    // The number, separator and sign are all single-cell text.
    let gutter: usize = body.iter().take(2).map(Span::width).sum();
    let mut body = Line::from(body.to_vec());
    for span in &mut body.spans {
        if span.content.contains('\t') {
            span.content = span.content.replace('\t', "    ").into();
        }
    }
    let glyphs: Vec<_> = body.styled_graphemes(Style::new()).collect();
    let lead = gutter
        + glyphs
            .iter()
            .skip(gutter)
            .take_while(|g| g.symbol == " ")
            .count();
    let mut lines = Vec::new();
    let mut start = 0;
    while start < glyphs.len() {
        let first = usize::from(glyphs[start].symbol.cell_width());
        let mut row = Line::default();
        let margin = if margin.width() + first <= width {
            row.push_span(margin.clone());
            margin.width()
        } else {
            0
        };
        let indent = if start >= lead {
            [lead, gutter]
                .into_iter()
                .find(|&n| margin + n + first <= width)
                .unwrap_or(0)
        } else {
            0
        };
        if indent > 0 {
            row.push_span(" ".repeat(indent));
        }

        let mut used = margin + indent;
        let mut drawn = used;
        let mut next = None;
        let mut end = glyphs.len();
        for (i, g) in glyphs.iter().enumerate().skip(start) {
            let cells = usize::from(g.symbol.cell_width());
            if i > start && i > lead && g.symbol != " " && glyphs[i - 1].symbol == " " {
                next = Some((i, drawn));
            }
            if i > start && used + cells > width {
                (end, drawn) = next.unwrap_or((i, drawn));
                break;
            }
            used += cells;
            if i < lead || g.symbol != " " {
                drawn = used;
            }
        }
        // A wide glyph can borrow the margin. Keep it in a span of
        // its own so the next glyph still gets the tint from column 2.
        if margin == 0 {
            let glyph = &glyphs[start];
            row.push_span(Span::styled(glyph.symbol.to_owned(), glyph.style));
            start += 1;
        }
        for run in glyphs[start..end].chunk_by(|a, b| a.style == b.style) {
            let text: String = run.iter().map(|g| g.symbol).collect();
            row.push_span(Span::styled(text, run[0].style));
        }
        if end > lead {
            trim_end(&mut row);
        }
        lines.push((row, drawn));
        start = end;
        while start > lead && glyphs.get(start).is_some_and(|g| g.symbol == " ") {
            start += 1;
        }
    }
    lines
}

/// The longest drawn line sets the tint's right edge for this diff,
/// including its context, excluding any rows the preview left out.
pub fn drawn(rows: &[Row], width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut longest = 0;
    for row in rows {
        if let (Some(line), Some(gutter)) = (&row.line, row.diff) {
            for (line, cells) in wrap(line, width) {
                longest = longest.max(cells);
                lines.push((line, cells, gutter.tint));
            }
        }
    }
    let edge = (longest + 1).min(usize::from(width));
    lines
        .into_iter()
        .map(|(mut line, cells, tint)| {
            if let Some(tint) = tint
                && width > 2
            {
                if cells < edge {
                    line.push_span(" ".repeat(edge - cells));
                }
                for span in line.spans.iter_mut().skip(1) {
                    span.style.bg = Some(tint);
                }
            }
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use serde_json::json;

    use super::*;
    use crate::app::App;
    use crate::render::{draw_lines, row_lines};

    fn texts(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.text.clone()).collect()
    }

    fn draw(rows: &[Row], width: u16, app: &App) -> Buffer {
        let lines = row_lines(rows, width, app);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, lines.len() as u16));
        draw_lines(&lines, &mut buf);
        buf
    }

    #[test]
    fn approval_and_merge_mask_both_sources_before_showing_the_question() {
        use fusor_agent::approval::{MergeDetails, MergeDiff, MergeFile};
        let env = crate::tests::env();
        let before = format!(
            "-----BEGIN {0}-----\nold body\n-----END {0}-----\nsafe\n",
            "PRIVATE KEY"
        );
        let after = "silver\nbirch\norchard\nsafe\n";
        std::fs::write(env.root.join("config"), &before).unwrap();
        let mut merge = request("Merge", json!({"paths":["config"]}), &env.root);
        merge.details.merge = Some(MergeDetails {
            title: "Change config".into(),
            files: vec![MergeFile {
                path: "config".into(),
                causes: vec![],
                before_mode: Some(0o100644),
                after_mode: Some(0o100644),
                diff: MergeDiff::Text {
                    before: before.clone(),
                    after: after.into(),
                },
            }],
            other_files: vec![],
        });
        for req in [
            merge,
            request(
                "Write",
                json!({"file_path":"config", "content":after}),
                &env.root,
            ),
            request(
                "Edit",
                json!({"file_path":"config", "old_string":before, "new_string":after}),
                &env.root,
            ),
        ] {
            let (mut app, _rx) = crate::tests::app(&env);
            let scanner = Scanner::empty();
            scanner.learn("PIN", "silver\nbirch\norchard");
            app.scanner = Some(scanner.into());
            let (tx, _answer) = tokio::sync::oneshot::channel();
            app.on_request(req, tx);
            app.announce_prompt(60, false);
            let rows = app.transcript.take_pending();
            assert_eq!(
                texts(&rows),
                [
                    "  config  +3 -3",
                    "  1 -[redacted: private_key]",
                    "  2 -[redacted: private_key]",
                    "  3 -[redacted: private_key]",
                    "  1 +[redacted: PIN]",
                    "  2 +[redacted: PIN]",
                    "  3 +[redacted: PIN]",
                    "  4  safe",
                ]
            );
        }
    }

    #[test]
    fn patch_signs_do_not_split_a_multiline_secret_on_either_side() {
        let scanner = Scanner::empty();
        scanner.learn("old", "silver\nbirch");
        scanner.learn("new", "oak\norchard");
        let patch = "@@\n silver\n-birch\n+oak\n orchard\n safe\n";
        let lines = v4a(patch, Some(&scanner));
        assert_eq!(
            texts(&all_rows("config", &lines, &Palette::default())),
            [
                "   [redacted: old]",
                "  -[redacted: old]",
                "  +[redacted: new]",
                "   [redacted: new]",
                "   safe",
            ]
        );
    }

    #[test]
    fn a_whitespace_mark_cannot_be_mistaken_for_literal_text_without_colour() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.set_colours(false, false, false);
        for (before, changed, literal) in [
            ("x\n", "x \n", "x·\n"),
            ("    x\n", "\tx\n", "→x\n"),
            ("x\n", "x\u{a0}\n", "x\\u{a0}\n"),
            ("x\n", "x", "x [no newline]\n"),
        ] {
            let added = |after| {
                let rows = all_rows("a.rs", &unified(before, after), &app.palette());
                row_lines(&rows, 60, &app).last().unwrap().to_string()
            };
            assert_ne!(added(changed), added(literal));
        }
    }

    #[test]
    fn otherwise_invisible_changes_survive_trimming_and_tab_expansion() {
        for (old, new, minus, plus) in [
            ("\tx\n", "    x\n", "[→@1] -    x", "+    x"),
            ("x\n", "x  \n", "-x", "[··] +x"),
            ("x \n", "x\u{a0}\n", "[·] -x", "[\\u{a0}] +x"),
            ("x y\n", "x\u{a0}y\n", "-x y", "[\\u{a0}@2] +x\u{a0}y"),
            ("x\r\n", "x\n", "[CRLF] -x", "[LF] +x"),
            ("x\n", "x", "[LF] -x", "[no newline] +x"),
        ] {
            let rows = all_rows("x", &unified(old, new), &Palette::default());
            for width in [60, 100] {
                let lines: Vec<_> = drawn(&rows, width).iter().map(Line::to_string).collect();
                assert_eq!(lines, [format!("  1 {minus}"), format!("  1 {plus}")]);
            }
        }
    }

    #[test]
    fn otherwise_invisible_changes_are_visible_in_patch_and_merge_previews() {
        use fusor_agent::approval::{MergeDiff, MergeFile};
        let c = Palette::default();
        let dir = tempfile::tempdir().unwrap();
        let req = request(
            "apply_patch",
            json!({"type":"update_file", "path":"x", "diff":"@@\n-\ta\n-b \n+extra\n+    a\n+b\n"}),
            dir.path(),
        );
        let shown = for_request(&req, &c);
        assert_eq!(
            texts(&shown.rows),
            [
                "  x  +3 -2",
                "  [→@1] -    a",
                "  [·] -b",
                "  +extra",
                "  +    a",
                "  +b"
            ]
        );
        let mixed = v4a("@@\n-same\r\n+same\n", None);
        assert_eq!(
            texts(&all_rows("x", &mixed, &c)),
            ["  [CRLF in patch] -same", "  [LF in patch] +same"]
        );
        let file = MergeFile {
            path: "x".into(),
            causes: vec![],
            before_mode: Some(0o100644),
            after_mode: Some(0o100644),
            diff: MergeDiff::Text {
                before: "a\r\n".into(),
                after: "a\n".into(),
            },
        };
        let mut limit = DIFF_CAP;
        let shown = merge_file(
            &file,
            &mut Line::default(),
            &mut limit,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            None,
            &c,
        );
        assert_eq!(texts(&shown), ["  1 [CRLF] -a", "  1 [LF] +a"]);
    }

    #[test]
    fn diff_colours_cover_the_number_sign_code_and_padding() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        let before = format!("{}        if ready {{\n        Some(x)\n", "a\n".repeat(13));
        let after = before.replace("Some(x)", "let wait = self.base * 2u32.pow(attempt - 1);");
        let changes = unified(&before, &after);
        for (background, grey, green, red, added, removed) in [
            (
                Background::Dark,
                Color::Rgb(139, 148, 158),
                Color::Rgb(63, 185, 80),
                Color::Rgb(255, 123, 114),
                Color::Rgb(18, 40, 29),
                Color::Rgb(51, 26, 29),
            ),
            (
                Background::Light,
                Color::Rgb(89, 99, 110),
                Color::Rgb(17, 99, 41),
                Color::Rgb(207, 34, 46),
                Color::Rgb(218, 251, 225),
                Color::Rgb(255, 235, 233),
            ),
        ] {
            app.set_colours(true, true, background == Background::Light);
            app.background = background;
            let rows = all_rows("retry.rs", &changes, &app.palette());
            for width in [100, 60] {
                let buf = draw(&rows, width, &app);
                assert_eq!(buf.area.height, 5);
                assert_eq!(buf[(2, 3)].symbol(), "1");
                assert_eq!(buf[(3, 3)].symbol(), "5");
                assert_eq!(buf[(2, 3)].fg, grey);
                assert!(!buf[(2, 3)].modifier.contains(Modifier::DIM));
                for x in 5..21 {
                    assert_eq!(buf[(x, 3)].fg, red);
                }
                assert_eq!(buf[(5, 4)].fg, green);
                // Highlight keywords on both context and added lines.
                for y in [2, 4] {
                    assert!(matches!(buf[(14, y)].fg, Color::Rgb(..)));
                }
                for x in 0..width {
                    let inside = (2..60).contains(&x);
                    assert_eq!(buf[(x, 2)].bg, Color::Reset);
                    assert_eq!(buf[(x, 3)].bg, if inside { removed } else { Color::Reset });
                    assert_eq!(buf[(x, 4)].bg, if inside { added } else { Color::Reset });
                }
            }
        }
    }

    #[test]
    fn the_tint_follows_drawn_width_for_each_diff_after_wrapping() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.set_colours(true, true, false);
        app.background = Background::Dark;
        let make = |old, new| all_rows("x", &unified(old, new), &app.palette());
        let mut rows = make("abcd efgh\n", "x\n");
        rows.extend(make("界界界\n", "界界界\ny\n"));
        let buf = draw(&rows, 13, &app);
        assert_eq!(buf.area.height, 5);
        // The wrapped lines end at column 8. In the next diff context is widest.
        for (y, edge) in [(0, 10), (1, 10), (2, 10), (4, 12)] {
            for x in 0..13 {
                assert_eq!(buf[(x, y)].bg != Color::Reset, (2..edge).contains(&x));
            }
        }
        assert_eq!(buf[(5, 1)].symbol(), "e");
        let buf = draw(&rows, 14, &app);
        assert_eq!(buf.area.height, 4);
        assert_ne!(buf[(13, 1)].bg, Color::Reset);
        assert_eq!(buf[(12, 3)].bg, Color::Reset);
        // Even when the gutter no longer fits, keep the margin clear.
        for width in 1..=5 {
            let buf = draw(&rows[..1], width, &app);
            for y in 0..buf.area.height {
                for x in 0..width {
                    assert_eq!(buf[(x, y)].bg != Color::Reset, x >= 2);
                }
            }
        }
    }

    #[test]
    fn a_wrap_keeps_the_indentation_that_changed() {
        let rows = all_rows("x", &unified("foo()\n", "    foo()\n"), &Palette::default());
        assert_eq!(
            drawn(&rows, 13)
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>(),
            ["  1 -foo()", "  1 +    foo(", "         )"]
        );
    }

    #[test]
    fn a_grapheme_wider_than_the_code_column_gets_a_row_with_room() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.set_colours(true, true, false);
        app.background = Background::Dark;
        let rows = all_rows("x", &unified("", "a界b\n"), &app.palette());
        for width in [6, 3, 2, 4, 5, 7, 8, 9] {
            let buf = draw(&rows, width, &app);
            let text: String = buf
                .content()
                .iter()
                .map(|cell| cell.symbol().trim())
                .collect();
            assert_eq!(text, "1+a界b", "at {width} columns: {buf:?}");
            if width == 3 {
                // The two-cell character can borrow the margin. Everything
                // from column two onwards still belongs to the tinted diff.
                for y in 0..buf.area.height {
                    assert_eq!(buf[(0, y)].bg, Color::Reset);
                    assert_eq!(buf[(1, y)].bg, Color::Reset);
                    assert_eq!(buf[(2, y)].bg, Color::Rgb(18, 40, 29));
                }
            }
        }
    }

    #[test]
    fn a_heart_and_its_selector_wrap_as_one_two_cell_grapheme() {
        let (app, _rx) = crate::tests::app(&crate::tests::env());
        let rows = all_rows("x", &unified("a❤️b\n", ""), &app.palette());
        for width in [7, 8, 9] {
            let buf = draw(&rows, width, &app);
            let text: String = buf
                .content()
                .iter()
                .map(|cell| cell.symbol().trim())
                .collect();
            assert_eq!(text, "1-a❤️b", "at {width} columns: {buf:?}");
            assert!(buf.content().iter().any(|cell| cell.symbol() == "❤️"));
        }
    }

    #[test]
    fn tint_padding_starts_after_the_last_grapheme_drawn_by_ratatui() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.set_colours(true, true, false);
        app.background = Background::Dark;
        let rows = all_rows("x", &unified("لاX\n", "Y\n"), &app.palette());
        let buf = draw(&rows, 12, &app);
        for (x, glyph) in [(5, "ل"), (6, "ا"), (7, "X"), (8, " ")] {
            assert_eq!(buf[(x, 0)].symbol(), glyph, "{buf:?}");
        }
        for y in 0..2 {
            assert_ne!(buf[(8, y)].bg, Color::Reset);
            assert_eq!(buf[(9, y)].bg, Color::Reset);
        }
    }

    #[test]
    fn a_halfwidth_voicing_mark_does_not_shift_the_next_span() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        app.set_colours(true, true, false);
        app.background = Background::Dark;
        let rows = all_rows("x", &unified("ﾊﾞX\n", "Y\n"), &app.palette());
        let buf = draw(&rows, 12, &app);
        let x = 5 + "ﾊﾞ".cell_width();
        assert_eq!(buf[(5, 0)].symbol(), "ﾊﾞ");
        assert_eq!(buf[(x, 0)].symbol(), "X", "{buf:?}");
        for y in 0..2 {
            assert_ne!(buf[(x + 1, y)].bg, Color::Reset);
            assert_eq!(buf[(x + 2, y)].bg, Color::Reset);
        }
    }

    #[test]
    fn no_tint_without_both_true_colour_and_a_known_background() {
        let (mut app, _rx) = crate::tests::app(&crate::tests::env());
        for (enabled, rgb, background) in [
            (true, true, Background::Unknown),
            (true, false, Background::Light),
            (false, true, Background::Dark),
        ] {
            app.set_colours(enabled, rgb, true);
            app.background = background;
            let rows = all_rows("x", &unified("a\n", "b\n"), &app.palette());
            let buf = draw(&rows, 60, &app);
            assert!(buf.content().iter().all(|cell| cell.bg == Color::Reset));
            assert!(buf[(2, 0)].modifier.contains(Modifier::DIM));
            if !enabled {
                assert!(buf.content().iter().all(|cell| cell.fg == Color::Reset));
            }
        }
    }

    #[test]
    fn edit_renders_a_numbered_unified_diff() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let input = json!({"file_path": "/r/x.txt", "old_string": "e\n", "new_string": "E\nE2\n"});
        let (path, lines) = for_call("Edit", &input, Some(before), None).unwrap();
        assert_eq!(path, "/r/x.txt");
        let (shown, rest) = rows(&path, &lines, &crate::palette::Palette::default());
        assert!(rest.is_empty());
        assert_eq!(
            texts(&shown),
            [
                "  2  b", "  3  c", "  4  d", "  5 -e", "  5 +E", "  6 +E2", "  7  f", "  8  g",
                "  9  h",
            ]
        );
        // Without the file, the strings alone, numbered from 1.
        let (_, lines) = for_call("Edit", &input, None, None).unwrap();
        assert_eq!(
            texts(&rows("x.txt", &lines, &crate::palette::Palette::default()).0),
            ["  1 -e", "  1 +E", "  2 +E2"]
        );
    }

    #[test]
    fn a_wrapped_code_line_continues_under_the_code() {
        let before = "a\n".repeat(9) + "old\n";
        let input =
            json!({"file_path": "x.txt", "old_string": "old", "new_string": "let one = two;"});
        let (path, lines) = for_call("Edit", &input, Some(&before), None).unwrap();
        let (app, _rx) = crate::tests::app(&crate::tests::env());
        let drawn: Vec<String> = crate::render::row_lines(
            &all_rows(&path, &lines, &crate::palette::Palette::default()),
            18,
            &app,
        )
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(drawn[drawn.len() - 2..], ["  10 +let one =", "      two;"]);
        // Even when fewer than half the columns are left for code.
        let drawn = crate::render::row_lines(
            &all_rows(&path, &lines, &crate::palette::Palette::default()),
            10,
            &app,
        );
        assert_eq!(drawn.last().unwrap().to_string(), "      two;");
    }

    #[test]
    fn write_of_a_new_file_is_all_additions() {
        let input = json!({"file_path": "new.txt", "content": "one\ntwo\n"});
        let (_, lines) = for_call("Write", &input, None, None).unwrap();
        assert!(lines.iter().all(|l| l.change == Change::Added));
        assert_eq!(
            texts(&rows("new.txt", &lines, &crate::palette::Palette::default()).0),
            ["  1 +one", "  2 +two"]
        );
    }

    #[test]
    fn diff_over_the_cap_is_cut_and_counted() {
        let content: String = (0..250).map(|i| format!("{i}\n")).collect();
        let input = json!({"file_path": "big.txt", "content": content});
        let (_, lines) = for_call("Write", &input, None, None).unwrap();
        let (shown, rest) = rows("big.txt", &lines, &crate::palette::Palette::default());
        assert_eq!((shown.len(), rest.len()), (DIFF_CAP, 50));
    }

    #[test]
    fn apply_patch_shows_like_an_edit() {
        let create = json!({"type": "create_file", "path": "a.py", "diff": "+x = 1\n+y = 2\n"});
        let (path, lines) = for_call("apply_patch", &create, None, None).unwrap();
        assert_eq!(path, "a.py");
        assert_eq!(
            texts(&rows(&path, &lines, &crate::palette::Palette::default()).0),
            ["  1 +x = 1", "  2 +y = 2"]
        );
        let update =
            json!({"type": "update_file", "path": "a.py", "diff": "@@\n x = 1\n-y = 2\n+y = 3\n"});
        let (_, lines) = for_call("apply_patch", &update, Some("x = 1\ny = 2\n"), None).unwrap();
        assert_eq!(
            texts(&rows("a.py", &lines, &crate::palette::Palette::default()).0),
            ["   x = 1", "  -y = 2", "  +y = 3"]
        );
    }

    #[test]
    fn apply_patch_skips_the_end_of_file_marker() {
        let create =
            json!({"type": "create_file", "path": "a.py", "diff": "+x = 1\n*** End of File\n"});
        let (_, lines) = for_call("apply_patch", &create, None, None).unwrap();
        assert_eq!(
            texts(&rows("a.py", &lines, &crate::palette::Palette::default()).0),
            ["  1 +x = 1"]
        );
        let update = json!({"type": "update_file", "path": "a.py", "diff": "@@\n-y = 2\n+y = 3\n*** End of File\n"});
        let (_, lines) = for_call("apply_patch", &update, Some("y = 2\n"), None).unwrap();
        assert_eq!(
            texts(&rows("a.py", &lines, &crate::palette::Palette::default()).0),
            ["  -y = 2", "  +y = 3"]
        );
    }

    /// An `Edit` written with `\n` against a CRLF file matches as the tool does, so the
    /// preview has the file's line numbers and context.
    #[test]
    fn edit_of_a_crlf_file_previews_in_place() {
        let before = "a\r\nb\r\nc\r\n";
        let input = json!({"file_path": "x.txt", "old_string": "b\n", "new_string": "B\n"});
        let (_, lines) = for_call("Edit", &input, Some(before), None).unwrap();
        assert_eq!(
            texts(&rows("x.txt", &lines, &crate::palette::Palette::default()).0),
            ["  1  a", "  2 -b", "  2 +B", "  3  c"]
        );
    }

    fn request(tool: &str, input: Value, cwd: &std::path::Path) -> fusor_agent::ApprovalRequest {
        fusor_agent::ApprovalRequest {
            details: Default::default(),
            tool: tool.into(),
            input,
            cwd: cwd.to_owned(),
            reason: "it changes files".into(),
            asker: fusor_agent::Asker::Lead,
            class: fusor_protocol::AskClass::Person,
        }
    }

    #[test]
    fn an_unavailable_deletion_preview_never_reports_zero_removals() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::File::create(dir.path().join("large.txt"))
            .unwrap()
            .set_len(fusor_tools::MAX_FILE_BYTES + 1)
            .unwrap();
        let req = request(
            "apply_patch",
            json!({"type":"delete_file","path":"large.txt"}),
            dir.path(),
        );
        let preview = for_request(&req, &Palette::default());
        assert_eq!(preview.verb, "delete");
        assert!(!preview.available);
        assert_eq!(texts(&preview.rows), ["  large.txt"]);
        std::fs::write(dir.path().join("large.txt"), "first\nsecond\n").unwrap();
        let preview = for_request(&req, &Palette::default());
        assert!(preview.available);
        assert_eq!(texts(&preview.rows)[0], "  large.txt  +0 -2");
    }

    #[test]
    fn a_preview_keeps_the_heart_grapheme_and_still_masks_controls() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(
            "Write",
            json!({"file_path": "a.txt", "content": "a❤️b\n\u{fe0f}\u{202e}\x1b\n"}),
            dir.path(),
        );
        let (app, _rx) = crate::tests::app(&crate::tests::env());
        let preview = for_request(&req, &app.palette());
        assert_eq!(preview.rows[2].text, "  2 +???");
        let buf = draw(&preview.rows[1..2], 7, &app);
        let glyphs: String = buf
            .content()
            .iter()
            .map(|cell| cell.symbol().trim())
            .collect();
        assert_eq!(glyphs, "1+a❤️b");
    }

    /// A prompt aimed at a FIFO shows no preview, and drawing it does not block on the
    /// FIFO; nor does one for a file past the tools' size limit.
    #[test]
    fn a_prompt_for_a_special_or_huge_file_shows_no_preview() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let req = request(
            "Write",
            json!({"file_path": "pipe", "content": "x\n"}),
            dir.path(),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send(texts(
                &for_request(&req, &crate::palette::Palette::default()).rows,
            ))
        });
        let n = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the preview blocked on a FIFO");
        // Against no file: the new content alone.
        assert_eq!(n, ["  pipe  +1 -0", "  1 +x"]);
        let big = dir.path().join("big.txt");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(fusor_tools::MAX_FILE_BYTES + 1)
            .unwrap();
        let req = request(
            "Write",
            json!({"file_path": "big.txt", "content": "x\n"}),
            dir.path(),
        );
        // An existing file too large to read is not shown as all additions.
        assert_eq!(
            texts(&for_request(&req, &crate::palette::Palette::default()).rows),
            ["  └ big.txt: existing file too large to preview; it will be replaced"]
        );
    }

    #[test]
    fn an_edit_below_an_unclosed_key_header_is_shown() {
        let scanner = Scanner::empty();
        let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let before = format!(
            "if pem.startsWith(\"{header}\") {{\n    return parse(pem);\n}}\n{}let a = 1;\n",
            "let filler = 0;\n".repeat(20)
        );
        let patch = format!(
            "@@\n if pem.startsWith(\"{header}\") {{\n   ok(pem);\n-let a = 1;\n+let a = 2;\n"
        );
        for (name, input) in [
            (
                "Edit",
                json!({"file_path":"x", "old_string":"let a = 1;", "new_string":"let a = 2;"}),
            ),
            (
                "apply_patch",
                json!({"type":"update_file", "path":"x", "diff":patch}),
            ),
        ] {
            let (_, lines) = for_call(name, &input, Some(&before), Some(&scanner)).unwrap();
            let changed: Vec<_> = lines
                .iter()
                .filter(|l| matches!(l.change, Change::Added | Change::Removed))
                .map(|l| l.text.as_str())
                .collect();
            assert_eq!(changed, ["let a = 1;", "let a = 2;"], "{name}");
        }
        // A token after the header is still found.
        let token = format!("ghp_{}", "a".repeat(36));
        let after = format!("say(\"{header}\");\nlet a = 1;\nlet t = \"{token}\";\nlet b = 2;\n");
        let input = json!({"file_path":"x", "content":after});
        let (_, lines) = for_call("Write", &input, None, Some(&scanner)).unwrap();
        let text: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            text,
            [
                "say(\"[redacted: private_key]",
                "let a = 1;",
                "let t = \"[redacted: github_token]\";",
                "let b = 2;"
            ]
        );
    }

    #[test]
    fn a_key_with_no_footer_is_hidden_to_its_last_line() {
        let scanner = Scanner::empty();
        for (style, wrap) in crate::keys::tests::STYLES {
            let key: String = crate::keys::tests::key()
                .iter()
                .map(|l| wrap(l) + "\n")
                .collect();
            for end in ["", "let next = 1;\n"] {
                let input = json!({"file_path":"x", "content":format!("{key}{end}")});
                let (_, lines) = for_call("Write", &input, None, Some(&scanner)).unwrap();
                let (first, rest) = lines.split_first().unwrap();
                assert!(first.text.contains("[redacted: private_key]"), "{style}");
                let (body, next) = rest.split_at(crate::keys::tests::key().len() - 1);
                for line in body {
                    assert_eq!(line.text, "[redacted: private_key]", "{style}");
                }
                assert_eq!(next.len(), end.lines().count(), "{style}");
                assert!(next.iter().all(|l| l.text == "let next = 1;"), "{style}");
            }
        }
    }

    #[test]
    fn a_broken_key_in_a_diff_shows_only_the_lines_around_it() {
        let scanner = Scanner::empty();
        let show = |content: String| {
            let input = json!({"file_path":"x", "content":content});
            let (_, lines) = for_call("Write", &input, None, Some(&scanner)).unwrap();
            lines.into_iter().map(|l| l.text).collect::<Vec<_>>()
        };
        let marker = "[redacted: private_key]";
        for key in crate::keys::tests::broken() {
            let shown = show(format!("{key}let next = 1;\n"));
            assert_eq!(shown.last().unwrap(), "let next = 1;");
            assert!(!shown.concat().contains("Qk3x"), "{shown:?}");
            let shown = show(format!("{key}-----END {}-----\n", "PRIVATE KEY"));
            assert!(shown[1..].iter().all(|l| l == marker), "{shown:?}");
        }
        assert_eq!(
            show(crate::keys::tests::broken()[2].clone()),
            [
                &format!("sb.append(\"{marker}"),
                "sb.append(\"\\n\");",
                &format!("sb.append(\"{marker}\\n\");"),
                &format!("sb.append(\"{marker}\\n\");"),
            ]
        );
        // Long names, hashes and words after a header are not key material.
        let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
        for line in [
            "0123456789abcdef0123456789abcdef01234567 is a commit",
            "aVeryLongFunctionNameWithNoDigitsInItAnywhere()",
            "Qk3xQk3xQk3xQk3xQk3xQk3xQk3xQk3 is 31 long",
        ] {
            let shown = show(format!(
                "if s == \"{header}\" {{\n  return go(pem);\n{line}\n"
            ));
            assert_eq!(shown[1..], ["  return go(pem);", line]);
        }
        // A known value that starts in a key and runs past it is hidden whole.
        let known = [("NOTE", "Qk3x\nlet hidden = 1")];
        let scanner = Scanner::new(fusor_secrets::KnownSecrets::from_env(
            &Default::default(),
            &known,
        ));
        let content = format!("{header}\nQk3x\nlet hidden = 1; let next = 2;\n");
        let input = json!({"file_path":"x", "content":content});
        let (_, lines) = for_call("Write", &input, None, Some(&scanner)).unwrap();
        assert_eq!(lines[2].text, format!("{marker}; let next = 2;"));
    }

    #[test]
    fn a_question_whose_whole_change_is_masked_does_not_point_above() {
        let env = crate::tests::env();
        let key = crate::keys::tests::key().join("\n") + "\n";
        for (content, note) in [
            (
                key.clone(),
                "The change holds a secret and cannot be shown in full.",
            ),
            (format!("{key}let next = 1;\n"), "The change is above."),
            ("[redacted: private_key]\n".into(), "The change is above."),
        ] {
            let (mut app, _rx) = crate::tests::app(&env);
            app.scanner = Some(Scanner::empty().into());
            let (tx, _answer) = tokio::sync::oneshot::channel();
            let input = json!({"file_path":"config", "content":content});
            app.on_request(request("Write", input, &env.root), tx);
            app.announce_prompt(60, false);
            let card = app.card().unwrap();
            let why = card.facts[0].1.to_string();
            assert!(why.ends_with(note), "{why}");
            assert_eq!(card.answers[0].text, "Yes, create this file");
        }
    }
}
