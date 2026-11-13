//! A Query task's citations, checked at its base commit (Task 14).
//!
//! A finding is kept only if its path names a regular file in the base commit's tree, its
//! line range lies inside that file, and its quote occurs within those lines. Every read goes
//! through the harness repo at `base`, never through the sidekick's work tree, so a file the
//! sidekick wrote or changed is never cited. A path is taken as written: one that is absolute
//! or holds `.`, `..` or an empty segment is dropped rather than resolved, and a link, a
//! gitlink, a directory, a file over [`Limits::citation_file_bytes`], a binary file (one
//! holding a NUL byte or not UTF-8) and a quote with no visible character are dropped too.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use fusor_git::{GitError, HarnessRepo};
use fusor_protocol::task::{Finding, GitSha};

use crate::Limits;

/// Where blob sizes and contents come from: the harness repo, or a test's fake.
trait Blobs {
    fn size(&self, sha: &GitSha) -> Result<u64, GitError>;
    fn read(&self, sha: &GitSha) -> Result<Vec<u8>, GitError>;
}

impl Blobs for HarnessRepo {
    fn size(&self, sha: &GitSha) -> Result<u64, GitError> {
        self.blob_size(sha)
    }

    fn read(&self, sha: &GitSha) -> Result<Vec<u8>, GitError> {
        self.read_blob(sha)
    }
}

/// The findings whose citation holds at `base`, in their order, and how many were dropped.
/// Past [`Limits::query_findings_max`], findings are dropped unchecked, as is one whose
/// path is over 4,096 bytes. A finding whose path cannot be listed at base is dropped.
pub fn check(
    h: &HarnessRepo,
    base: &GitSha,
    findings: Vec<Finding>,
    limits: &Limits,
) -> (Vec<Finding>, usize) {
    let total = findings.len();
    // Only the cited paths are listed, each taken literally. A path too long to be a real
    // one is dropped unlisted, and the rest go to git in batches, so no argv nears the
    // system's cap: one call for every path could fail to start and drop every finding.
    let mut cited: Vec<&Path> = findings
        .iter()
        .take(limits.query_findings_max)
        .filter_map(|f| plain(&f.path))
        .filter(|p| p.as_os_str().len() <= PATH_BYTES)
        .collect();
    cited.sort();
    cited.dedup();
    let mut files: BTreeMap<PathBuf, GitSha> = BTreeMap::new();
    for batch in batches(&cited) {
        match h.ls_tree_paths(base, batch) {
            Ok(entries) => files.extend(
                entries
                    .into_iter()
                    .filter(|e| e.kind == "blob" && e.mode & 0o170000 == 0o100000)
                    .map(|e| (e.path, e.sha)),
            ),
            // Only this batch's citations are dropped.
            Err(e) => tracing::warn!(error = %e, "listing cited paths at base failed"),
        }
    }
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
        let lines = Lines::new(&text);
        for i in cited {
            keep[i] = lines.holds(&findings[i]);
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

/// The longest cited path listed, in bytes; a longer one is dropped unchecked.
const PATH_BYTES: usize = 4_096;

/// The most bytes of paths on one `ls-tree` argv.
const BATCH_BYTES: usize = 64 << 10;

/// `paths` in runs whose total length stays under [`BATCH_BYTES`] (each path is at most
/// [`PATH_BYTES`], so every run holds at least one).
fn batches<'a, 'b>(paths: &'b [&'a Path]) -> Vec<&'b [&'a Path]> {
    let mut out = Vec::new();
    let (mut from, mut bytes) = (0, 0);
    for (i, p) in paths.iter().enumerate() {
        let n = p.as_os_str().len() + 1;
        if bytes + n > BATCH_BYTES && i > from {
            out.push(&paths[from..i]);
            (from, bytes) = (i, 0);
        }
        bytes += n;
    }
    if from < paths.len() {
        out.push(&paths[from..]);
    }
    out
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
    // `components` folds a `.` in the middle, an empty segment and a trailing `/` away:
    // refuse them in the raw bytes too.
    let odd = p
        .as_os_str()
        .as_encoded_bytes()
        .split(|b| *b == b'/')
        .any(|seg| seg.is_empty() || seg == b"." || seg == b"..");
    (any && !odd).then_some(p)
}

/// The blob's text, if it is at most `cap` bytes, UTF-8 and free of NUL bytes. Its size is
/// read first, so a bigger blob is never read.
fn read_text(h: &dyn Blobs, sha: &GitSha, cap: u64) -> Option<String> {
    match h.size(sha) {
        Ok(n) if n <= cap => {}
        _ => return None,
    }
    let bytes = h.read(sha).ok()?;
    if bytes.len() as u64 > cap || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// A file's text with where each line starts, built once for every finding citing it. Lines
/// are counted from 1 and end at `\n`; a final `\n` does not start another line.
struct Lines<'a> {
    body: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Lines<'a> {
        let body = text.strip_suffix('\n').unwrap_or(text);
        let starts = if body.is_empty() {
            Vec::new()
        } else {
            std::iter::once(0)
                .chain(body.match_indices('\n').map(|(i, _)| i + 1))
                .collect()
        };
        Lines { body, starts }
    }

    /// Whether `f`'s line range lies in the file and its quote occurs within those lines. A
    /// quote's trailing line ends are not part of what it must match, and a quote with no
    /// visible character matches nothing.
    fn holds(&self, f: &Finding) -> bool {
        let quote = f.quote.trim_end_matches(['\n', '\r']);
        if quote.trim().is_empty() || f.start_line == 0 || f.end_line < f.start_line {
            return false;
        }
        let (s, e) = (f.start_line as usize, f.end_line as usize);
        if e > self.starts.len() {
            return false;
        }
        let from = self.starts[s - 1];
        let to = self.starts.get(e).map_or(self.body.len(), |n| n - 1);
        self.body[from..to].contains(quote)
    }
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

    fn holds(text: &str, f: &Finding) -> bool {
        Lines::new(text).holds(f)
    }

    /// Blobs of one size, counting reads.
    struct Fake {
        size: u64,
        reads: std::cell::Cell<usize>,
    }

    impl Blobs for Fake {
        fn size(&self, _: &GitSha) -> Result<u64, GitError> {
            Ok(self.size)
        }

        fn read(&self, _: &GitSha) -> Result<Vec<u8>, GitError> {
            self.reads.set(self.reads.get() + 1);
            Ok(vec![b'x'; self.size as usize])
        }
    }

    #[test]
    fn a_blob_over_the_bound_is_never_read() {
        let sha = GitSha::parse(&"0".repeat(40)).unwrap();
        let big = Fake {
            size: 10_000,
            reads: Default::default(),
        };
        assert_eq!(read_text(&big, &sha, 1_000), None);
        assert_eq!(big.reads.get(), 0);
        let small = Fake {
            size: 10,
            reads: Default::default(),
        };
        assert_eq!(
            read_text(&small, &sha, 1_000).as_deref(),
            Some("xxxxxxxxxx")
        );
        assert_eq!(small.reads.get(), 1);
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
        assert!(!holds("a b\n", &f(1, 1, " ")));
    }

    #[test]
    fn batches_stay_under_their_byte_bound() {
        let long: Vec<PathBuf> = (0..100)
            .map(|i| PathBuf::from(format!("{i:03}{}", "a".repeat(2_000))))
            .collect();
        let refs: Vec<&Path> = long.iter().map(PathBuf::as_path).collect();
        let b = batches(&refs);
        assert!(b.len() > 1);
        assert_eq!(b.iter().map(|x| x.len()).sum::<usize>(), 100);
        for x in &b {
            assert!(x.iter().map(|p| p.as_os_str().len() + 1).sum::<usize>() <= BATCH_BYTES);
        }
        assert!(batches(&[]).is_empty());
    }

    #[test]
    fn plain_paths_hold_names_only() {
        assert!(plain(Path::new("a/b.rs")).is_some());
        for p in [
            "", "/a", "./a", "a/./b", "a/../b", "..", "a/..", "a//b", "a/",
        ] {
            assert!(plain(Path::new(p)).is_none(), "{p}");
        }
    }
}
