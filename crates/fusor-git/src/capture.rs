//! The capture walk (Spike 17 rule 2, with R4-1 and R4-2): Fusor walks a tree the sidekick
//! controls and turns it into a commit in the harness repo. Git is never given the tree; it
//! sees only a `fast-import` stream that this module writes line by line.
//!
//! - **Opening.** Every entry is reached from its parent's descriptor ([`crate::walk`]). An
//!   entry whose type or identity changes between the `lstat` and the open is refused and
//!   flagged, and the walk goes on.
//! - **Entry types.** Symlinks are links (mode `120000`, the target as data), never followed.
//!   The executable bit is the owner's. FIFOs, sockets and devices are skipped and flagged.
//! - **`.git` names** ([`crate::gitname`]) are never statted, opened or listed. Any other
//!   directory holding one is an embedded repo: captured as plain files without it, and
//!   flagged. A base gitlink keeps its entry and is never entered.
//! - **Ignore rules** come from each directory's `.gitignore`, read as data through its
//!   descriptor, then the [`IgnoreSources`] passed in. Never from the tree's own `.git`.
//! - **Tracked paths** (in the base) are captured even when ignored. One that is refused or
//!   skipped keeps its base entry rather than being deleted (R4-1).
//! - **Unchanged files** hash, in the harness repo's object format, to their base entry and are
//!   written as a reference to it. Only changed bytes are streamed, and only they count toward
//!   [`Caps::total_streamed`].
//!
//! The stream holds only `blob` and `commit` commands, with `M` and `D` file lines. Every path
//! is C-quoted and every payload is framed by an exact `data <len>`, so no name or content can
//! start a command of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use fusor_protocol::task::{Flag, GitSha};
use fusor_secrets::Scanner;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use sha1::Digest;

use crate::fold;
use crate::gitname::{self, GitName};
use crate::harness::{HARNESS_IDENT, HarnessRepo, ObjectFormat};
use crate::runner::GitError;
use crate::secret::is_secret_name;
use crate::snapshot::Progress;
use crate::user_repo::IgnoreSources;
use crate::walk::{self, Dir, Kind, Stat};

pub(crate) mod private;
mod rules;
use rules::DirectoryRules;

/// Size limits for one capture (Ruling 49).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// A file larger than this is never read.
    pub per_file: u64,
    /// The bytes one capture may send to `fast-import`: changed and new content, plus each
    /// stream line's C-quoted path and [`LINE_OVERHEAD`] bytes per line, so a tree of many
    /// empty files with long names cannot grow the harness's memory without bound either.
    pub total_streamed: u64,
    /// The directory entries one capture may list, counted as they are read.
    pub entries: u64,
}

/// The bytes charged to [`Caps::total_streamed`] for each stream line or flag, on top of its
/// path.
pub const LINE_OVERHEAD: u64 = 64;

/// The most flags one capture may raise; one more refuses the capture
/// ([`CaptureError::TooManyFlags`]).
pub const MAX_FLAGS: usize = 10_000;

impl Default for Caps {
    /// 100 MiB per file, 1 GiB streamed and 1,000,000 entries (the Linux kernel has about
    /// 100,000).
    fn default() -> Caps {
        Caps {
            per_file: 100 << 20,
            total_streamed: 1 << 30,
            entries: 1_000_000,
        }
    }
}

/// A capture's result: a commit on the requested ref whose parent is the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub commit: GitSha,
    pub tree: GitSha,
    pub flags: Vec<Flag>,
    /// Content bytes streamed (changed and new files and links); line overhead not included.
    pub bytes_streamed: u64,
}

/// Why a capture made no commit. None of these leaves the ref behind.
#[derive(Debug)]
pub enum CaptureError {
    /// Streaming `path` would have passed the total cap; the whole capture is refused.
    TotalCap { path: PathBuf, cap: u64 },
    /// The tree holds more entries than [`Caps::entries`]; the whole capture is refused.
    EntryCap { cap: u64 },
    /// The capture raised more than [`MAX_FLAGS`] flags. Dropping any could hide one that holds
    /// the result, so the whole capture is refused.
    TooManyFlags { cap: usize },
    /// `fast-import` failed, with its message. Its crash report has been removed.
    FastImport(String),
    /// The tree's root or a trusted ignore source could not be read, or the process ran out of
    /// file descriptors.
    Io(io::Error),
    /// The base or the ref was refused, or harness git failed.
    Git(GitError),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::TotalCap { path, cap } => write!(
                f,
                "capture refused: {} would pass the {cap}-byte total cap, try a smaller folder",
                path.display()
            ),
            CaptureError::TooManyFlags { cap } => {
                write!(f, "capture refused: it raised more than {cap} flags")
            }
            CaptureError::EntryCap { cap } => {
                write!(
                    f,
                    "capture refused: the tree holds more than {cap} entries, try a smaller folder"
                )
            }
            CaptureError::FastImport(m) => write!(f, "capture failed in fast-import: {m}"),
            CaptureError::Io(e) => write!(f, "capture failed: {e}"),
            CaptureError::Git(e) => write!(f, "capture failed: {e}"),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<io::Error> for CaptureError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<GitError> for CaptureError {
    fn from(e: GitError) -> Self {
        CaptureError::Git(e)
    }
}

/// Directories nested deeper than this are refused: each level holds a descriptor open.
const MAX_DEPTH: usize = 128;
/// Why an entry whose name folds to `.gitignore` or `.gitattributes`, but is not spelled so,
/// gives no rules: git reads none from a directory, and an ignore FIFO as empty. It is walked
/// as any entry.
const ALIAS_NOT_A_FILE: &str = "rules not read: named like a rules file but not a regular file; its entries are captured \
     as usual";

/// The bytes the aliases of one rules file in one directory may be read for together: the
/// per-file cap, so thousands of aliases (case variants on a case-sensitive filesystem, or
/// HFS+'s ignored code points anywhere) cannot hold gigabytes. An alias past it is read as one
/// whose rules cannot be read safely. The exact name is never charged.
struct AliasBudget(u64);

impl AliasBudget {
    fn new(caps: Caps) -> AliasBudget {
        AliasBudget(rules_cap(caps))
    }

    /// Charges `size` bytes, or says why the alias is not read.
    fn charge(&mut self, size: u64) -> Result<(), String> {
        if size > self.0 {
            return Err(
                "is not read: with the other aliases of this rules file here it is over the \
                 rules cap"
                    .into(),
            );
        }
        self.0 -= size;
        Ok(())
    }
}

/// A `.gitignore` larger than this is not read.
const MAX_IGNORE_FILE: u64 = 1 << 20;
const CHUNK: usize = 1 << 20;

const MODE_FILE: u32 = 0o100644;
const MODE_EXEC: u32 = 0o100755;
const MODE_LINK: u32 = 0o120000;
const MODE_GITLINK: u32 = 0o160000;

/// Captures the tree at `tree_root` as a commit on `to_ref` (under `refs/fusor/`, and absent or
/// an ancestor of the new commit) whose parent is `base`, with message `msg`.
///
/// `src` supplies the ignore sources beyond each directory's `.gitignore`: `extra` patterns
/// outrank every other rule, then `info_exclude` (later files outrank earlier), then
/// `excludes_file`. Each path in `keep_base` keeps its base entry without being read and is
/// flagged [`Flag::Filtered`] with the attribute given.
///
/// Each blob it streams, a changed or new file's or link's (so never one over
/// [`Caps::per_file`], one kept at its base or one left out unread), is scanned with
/// `scanner` as it streams (Ruling S11): one that holds a hit is flagged
/// [`Flag::SecretContent`] with the first hit's kind.
#[allow(clippy::too_many_arguments)]
pub fn capture(
    h: &HarnessRepo,
    tree_root: &Path,
    base: &GitSha,
    to_ref: &str,
    src: &IgnoreSources,
    keep_base: &BTreeMap<PathBuf, String>,
    caps: Caps,
    msg: &str,
    scanner: &Scanner,
) -> Result<Capture, CaptureError> {
    run(
        h,
        tree_root,
        base,
        to_ref,
        src,
        keep_base,
        caps,
        msg,
        &mut |_| {},
        None,
        &BTreeSet::new(),
        None,
        None,
        Some(scanner),
        &mut |_| true,
    )
}

/// The attributes that make git convert a file not in the base: for a path, the attribute
/// text (such as `filter=git-crypt`) or `None` when it is stored as it is.
pub type NewFileAttrs<'a> = dyn FnMut(&Path) -> Result<Option<String>, GitError> + 'a;

/// [`capture`] with `new_file` asked about every regular file not in the base, before it is
/// read (Ruling 48), and with each directory's `.gitattributes` checked by the walk: one that
/// is new or changed and may convert content fails closed for its subtree. `redefined` are the
/// attribute names some macro in force redefines, which such a file may not set either. A file it names an attribute for is never read or streamed: it is left out
/// of the commit and flagged [`Flag::Filtered`]. An error from `new_file` fails the capture.
/// Each blob it streams is scanned with `scanner`, as [`capture`] says.
#[allow(clippy::too_many_arguments)]
pub fn capture_with_attrs(
    h: &HarnessRepo,
    tree_root: &Path,
    base: &GitSha,
    to_ref: &str,
    src: &IgnoreSources,
    keep_base: &BTreeMap<PathBuf, String>,
    caps: Caps,
    msg: &str,
    new_file: &mut NewFileAttrs<'_>,
    redefined: &BTreeSet<String>,
    scanner: &Scanner,
) -> Result<Capture, CaptureError> {
    run(
        h,
        tree_root,
        base,
        to_ref,
        src,
        keep_base,
        caps,
        msg,
        &mut |_| {},
        Some(new_file),
        redefined,
        None,
        None,
        Some(scanner),
        &mut |_| true,
    )
}

/// Whether a path (relative to the tree's root, as written; whether it is a directory) is
/// listed in `.fusorignore`.
pub(crate) type ListedFn<'a> = dyn Fn(&Path, bool) -> bool + 'a;

/// Whether a link (its path relative to the tree's root, and its text) points into a path
/// listed in `.fusorignore`.
pub(crate) type LinkListedFn<'a> = dyn Fn(&Path, &Path) -> bool + 'a;

/// What `.fusorignore` (Ruling S13) takes out of a capture.
pub(crate) struct Listed<'a> {
    /// Recheck the sources read by the snapshot caller before committing.
    pub validate: &'a dyn Fn() -> Result<(), CaptureError>,
    /// Whether a path is listed. A listed path the walk finds is left out, with every base
    /// entry under it kept, and never read.
    pub matches: &'a ListedFn<'a>,
    /// Whether a link found in the tree points into a listed path: it is taken out as a
    /// listed path is, so a new link never carries a listed path into a checkout or a landing.
    pub links: &'a LinkListedFn<'a>,
    /// Base paths kept at their base entry without being read and without a flag: the paths
    /// a filtered checkout left out of the tree.
    pub keep: &'a [PathBuf],
    /// Whether a listed or kept path found in the tree is flagged `CaptureRefused`: a task's
    /// tree never holds one unless its sidekick made it.
    pub refuse: bool,
}

/// The reason a listed path found in a task's tree is refused.
pub(crate) const LISTED_REASON: &str =
    "listed in .fusorignore or left out of the checkout; never read, and its base kept";

/// [`capture_with_attrs`] with `.fusorignore`'s paths taken out as `listed` says: a listed
/// path is never read, so never scanned. With no `scanner`, nothing is scanned.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_listed(
    h: &HarnessRepo,
    tree_root: &Path,
    base: &GitSha,
    to_ref: &str,
    src: &IgnoreSources,
    keep_base: &BTreeMap<PathBuf, String>,
    caps: Caps,
    msg: &str,
    new_file: &mut NewFileAttrs<'_>,
    redefined: &BTreeSet<String>,
    listed: &Listed<'_>,
    scanner: Option<&Scanner>,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Capture, CaptureError> {
    run(
        h,
        tree_root,
        base,
        to_ref,
        src,
        keep_base,
        caps,
        msg,
        &mut |_| {},
        Some(new_file),
        redefined,
        None,
        Some(listed),
        scanner,
        progress,
    )
}

/// [`capture`] with `hook` called with each entry's path after its `lstat` and before it is
/// opened, with the empty path after the root is opened and before it is listed, and with a
/// directory's `.gitignore` path before that file is opened for its rules, so a test can
/// change the entry in between.
#[cfg(any(test, feature = "test-util"))]
#[allow(clippy::too_many_arguments)]
pub fn capture_with_hook(
    h: &HarnessRepo,
    tree_root: &Path,
    base: &GitSha,
    to_ref: &str,
    src: &IgnoreSources,
    keep_base: &BTreeMap<PathBuf, String>,
    caps: Caps,
    msg: &str,
    hook: &mut dyn FnMut(&Path),
) -> Result<Capture, CaptureError> {
    run(
        h,
        tree_root,
        base,
        to_ref,
        src,
        keep_base,
        caps,
        msg,
        hook,
        None,
        &BTreeSet::new(),
        None,
        None,
        None,
        &mut |_| true,
    )
}

#[allow(clippy::too_many_arguments)]
fn run(
    h: &HarnessRepo,
    tree_root: &Path,
    base: &GitSha,
    to_ref: &str,
    src: &IgnoreSources,
    keep_base: &BTreeMap<PathBuf, String>,
    caps: Caps,
    msg: &str,
    hook: &mut dyn FnMut(&Path),
    new_file: Option<&mut NewFileAttrs<'_>>,
    redefined: &BTreeSet<String>,
    // Tests only: the device the walk takes as the root's.
    root_dev: Option<u64>,
    listed: Option<&Listed<'_>>,
    scanner: Option<&Scanner>,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Capture, CaptureError> {
    // Only a capture that checks new files' attributes guards against changed
    // `.gitattributes` too (the snapshot of the user's tree).
    let guard_attrs = new_file.is_some();
    let mut no_check = |_: &Path| Ok(None);
    let new_file: &mut NewFileAttrs<'_> = match new_file {
        Some(f) => f,
        None => &mut no_check,
    };
    check_capture_ref(to_ref)?;
    if h.resolve(&format!("{base}^{{commit}}"))?.as_ref() != Some(base) {
        return Err(
            GitError::Refused(format!("{base} is not a commit in the harness repo")).into(),
        );
    }
    let mut entries = BTreeMap::new();
    for e in h.ls_tree(base)? {
        entries.insert(
            e.path.as_os_str().as_bytes().to_vec(),
            BaseEntry {
                mode: e.mode,
                sha: e.sha,
            },
        );
    }
    let root = Dir::open_root(tree_root).map_err(CaptureError::Io)?;
    let root_dev = match root_dev {
        Some(d) => d,
        None => root.stat().map_err(CaptureError::Io)?.dev,
    };
    let ignore = Ignore::new(tree_root, src)?;

    let listed_keep: BTreeSet<Vec<u8>> = listed
        .map(|l| l.keep.iter())
        .into_iter()
        .flatten()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect();
    let mut proc = h.fast_import_process()?;
    let mut w = Walker {
        base: Base::new(entries),
        keep: keep_base
            .keys()
            .map(|p| p.as_os_str().as_bytes().to_vec())
            .chain(listed_keep.iter().cloned())
            .collect(),
        listed: listed.map(|l| l.matches),
        listed_link: listed.map(|l| l.links),
        listed_keep,
        listed_refuse: listed.is_some_and(|l| l.refuse),
        ignore,
        format: h.hash_object_format(),
        caps,
        stream: Stream::new(proc.input()),
        files: Vec::new(),
        accounted: BTreeSet::new(),
        flags: Vec::new(),
        too_many_flags: false,
        progress,
        counts: Progress::default(),
        rule_checks: Vec::new(),
        charged: 0,
        root_dev,
        hook,
        new_file,
        guard_attrs,
        redefined: redefined.clone(),
        attrs_taint: Vec::new(),
        scanner,
    };
    let walked = w
        .keep_base_paths(keep_base)
        .map(|()| w.keep_listed())
        .and_then(|()| w.walk(&root, b"", false, 0));
    let walked = walked.and_then(|()| {
        let mut deletes = Vec::new();
        let base_entries = std::mem::take(&mut w.base.entries);
        for (i, path) in base_entries.into_keys().enumerate() {
            if i % 256 == 255 {
                w.report().map_err(|e| Fatal::Capture(e.into()))?;
            }
            if !w.accounted.contains(&path) {
                w.charge(&path);
                deletes.push(path);
            }
        }
        w.check_charged(b"").map_err(|e| match e {
            Skip::Fatal(f) => f,
            Skip::Refuse(r) => Fatal::Capture(CaptureError::Io(io::Error::other(r))),
        })?;
        w.report().map_err(|e| Fatal::Capture(e.into()))?;
        if let Some(listed) = listed {
            (listed.validate)().map_err(Fatal::Capture)?;
        }
        w.ignore.validate_external().map_err(Fatal::Capture)?;
        let mut poll = || w.counts.report(w.progress);
        rules::validate(&root, &w.rule_checks, caps, &mut poll).map_err(Fatal::Capture)?;
        w.stream
            .commit(Some(to_ref), msg, base, &deletes, &w.files, poll)
            .and_then(|()| w.stream.out.flush())
            .map_err(|e| match e.kind() {
                // A cancelled commit has no `done`. Kill the importer instead
                // of closing its input and reporting Git's premature EOF.
                io::ErrorKind::Interrupted => Fatal::Capture(e.into()),
                _ => Fatal::Write(e),
            })
    });
    let (flags, streamed) = (std::mem::take(&mut w.flags), w.counts.bytes_streamed);
    drop(w);
    match walked {
        Ok(()) => {}
        Err(Fatal::Capture(e)) => {
            // No `done` was sent, so the kill leaves no ref. Objects already written
            // by Git can remain unreferenced until cleanup.
            proc.kill();
            return Err(e);
        }
        Err(Fatal::Write(e)) => {
            // fast-import stopped reading: its exit says why.
            return Err(match proc.finish() {
                Err(g) => fast_import_error(g),
                Ok(()) => CaptureError::Io(e),
            });
        }
    }
    proc.finish().map_err(fast_import_error)?;
    let commit = h
        .resolve(to_ref)?
        .ok_or_else(|| GitError::Refused(format!("fast-import did not write {to_ref}")))?;
    let tree = h
        .resolve(&format!("{commit}^{{tree}}"))?
        .ok_or_else(|| GitError::Refused(format!("{commit} has no tree")))?;
    Ok(Capture {
        commit,
        tree,
        flags,
        bytes_streamed: streamed,
    })
}

fn fast_import_error(e: GitError) -> CaptureError {
    match e {
        GitError::Failed { stderr, .. } => {
            CaptureError::FastImport(stderr.lines().next().unwrap_or("no message").to_owned())
        }
        other => CaptureError::FastImport(other.to_string()),
    }
}

/// Refuses a ref outside `refs/fusor/` or one that is not a plain ref name, so it can go into
/// the stream unquoted.
pub(crate) fn check_capture_ref(name: &str) -> Result<(), GitError> {
    let refuse = || GitError::Refused(format!("{name:?} is not a capture ref under refs/fusor/"));
    let Some(rest) = name.strip_prefix("refs/fusor/") else {
        return Err(refuse());
    };
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_graphic() && !b"~^:?*[\\".contains(&b));
    let parts_ok = rest.split('/').all(|p| {
        !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock") && !p.ends_with('.')
    });
    if !plain || !parts_ok || name.contains("..") || name.contains("@{") {
        return Err(refuse());
    }
    Ok(())
}

struct BaseEntry {
    mode: u32,
    sha: GitSha,
}

impl BaseEntry {
    fn is_blob(&self) -> bool {
        matches!(self.mode, MODE_FILE | MODE_EXEC | MODE_LINK)
    }
}

/// The base tree: every non-tree entry by path, and every directory holding one.
struct Base {
    entries: BTreeMap<Vec<u8>, BaseEntry>,
    dirs: BTreeSet<Vec<u8>>,
}

impl Base {
    fn new(entries: BTreeMap<Vec<u8>, BaseEntry>) -> Base {
        let mut dirs = BTreeSet::new();
        for p in entries.keys() {
            for (i, b) in p.iter().enumerate() {
                if *b == b'/' {
                    dirs.insert(p[..i].to_vec());
                }
            }
        }
        Base { entries, dirs }
    }

    fn tracked(&self, path: &[u8]) -> bool {
        self.entries.contains_key(path) || self.dirs.contains(path)
    }
}

/// The ignore rules: `extra` first, then each walked directory's `.gitignore` (deepest
/// first), then `info_exclude`, then `excludes_file`. The first rule set with a match decides.
struct Ignore {
    root: PathBuf,
    icase: bool,
    extra: Gitignore,
    dirs: Vec<Gitignore>,
    info_exclude: Gitignore,
    excludes_file: Gitignore,
    external: Vec<(PathBuf, Option<[u8; 32]>)>,
}

/// Bytes as text the `ignore` crate can take. Its matcher works on bytes, so valid UTF-8 is
/// kept as it is and matches byte for byte, as in git. Only a byte that is not part of valid
/// UTF-8 is replaced, by its own code point in a private-use block, the same way in patterns
/// and in paths, so a rule naming such a byte matches exactly that byte (not the U+FFFD a lossy
/// decode would give every such byte). Limits, against git: a `?` or a bracket class does not
/// match such a byte, and globset's classes match ASCII only. A raw byte and a real U+F780 to
/// U+F7FF character in a name map alike, so such a pair can collide; that only adds matches
/// (more left out), and tracked paths are captured whatever the rules say.
pub(crate) fn rule_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for &b in chunk.invalid() {
            out.push(char::from_u32(0xF700 + u32::from(b)).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }
    out
}

fn add_lines(b: &mut GitignoreBuilder, data: &[u8]) {
    add_rules(b, data, true);
}

/// [`add_lines`], with `!` lines (negations) dropped unless `negations`: rules that may only
/// leave more out.
pub(crate) fn add_rules(b: &mut GitignoreBuilder, data: &[u8], negations: bool) {
    for line in patterns(data, negations) {
        // A pattern that does not parse matches nothing, as in git.
        let _ = b.add_line(None, &rule_text(line));
    }
}

fn patterns(data: &[u8], negations: bool) -> impl Iterator<Item = &[u8]> {
    data.strip_prefix("\u{feff}".as_bytes())
        .unwrap_or(data)
        .split(|c| *c == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(move |line| {
            !line.is_empty() && !line.starts_with(b"#") && (negations || !line.starts_with(b"!"))
        })
}

/// Retain the patterns a matcher used, without file comments. The initial
/// newline keeps a literal BOM on an interior line literal on reloading.
pub(crate) fn saved_patterns(data: &[u8], negations: bool) -> String {
    let mut saved = String::new();
    for line in patterns(data, negations) {
        saved.push('\n');
        saved.push_str(&rule_text(line));
    }
    saved
}

fn rule_digest(data: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(data).into()
}

impl Ignore {
    fn new(root: &Path, src: &IgnoreSources) -> Result<Ignore, CaptureError> {
        let mut external = Vec::new();
        let mut ignore = Self::with_reader(root, src, |path| {
            let bytes = Self::read_external(path)?;
            external.push((path.to_owned(), bytes.as_deref().map(rule_digest)));
            Ok(bytes)
        })?;
        ignore.external = external;
        Ok(ignore)
    }

    fn read_external(path: &Path) -> io::Result<Option<Vec<u8>>> {
        read_rules_file(path, MAX_IGNORE_FILE)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    }

    fn validate_external(&self) -> Result<(), CaptureError> {
        for (path, digest) in &self.external {
            if Self::read_external(path)?.as_deref().map(rule_digest) != *digest {
                return Err(io::Error::other(format!(
                    "Git rules file {} changed during capture",
                    path.display()
                ))
                .into());
            }
        }
        Ok(())
    }

    fn with_reader(
        root: &Path,
        src: &IgnoreSources,
        mut read: impl FnMut(&Path) -> Result<Option<Vec<u8>>, CaptureError>,
    ) -> Result<Ignore, CaptureError> {
        let mut ig = Ignore {
            root: root.to_path_buf(),
            icase: src.ignorecase,
            extra: Gitignore::empty(),
            dirs: Vec::new(),
            info_exclude: Gitignore::empty(),
            excludes_file: Gitignore::empty(),
            external: Vec::new(),
        };
        let mut b = ig.builder(root);
        for line in &src.extra {
            add_lines(&mut b, line.as_bytes());
        }
        ig.extra = b.build().map_err(io::Error::other)?;
        let mut b = ig.builder(root);
        for p in &src.info_exclude {
            if let Some(d) = read(p)? {
                add_lines(&mut b, &d);
            }
        }
        ig.info_exclude = b.build().map_err(io::Error::other)?;
        let mut b = ig.builder(root);
        if let Some(p) = &src.excludes_file
            && let Some(d) = read(p)?
        {
            add_lines(&mut b, &d);
        }
        ig.excludes_file = b.build().map_err(io::Error::other)?;
        Ok(ig)
    }

    fn builder(&self, dir: &Path) -> GitignoreBuilder {
        let mut b = GitignoreBuilder::new(rule_text(dir.as_os_str().as_bytes()));
        let _ = b.case_insensitive(self.icase);
        b
    }

    fn ignored(&self, path: &[u8], is_dir: bool) -> bool {
        self.ignored_with(path, is_dir, self.dirs.iter().rev())
    }

    fn ignored_with<'a>(
        &'a self,
        path: &[u8],
        is_dir: bool,
        dirs: impl Iterator<Item = &'a Gitignore>,
    ) -> bool {
        let full = self.root.join(OsStr::from_bytes(path));
        let full = PathBuf::from(rule_text(full.as_os_str().as_bytes()));
        let sets = std::iter::once(&self.extra)
            .chain(dirs)
            .chain([&self.info_exclude, &self.excludes_file]);
        for set in sets {
            let m = set.matched(&full, is_dir);
            if m.is_ignore() {
                return true;
            }
            if m.is_whitelist() {
                return false;
            }
        }
        false
    }
}

fn build(b: &GitignoreBuilder) -> Gitignore {
    b.build().unwrap_or_else(|_| Gitignore::empty())
}

/// What a directory's `.gitignore` gives the walk.
enum Rules {
    Read(Gitignore),
    /// None (a symlinked `.gitignore`, which git does not follow either).
    None,
    /// Unreadable rules, for the reason given: the directory keeps its base (at the root, the
    /// capture fails instead).
    KeepBase(String),
}

/// A file entry of the commit: its mode, where its content is, and its path.
struct FileLine {
    mode: u32,
    data: DataRef,
    path: Vec<u8>,
}

enum DataRef {
    Object(GitSha),
    Mark(u64),
}

/// An error that stops the whole capture.
enum Fatal {
    Capture(CaptureError),
    /// Writing to `fast-import` failed.
    Write(io::Error),
}

/// Why one entry was not captured as it is on disk.
enum Skip {
    /// Refused, with the reason for its flag; a tracked path keeps its base entry.
    Refuse(String),
    Fatal(Fatal),
}

impl From<io::Error> for Skip {
    fn from(e: io::Error) -> Self {
        if walk::exhausted(&e) {
            Skip::Fatal(Fatal::Capture(CaptureError::Io(e)))
        } else {
            Skip::Refuse(e.to_string())
        }
    }
}

/// The C-quoted length of `path`, as [`quote`] writes it.
fn quoted_len(path: &[u8]) -> u64 {
    2 + path
        .iter()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\t' => 2,
            0x20..=0x7e => 1,
            _ => 4,
        })
        .sum::<u64>()
}

/// The `fast-import` stream. Its only commands are `blob` and `commit`, with `M` and `D` file
/// lines; paths are always C-quoted and payloads always exactly as long as their `data` line.
pub(crate) struct Stream<W> {
    out: W,
    next_mark: u64,
    /// Bytes still owed to the open blob's payload.
    owed: u64,
}

/// Appends `path` C-quoted, as `fast-import` reads it: printable ASCII as itself except `"`
/// and `\`, everything else escaped, so the quoted form holds no control byte.
pub(crate) fn quote(path: &[u8], out: &mut Vec<u8>) {
    out.push(b'"');
    for &b in path {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x20..=0x7e => out.push(b),
            _ => out.extend_from_slice(format!("\\{b:03o}").as_bytes()),
        }
    }
    out.push(b'"');
}

impl<W: Write> Stream<W> {
    pub(crate) fn new(out: W) -> Self {
        Stream {
            out,
            next_mark: 1,
            owed: 0,
        }
    }

    /// Starts a blob of exactly `len` bytes and returns its mark.
    pub(crate) fn begin_blob(&mut self, len: u64) -> io::Result<u64> {
        debug_assert_eq!(self.owed, 0);
        let mark = self.next_mark;
        self.next_mark += 1;
        write!(self.out, "blob\nmark :{mark}\ndata {len}\n")?;
        self.owed = len;
        Ok(mark)
    }

    /// Writes payload bytes, never more than the blob still owes.
    pub(crate) fn payload(&mut self, bytes: &[u8]) -> io::Result<()> {
        let n = bytes
            .len()
            .min(usize::try_from(self.owed).unwrap_or(usize::MAX));
        self.out.write_all(&bytes[..n])?;
        self.owed -= n as u64;
        Ok(())
    }

    /// Ends the blob, padding with zero bytes if the payload fell short, so the framing holds
    /// whatever the file did.
    pub(crate) fn end_blob(&mut self) -> io::Result<()> {
        let zeros = [0u8; 8192];
        while self.owed > 0 {
            let n = usize::try_from(self.owed)
                .unwrap_or(usize::MAX)
                .min(zeros.len());
            self.out.write_all(&zeros[..n])?;
            self.owed -= n as u64;
        }
        self.out.write_all(b"\n")
    }

    /// Get the commit ID without asking fast-import to publish a ref. Git
    /// can absolutize a ref lock's path even with a descriptor-pinned cwd.
    fn private_commit(
        &mut self,
        msg: &str,
        base: &GitSha,
        files: &[FileLine],
        poll: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        self.commit(None, msg, base, &[], files, poll)
    }

    /// Write deletions before replacements. With no destination ref, return
    /// the commit mark and clear the temporary ref before ending the stream.
    fn commit(
        &mut self,
        to_ref: Option<&str>,
        msg: &str,
        base: &GitSha,
        deletes: &[Vec<u8>],
        files: &[FileLine],
        mut poll: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let return_mark = to_ref.is_none();
        let to_ref = to_ref.unwrap_or("refs/fusor/import");
        writeln!(self.out, "commit {to_ref}")?;
        if return_mark {
            writeln!(self.out, "mark :{}", self.next_mark)?;
        }
        let (name, email) = HARNESS_IDENT;
        let when = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        write!(
            self.out,
            "committer {name} <{email}> {when} +0000\ndata {}\n",
            msg.len()
        )?;
        self.out.write_all(msg.as_bytes())?;
        write!(self.out, "\nfrom {base}\n")?;
        let mut line = Vec::new();
        for (i, path) in deletes.iter().enumerate() {
            if i % 256 == 255 {
                poll()?;
            }
            line.clear();
            line.extend_from_slice(b"D ");
            quote(path, &mut line);
            line.push(b'\n');
            self.out.write_all(&line)?;
        }
        for (i, f) in files.iter().enumerate() {
            if i % 256 == 255 {
                poll()?;
            }
            line.clear();
            match &f.data {
                DataRef::Object(sha) => write!(line, "M {:o} {sha} ", f.mode)?,
                DataRef::Mark(m) => write!(line, "M {:o} :{m} ", f.mode)?,
            }
            quote(&f.path, &mut line);
            line.push(b'\n');
            self.out.write_all(&line)?;
        }
        if return_mark {
            write!(self.out, "\nget-mark :{}\nreset {to_ref}\n", self.next_mark)?;
        } else {
            poll()?;
        }
        // With `--done`, a stream that ends before this line commits nothing.
        self.out.write_all(b"\ndone\n")
    }
}

/// A blob hash in the harness repo's object format.
pub(crate) enum Hasher {
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
}

impl Hasher {
    pub(crate) fn blob(format: ObjectFormat, len: u64) -> Hasher {
        let mut h = match format {
            ObjectFormat::Sha1 => Hasher::Sha1(sha1::Sha1::new()),
            ObjectFormat::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
        };
        h.update(format!("blob {len}\0").as_bytes());
        h
    }

    pub(crate) fn update(&mut self, b: &[u8]) {
        match self {
            Hasher::Sha1(h) => h.update(b),
            Hasher::Sha256(h) => h.update(b),
        }
    }

    pub(crate) fn finish(self) -> String {
        let bytes: Vec<u8> = match self {
            Hasher::Sha1(h) => h.finalize().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
        };
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Reads exactly `len` bytes of `f` from its start, feeding each chunk to `sink`. Returns
/// whether the file held exactly `len` bytes: a short file or one with more is inconsistent
/// with its `fstat`, so it changed while being read.
fn read_exact_len(
    f: &File,
    len: u64,
    mut sink: impl FnMut(&[u8]) -> Result<(), Fatal>,
) -> Result<bool, Skip> {
    let mut buf = vec![0u8; CHUNK.min(usize::try_from(len).unwrap_or(CHUNK)).max(1)];
    let mut off = 0u64;
    while off < len {
        let want = usize::try_from(len - off)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = match f.read_at(&mut buf[..want], off) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Ok(false);
        }
        sink(&buf[..n]).map_err(Skip::Fatal)?;
        off += n as u64;
    }
    let mut one = [0u8; 1];
    Ok(f.read_at(&mut one, len)? == 0)
}

struct Walker<'a, 'h> {
    base: Base,
    keep: BTreeSet<Vec<u8>>,
    /// `.fusorignore`'s matcher, as written ([`Listed::matches`]).
    listed: Option<&'h ListedFn<'h>>,
    /// [`Listed::links`].
    listed_link: Option<&'h LinkListedFn<'h>>,
    /// [`Listed::keep`]: also in `keep`, and kept without a flag.
    listed_keep: BTreeSet<Vec<u8>>,
    /// [`Listed::refuse`].
    listed_refuse: bool,
    ignore: Ignore,
    format: ObjectFormat,
    caps: Caps,
    stream: Stream<&'a mut dyn Write>,
    files: Vec<FileLine>,
    /// Base paths the commit already accounts for; the rest are deleted.
    accounted: BTreeSet<Vec<u8>>,
    flags: Vec<Flag>,
    /// A flag past [`MAX_FLAGS`] was raised.
    too_many_flags: bool,
    progress: &'h mut dyn FnMut(Progress) -> bool,
    counts: Progress,
    rule_checks: Vec<DirectoryRules>,
    /// Bytes charged to the total cap: content plus each line's path and overhead.
    charged: u64,
    root_dev: u64,
    hook: &'h mut dyn FnMut(&Path),
    new_file: &'h mut NewFileAttrs<'h>,
    /// Whether changed `.gitattributes` are guarded against ([`capture_with_attrs`]).
    guard_attrs: bool,
    /// Attribute names some macro redefines, which no changed `.gitattributes` may set.
    redefined: BTreeSet<String>,
    /// Why the directories being walked fail closed, outermost first: each a changed or new
    /// `.gitattributes` whose rules may convert content. While any is set, no new file is read
    /// and no changed tracked file is streamed.
    attrs_taint: Vec<String>,
    /// What each streamed blob is scanned with (Ruling S11), if anything.
    scanner: Option<&'h Scanner>,
}

/// The path a flag names, if any.
fn flag_path(f: &Flag) -> Option<&Path> {
    match f {
        Flag::CaptureRefused { path, .. }
        | Flag::SecretName { path }
        | Flag::SecretContent { path, .. }
        | Flag::Symlink { path }
        | Flag::Oversize { path }
        | Flag::CrossDevice { path }
        | Flag::EmbeddedRepo { path }
        | Flag::Submodule { path }
        | Flag::Filtered { path, .. } => Some(path),
        _ => None,
    }
}

/// Attributes git uses only to show, diff, merge or archive content, never to convert it.
/// `binary` is the built-in macro for `-diff -merge -text`, and unsetting `text` turns
/// conversion off. Anything else, `text`, `eol`, `crlf`, `filter`, `ident` and
/// `working-tree-encoding` included, may convert content.
const HARMLESS_ATTRS: [&str; 10] = [
    "diff",
    "merge",
    "export-ignore",
    "export-subst",
    "delta",
    "whitespace",
    "binary",
    "conflict-marker-size",
    "encoding",
    "lockable",
];

/// The most bytes of an ignore or attributes file that are read, under `caps`.
pub(crate) fn rules_cap(caps: Caps) -> u64 {
    caps.per_file.min(MAX_IGNORE_FILE)
}

/// Reads all `len` bytes of `f`, or fails if it holds a different number (it changed).
pub(crate) fn read_whole(f: &File, len: u64) -> io::Result<Vec<u8>> {
    let mut data = vec![0u8; usize::try_from(len).map_err(io::Error::other)?];
    let mut off = 0;
    while off < data.len() {
        match f.read_at(&mut data[off..], off as u64) {
            Ok(0) => return Err(io::Error::other("changed while being read")),
            Ok(n) => off += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let mut one = [0u8; 1];
    if f.read_at(&mut one, len)? != 0 {
        return Err(io::Error::other("changed while being read"));
    }
    Ok(data)
}

/// Reads the rules file `name` in the tree directory `dir` as the walk reads a `.gitignore`:
/// never through a link (git does not follow one either: `None`), opened `O_NOFOLLOW |
/// O_NONBLOCK | O_NOCTTY` so a FIFO cannot block, checked with `fstat` to be the regular file
/// the `lstat` saw, and at most `cap` bytes. `None` if there is none; an error says why it
/// cannot be read safely.
pub(crate) fn read_rules_at(dir: &Dir, name: &[u8], cap: u64) -> io::Result<Option<Vec<u8>>> {
    let st = match dir.lstat(name) {
        Ok(st) => st,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match st.kind {
        Kind::File => {}
        Kind::Symlink => return Ok(None),
        _ => return Err(io::Error::other("is not a regular file")),
    }
    if st.size > cap {
        return Err(io::Error::other(format!("is over {cap} bytes")));
    }
    let f = dir.open_file(name)?;
    let fst = walk::fstat(&f)?;
    if !fst.same_file(&st) || fst.size > cap {
        return Err(io::Error::other("changed while being read"));
    }
    read_whole(&f, fst.size).map(Some)
}

/// The macro names the tree root's attributes files define: each entry `dir` lists whose name
/// folds to `.gitattributes` as a filesystem folds names ([`fold::rules_fold_bytes`]), read by
/// its name as listed, never by opening the exact spelling, which a case-folding filesystem
/// would serve from a `.GITATTRIBUTES/` directory. Each file's names are taken as it is read,
/// so no text is kept.
///
/// The exact name is read as [`read_rules_at`] reads it, and an error says why it cannot be
/// read safely, including one across a mount boundary: a FUSE or stalled remote
/// mount could block the read. An alias gives nothing when it is not a file, is on another
/// mount, cannot be read, or would take the aliases past `cap` bytes together: the walk
/// flags the first and holds the tree under the others ([`AliasBudget`]), so no macro it
/// might define can let a file through.
pub(crate) fn root_macros(
    dir: &Dir,
    cap: u64,
    max_entries: usize,
    root_dev: u64,
) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut budget = AliasBudget(cap);
    let names = dir.names(max_entries)?;
    for name in names
        .iter()
        .filter(|n| fold::rules_fold_bytes(n) == ".gitattributes")
    {
        let exact = name == b".gitattributes";
        let st = match dir.lstat(name) {
            Ok(st) => st,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if exact => return Err(e),
            Err(_) => continue,
        };
        match dir.crosses_mount(name, root_dev, &st) {
            Ok(false) => {}
            Ok(true) if exact => return Err(io::Error::other("is on another filesystem or mount")),
            Err(e) if exact => return Err(e),
            _ => continue,
        }
        if !exact && budget.charge(st.size).is_err() {
            continue;
        }
        let read = read_rules_at(dir, name, cap);
        let data = if exact { read? } else { read.ok().flatten() };
        found.extend(data.iter().flat_map(|d| macro_names(d)));
    }
    Ok(found)
}

/// Git follows links to external ignore and attribute files. Open non-blocking so a FIFO
/// cannot stall the read. Accept regular files up to `cap` bytes and the null device
/// (empty rules). A missing source gives `None`.
pub(crate) fn read_rules_file(path: &Path, cap: u64) -> io::Result<Option<Vec<u8>>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let st = f.metadata()?;
    if st.file_type().is_char_device() {
        let null = std::fs::metadata("/dev/null")?;
        if null.file_type().is_char_device() && st.rdev() == null.rdev() {
            return Ok(Some(Vec::new()));
        }
    }
    if !st.is_file() {
        return Err(io::Error::other("is not a regular file"));
    }
    if st.len() > cap {
        return Err(io::Error::other(format!("is over {cap} bytes")));
    }
    read_whole(&f, st.len()).map(Some)
}

/// Git's blanks in an attributes file: a form feed or other ASCII white space is not one.
fn attr_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// The lines of an attributes file as git reads them: each with its leading blanks gone, and
/// comments and empty lines left out.
fn attr_lines(data: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let data = data.strip_prefix("\u{feff}".as_bytes()).unwrap_or(data);
    data.split(|b| *b == b'\n')
        .enumerate()
        .map(|(n, line)| {
            let start = line
                .iter()
                .position(|b| !attr_blank(*b))
                .unwrap_or(line.len());
            (n + 1, &line[start..])
        })
        .filter(|(_, line)| !line.is_empty() && line[0] != b'#')
}

/// The names that `[attr]<name>` lines in `data` define as macros.
pub(crate) fn macro_names(data: &[u8]) -> Vec<String> {
    attr_lines(data)
        .filter_map(|(_, line)| line.strip_prefix(b"[attr]"))
        .map(|rest| {
            let end = rest
                .iter()
                .position(|b| attr_blank(*b))
                .unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end]).into_owned()
        })
        .collect()
}

/// Why a `.gitattributes` text may make git convert content, or `None` if every line only
/// sets, unsets or unspecifies attributes in [`HARMLESS_ATTRS`] (or `linguist-*`) that no
/// macro in `redefined` has redefined. A macro definition (`[attr]`), a line that does not
/// parse and an attribute not known to be harmless are all reasons. Blanks are git's
/// (`[ \t\r\n]`).
pub(crate) fn risky_attributes(data: &[u8], redefined: &BTreeSet<String>) -> Option<String> {
    for (n, line) in attr_lines(data) {
        let at = |why: String| Some(format!("line {n} {why}"));
        if line.starts_with(b"[attr]") {
            return at("defines an attribute macro".into());
        }
        // The pattern: a C-quoted string, or everything up to the first blank.
        let rest = if line[0] == b'"' {
            let mut i = 1;
            loop {
                match line.get(i) {
                    None => return at("has an unterminated quoted pattern".into()),
                    Some(b'\\') => i += 2,
                    Some(b'"') => break &line[i + 1..],
                    Some(_) => i += 1,
                }
            }
        } else {
            let end = line
                .iter()
                .position(|b| attr_blank(*b))
                .unwrap_or(line.len());
            &line[end..]
        };
        for token in rest.split(|b| attr_blank(*b)).filter(|t| !t.is_empty()) {
            let token = token
                .strip_prefix(b"-")
                .or_else(|| token.strip_prefix(b"!"))
                .unwrap_or(token);
            let name = token.split(|b| *b == b'=').next().unwrap_or_default();
            let valid = !name.is_empty()
                && name[0] != b'-'
                && name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b));
            if !valid {
                return at(format!(
                    "does not parse ({:?})",
                    String::from_utf8_lossy(token)
                ));
            }
            let name = std::str::from_utf8(name).unwrap_or_default();
            if redefined.contains(name) {
                return at(format!("sets {name}, which a macro redefines"));
            }
            if !(HARMLESS_ATTRS.contains(&name) || name.starts_with("linguist-")) {
                return at(format!("sets or unsets {name}, which may convert content"));
            }
        }
    }
    None
}

fn path_buf(p: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(p))
}

fn join(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(prefix.len() + name.len());
    p.extend_from_slice(prefix);
    p.extend_from_slice(name);
    p
}

impl Walker<'_, '_> {
    fn report(&mut self) -> io::Result<()> {
        // reserve() charges the entire blob before the first chunk is sent.
        let mut counts = self.counts;
        counts.bytes_streamed -= self.stream.owed;
        counts.report(self.progress)
    }

    fn read_chunk(&mut self, len: usize) -> Result<(), Fatal> {
        self.counts.bytes_read += len as u64;
        if len == CHUNK {
            self.report().map_err(|e| Fatal::Capture(e.into()))?;
        }
        Ok(())
    }

    /// Records a flag, charging its path and [`LINE_OVERHEAD`] to the total cap like a stream
    /// line. Past [`MAX_FLAGS`] it is not kept but marks the capture for refusal, which
    /// [`Walker::check_charged`] enforces with the total cap.
    fn flag(&mut self, f: Flag) {
        let len = flag_path(&f).map_or(0, |p| quoted_len(p.as_os_str().as_bytes()));
        self.charged = self.charged.saturating_add(len + LINE_OVERHEAD);
        if self.flags.len() < MAX_FLAGS {
            self.flags.push(f);
        } else {
            self.too_many_flags = true;
        }
    }

    fn refuse(&mut self, path: &[u8], reason: &str) {
        self.flag(Flag::CaptureRefused {
            path: path_buf(path),
            reason: reason.to_owned(),
        });
    }

    /// Charges one stream line for `path` to the total cap; [`Walker::check_charged`] enforces
    /// it after each entry.
    fn charge(&mut self, path: &[u8]) {
        self.charged = self
            .charged
            .saturating_add(quoted_len(path) + LINE_OVERHEAD);
    }

    /// Refuses the capture once the total cap is passed, by stream lines, content or flags, or
    /// once more than [`MAX_FLAGS`] flags are raised.
    fn check_charged(&self, path: &[u8]) -> Result<(), Skip> {
        if self.too_many_flags {
            return Err(Skip::Fatal(Fatal::Capture(CaptureError::TooManyFlags {
                cap: MAX_FLAGS,
            })));
        }
        if self.charged > self.caps.total_streamed {
            return Err(Skip::Fatal(Fatal::Capture(CaptureError::TotalCap {
                path: path_buf(path),
                cap: self.caps.total_streamed,
            })));
        }
        Ok(())
    }

    fn add(&mut self, mode: u32, data: DataRef, path: &[u8]) {
        self.charge(path);
        self.accounted.insert(path.to_vec());
        self.files.push(FileLine {
            mode,
            data,
            path: path.to_vec(),
        });
    }

    /// R4-1: keeps the base entry at `path` and every base entry under it. The empty path is
    /// the root, under which every entry lies.
    fn keep_base_under(&mut self, path: &[u8]) {
        let under = if path.is_empty() {
            Vec::new()
        } else {
            join(path, b"/")
        };
        let kept: Vec<(Vec<u8>, u32, GitSha)> = self
            .base
            .entries
            .range(path.to_vec()..)
            .take_while(|(p, _)| p.starts_with(path))
            .filter(|(p, _)| p.as_slice() == path || p.starts_with(&under))
            .filter(|(p, _)| !self.accounted.contains(*p))
            .map(|(p, e)| (p.clone(), e.mode, e.sha.clone()))
            .collect();
        for (p, mode, sha) in kept {
            self.add(mode, DataRef::Object(sha), &p);
        }
    }

    fn keep_base_paths(&mut self, keep: &BTreeMap<PathBuf, String>) -> Result<(), Fatal> {
        for (path, attr) in keep {
            let p = path.as_os_str().as_bytes();
            if let Some(e) = self.base.entries.get(p) {
                let (mode, sha) = (e.mode, e.sha.clone());
                self.add(mode, DataRef::Object(sha), p);
            }
            self.flag(Flag::Filtered {
                path: path.clone(),
                attr: attr.clone(),
            });
        }
        Ok(())
    }

    /// Keeps each [`Listed::keep`] path at its base entry, unflagged.
    fn keep_listed(&mut self) {
        let kept: Vec<(Vec<u8>, u32, GitSha)> = self
            .listed_keep
            .iter()
            .filter(|p| !self.accounted.contains(*p))
            .filter_map(|p| {
                self.base
                    .entries
                    .get(p)
                    .map(|e| (p.clone(), e.mode, e.sha.clone()))
            })
            .collect();
        for (p, mode, sha) in kept {
            self.add(mode, DataRef::Object(sha), &p);
        }
    }

    /// Walks the directory open at `dir`, whose path is `prefix` (empty, or ending in `/`).
    /// Inside an ignored directory only tracked paths are captured.
    fn walk(
        &mut self,
        dir: &Dir,
        prefix: &[u8],
        in_ignored: bool,
        depth: usize,
    ) -> Result<(), Fatal> {
        if prefix.is_empty() {
            (self.hook)(Path::new(""));
        }
        let budget = self.caps.entries.saturating_sub(self.counts.entries);
        let names = dir.names_while(usize::try_from(budget).unwrap_or(usize::MAX), || {
            self.counts.entries += 1;
            if self.counts.entries % 256 == 1 {
                self.report()?;
            }
            Ok(())
        });
        let names = match names {
            Ok(n) => n,
            // Cancellation in a subdirectory must abort the whole capture too.
            Err(e)
                if prefix.is_empty()
                    || walk::exhausted(&e)
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                return Err(Fatal::Capture(CaptureError::Io(e)));
            }
            Err(e) => {
                let path = prefix.strip_suffix(b"/").unwrap_or(prefix);
                self.refuse(path, &e.to_string());
                self.keep_base_under(path);
                return Ok(());
            }
        };
        if self.counts.entries > self.caps.entries {
            return Err(Fatal::Capture(CaptureError::EntryCap {
                cap: self.caps.entries,
            }));
        }
        // Every name a case-folding filesystem opens as `.gitignore` (`.GITIGNORE`): git in such
        // a checkout reads its rules. Where names do not fold, git reads only the exact name,
        // so the others' negations are dropped and their rules only leave more out. The names
        // are picked with the filesystems' own fold ([`fold::rules_fold_bytes`]: case, canonical
        // normalization and HFS+'s ignored code points), no wider, so a name no filesystem
        // serves as `.gitignore` (`\u{ff0e}gitignore`) cannot change what is captured.
        let mut checks = DirectoryRules::new(dir, &path_buf(prefix), depth, &names)
            .map_err(|e| Fatal::Capture(e.into()))?;
        let mut read = Vec::new();
        // An alias whose rules cannot be read safely leaves out every untracked path in this
        // directory, as if ignored: its rules are unknown, and keeping the directory at its
        // base would let anyone who can write one freeze it. Tracked paths still flow.
        let mut unknown_rules = false;
        let mut budget = AliasBudget::new(self.caps);
        let ignore_files = names
            .iter()
            .filter(|n| !in_ignored && fold::rules_fold_bytes(n) == ".gitignore");
        for name in ignore_files {
            match self.read_gitignore(dir, prefix, name, &mut budget, &mut checks)? {
                Rules::Read(gi) => read.push(gi),
                Rules::None => {}
                // Keeping the whole tree at its base would look like "no changes", so at the
                // root the exact `.gitignore` fails the capture, saying what to fix. An alias
                // there keeps the tree at its base, flagged: anyone who can make one could
                // otherwise stop every snapshot.
                Rules::KeepBase(reason) if prefix.is_empty() && name == b".gitignore" => {
                    return Err(Fatal::Capture(CaptureError::Io(io::Error::other(format!(
                        "root {} {reason}; its rules cannot be applied, so nothing was \
                         captured",
                        String::from_utf8_lossy(name)
                    )))));
                }
                Rules::KeepBase(_) if name != b".gitignore" => unknown_rules = true,
                Rules::KeepBase(_) => {
                    self.keep_base_under(prefix.strip_suffix(b"/").unwrap_or(prefix));
                    return Ok(());
                }
            }
        }
        let pushed = read.len();
        self.ignore.dirs.extend(read);
        let mut tainted = false;
        if self.guard_attrs {
            // Every name a case-folding filesystem opens as `.gitattributes`, the long s
            // (`.gitattribute\u{17f}`) included: git in an APFS checkout reads its rules. Picked
            // with the filesystem's fold, as the ignore files are, so a name no filesystem
            // serves as `.gitattributes` cannot hold a subtree.
            let mut budget = AliasBudget::new(self.caps);
            for name in names
                .iter()
                .filter(|n| fold::rules_fold_bytes(n) == ".gitattributes")
            {
                if let Some(reason) =
                    self.check_attributes(dir, prefix, name, &mut budget, &mut checks)?
                {
                    self.attrs_taint.push(reason);
                    tainted = true;
                    break;
                }
            }
        }
        self.rule_checks.push(checks);
        let result = self.walk_names(dir, prefix, &names, in_ignored || unknown_rules, depth);
        if tainted {
            self.attrs_taint.pop();
        }
        self.ignore.dirs.truncate(self.ignore.dirs.len() - pushed);
        result
    }

    fn walk_names(
        &mut self,
        dir: &Dir,
        prefix: &[u8],
        names: &[Vec<u8>],
        in_ignored: bool,
        depth: usize,
    ) -> Result<(), Fatal> {
        let mut embedded = false;
        for (i, name) in names.iter().enumerate() {
            if i % 256 == 0 {
                self.report().map_err(|e| Fatal::Capture(e.into()))?;
            }
            let path = join(prefix, name);
            match gitname::classify(name) {
                GitName::Exact => {
                    embedded = true;
                    continue;
                }
                GitName::Variant => {
                    embedded = true;
                    self.refuse(&path, "a name git treats as .git; never read");
                    self.keep_base_under(&path);
                    continue;
                }
                GitName::Gitmodules | GitName::No => {}
            }
            if self.keep.contains(&path) {
                if self.listed_refuse && self.listed_keep.contains(&path) {
                    self.refuse(&path, LISTED_REASON);
                }
                continue;
            }
            let done = self
                .entry(dir, name, &path, in_ignored, depth)
                .and_then(|()| self.check_charged(&path));
            match done {
                Ok(()) => {}
                Err(Skip::Refuse(reason)) => {
                    self.refuse(&path, &reason);
                    self.keep_base_under(&path);
                }
                Err(Skip::Fatal(f)) => return Err(f),
            }
        }
        if embedded && !prefix.is_empty() {
            self.flag(Flag::EmbeddedRepo {
                path: path_buf(prefix.strip_suffix(b"/").unwrap_or(prefix)),
            });
        }
        Ok(())
    }

    /// Reads `<prefix><name>` (a `.gitignore`, spelled as listed) as data through `dir`. Like
    /// git, never through a link: a symlinked one is flagged and not followed (the link itself
    /// is captured as a link), and the directory is walked without it. Rules that cannot be
    /// read safely (across a mount, over the size cap, not a regular file, changed or
    /// unreadable) are never read and keep the whole directory at its base: walking it without
    /// them could capture what they ignore. For an alias (a name not spelled exactly
    /// `.gitignore`) such rules leave out every untracked path in the directory instead, and
    /// one that is not a regular file holds no rules git could read (git reads a FIFO as
    /// empty): it is flagged and gives none.
    fn read_gitignore(
        &mut self,
        dir: &Dir,
        prefix: &[u8],
        name: &[u8],
        budget: &mut AliasBudget,
        checks: &mut DirectoryRules,
    ) -> Result<Rules, Fatal> {
        let path = join(prefix, name);
        let cap = self.caps.per_file.min(MAX_IGNORE_FILE);
        let refuse = |r: &str| Skip::Refuse(r.to_owned());
        // `Skip::from` makes running out of descriptors fatal; anything else refuses the rules.
        let read = (|| -> Result<Rules, Skip> {
            // Everything is decided from the `lstat` before the file is opened.
            let unreadable = |e: io::Error| match Skip::from(e) {
                Skip::Refuse(r) => Skip::Refuse(format!("could not be read ({r})")),
                fatal => fatal,
            };
            let st = dir.lstat(name).map_err(unreadable)?;
            if name != b".gitignore" && !matches!(st.kind, Kind::File | Kind::Symlink) {
                checks.record(name, st, None);
                self.refuse(&path, ALIAS_NOT_A_FILE);
                return Ok(Rules::None);
            }
            if dir
                .crosses_mount(name, self.root_dev, &st)
                .map_err(unreadable)?
            {
                self.flag(Flag::CrossDevice {
                    path: path_buf(&path),
                });
                return Ok(Rules::KeepBase("is on another filesystem or mount".into()));
            }
            match st.kind {
                Kind::File => {}
                Kind::Symlink => {
                    checks.record(name, st, None);
                    self.flag(Flag::Symlink {
                        path: path_buf(&path),
                    });
                    return Ok(Rules::None);
                }
                _ => return Err(refuse("is not a regular file")),
            }
            if st.size > cap {
                self.flag(Flag::Oversize {
                    path: path_buf(&path),
                });
                return Ok(Rules::KeepBase(format!("is over {cap} bytes")));
            }
            let alias = name != b".gitignore";
            if alias {
                budget.charge(st.size).map_err(|r| refuse(&r))?;
            }
            (self.hook)(&path_buf(&path));
            let f = dir.open_file(name).map_err(unreadable)?;
            let fst = walk::fstat(&f).map_err(unreadable)?;
            if !fst.same_file(&st) || fst.size > cap || (alias && fst.size > st.size) {
                return Err(refuse("changed while being read"));
            }
            let mut data = Vec::new();
            let ok = read_exact_len(&f, fst.size, |b| {
                data.extend_from_slice(b);
                Ok(())
            })?;
            if !ok {
                return Err(refuse("changed while being read"));
            }
            checks.record(name, fst, Some(&data));
            let mut b = self
                .ignore
                .builder(&self.ignore.root.join(OsStr::from_bytes(prefix)));
            // Only the exact name may re-include. Where names do not fold, git reads no other
            // spelling, so a `!` there must not bring back what `.gitignore` ignores.
            add_rules(&mut b, &data, name == b".gitignore");
            Ok(Rules::Read(build(&b)))
        })();
        match read {
            Ok(rules) => Ok(rules),
            Err(Skip::Refuse(reason)) => {
                let then = if name == b".gitignore" {
                    "directory kept at base"
                } else {
                    "every untracked path under it left out"
                };
                self.refuse(&path, &format!("ignore rules not read: {reason}; {then}"));
                Ok(Rules::KeepBase(reason))
            }
            Err(Skip::Fatal(f)) => Err(f),
        }
    }

    /// Reads `<prefix><name>` (a `.gitattributes`) as data through `dir`, the way
    /// [`Self::read_gitignore`] reads ignore rules, and says why its directory must fail closed:
    /// it is new or differs from the base's blob, and a line may make git convert content
    /// ([`risky_attributes`]), or it cannot be read safely. Committed rules need no answer
    /// here: `check-attr --source=<base>` applies them. A symlinked one is not followed by git
    /// either, and leaves the base's rules in force. An alias that is a directory holds no rules
    /// git could read: it is flagged and holds nothing. Git does read an alias FIFO, so that
    /// and any other kind still fail closed.
    fn check_attributes(
        &mut self,
        dir: &Dir,
        prefix: &[u8],
        name: &[u8],
        budget: &mut AliasBudget,
        checks: &mut DirectoryRules,
    ) -> Result<Option<String>, Fatal> {
        let path = join(prefix, name);
        let shown = String::from_utf8_lossy(&path).into_owned();
        let cap = self.caps.per_file.min(MAX_IGNORE_FILE);
        let read = (|| -> Result<Option<String>, Skip> {
            let st = dir.lstat(name)?;
            // Only a directory: git reads a FIFO alias (`check-attr` gives its filter).
            if name != b".gitattributes" && st.kind == Kind::Dir {
                checks.record(name, st, None);
                self.refuse(&path, ALIAS_NOT_A_FILE);
                return Ok(None);
            }
            if dir.crosses_mount(name, self.root_dev, &st)? {
                return Err(Skip::Refuse("is on another filesystem or mount".into()));
            }
            match st.kind {
                Kind::File => {}
                Kind::Symlink => {
                    checks.record(name, st, None);
                    return Ok(None);
                }
                _ => return Err(Skip::Refuse("is not a regular file".into())),
            }
            if st.size > cap {
                return Err(Skip::Refuse(format!("is over {cap} bytes")));
            }
            let alias = name != b".gitattributes";
            if alias {
                budget.charge(st.size).map_err(Skip::Refuse)?;
            }
            let f = dir.open_file(name)?;
            let fst = walk::fstat(&f)?;
            if !fst.same_file(&st) || fst.size > cap || (alias && fst.size > st.size) {
                return Err(Skip::Refuse("changed while being read".into()));
            }
            let mut data = Vec::new();
            if !read_exact_len(&f, fst.size, |b| {
                data.extend_from_slice(b);
                Ok(())
            })? {
                return Err(Skip::Refuse("changed while being read".into()));
            }
            checks.record(name, fst, Some(&data));
            let mut h = Hasher::blob(self.format, data.len() as u64);
            h.update(&data);
            // Only the exact name is exempt when committed: `check-attr --source=<base>` reads
            // tree names exactly, so it applies no rule of a committed folded alias.
            if name == b".gitattributes"
                && self
                    .base_blob(&path)
                    .is_some_and(|b| b.as_str() == h.finish())
            {
                return Ok(None);
            }
            Ok(risky_attributes(&data, &self.redefined))
        })();
        match read {
            Ok(None) => Ok(None),
            Ok(Some(why)) if name == b".gitattributes" => {
                Ok(Some(format!("{shown} is not committed and {why}")))
            }
            Ok(Some(why)) => Ok(Some(format!(
                "{shown} is read as .gitattributes where names fold, no committed rule covers \
                 it, and {why}"
            ))),
            Err(Skip::Refuse(why)) => Ok(Some(format!("{shown} {why}"))),
            Err(Skip::Fatal(f)) => Err(f),
        }
    }

    fn entry(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &[u8],
        in_ignored: bool,
        depth: usize,
    ) -> Result<(), Skip> {
        let st = dir.lstat(name)?;
        (self.hook)(&path_buf(path));
        let base = self.base.entries.get(path);
        let base_gitlink = base.is_some_and(|e| e.mode == MODE_GITLINK);
        let is_dir = st.kind == Kind::Dir;
        let tracked = self.base.tracked(path);
        let ignored = in_ignored || self.ignore.ignored(path, is_dir);
        if ignored && !tracked {
            return Ok(());
        }
        // A `.fusorignore` path is never read (Ruling S13): what the base holds under it is
        // kept, and one a sidekick made is flagged. A link is checked by its target too; only
        // its text is read. A rule file (`.gitignore`, `.gitattributes`) that is listed was
        // still read for its rules by `walk`: its content is never stored, only applied.
        let listed_here = self
            .listed
            .is_some_and(|listed| listed(&path_buf(path), is_dir))
            || (st.kind == Kind::Symlink
                && match self.listed_link {
                    Some(link) => {
                        let target = dir.readlink(name)?;
                        link(&path_buf(path), Path::new(OsStr::from_bytes(&target)))
                    }
                    None => false,
                });
        if listed_here {
            if self.listed_refuse {
                self.refuse(path, LISTED_REASON);
            }
            self.keep_base_under(path);
            return Ok(());
        }
        // A mount point inside the tree (a FUSE or bind mount) is never entered or read: its
        // reads can block, and it can serve content from outside the tree. An ignored one
        // (a `node_modules` volume) was left out above without a flag.
        if dir.crosses_mount(name, self.root_dev, &st)? {
            self.flag(Flag::CrossDevice {
                path: path_buf(path),
            });
            self.keep_base_under(path);
            return Ok(());
        }
        match st.kind {
            Kind::Dir if base_gitlink => self.gitlink(dir, name, path, &st),
            Kind::Dir => {
                if depth >= MAX_DEPTH {
                    return Err(Skip::Refuse(format!(
                        "directories nested too deep (over {MAX_DEPTH})"
                    )));
                }
                let sub = dir.open_dir(name)?;
                if !sub.stat()?.same_file(&st) {
                    return Err(Skip::Refuse("changed during capture".into()));
                }
                let prefix = join(path, b"/");
                self.walk(&sub, &prefix, ignored, depth + 1)
                    .map_err(Skip::Fatal)
            }
            Kind::Other => Err(Skip::Refuse("not a file, directory or symlink".into())),
            Kind::Symlink if gitname::classify(name) == GitName::Gitmodules => Err(Skip::Refuse(
                "a symlink named as .gitmodules, which git refuses".into(),
            )),
            Kind::Symlink | Kind::File if self.keeps_under(path) => Err(Skip::Refuse(
                "would replace a directory holding a path kept at its base; base kept".into(),
            )),
            Kind::Symlink | Kind::File => {
                let secret = is_secret_name(&path_buf(path));
                if secret && base.is_none() {
                    self.flag(Flag::SecretName {
                        path: path_buf(path),
                    });
                    return Ok(());
                }
                let untracked = base.is_none();
                if untracked
                    && st.kind == Kind::File
                    && let Some(why) = self.attrs_taint.last()
                {
                    // Under rules no committed attribute covers: never read.
                    let attr = format!("unchecked attributes: {why}");
                    self.flag(Flag::Filtered {
                        path: path_buf(path),
                        attr,
                    });
                    return Ok(());
                }
                if untracked && st.kind == Kind::File {
                    // Ruling 48 for a new file: one git would convert is never read.
                    let attr = (self.new_file)(&path_buf(path))
                        .map_err(|e| Skip::Fatal(Fatal::Capture(CaptureError::Git(e))))?;
                    if let Some(attr) = attr {
                        self.flag(Flag::Filtered {
                            path: path_buf(path),
                            attr,
                        });
                        return Ok(());
                    }
                }
                let changed = if st.kind == Kind::Symlink {
                    self.symlink(dir, name, path, &st)?
                } else {
                    self.file(dir, name, path, &st)?
                };
                let Some(changed) = changed else {
                    return Ok(());
                };
                if secret && changed {
                    self.flag(Flag::SecretName {
                        path: path_buf(path),
                    });
                }
                Ok(())
            }
        }
    }

    /// A base gitlink keeps its entry; the directory is listed only to see if it holds
    /// anything, and never entered.
    fn gitlink(&mut self, dir: &Dir, name: &[u8], path: &[u8], st: &Stat) -> Result<(), Skip> {
        let e = &self.base.entries[path];
        let (mode, sha) = (e.mode, e.sha.clone());
        self.add(mode, DataRef::Object(sha), path);
        let sub = dir.open_dir(name)?;
        if !sub.stat()?.same_file(st) {
            return Err(Skip::Refuse("changed during capture".into()));
        }
        if !sub.names(0)?.is_empty() {
            self.flag(Flag::Submodule {
                path: path_buf(path),
            });
        }
        Ok(())
    }

    /// Whether a `keep_base` path lies under `path`, so writing `path` as a file or link would
    /// erase it.
    fn keeps_under(&self, path: &[u8]) -> bool {
        let under = join(path, b"/");
        self.keep
            .range(under.clone()..)
            .next()
            .is_some_and(|k| k.starts_with(&under))
    }

    /// The base entry's ID if `path` was a blob in the base.
    fn base_blob(&self, path: &[u8]) -> Option<&GitSha> {
        self.base
            .entries
            .get(path)
            .filter(|e| e.is_blob())
            .map(|e| &e.sha)
    }

    /// Returns whether the link differs from its base entry.
    /// Captures a link. Returns whether it differs from its base entry, in content or mode,
    /// or `None` if its target is over the per-file cap and it was not stored.
    fn symlink(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &[u8],
        st: &Stat,
    ) -> Result<Option<bool>, Skip> {
        if st.size > self.caps.per_file {
            self.oversize(path);
            return Ok(None);
        }
        let target = dir.readlink(name)?;
        self.counts.bytes_read += target.len() as u64;
        if target.len() as u64 > self.caps.per_file {
            self.oversize(path);
            return Ok(None);
        }
        let mut h = Hasher::blob(self.format, target.len() as u64);
        h.update(&target);
        let id = h.finish();
        if let Some(sha) = self.base_blob(path).filter(|s| s.as_str() == id).cloned() {
            let changed = self.base.entries[path].mode != MODE_LINK;
            self.add(MODE_LINK, DataRef::Object(sha), path);
            return Ok(Some(changed));
        }
        let len = target.len() as u64;
        self.reserve(path, len)?;
        let mark = (|| {
            let mark = self.stream.begin_blob(len)?;
            self.stream.payload(&target)?;
            self.stream.end_blob()?;
            Ok(mark)
        })()
        .map_err(|e| Skip::Fatal(Fatal::Write(e)))?;
        let mut scan = SecretScan::new(self.scanner);
        scan.push(&target);
        self.add(MODE_LINK, DataRef::Mark(mark), path);
        self.flag_secret(path, scan);
        Ok(Some(true))
    }

    /// Counts `len` content bytes, and the blob's line, toward the total cap, refusing the
    /// capture if they would pass it.
    fn reserve(&mut self, path: &[u8], len: u64) -> Result<(), Skip> {
        let charged = self
            .charged
            .saturating_add(len)
            .saturating_add(LINE_OVERHEAD);
        if charged > self.caps.total_streamed {
            return Err(Skip::Fatal(Fatal::Capture(CaptureError::TotalCap {
                path: path_buf(path),
                cap: self.caps.total_streamed,
            })));
        }
        self.counts.bytes_streamed += len;
        self.charged = charged;
        Ok(())
    }

    fn oversize(&mut self, path: &[u8]) {
        self.flag(Flag::Oversize {
            path: path_buf(path),
        });
        self.keep_base_under(path);
    }

    /// Captures a regular file. Returns whether it differs from its base entry, or `None` if
    /// it was left out (over the per-file cap).
    fn file(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &[u8],
        st: &Stat,
    ) -> Result<Option<bool>, Skip> {
        if st.size > self.caps.per_file {
            self.oversize(path);
            return Ok(None);
        }
        let f = dir.open_file(name)?;
        let fst = walk::fstat(&f)?;
        if !fst.same_file(st) {
            return Err(Skip::Refuse("changed during capture".into()));
        }
        if fst.size > self.caps.per_file {
            self.oversize(path);
            return Ok(None);
        }
        let mode = if fst.owner_exec { MODE_EXEC } else { MODE_FILE };
        let len = fst.size;
        let format = self.format;
        // A tracked file is hashed first, so an unchanged one streams nothing.
        let first = match self.base_blob(path).cloned() {
            Some(base) => {
                let mut h = Hasher::blob(format, len);
                if !read_exact_len(&f, len, |b| {
                    h.update(b);
                    self.read_chunk(b.len())
                })? {
                    return Err(Skip::Refuse("changed during capture".into()));
                }
                let id = h.finish();
                if base.as_str() != id
                    && let Some(why) = self.attrs_taint.last()
                {
                    // Changed under rules no committed attribute covers: kept at base.
                    let attr = format!("unchecked attributes: {why}");
                    let e = &self.base.entries[path];
                    let (bmode, bsha) = (e.mode, e.sha.clone());
                    self.add(bmode, DataRef::Object(bsha), path);
                    self.flag(Flag::Filtered {
                        path: path_buf(path),
                        attr,
                    });
                    return Ok(None);
                }
                if base.as_str() == id {
                    // Same content; a mode change (the exec bit, or a link that became a
                    // file) is still a change.
                    let changed = self.base.entries[path].mode != mode;
                    self.add(mode, DataRef::Object(base), path);
                    return Ok(Some(changed));
                }
                Some(id)
            }
            None => None,
        };
        self.reserve(path, len)?;
        let mark = self
            .stream
            .begin_blob(len)
            .map_err(|e| Skip::Fatal(Fatal::Write(e)))?;
        let mut h = Hasher::blob(format, len);
        let mut scan = SecretScan::new(self.scanner);
        let read = read_exact_len(&f, len, |b| {
            h.update(b);
            scan.push(b);
            self.stream.payload(b).map_err(Fatal::Write)?;
            self.read_chunk(b.len())
        });
        // A fatal error stops the importer. Otherwise keep its framing intact
        // even if the file grew or shrank under us.
        if let Err(Skip::Fatal(e)) = read {
            return Err(Skip::Fatal(e));
        }
        self.stream
            .end_blob()
            .map_err(|e| Skip::Fatal(Fatal::Write(e)))?;
        let consistent = read? && first.is_none_or(|id| id == h.finish());
        if !consistent {
            // The streamed blob is left unreferenced.
            return Err(Skip::Refuse("changed during capture".into()));
        }
        self.add(mode, DataRef::Mark(mark), path);
        self.flag_secret(path, scan);
        Ok(Some(true))
    }

    /// Flags `path` [`Flag::SecretContent`] if its blob, as streamed, held a hit, or if the
    /// path itself does: a path holding a PEM header swallows its file's part of a redacted
    /// diff, so the review packet cannot show what the file holds.
    fn flag_secret(&mut self, path: &[u8], scan: SecretScan) {
        let in_path = || {
            let s = self.scanner?;
            let hits = s.redact(&String::from_utf8_lossy(path)).hits;
            hits.into_iter().next().map(|h| h.kind)
        };
        if let Some(kind) = scan.finish().or_else(in_path) {
            self.flag(Flag::SecretContent {
                path: path_buf(path),
                kind,
            });
        }
    }
}

/// The scan of one streamed blob (Ruling S11): its bytes go through a redactor whose output
/// is dropped, until the first hit is known. It stops taking bytes once a hit is held, so
/// the hits it keeps are those of one chunk at most, however many secrets the blob holds.
struct SecretScan(Option<fusor_secrets::StreamRedactor>);

impl SecretScan {
    fn new(scanner: Option<&Scanner>) -> SecretScan {
        SecretScan(scanner.map(Scanner::stream))
    }

    fn push(&mut self, bytes: &[u8]) {
        if let Some(r) = &mut self.0
            && r.hits_held() == 0
        {
            r.push(bytes);
        }
    }

    /// The kind of the blob's first hit, if any. A PEM block with no footer still counts.
    fn finish(self) -> Option<String> {
        let (_, hits) = self.0?.finish();
        hits.into_iter().next().map(|h| h.kind)
    }
}

#[cfg(test)]
mod device_tests {
    //! The mount-point rule, with the root's device faked, since a test cannot mount.

    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::process::Command;

    use fusor_protocol::task::Flag;

    use super::{Caps, run};
    use crate::harness::HarnessRepo;
    use crate::runner::UserEnv;
    use crate::user_repo::{IgnoreSources, UserRepo};

    fn git(dir: &Path, home: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn device_fixture() -> (tempfile::TempDir, std::path::PathBuf, HarnessRepo) {
        let fixture = tempfile::tempdir().unwrap();
        let tmp = fixture.path().canonicalize().unwrap();
        let home = tmp.join("home");
        let repo = tmp.join("u");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(repo.join("a.txt"), b"a\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), b"x\n").unwrap();
        git(&repo, &home, &["init", "-q"]);
        git(&repo, &home, &["add", "-A"]);
        git(&repo, &home, &["commit", "-q", "-m", "base"]);
        let user = UserRepo::discover_with(&repo, UserEnv::isolated(&home)).unwrap();
        let h = HarnessRepo::open_or_create(&tmp.join("fusor"), &user).unwrap();
        (fixture, repo, h)
    }

    #[test]
    fn same_device_mounts_keep_the_base_without_failing_rule_validation() {
        use crate::walk::TEST_MOUNT;
        use std::os::unix::fs::MetadataExt;

        let (_tmp, repo, h) = device_fixture();
        let base = h.resolve("HEAD").unwrap().unwrap();
        std::fs::write(repo.join("src/.gitignore"), "*.log\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "withheld").unwrap();
        std::fs::write(repo.join("a.txt"), "changed").unwrap();
        for (i, path) in ["src", "src/.gitignore"].into_iter().enumerate() {
            let st = std::fs::metadata(repo.join(path)).unwrap();
            TEST_MOUNT.set(Some((st.dev(), st.ino())));
            let result = super::capture(
                &h,
                &repo,
                &base,
                &format!("refs/fusor/capture/{i}"),
                &IgnoreSources::default(),
                &BTreeMap::new(),
                Caps::default(),
                "capture",
                &fusor_secrets::Scanner::empty(),
            );
            TEST_MOUNT.set(None);
            let c = result.unwrap();
            assert!(c.flags.contains(&Flag::CrossDevice { path: path.into() }));
            let files = h.ls_tree(&c.tree).unwrap();
            assert_eq!(files.len(), 2);
            assert_eq!(h.read_blob(&files[0].sha).unwrap(), b"changed");
            assert_eq!(h.read_blob(&files[1].sha).unwrap(), b"x\n");
        }
    }

    #[test]
    fn entries_on_another_device_are_never_entered_and_keep_their_base() {
        let (_tmp, repo, h) = device_fixture();
        let base = h.resolve("HEAD").unwrap().unwrap();
        // Changes the walk must not see.
        std::fs::write(repo.join("a.txt"), b"changed\n").unwrap();
        std::fs::write(repo.join("src/new.rs"), b"new\n").unwrap();
        // An ignored, untracked mount (a `node_modules` volume) is left out unflagged; an
        // ignored but tracked one is still flagged.
        std::fs::create_dir_all(repo.join("build")).unwrap();
        std::fs::write(repo.join("build/out"), b"o\n").unwrap();
        let src = IgnoreSources {
            extra: vec!["build/".into(), "src/".into()],
            ..IgnoreSources::default()
        };
        let c = run(
            &h,
            &repo,
            &base,
            "refs/fusor/capture/x",
            &src,
            &BTreeMap::new(),
            Caps::default(),
            "m",
            &mut |_| {},
            None,
            &BTreeSet::new(),
            Some(u64::MAX),
            None,
            None,
            &mut |_| true,
        )
        .unwrap();
        let base_tree = h.resolve(&format!("{base}^{{tree}}")).unwrap().unwrap();
        assert_eq!(c.tree, base_tree);
        for p in ["a.txt", "src"] {
            assert!(
                c.flags.contains(&Flag::CrossDevice { path: p.into() }),
                "{p}: {:?}",
                c.flags
            );
        }
        assert!(
            !c.flags
                .iter()
                .any(|f| matches!(f, Flag::CrossDevice { path } if path.as_os_str() == "build")),
            "{:?}",
            c.flags
        );
        // The real root device crosses nothing.
        let c = run(
            &h,
            &repo,
            &base,
            "refs/fusor/capture/y",
            &IgnoreSources::default(),
            &BTreeMap::new(),
            Caps::default(),
            "m",
            &mut |_| {},
            None,
            &BTreeSet::new(),
            None,
            None,
            None,
            &mut |_| true,
        )
        .unwrap();
        assert!(c.flags.is_empty(), "{:?}", c.flags);
        assert_ne!(c.tree, base_tree);
    }

    #[test]
    fn a_root_gitignore_on_another_device_is_never_read_and_fails_the_capture() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let home = tmp.join("home");
        let repo = tmp.join("u");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(repo.join(".gitignore"), b"*.log\n").unwrap();
        std::fs::write(repo.join("a.txt"), b"a\n").unwrap();
        git(&repo, &home, &["init", "-q"]);
        git(&repo, &home, &["add", "-A"]);
        git(&repo, &home, &["commit", "-q", "-m", "base"]);
        let user = UserRepo::discover_with(&repo, UserEnv::isolated(&home)).unwrap();
        let h = HarnessRepo::open_or_create(&tmp.join("fusor"), &user).unwrap();
        let base = h.resolve("HEAD").unwrap().unwrap();
        std::fs::write(repo.join("a.txt"), b"changed\n").unwrap();
        // Unreadable, so an attempt to read the rules would show up as a different flag.
        let rules = repo.join(".gitignore");
        std::fs::set_permissions(&rules, std::os::unix::fs::PermissionsExt::from_mode(0o000))
            .unwrap();
        // At the root, unread rules fail the capture rather than keep the whole tree.
        let r = run(
            &h,
            &repo,
            &base,
            "refs/fusor/capture/x",
            &IgnoreSources::default(),
            &BTreeMap::new(),
            Caps::default(),
            "m",
            &mut |_| {},
            None,
            &BTreeSet::new(),
            Some(u64::MAX),
            None,
            None,
            &mut |_| true,
        );
        std::fs::set_permissions(&rules, std::os::unix::fs::PermissionsExt::from_mode(0o644))
            .unwrap();
        match r {
            Err(super::CaptureError::Io(e)) => {
                let m = e.to_string();
                assert!(
                    m.contains("root .gitignore") && m.contains("another filesystem"),
                    "{m}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(h.resolve("refs/fusor/capture/x").unwrap(), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn external_rules_recognize_the_null_device_through_a_link_but_reject_other_devices() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rules");
        std::os::unix::fs::symlink("/dev/null", &path).unwrap();
        assert_eq!(super::read_rules_file(&path, 0).unwrap(), Some(vec![]));
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
        let err = super::read_rules_file(&path, 0).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err}");
    }

    /// A tree root holding `files` (name, bytes), opened as the walk opens it.
    fn root_with(files: &[(&str, &[u8])]) -> (tempfile::TempDir, crate::walk::Dir, u64) {
        let tmp = tempfile::tempdir().unwrap();
        for (name, data) in files {
            std::fs::write(tmp.path().join(name), data).unwrap();
        }
        let dir = crate::walk::Dir::open_root(tmp.path()).unwrap();
        let dev = dir.stat().unwrap().dev;
        (tmp, dir, dev)
    }

    #[test]
    fn root_aliases_on_another_device_give_no_macros() {
        // Greptile on PR #49: the root's aliases were opened before the walk's device check,
        // so one on a FUSE or stalled remote mount could block. The exact name fails, as an
        // unreadable root `.gitattributes` does; an alias gives nothing (the walk holds it).
        use super::root_macros;
        let alias = ".git\u{200c}attributes";
        let (_t, dir, dev) = root_with(&[(alias, b"[attr]m filter=x\n")]);
        assert_eq!(root_macros(&dir, 1000, 100, dev).unwrap(), vec!["m"]);
        assert!(root_macros(&dir, 1000, 100, dev + 1).unwrap().is_empty());

        let (_t, dir, dev) = root_with(&[(".gitattributes", b"[attr]e filter=y\n")]);
        assert_eq!(root_macros(&dir, 1000, 100, dev).unwrap(), vec!["e"]);
        let e = root_macros(&dir, 1000, 100, dev + 1).unwrap_err();
        assert!(e.to_string().contains("another filesystem"), "{e}");
    }

    #[test]
    fn root_aliases_share_one_byte_budget() {
        // Greptile on PR #49: every alias's text was kept, each up to the cap, so thousands of
        // aliases could hold gigabytes. Aliases read at most `cap` bytes together; the rest give
        // no macros (the walk holds the tree under them). The exact name is not charged.
        use super::root_macros;
        let pad = |m: &str| format!("[attr]{m} filter=x\n{}\n", "#".repeat(40)).into_bytes();
        let (a, b, e) = (pad("a"), pad("b"), pad("e"));
        let (_t, dir, dev) = root_with(&[
            (".git\u{200c}attributes", &a),
            (".git\u{200d}attributes", &b),
            (".gitattributes", &e),
        ]);
        let mut got = root_macros(&dir, 100, 100, dev).unwrap();
        got.sort();
        assert_eq!(got, vec!["a", "e"]);
    }

    #[test]
    fn only_display_and_merge_attributes_are_harmless() {
        use super::risky_attributes;
        let none = std::collections::BTreeSet::new();
        let risky = |d: &[u8]| risky_attributes(d, &none);
        for ok in [
            &b""[..],
            b"# comment\n\n",
            b"*.md diff linguist-documentation\n",
            b"*.png binary -delta\n",
            b"\"with space/*\" export-ignore !merge whitespace=-trailing-space\n",
            b"\xef\xbb\xbf*.c diff=cpp\r\n",
        ] {
            assert_eq!(risky(ok), None, "{}", String::from_utf8_lossy(ok));
        }
        for bad in [
            &b"* filter=git-crypt\n"[..],
            b"*.txt text\n",
            b"*.txt -text\n",
            b"*.bat eol=crlf\n",
            b"* crlf\n",
            b"*.c ident\n",
            b"*.x working-tree-encoding=UTF-16\n",
            b"[attr]secret filter=x\n",
            b"*.x custom-thing\n",
            b"\"unterminated diff\n",
            b"*.x -\n",
            b"*.x na\xffme\n",
            b"*\rfilter=x diff\n",
            b"\x0c#\tfilter=x\n",
        ] {
            assert!(risky(bad).is_some(), "{}", String::from_utf8_lossy(bad));
        }
    }
    use super::{DataRef, FileLine, Stream, check_capture_ref, quote};
    use crate::harness::check_fast_import_stream;
    use fusor_protocol::task::GitSha;

    /// The command word of every line outside `data` payloads.
    fn command_words(stream: &[u8]) -> Vec<String> {
        let mut words = Vec::new();
        let mut rest = stream;
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            let line = &rest[..end];
            rest = rest.get(end + 1..).unwrap_or_default();
            let word = line.split(|b| *b == b' ').next().unwrap_or_default();
            words.push(String::from_utf8_lossy(word).into_owned());
            if let Some(n) = line.strip_prefix(b"data ") {
                let n: usize = std::str::from_utf8(n).unwrap().parse().unwrap();
                rest = &rest[n..];
            }
        }
        words
    }

    fn hostile_stream() -> Vec<u8> {
        let mut out = Vec::new();
        let names: [&[u8]; 5] = [
            b"evil\noption git export-marks=/tmp/x\n",
            b"a\"b\\c\td\re",
            b"\x01\x7f\xff\xfe",
            b"tag v1\nreset refs/heads/main",
            b"\"quoted\"",
        ];
        let base = GitSha::parse(&"a".repeat(40)).unwrap();
        let mut s = Stream::new(&mut out);
        let mut files = Vec::new();
        for n in names {
            let mark = s.begin_blob(3).unwrap();
            // A short payload is padded, so the framing still holds.
            s.payload(b"x").unwrap();
            s.end_blob().unwrap();
            files.push(FileLine {
                mode: 0o100644,
                data: DataRef::Mark(mark),
                path: n.to_vec(),
            });
        }
        let deletes: Vec<Vec<u8>> = names.iter().map(|n| n.to_vec()).collect();
        s.commit(
            Some("refs/fusor/capture/s/t/1"),
            "msg\noption x\n",
            &base,
            &deletes,
            &files,
            || Ok(()),
        )
        .unwrap();
        out
    }

    #[test]
    fn hostile_names_cannot_add_stream_commands() {
        let out = hostile_stream();
        check_fast_import_stream(&out).unwrap();
        let words = command_words(&out);
        for w in &words {
            assert!(
                [
                    "blob",
                    "mark",
                    "data",
                    "commit",
                    "committer",
                    "from",
                    "M",
                    "D",
                    "done",
                    ""
                ]
                .contains(&w.as_str()),
                "{w:?} in {}",
                String::from_utf8_lossy(&out)
            );
        }
        assert_eq!(words.iter().filter(|w| *w == "M").count(), 5);
        assert_eq!(words.iter().filter(|w| *w == "D").count(), 5);
        assert_eq!(
            words
                .iter()
                .rev()
                .find(|w| !w.is_empty())
                .map(String::as_str),
            Some("done")
        );
    }

    #[test]
    fn every_path_is_quoted_without_control_bytes() {
        let mut q = Vec::new();
        quote(b"a\nb\"c\\d\x01\xff", &mut q);
        assert_eq!(q, b"\"a\\nb\\\"c\\\\d\\001\\377\"");
        assert!(q.iter().all(|b| (0x20..0x7f).contains(b)));
    }

    #[test]
    fn payload_never_exceeds_its_data_length() {
        let mut out = Vec::new();
        let mut s = Stream::new(&mut out);
        s.begin_blob(2).unwrap();
        s.payload(b"abcdef").unwrap();
        s.end_blob().unwrap();
        assert_eq!(out, b"blob\nmark :1\ndata 2\nab\n");
    }

    #[test]
    fn ignore_rules_match_bytes_not_their_lossy_text() {
        use super::{Ignore, add_lines, build};
        let root = std::path::Path::new("/r\u{e9}");
        let mut ig = Ignore::new(root, &crate::user_repo::IgnoreSources::default()).unwrap();
        let mut b = ig.builder(root);
        add_lines(&mut b, "private\u{fffd}.never\ncaf\u{e9}.tmp\n".as_bytes());
        add_lines(&mut b, b"private\xff.log\n");
        ig.dirs.push(build(&b));
        assert!(ig.ignored(b"private\xff.log", false));
        assert!(!ig.ignored("private\u{fffd}.log".as_bytes(), false));
        assert!(!ig.ignored(b"private\xfe.log", false));
        // Valid UTF-8 is matched byte for byte, as globset and git both do.
        assert!(ig.ignored("caf\u{e9}.tmp".as_bytes(), false));
        assert!(!ig.ignored(b"cafe.tmp", false));
    }

    #[test]
    fn capture_refs_are_plain_names_under_refs_fusor() {
        check_capture_ref("refs/fusor/capture/s1/t1/1").unwrap();
        for bad in [
            "refs/heads/x",
            "refs/fusor/",
            "refs/fusor/a b",
            "refs/fusor/a\nb",
            "refs/fusor/a..b",
            "refs/fusor/.a",
            "refs/fusor/a.lock",
            "refs/fusor/a//b",
            "refs/fusor/a@{1}",
            "refs/fusor/a:b",
        ] {
            assert!(check_capture_ref(bad).is_err(), "{bad:?}");
        }
    }
}
