//! A Query task's citations, checked at its base commit (Task 14).
//!
//! A finding is kept only if its path names a regular file in the base commit's tree, its
//! line range lies inside that file, and its quote occurs within those lines. Every read goes
//! through the harness repo at `base`, never through the sidekick's work tree, so a file the
//! sidekick wrote or changed is never cited. A path is taken as written: one that is absolute
//! or holds `.` or `..` is dropped rather than resolved, and a link, a gitlink, a directory, a
//! file over [`Limits::citation_file_bytes`], a binary file (one holding a NUL byte or not
//! UTF-8) and an empty quote are dropped too.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use fusor_git::HarnessRepo;
use fusor_protocol::task::{Finding, GitSha};

use crate::Limits;

/// The findings whose citation holds at `base`, in their order, and how many were dropped.
/// Past [`Limits::query_findings_max`], findings are dropped unchecked. If the base tree
/// cannot be listed, every finding is dropped.
pub fn check(
    h: &HarnessRepo,
    base: &GitSha,
    findings: Vec<Finding>,
    limits: &Limits,
) -> (Vec<Finding>, usize) {
    let total = findings.len();
    let files: BTreeMap<PathBuf, GitSha> = match h.ls_tree(base) {
        Ok(entries) => entries
            .into_iter()
            .filter(|e| e.kind == "blob" && e.mode & 0o170000 == 0o100000)
            .map(|e| (e.path, e.sha))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "listing the base tree for a citation check failed");
            return (Vec::new(), total);
        }
    };
    // Each file is read once, for every finding that cites it, and let go before the next.
    let mut by_file: BTreeMap<&GitSha, Vec<usize>> = BTreeMap::new();
    for (i, f) in findings.iter().enumerate().take(limits.query_findings_max) {
        if let Some(sha) = plain(&f.path).and_then(|p| files.get(p)) {
            by_file.entry(sha).or_default().push(i);
        }
    }
    let mut keep = vec![false; total];
    for (sha, cited) in by_file {
        let Some(text) = read_text(h, sha, limits.citation_file_bytes) else {
            continue;
        };
        for i in cited {
            keep[i] = holds(&text, &findings[i]);
        }
    }
    let kept: Vec<Finding> = findings
        .into_iter()
        .zip(keep)
        .filter_map(|(f, k)| k.then_some(f))
        .collect();
    let dropped = total - kept.len();
    (kept, dropped)
}

/// `p` if it is a relative path of plain names only.
fn plain(p: &Path) -> Option<&Path> {
    let mut any = false;
    for c in p.components() {
        match c {
            Component::Normal(_) => any = true,
            _ => return None,
        }
    }
    // `components` folds a `.` in the middle away: refuse it in the raw bytes too.
    let dotted = p
        .as_os_str()
        .as_encoded_bytes()
        .split(|b| *b == b'/')
        .any(|seg| seg == b"." || seg == b"..");
    (any && !dotted).then_some(p)
}

/// The blob's text, if it is at most `cap` bytes, UTF-8 and free of NUL bytes. Its size is
/// read first, so a bigger blob is never read.
fn read_text(h: &HarnessRepo, sha: &GitSha, cap: u64) -> Option<String> {
    match h.blob_size(sha) {
        Ok(n) if n <= cap => {}
        _ => return None,
    }
    let bytes = h.read_blob(sha).ok()?;
    if bytes.len() as u64 > cap || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Whether `f`'s line range lies in `text` and its quote occurs within those lines. Lines
/// are counted from 1 and end at `\n`; a final `\n` does not start another line. A quote's
/// trailing line ends are not part of what it must match.
fn holds(text: &str, f: &Finding) -> bool {
    let quote = f.quote.trim_end_matches(['\n', '\r']);
    if quote.is_empty() || f.start_line == 0 || f.end_line < f.start_line {
        return false;
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return false;
    }
    // Byte offsets where each line starts.
    let starts: Vec<usize> = std::iter::once(0)
        .chain(body.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let (s, e) = (f.start_line as usize, f.end_line as usize);
    if e > starts.len() {
        return false;
    }
    let from = starts[s - 1];
    let to = starts.get(e).map_or(body.len(), |n| n - 1);
    body[from..to].contains(quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(start: u32, end: u32, quote: &str) -> Finding {
        Finding {
            path: "x".into(),
            start_line: start,
            end_line: end,
            quote: quote.into(),
        }
    }

    #[test]
    fn a_quote_must_lie_inside_its_lines() {
        let t = "one\ntwo\nthree\n";
        assert!(holds(t, &f(1, 1, "one")));
        assert!(holds(t, &f(2, 3, "two\nthree")));
        assert!(holds(t, &f(3, 3, "three\n")));
        assert!(holds("no newline", &f(1, 1, "newline")));
        assert!(!holds(t, &f(1, 1, "one\ntwo")));
        assert!(!holds(t, &f(2, 2, "one")));
        assert!(!holds(t, &f(4, 4, "three")));
        assert!(!holds(t, &f(0, 1, "one")));
        assert!(!holds(t, &f(2, 1, "two")));
        assert!(!holds(t, &f(1, 1, "\r\n")));
        assert!(!holds("", &f(1, 1, "x")));
    }

    #[test]
    fn plain_paths_hold_names_only() {
        assert!(plain(Path::new("a/b.rs")).is_some());
        for p in ["", "/a", "./a", "a/./b", "a/../b", "..", "a/.."] {
            assert!(plain(Path::new(p)).is_none(), "{p}");
        }
    }
}
