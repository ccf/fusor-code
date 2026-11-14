//! Names git treats as `.git` or `.gitmodules` (Spike 17 rule 2, "Names git refuses").
//!
//! Implemented from git's documented behaviour (`core.protectHFS` and `core.protectNTFS` in
//! git-config(1)) and the filesystems' own documented rules, never from git's source. The check
//! is the union of both platforms' rules, applied everywhere, so a name that is `.git` on any
//! filesystem is refused on all of them:
//!
//! - **HFS+** compares names case-insensitively and ignores a fixed set of zero-width code
//!   points (Apple Technical Note TN1150, "Unicode Subtleties").
//! - **NTFS** compares case-insensitively, drops trailing dots and spaces, treats `:` as the
//!   start of an alternate data stream and `\` as a directory separator, and gives `.git` the
//!   8.3 short name `git~1`. `.gitmodules` has the short names `gitmod~<n>` and `gi7eba~<n>`.
//!
//! Over-matching is safe here: a name wrongly taken for `.git` is skipped and flagged, while a
//! name missed could make git read the sidekick's files as a repository.

/// What a single path component is to git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitName {
    /// Exactly `.git`.
    Exact,
    /// Another name that some filesystem resolves to `.git`.
    Variant,
    /// `.gitmodules` or a name some filesystem resolves to it. It matters only for a symlink,
    /// which git refuses under this name.
    Gitmodules,
    /// Neither.
    No,
}

/// The code points HFS+ ignores when it compares names (TN1150).
pub(crate) fn hfs_ignorable(c: char) -> bool {
    matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// The form both filesystems compare: ignorable code points dropped and fully case folded
/// ([`crate::fold::fold_name`]), so APFS's long s (`.gitmodule\u{17f}`) is an `s`. Bytes that
/// are not UTF-8 stay as U+FFFD, which matches nothing.
fn fold(part: &[u8]) -> String {
    let kept: String = String::from_utf8_lossy(part)
        .chars()
        .filter(|c| !hfs_ignorable(*c))
        .collect();
    crate::fold::fold_name(&kept)
}

/// After `stem`, NTFS ignores trailing dots and spaces and anything from a `:` on.
fn ntfs_tail(rest: &str) -> bool {
    let rest = rest.trim_start_matches(['.', ' ']);
    rest.is_empty() || rest.starts_with(':')
}

/// `name` is `stem` followed by `~` and one or more digits, then an NTFS tail.
fn short_name(name: &str, stem: &str) -> bool {
    let Some(rest) = name.strip_prefix(stem).and_then(|r| r.strip_prefix('~')) else {
        return false;
    };
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    digits > 0 && ntfs_tail(&rest[digits..])
}

fn is_dotgit(folded: &str) -> bool {
    folded.strip_prefix(".git").is_some_and(ntfs_tail)
        || folded.strip_prefix("git~1").is_some_and(ntfs_tail)
}

fn is_dotgitmodules(folded: &str) -> bool {
    folded.strip_prefix(".gitmodules").is_some_and(ntfs_tail)
        || short_name(folded, "gitmod")
        || short_name(folded, "gi7eba")
}

/// Classifies one path component, given as raw bytes.
pub fn classify(name: &[u8]) -> GitName {
    if name == b".git" {
        return GitName::Exact;
    }
    // NTFS splits on `\`, so any part may be the `.git`.
    let parts: Vec<String> = name.split(|b| *b == b'\\').map(fold).collect();
    if parts.iter().any(|p| is_dotgit(p)) {
        GitName::Variant
    } else if parts.iter().any(|p| is_dotgitmodules(p)) {
        GitName::Gitmodules
    } else {
        GitName::No
    }
}
