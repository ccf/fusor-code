//! `@path` imports in instruction files.
//!
//! An import is `@` at the start of a line or after whitespace, followed by a path that
//! runs to the next unescaped whitespace (`\ ` is a space). It resolves relative to the
//! importing file, from `~/`, or as an absolute path, and its text replaces the `@path`
//! token. Imports inside code spans or fences are ignored, a quoted path is not an import,
//! and a target that does not exist leaves the token as written.
//!
//! An import in a repo file whose target lies outside the project root, lexically or after
//! resolving symlinks, is reported and never opened. Imports nest up to
//! [`MAX_IMPORT_HOPS`] hops from the instruction file; a deeper import, or one that would
//! form a cycle, is reported and left as written.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::fs::ReadFs;
use crate::instructions::{
    Located, fence_marker, locate, normalize, read_text, strip_html_comments,
};
use crate::report::ParseReport;
use crate::rules::outside_message;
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
    let start = fs
        .canonicalize(importing_file)
        .unwrap_or_else(|_| normalize(importing_file));
    let mut stack = vec![start];
    expand(text, importing_file, ctx, fs, report, &mut stack)
}

/// `stack` holds the resolved paths from the instruction file down to `file`.
fn expand(
    text: &str,
    file: &Path,
    ctx: &ImportCtx,
    fs: &dyn ReadFs,
    report: &mut ParseReport,
    stack: &mut Vec<PathBuf>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (range, raw) in find_imports(text) {
        out.push_str(&text[last..range.start]);
        let token = &text[range.clone()];
        match import(&raw, token, file, ctx, fs, report, stack) {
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
    ctx: &ImportCtx,
    fs: &dyn ReadFs,
    report: &mut ParseReport,
    stack: &mut Vec<PathBuf>,
) -> Option<String> {
    let target = normalize(&match raw.strip_prefix("~/") {
        Some(rest) => ctx.home.join(rest),
        None => file.parent().unwrap_or(Path::new("/")).join(raw),
    });
    let boundary = ctx.scope.is_repo().then_some(ctx.project_root);
    let mut skip = |why: String| {
        report
            .file_errors
            .push((file.to_path_buf(), format!("import {token} {why}")));
        None
    };
    let real = match locate(fs, &target, boundary) {
        Located::Found(real) => real,
        Located::Missing => return None,
        Located::Outside => return skip(outside_message()),
        Located::Failed(e) => return skip(e.to_string()),
    };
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
    let expanded = expand(&text, &target, ctx, fs, report, stack);
    stack.pop();
    Some(expanded)
}

/// Each import's byte range in `text` (from the `@`) and its unescaped path.
fn find_imports(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if let Some(open) = fence {
            if fence_marker(line).is_some_and(|m| m.0 == open.0 && m.1 >= open.1 && m.2) {
                fence = None;
            }
            continue;
        }
        if let Some((ch, len, _)) = fence_marker(line) {
            fence = Some((ch, len));
            continue;
        }
        find_in_line(line, line_start, &mut found);
    }
    found
}

fn find_in_line(line: &str, line_start: usize, found: &mut Vec<(Range<usize>, String)>) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut span: Option<usize> = None;
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        if c == '`' {
            let run = chars[i..].iter().take_while(|(_, c)| *c == '`').count();
            span = match span {
                None => Some(run),
                Some(open) if open == run => None,
                other => other,
            };
            i += run;
            continue;
        }
        let after_space = i == 0 || chars[i - 1].1.is_whitespace();
        if span.is_some() || c != '@' || !after_space {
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
        let end = chars.get(j).map_or(line.len(), |(at, _)| *at);
        if !path.is_empty() && !path.starts_with(['"', '\'', '@']) {
            found.push((line_start + at..line_start + end, path));
        }
        i = j;
    }
}
