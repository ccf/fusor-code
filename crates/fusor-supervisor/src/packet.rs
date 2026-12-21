//! The review packet the lead reads for an Edit result, and the paged diff behind `ReadDiff`.
//!
//! Every path, hunk and line here is sidekick-written. This module only selects and pages
//! it; the supervisor and the `ReadDiff` tool deliver it to the lead inside the untrusted-data
//! envelope (Ruling 59), and the patch bytes are stored as a blob labelled `diff` (Ruling 69).
//! Each file's part of the diff is redacted whole before anything is cut from it (Rulings S10
//! and S11): a secret cut by a hunk or a page boundary would leave its later part with
//! nothing for the scanner to start from, such as a private key's base64 lines without its
//! header.
//!
//! That redaction sees only the diff, and git cuts a file into hunks first: an edit far
//! from a key's header gives hunks of key lines with no header in them. So a file the
//! capture flagged [`Flag::SecretContent`] (it scans the whole new blob) is withheld whole:
//! no hunk, only its `diff --git` line and a note in the stored diff, and `ReadDiff`
//! refuses it. The per-section redaction stays the second layer, for files not flagged.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fusor_git::{GitError, HarnessRepo, diff};
use fusor_protocol::task::{Flag, GitSha, Hunk, HunkReason, Omitted, ReviewPacket, TaskBrief};
use fusor_secrets::Scanner;
use fusor_tools::envelope::{Cursor, page};
use ignore::gitignore::GitignoreBuilder;

use crate::Limits;
use crate::flags::{in_brief, is_lockfile, paths_of};

/// A diff over the hard limit (Ruling 17): the result is refused, never summarized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooLarge {
    pub lines: u64,
    /// The patch's bytes; over `max_bytes`, the read stopped there, so this is
    /// `max_bytes + 1`, a lower bound.
    pub bytes: u64,
    pub max_lines: u64,
    pub max_bytes: u64,
}

/// Why no packet was built.
#[derive(Debug)]
pub enum PacketError {
    TooLarge(TooLarge),
    Git(GitError),
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PacketError::TooLarge(t) => write!(
                f,
                "the diff is too large to review: {} changed lines and {} bytes \
                 (limits {} and {})",
                t.lines, t.bytes, t.max_lines, t.max_bytes
            ),
            PacketError::Git(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PacketError {}

impl From<GitError> for PacketError {
    fn from(e: GitError) -> Self {
        PacketError::Git(e)
    }
}

/// The review packet for `base..head`, with `patch: None`, and the patch bytes, which the
/// supervisor stores as a blob labelled `diff` and names in `patch` (Ruling 69).
///
/// Each file's part of the patch is redacted with `scanner` as a whole, before its hunks are
/// cut from it, and the bytes returned are the redacted patch; the patch ID is the git
/// patch's own. A file [`withheld`] by `flags` gives no hunk, is listed in `omitted` with the
/// flag's kind as its reason, and its part of the returned bytes is only its `diff --git`
/// line and a note.
///
/// Hunks of flagged paths, then of paths in `brief.files`, come first, while they fit in
/// `limits.packet_inline_chars`; a path whose hunks do not fit, and every other path, goes
/// in `omitted`. Any flag, or `sample`, makes the packet `full`: every hunk is inlined. In
/// either case lockfiles, binary changes and the files that the base commit's `.gitattributes`
/// marks `linguist-generated` or `-diff` are never inlined (Ruling 23). A path whose part's
/// redaction changed its `diff --git` line or swallowed a hunk or a binary marker is listed
/// in `omitted` as well, so it never drops out of the packet. Over the hard limit
/// (`diff_max_lines` or `diff_max_bytes`) it is [`PacketError::TooLarge`].
#[allow(clippy::too_many_arguments)]
pub fn build(
    h: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    brief: &TaskBrief,
    flags: &[Flag],
    sample: bool,
    limits: &Limits,
    scanner: &Scanner,
) -> Result<(ReviewPacket, Vec<u8>), PacketError> {
    let diffstat = diff::stat(h, base, head)?;
    let lines: u64 = diffstat
        .iter()
        .map(|s| u64::from(s.added) + u64::from(s.removed))
        .sum();
    let too_large = |bytes: u64| {
        PacketError::TooLarge(TooLarge {
            lines,
            bytes,
            max_lines: limits.diff_max_lines,
            max_bytes: limits.diff_max_bytes,
        })
    };
    // The patch is read only up to the byte limit, so a huge change is never held whole.
    let Some(patch) = diff::patch_capped(h, base, head, limits.diff_max_bytes)? else {
        return Err(too_large(limits.diff_max_bytes.saturating_add(1)));
    };
    if lines > limits.diff_max_lines {
        return Err(too_large(patch.len() as u64));
    }
    let patch_id = diff::patch_id_of(h, &patch)?;
    let generated = Generated::at(h, base)?;
    let sections = sections(&patch, scanner)?;
    let mut withheld = withheld(flags);
    // A later private walk may have retired a previously shareable path.
    // The current packet and its stored patch must agree with ReadDiff.
    for section in &sections {
        if h.excluded(&section.path)? {
            withheld.insert(&section.path, "excluded");
        }
    }
    let first = section_starts(&patch)
        .first()
        .copied()
        .unwrap_or(patch.len());
    let mut redacted = scanner
        .redact(&String::from_utf8_lossy(&patch[..first]))
        .text
        .into_bytes();
    for s in &sections {
        match withheld.get(s.path.as_path()) {
            Some(kind) => {
                // The `diff --git` line, redacted as the section was, names the file.
                let line = s.text.lines().next().unwrap_or_default();
                redacted.extend_from_slice(
                    format!("{line}\n[fusor: withheld: the capture flagged it {kind}]\n")
                        .as_bytes(),
                );
            }
            None => redacted.extend_from_slice(s.text.as_bytes()),
        }
    }

    let flagged: BTreeSet<&Path> = flags.iter().flat_map(paths_of).collect();
    let full = !flags.is_empty() || sample;
    let reason = |p: &Path| {
        if flagged.contains(p) {
            Some(HunkReason::Flagged)
        } else if in_brief(p, &brief.files) {
            Some(HunkReason::InBrief)
        } else {
            None
        }
    };
    let rank = |r: Option<HunkReason>| match r {
        Some(HunkReason::Flagged) => 0,
        Some(HunkReason::InBrief) => 1,
        _ => 2,
    };
    let mut order: Vec<&Section> = sections.iter().collect();
    order.sort_by_key(|s| rank(reason(&s.path)));

    let counted: BTreeMap<&Path, u32> = diffstat
        .iter()
        .map(|s| (s.path.as_path(), s.added + s.removed))
        .collect();
    let (mut hunks, mut omitted) = (Vec::new(), Vec::new());
    let mut used = 0usize;
    for s in order {
        let lines = counted.get(s.path.as_path()).copied().unwrap_or(0);
        if let Some(kind) = withheld.get(s.path.as_path()) {
            omitted.push(Omitted {
                path: s.path.clone(),
                lines,
                reason: Some((*kind).to_owned()),
            });
            continue;
        }
        if s.hunks.is_empty() && !s.binary && !s.hidden {
            continue; // nothing to read: a mode change or an empty file
        }
        // Only text halves have hunks: a binary half (of a type change too) is never inlined,
        // and the other half still is.
        let skip = s.hunks.is_empty() || is_lockfile(&s.path) || generated.contains(&s.path);
        let why = reason(&s.path);
        let size: usize = s
            .hunks
            .iter()
            .map(|(hd, t)| hd.chars().count() + t.chars().count())
            .sum();
        let inline = !skip
            && if full {
                true
            } else {
                why.is_some() && used + size <= limits.packet_inline_chars
            };
        if !inline {
            omitted.push(Omitted {
                path: s.path.clone(),
                lines,
                reason: None,
            });
            continue;
        }
        used += size;
        if s.binary || s.hidden {
            omitted.push(Omitted {
                path: s.path.clone(),
                lines,
                reason: None,
            });
        }
        let why = why.unwrap_or(HunkReason::Full);
        hunks.extend(s.hunks.iter().map(|(header, text)| Hunk {
            path: s.path.clone(),
            header: header.clone(),
            text: text.clone(),
            why,
        }));
    }
    let packet = ReviewPacket {
        diffstat,
        hunks,
        omitted,
        full,
        sampled: sample,
        patch: None,
        patch_id: Some(patch_id),
        logs: BTreeMap::new(),
    };
    Ok((packet, redacted))
}

/// One page of one file's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPage {
    pub text: String,
    /// Where the next page starts; `None` at the end.
    pub next: Option<Cursor>,
    /// The kind of the flag that withholds the file (see [`withheld`]); its page is then
    /// empty.
    pub withheld: Option<String>,
}

/// The files whose diff is withheld whole, with the kind of the flag that withholds each:
/// those `flags` mark [`Flag::SecretContent`] (Ruling S11). The capture scanned each one's
/// whole blob, while the diff's redaction sees only the hunks git cut from it.
pub fn withheld(flags: &[Flag]) -> BTreeMap<&Path, &'static str> {
    flags
        .iter()
        .filter_map(|f| match f {
            Flag::SecretContent { path, .. } => Some((path.as_path(), "secret_content")),
            _ => None,
        })
        .collect()
}

/// The page from `from` of `path`'s part of the diff `base..head` (every `diff --git`
/// section for it, with headers and hunks: a type change has two), holding at most `budget` characters, as [`page`] cuts it (Ruling 84).
/// The section is redacted with `scanner` as a whole before it is cut or paged, so `from`
/// and `end_line` count the redacted text's lines, as the pages the lead reads do. With
/// `end_line`, the section ends after that line. A path the diff does not change gives an
/// empty page.
///
/// A path [`withheld`] by `flags`, the flags of `head`'s capture, gives an empty page whose
/// `withheld` names the flag's kind, and its diff is never read.
///
/// The `ReadDiff` tool wraps the text as untrusted data with `source="diff"`, sizes `budget`
/// as `page_cap(cap_chars) - PAGE_RESERVE` and adds a trusted note naming `next`.
#[allow(clippy::too_many_arguments)]
pub fn read_diff(
    h: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    path: &Path,
    from: Cursor,
    end_line: Option<u32>,
    budget: usize,
    scanner: &Scanner,
    flags: &[Flag],
) -> Result<DiffPage, GitError> {
    let reason = if h.excluded(path)? {
        Some("excluded")
    } else {
        withheld(flags).get(path).copied()
    };
    if let Some(kind) = reason {
        return Ok(DiffPage {
            text: String::new(),
            next: None,
            withheld: Some(kind.to_owned()),
        });
    }
    let patch = diff::patch(h, base, head)?;
    let Some(section) = sections(&patch, scanner)?
        .into_iter()
        .find(|s| s.path == path)
    else {
        return Ok(DiffPage {
            text: String::new(),
            next: None,
            withheld: None,
        });
    };
    let text = match end_line {
        Some(end) => {
            let cut: usize = section
                .text
                .split_inclusive('\n')
                .take(end as usize)
                .map(str::len)
                .sum();
            &section.text[..cut]
        }
        None => section.text.as_str(),
    };
    let p = page(text, from, budget);
    Ok(DiffPage {
        text: p.text.to_owned(),
        next: p.next,
        withheld: None,
    })
}

/// One file's part of a patch.
#[derive(Debug)]
struct Section {
    path: PathBuf,
    /// The whole section, as text, redacted.
    text: String,
    /// Each hunk's `@@` line and its body, from the section's text halves.
    hunks: Vec<(String, String)>,
    /// Whether a half of it (both, for a type change) is a binary patch.
    binary: bool,
    /// Whether its redaction changed its `diff --git` line or swallowed a hunk's `@@` line or
    /// a binary marker (a path holding a PEM header does), so its hunks do not show all of the
    /// change: it is listed in `omitted` too.
    hidden: bool,
}

/// Where each section of a `diff-tree -p` patch starts: at each line beginning
/// `diff --git `. No hunk line can, since each starts with ` `, `+`, `-` or `\`, and a binary
/// patch's base85 lines hold no space.
fn section_starts(patch: &[u8]) -> Vec<usize> {
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    for line in patch.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            starts.push(at);
        }
        at += line.len();
    }
    starts
}

/// Splits a `diff-tree -p` patch into its files' sections, one per path, at
/// [`section_starts`]. Each part's text is redacted with `scanner` as a whole, before its
/// hunks are cut from it (Ruling S10): a secret without its end (a private key with no
/// footer) runs to the end of its part and no further.
fn sections(patch: &[u8], scanner: &Scanner) -> Result<Vec<Section>, GitError> {
    let starts = section_starts(patch);
    let mut out: Vec<Section> = Vec::new();
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(patch.len());
        let raw = &patch[start..end];
        let first = raw.split(|b| *b == b'\n').next().unwrap_or_default();
        let path = header_path(&first[b"diff --git ".len()..]).ok_or_else(|| GitError::Output {
            argv: vec!["diff-tree".into(), "-p".into()],
            detail: String::from_utf8_lossy(first).into_owned(),
        })?;
        let raw_text = String::from_utf8_lossy(raw);
        let text = scanner.redact(&raw_text).text;
        let count = |t: &str, f: fn(&str) -> bool| t.split_inclusive('\n').filter(|l| f(l)).count();
        // The path itself redacted, a hunk's `@@` line swallowed, or a binary marker (a binary
        // section has no hunks) swallowed: the section's hunks do not show the whole change.
        let hidden = text.lines().next() != raw_text.lines().next()
            || count(&text, is_hunk_line) < count(&raw_text, is_hunk_line)
            || count(&text, is_binary_line) < count(&raw_text, is_binary_line);
        let mut hunks: Vec<(String, String)> = Vec::new();
        let mut binary = false;
        for line in text.split_inclusive('\n') {
            if line.starts_with("@@ ") {
                hunks.push((line.trim_end_matches('\n').to_owned(), String::new()));
            } else if let Some((_, body)) = hunks.last_mut() {
                body.push_str(line);
            } else if is_binary_line(line) {
                binary = true;
            }
        }
        // A type change (a file becoming a link) is a deletion and an addition of one path,
        // next to each other: one section.
        match out.last_mut() {
            Some(last) if last.path == path => {
                last.text.push_str(&text);
                last.hunks.extend(hunks);
                last.binary |= binary;
                last.hidden |= hidden;
            }
            _ => out.push(Section {
                path,
                text,
                hunks,
                binary,
                hidden,
            }),
        }
    }
    Ok(out)
}

/// Whether `line` opens a hunk.
fn is_hunk_line(line: &str) -> bool {
    line.starts_with("@@ ")
}

/// Whether `line` marks a binary half of a section.
fn is_binary_line(line: &str) -> bool {
    line.starts_with("GIT binary patch") || line.starts_with("Binary files ")
}

/// The path of a `diff --git` header's rest, `a/P b/P` or C-quoted `"a/P" "b/P"`. Renames
/// are off, so both sides name the same path; an unquoted rest is split by length, which
/// holds whatever spaces `P` contains.
fn header_path(rest: &[u8]) -> Option<PathBuf> {
    let p = if rest.first() == Some(&b'"') {
        let (a, _) = unquote(rest)?;
        a.strip_prefix(b"a/")?.to_vec()
    } else {
        if rest.len() < 5 || !(rest.len() - 5).is_multiple_of(2) {
            return None;
        }
        let n = (rest.len() - 5) / 2;
        let a = rest.strip_prefix(b"a/")?;
        let (p, b) = a.split_at(n);
        if b != [b" b/", p].concat().as_slice() {
            return None;
        }
        p.to_vec()
    };
    Some(PathBuf::from(OsStr::from_bytes(&p)))
}

/// A C-quoted string at the start of `s` and the bytes after it.
fn unquote(s: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut out = Vec::new();
    let mut i = 1;
    while i < s.len() {
        match s[i] {
            b'"' => return Some((out, &s[i + 1..])),
            b'\\' => {
                let c = *s.get(i + 1)?;
                i += 2;
                match c {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'0'..=b'7' => {
                        let digits = s.get(i - 1..i + 2)?;
                        let v = std::str::from_utf8(digits).ok()?;
                        out.push(u8::from_str_radix(v, 8).ok()?);
                        i += 2;
                    }
                    other => out.push(other),
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

/// The generated files of a commit: those its own `.gitattributes` files mark
/// `linguist-generated` or `-diff` (Ruling 23). Read from the base commit, so a sidekick
/// cannot hide its change by marking a file generated.
struct Generated {
    rules: Vec<AttrRule>,
}

struct AttrRule {
    /// The directory of the `.gitattributes` file the rule is in.
    dir: PathBuf,
    matcher: ignore::gitignore::Gitignore,
    /// `Some(true)` sets `linguist-generated`, `Some(false)` unsets it.
    generated: Option<bool>,
    /// `Some(true)` unsets `diff` (`-diff` or `binary`), `Some(false)` sets it.
    no_diff: Option<bool>,
}

impl Generated {
    fn at(h: &HarnessRepo, commit: &GitSha) -> Result<Generated, GitError> {
        let mut files: Vec<_> = h
            .ls_tree(commit)?
            .into_iter()
            .filter(|e| {
                e.kind == "blob" && e.path.file_name() == Some(OsStr::new(".gitattributes"))
            })
            .collect();
        // Deeper files override shallower ones; later lines override earlier ones.
        files.sort_by_key(|e| e.path.components().count());
        let mut rules = Vec::new();
        for f in files {
            let dir = f.path.parent().unwrap_or(Path::new("")).to_path_buf();
            let text = h.read_blob(&f.sha)?;
            for line in String::from_utf8_lossy(&text).lines() {
                if let Some(rule) = AttrRule::parse(&dir, line) {
                    rules.push(rule);
                }
            }
        }
        Ok(Generated { rules })
    }

    fn contains(&self, path: &Path) -> bool {
        let (mut generated, mut no_diff) = (false, false);
        for r in &self.rules {
            if !path.starts_with(&r.dir) {
                continue;
            }
            let abs = Path::new("/").join(path);
            if !r.matcher.matched(&abs, false).is_ignore() {
                continue;
            }
            if let Some(g) = r.generated {
                generated = g;
            }
            if let Some(d) = r.no_diff {
                no_diff = d;
            }
        }
        generated || no_diff
    }
}

impl AttrRule {
    fn parse(dir: &Path, line: &str) -> Option<AttrRule> {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') || line.starts_with("[attr]") {
            return None;
        }
        let (pattern, rest) = if line.starts_with('"') {
            let (p, rest) = unquote(line.as_bytes())?;
            (String::from_utf8(p).ok()?, std::str::from_utf8(rest).ok()?)
        } else {
            let end = line.find([' ', '\t']).unwrap_or(line.len());
            (line[..end].to_owned(), &line[end..])
        };
        // Negative patterns are not allowed in `.gitattributes`.
        if pattern.starts_with('!') {
            return None;
        }
        let (mut generated, mut no_diff) = (None, None);
        for attr in rest.split_whitespace() {
            match attr {
                "linguist-generated" | "linguist-generated=true" => generated = Some(true),
                "-linguist-generated" | "!linguist-generated" | "linguist-generated=false" => {
                    generated = Some(false)
                }
                "-diff" | "binary" => no_diff = Some(true),
                a if a == "diff" || a == "!diff" || a.starts_with("diff=") => no_diff = Some(false),
                _ => {}
            }
        }
        if generated.is_none() && no_diff.is_none() {
            return None;
        }
        let mut b = GitignoreBuilder::new(Path::new("/").join(dir));
        b.add_line(None, &pattern).ok()?;
        let matcher = b.build().ok()?;
        Some(AttrRule {
            dir: dir.to_path_buf(),
            matcher,
            generated,
            no_diff,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_paths_with_spaces_and_quotes_parse() {
        assert_eq!(header_path(b"a/x y b/x y"), Some(PathBuf::from("x y")));
        assert_eq!(
            header_path(b"a/b b/c b/b b/c"),
            Some(PathBuf::from("b b/c"))
        );
        assert_eq!(
            header_path(br#""a/t\tb" "b/t\tb""#),
            Some(PathBuf::from("t\tb"))
        );
        assert_eq!(
            header_path(br#""a/\303\251" "b/\303\251""#),
            Some(PathBuf::from("\u{e9}"))
        );
        assert_eq!(header_path(b"a/x b/y"), None);
    }
}
