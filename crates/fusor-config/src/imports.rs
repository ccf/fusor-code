//! `@path` imports in instruction files.
//!
//! An import is `@` at the start of a line or after whitespace, followed by a path that
//! runs to the next unescaped whitespace (`\ ` is a space). It resolves relative to the
//! importing file, from `~/`, or as an absolute path, and its text replaces the `@path`
//! token. Imports inside code spans (which may cross lines), fenced code or indented code
//! blocks are ignored, a quoted path is not an import,
//! and a target that does not exist leaves the token as written.
//!
//! An import in a repo file whose target lies outside the project root, lexically or after
//! resolving symlinks, is reported and never opened. Imports nest up to
//! [`MAX_IMPORT_HOPS`] hops from the instruction file; a deeper import, or one that would
//! form a cycle, is reported and left as written.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::fs::ReadFs;
use crate::instructions::{
    Located, Shut, fence_marker, locate, normalize, read_text, strip_html_comments,
};
use crate::report::ParseReport;
use crate::settings::Scope;

/// How many imports deep an instruction file may reach.
pub const MAX_IMPORT_HOPS: usize = 4;

/// Where an instruction file sits, which decides what it may import.
#[derive(Debug, Clone, Copy)]
pub struct ImportCtx<'a> {
    /// The importing file's scope. Repo scopes may import only inside `project_root`.
    pub scope: Scope,
    /// The directory a repo file's imports must stay inside.
    pub project_root: &'a Path,
    /// What `~/` expands to.
    pub home: &'a Path,
}

/// `text` with each import replaced by the imported file's text, itself expanded.
/// Skipped imports are recorded in `report` against the file that holds them.
pub fn expand_imports(
    text: &str,
    importing_file: &Path,
    ctx: &ImportCtx,
    fs: &dyn ReadFs,
    report: &mut ParseReport,
) -> String {
    expand_imports_shut(text, importing_file, ctx, fs, report, None)
}

/// [`expand_imports`] for a session that may not be loading the project's files: with
/// `shut`, an import the person's own file makes, at any depth, that resolves inside the
/// project is reported and never opened, so nothing it imports in turn is read either.
pub(crate) fn expand_imports_shut(
    text: &str,
    importing_file: &Path,
    ctx: &ImportCtx,
    fs: &dyn ReadFs,
    report: &mut ParseReport,
    shut: Option<&Shut>,
) -> String {
    let start = fs
        .canonicalize(importing_file)
        .unwrap_or_else(|_| normalize(importing_file));
    let mut stack = vec![start];
    let to = Reader { ctx, fs, shut };
    expand(text, importing_file, &to, report, &mut stack)
}

/// What every import of one instruction file is resolved and read with.
struct Reader<'a> {
    ctx: &'a ImportCtx<'a>,
    fs: &'a dyn ReadFs,
    shut: Option<&'a Shut>,
}

/// `stack` holds the resolved paths from the instruction file down to `file`.
fn expand(
    text: &str,
    file: &Path,
    to: &Reader,
    report: &mut ParseReport,
    stack: &mut Vec<PathBuf>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (range, raw) in find_imports(text) {
        out.push_str(&text[last..range.start]);
        let token = &text[range.clone()];
        match import(&raw, token, file, to, report, stack) {
            Some(imported) => out.push_str(&imported),
            None => out.push_str(token),
        }
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

fn import(
    raw: &str,
    token: &str,
    file: &Path,
    to: &Reader,
    report: &mut ParseReport,
    stack: &mut Vec<PathBuf>,
) -> Option<String> {
    let Reader { ctx, fs, shut } = *to;
    // `locate` sees the joined path before normalizing, so it can refuse `//host` paths.
    let joined = match raw.strip_prefix("~/") {
        Some(rest) => ctx.home.join(rest),
        None => file.parent().unwrap_or(Path::new("/")).join(raw),
    };
    let target = normalize(&joined);
    let boundary = ctx.scope.is_repo().then_some(ctx.project_root);
    let mut skip = |why: String| {
        report
            .file_errors
            .push((file.to_path_buf(), format!("import {token} {why}")));
        None
    };
    let real = match locate(fs, &joined, boundary) {
        Located::Found(real) => real,
        Located::Missing => return None,
        Located::Skipped(why) => return skip(why),
    };
    if let Some(folders) = shut.and_then(|s| s.holds(ctx.scope, fs, &joined, &real)) {
        report.skip_in_folder(file, folders);
        return None;
    }
    if stack.len() > MAX_IMPORT_HOPS {
        return skip(format!(
            "is more than {MAX_IMPORT_HOPS} hops from the instruction file; skipped"
        ));
    }
    if stack.contains(&real) {
        return skip("forms a cycle; cut".to_string());
    }
    let text = strip_html_comments(&read_text(fs, &real, &target, report)?);
    stack.push(real);
    let expanded = expand(&text, &target, to, report, stack);
    stack.pop();
    Some(expanded)
}

/// Each import's byte range in `text` (from the `@`) and its unescaped path. Fenced and
/// indented code blocks are skipped whole; the rest is split into paragraphs, where code
/// spans may cross lines.
fn find_imports(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut paragraph: Option<Range<usize>> = None;
    let flush = |paragraph: &mut Option<Range<usize>>, found: &mut Vec<_>| {
        if let Some(range) = paragraph.take() {
            find_in_paragraph(text, range, found);
        }
    };
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if let Some(open) = fence {
            if fence_marker(line).is_some_and(|m| m.0 == open.0 && m.1 >= open.1 && m.2) {
                fence = None;
            }
            continue;
        }
        if let Some((ch, len, _)) = fence_marker(line) {
            flush(&mut paragraph, &mut found);
            fence = Some((ch, len));
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut paragraph, &mut found);
            continue;
        }
        // An indented line outside a paragraph is code; inside one it continues it.
        let indented = line.starts_with("    ") || line.starts_with('\t');
        if indented && paragraph.is_none() {
            continue;
        }
        paragraph = Some(paragraph.map_or(start..offset, |p| p.start..offset));
    }
    flush(&mut paragraph, &mut found);
    found
}

/// Imports in one paragraph, outside code spans. A backtick run opens a span only if a
/// run of the same length closes it later in the paragraph; otherwise it is literal.
fn find_in_paragraph(text: &str, range: Range<usize>, found: &mut Vec<(Range<usize>, String)>) {
    let base = range.start;
    let para = &text[range];
    let chars: Vec<(usize, char)> = para.char_indices().collect();
    // Every backtick run, and for each the next run of the same length, found in one
    // pass each way so the scan stays linear however many runs never close.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut k = 0;
    while k < chars.len() {
        let len = chars[k..].iter().take_while(|(_, c)| *c == '`').count();
        if len > 0 {
            runs.push((k, len));
            k += len;
        } else {
            k += 1;
        }
    }
    let mut next_same = vec![None; runs.len()];
    let mut later: HashMap<usize, usize> = HashMap::new();
    for (r, &(_, len)) in runs.iter().enumerate().rev() {
        next_same[r] = later.insert(len, r);
    }
    let mut r = 0;
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        if c == '`' {
            // Runs inside an import path were consumed with it.
            while runs[r].0 < i {
                r += 1;
            }
            let (_, len) = runs[r];
            match next_same[r] {
                Some(close) => {
                    i = runs[close].0 + len;
                    r = close + 1;
                }
                None => {
                    i += len;
                    r += 1;
                }
            }
            continue;
        }
        if c != '@' || !(i == 0 || chars[i - 1].1.is_whitespace()) {
            i += 1;
            continue;
        }
        let mut path = String::new();
        let mut j = i + 1;
        while j < chars.len() {
            let c = chars[j].1;
            if c == '\\' && chars.get(j + 1).is_some_and(|n| n.1 == ' ') {
                path.push(' ');
                j += 2;
            } else if c.is_whitespace() {
                break;
            } else {
                path.push(c);
                j += 1;
            }
        }
        let end = chars.get(j).map_or(para.len(), |(at, _)| *at);
        if !path.is_empty() && !path.starts_with(['"', '\'', '@']) {
            found.push((base + at..base + end, path));
        }
        i = j;
    }
}
