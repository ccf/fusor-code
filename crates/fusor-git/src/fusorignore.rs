//! `.fusorignore` (Rulings S12 and S13): paths the user keeps out of snapshots, task and gate
//! checkouts and every reader, in gitignore syntax, from `<user root>/.fusorignore` and
//! `~/.fusor/fusorignore`.
//!
//! The session's matcher is a list of generations, one per read of the files (the first load,
//! then each refresh at a snapshot). A generation is only ever appended, and a path is ignored
//! when any generation ignores it, so a path the session once treated as ignored stays ignored
//! until the session ends: a removed line or an added `!` line affects only the new generation.
//! A refresh that cannot read the files keeps every generation and fails, and so fails the
//! snapshot that asked for it; it never falls back to fewer patterns.
//!
//! Matching is broad: each generation is compiled twice, as written and case-insensitively,
//! and a path matches when either ignores it or any of its parents (the `ignore` crate's
//! `matched_path_or_any_parents`). [`SessionIgnore::matches`] checks a path as written and
//! again with its links resolved under the user root.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

use fusor_protocol::task::GitSha;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::capture::{add_rules, read_whole, rule_text};
use crate::harness::HarnessRepo;
use crate::runner::GitError;
use crate::walk::{self, Kind};

/// The repo's file, at the user root.
pub const REPO_FILE: &str = ".fusorignore";
/// The user's file, in `ConfigPaths.fusor_dir` (`~/.fusor/fusorignore`).
pub const USER_FILE: &str = "fusorignore";
/// The largest file read (Ruling S12).
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// The attribute a snapshot's `Filtered` flag names for a tracked listed path (Ruling S13).
pub const ATTR: &str = ".fusorignore";
/// The most links [`SessionIgnore::link_listed`] resolves for one link; past it the link is
/// taken as listed.
const MAX_LINK_HOPS: u32 = 40;

/// A `.fusorignore` file that exists and could not be read safely: the run stops (`-p` exits
/// 2), or the snapshot that refreshed fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusorIgnoreError {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for FusorIgnoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for FusorIgnoreError {}

/// The text one read of the two files gave: `None` for a missing file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sources {
    pub user: Option<Vec<u8>>,
    pub repo: Option<Vec<u8>>,
}

/// One read of the files, compiled. A path is listed when any matcher ignores it.
struct Generation {
    sources: Sources,
    matchers: Vec<Gitignore>,
}

/// The session's `.fusorignore` matcher, shared as one `Arc` with every reader.
pub struct SessionIgnore {
    user_root: PathBuf,
    /// The user root with its links resolved, for [`SessionIgnore::matches`].
    canonical_root: PathBuf,
    fusor_dir: PathBuf,
    tasks_root: Option<PathBuf>,
    session: Option<String>,
    /// Whether the repo's file may only add to what the user's file lists
    /// ([`SessionIgnore::load_adding_only`]).
    adding_only: bool,
    generations: RwLock<Vec<Generation>>,
}

impl fmt::Debug for SessionIgnore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionIgnore")
            .field("user_root", &self.user_root)
            .field("fusor_dir", &self.fusor_dir)
            .field("generations", &self.generations().len())
            .finish_non_exhaustive()
    }
}

impl SessionIgnore {
    /// Reads `<user_root>/.fusorignore` and `<fusor_dir>/fusorignore` (Ruling S12): a missing
    /// file is no patterns; each is opened `O_NONBLOCK` and must be a regular file of at most
    /// [`MAX_FILE_BYTES`]; the repo's is opened `O_NOFOLLOW`, so a link there is refused, and
    /// the user's may be a link to a regular file. `tasks_root` and `session` are kept for the
    /// readers that map a task's `work/` paths to the user root's (Task 12).
    pub fn load(
        user_root: &Path,
        fusor_dir: &Path,
        tasks_root: Option<&Path>,
        session: Option<&str>,
    ) -> Result<SessionIgnore, FusorIgnoreError> {
        Self::load_as(user_root, fusor_dir, tasks_root, session, false)
    }

    /// [`SessionIgnore::load`] for a session that does not load the folder's files: the
    /// repo's file can only add to what the user's file lists, never take from it. The two
    /// files are compiled apart and a path is listed when either lists it, so no line of the
    /// repo's file is ever weighed against a line of the user's. The repo's `!` lines are
    /// dropped, and [`SessionIgnore::dropped_negations`] counts them: one could only un-list
    /// a path, and what un-lists a path is not this file's to say here.
    pub fn load_adding_only(
        user_root: &Path,
        fusor_dir: &Path,
        tasks_root: Option<&Path>,
        session: Option<&str>,
    ) -> Result<SessionIgnore, FusorIgnoreError> {
        Self::load_as(user_root, fusor_dir, tasks_root, session, true)
    }

    fn load_as(
        user_root: &Path,
        fusor_dir: &Path,
        tasks_root: Option<&Path>,
        session: Option<&str>,
        adding_only: bool,
    ) -> Result<SessionIgnore, FusorIgnoreError> {
        let sources = read_sources(user_root, fusor_dir)?;
        Ok(Self::from_sources(
            user_root,
            fusor_dir,
            tasks_root,
            session,
            adding_only,
            sources,
        ))
    }

    pub(crate) fn from_sources(
        user_root: &Path,
        fusor_dir: &Path,
        tasks_root: Option<&Path>,
        session: Option<&str>,
        adding_only: bool,
        sources: Sources,
    ) -> Self {
        let generation = compile(user_root, sources, adding_only);
        SessionIgnore {
            user_root: user_root.to_path_buf(),
            canonical_root: fs::canonicalize(user_root).unwrap_or_else(|_| user_root.into()),
            fusor_dir: fusor_dir.to_path_buf(),
            tasks_root: tasks_root.map(Path::to_path_buf),
            session: session.map(str::to_owned),
            adding_only,
            generations: RwLock::new(vec![generation]),
        }
    }

    /// How many `!` lines of the repo's file were dropped, in the generation that dropped
    /// the most. Always 0 for [`SessionIgnore::load`], which drops none.
    pub fn dropped_negations(&self) -> usize {
        if !self.adding_only {
            return 0;
        }
        self.generations()
            .iter()
            .map(|g| g.sources.repo.as_deref().map_or(0, negations))
            .max()
            .unwrap_or(0)
    }

    /// Reads the files again, at the user root given at load, and appends a generation
    /// compiled from their current text, unless a generation already holds that same text. On
    /// an error every generation is kept and the error is returned. Every generation is rooted
    /// at that same spelling of the root, which [`SessionIgnore::matches_as_written`] joins to.
    pub fn refresh(&self) -> Result<(), FusorIgnoreError> {
        let sources = read_sources(&self.user_root, &self.fusor_dir)?;
        self.remember(sources);
        Ok(())
    }

    /// Compare both the current files and the session's matcher. Returning to
    /// previously seen text does not add a generation, and another reader can
    /// add a generation while a capture is in flight.
    pub(crate) fn capture_state(&self) -> Result<(Sources, usize), FusorIgnoreError> {
        let sources = read_sources(&self.user_root, &self.fusor_dir)?;
        self.remember(sources.clone());
        Ok((sources, self.generation_count()))
    }

    /// Include exclusions the lead observed before the first private walk.
    pub(crate) fn include(&self, other: &Self) {
        for generation in other.generations().iter() {
            self.remember(generation.sources.clone());
        }
    }

    /// For a trusted snapshot source, each generation compiles the two
    /// files together, in this order. Keep negations within that generation.
    pub(crate) fn saved_patterns(&self) -> Vec<String> {
        debug_assert!(!self.adding_only);
        self.generations()
            .iter()
            .map(|g| {
                g.sources
                    .user
                    .iter()
                    .chain(&g.sources.repo)
                    .map(|bytes| crate::capture::saved_patterns(bytes, true))
                    .collect()
            })
            .filter(|text: &String| !text.is_empty())
            .collect()
    }

    pub(crate) fn remember(&self, sources: Sources) {
        if self.generations().iter().any(|g| g.sources == sources) {
            return;
        }
        let generation = compile(&self.user_root, sources, self.adding_only);
        let mut gens = self.generations.write().unwrap_or_else(|e| e.into_inner());
        if !gens.iter().any(|g| g.sources == generation.sources) {
            gens.push(generation);
        }
    }

    /// Whether `rel` (relative to the user root) is listed: any generation matches it or any
    /// of its parents, as written or with its links resolved under the user root.
    pub fn matches(&self, rel: &Path, is_dir: bool) -> bool {
        if self.matches_as_written(rel, is_dir) {
            return true;
        }
        if !self.has_patterns() {
            return false;
        }
        match self.resolve(rel) {
            Some((real, real_dir)) => {
                real.as_path() != rel && self.matches_as_written(&real, real_dir)
            }
            None => false,
        }
    }

    /// Whether `rel` (relative to the root of a tree laid out as the user's: the user root or
    /// a task's `work/`) is listed as written, without resolving links. An absolute path
    /// under the user root is taken relative to it; any other absolute path, or one that
    /// leaves the root through `..`, is not under the root and is not listed.
    pub fn matches_as_written(&self, rel: &Path, is_dir: bool) -> bool {
        let Some(rel) = self.relative(rel) else {
            return false;
        };
        if rel.as_os_str().is_empty() {
            return false;
        }
        let full = PathBuf::from(rule_text(self.user_root.join(&rel).as_os_str().as_bytes()));
        self.generations().iter().any(|g| {
            g.matchers
                .iter()
                .any(|m| m.matched_path_or_any_parents(&full, is_dir).is_ignore())
        })
    }

    /// Whether the link at `link` (relative to `tree_root`, a tree laid out as the user's: the
    /// user root or a task's `work/`), whose text is `target`, points into a listed path
    /// (Ruling S13: a path is checked with its links resolved). The target is resolved
    /// lexically in the tree: each component inside the tree is checked with `lstat` and, when
    /// it is a link, replaced by its text, so no link is ever followed and no file is opened.
    /// A path that leaves the tree is checked as [`SessionIgnore::matches`] checks an absolute
    /// path. Broad: a link that resolves through more than [`MAX_LINK_HOPS`] links, or whose
    /// text cannot be read, is taken as listed.
    pub fn link_listed(&self, tree_root: &Path, link: &Path, target: &Path) -> bool {
        if !self.has_patterns() {
            return false;
        }
        let roots: Vec<PathBuf> = [
            Some(tree_root.to_path_buf()),
            fs::canonicalize(tree_root).ok(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let in_tree = |p: &Path| {
            roots
                .iter()
                .find_map(|r| p.strip_prefix(r).ok().map(Path::to_path_buf))
        };
        let mut cur = tree_root.join(link.parent().unwrap_or(Path::new("")));
        let mut pending: VecDeque<Step> = steps(target).into();
        let mut hops = 0;
        while let Some(step) = pending.pop_front() {
            match step {
                Step::Root => cur = PathBuf::from("/"),
                Step::Up => {
                    cur.pop();
                }
                Step::Name(n) => {
                    let next = cur.join(&n);
                    let inside = in_tree(&next).is_some_and(|r| !r.as_os_str().is_empty());
                    if inside
                        && fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink())
                    {
                        hops += 1;
                        let Ok(text) = fs::read_link(&next) else {
                            return true;
                        };
                        if hops > MAX_LINK_HOPS {
                            return true;
                        }
                        for s in steps(&text).into_iter().rev() {
                            pending.push_front(s);
                        }
                        continue;
                    }
                    cur = next;
                }
            }
        }
        match in_tree(&cur) {
            Some(rel) => {
                self.matches_as_written(&rel, false) || self.matches_as_written(&rel, true)
            }
            None => self.matches(&cur, false) || self.matches(&cur, true),
        }
    }

    /// The user root the files were first read from.
    pub fn user_root(&self) -> &Path {
        &self.user_root
    }

    /// The tasks root given at load, if any.
    pub fn tasks_root(&self) -> Option<&Path> {
        self.tasks_root.as_deref()
    }

    /// The session given at load, if any.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// How many generations the session holds.
    pub fn generation_count(&self) -> usize {
        self.generations().len()
    }

    fn generations(&self) -> std::sync::RwLockReadGuard<'_, Vec<Generation>> {
        self.generations.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether any generation holds a pattern that ignores: with none, nothing is listed and
    /// a reader can skip every check.
    pub fn has_patterns(&self) -> bool {
        self.generations()
            .iter()
            .any(|g| g.matchers.iter().any(|m| m.num_ignores() > 0))
    }

    /// `rel` lexically normalized and relative to the user root, or `None` when it is not
    /// under it.
    fn relative(&self, rel: &Path) -> Option<PathBuf> {
        let rel = if rel.has_root() {
            rel.strip_prefix(&self.user_root)
                .or_else(|_| rel.strip_prefix(&self.canonical_root))
                .ok()?
        } else {
            rel
        };
        let mut out = PathBuf::new();
        for c in rel.components() {
            match c {
                Component::Normal(n) => out.push(n),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !out.pop() {
                        return None;
                    }
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        Some(out)
    }

    /// `rel` with its links resolved, relative to the user root's real path, and whether it
    /// is a directory: the longest existing prefix is resolved and the rest appended. `None`
    /// when it resolves outside the root or cannot be resolved.
    fn resolve(&self, rel: &Path) -> Option<(PathBuf, bool)> {
        let rel = self.relative(rel)?;
        let full = self.user_root.join(&rel);
        let mut existing = full.as_path();
        let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
        let real = loop {
            match fs::canonicalize(existing) {
                Ok(c) => break c,
                Err(_) => {
                    rest.push(existing.file_name()?);
                    existing = existing.parent()?;
                }
            }
        };
        let mut real = real;
        for name in rest.iter().rev() {
            real.push(name);
        }
        let is_dir = fs::metadata(&real).is_ok_and(|m| m.is_dir());
        let under = real.strip_prefix(&self.canonical_root).ok()?.to_path_buf();
        Some((under, is_dir))
    }
}

/// One step of a path being resolved by [`SessionIgnore::link_listed`].
enum Step {
    Root,
    Up,
    Name(OsString),
}

fn steps(p: &Path) -> Vec<Step> {
    p.components()
        .filter_map(|c| match c {
            Component::RootDir | Component::Prefix(_) => Some(Step::Root),
            Component::ParentDir => Some(Step::Up),
            Component::Normal(n) => Some(Step::Name(n.to_owned())),
            Component::CurDir => None,
        })
        .collect()
}

fn read_sources(user_root: &Path, fusor_dir: &Path) -> Result<Sources, FusorIgnoreError> {
    Ok(Sources {
        user: read_file(&fusor_dir.join(USER_FILE), false)?,
        repo: read_file(&user_root.join(REPO_FILE), true)?,
    })
}

/// Reads one file as Ruling S12 says. `None` if there is no entry at `path`; a link whose
/// target is missing, or a link loop, is refused.
fn read_file(path: &Path, no_follow: bool) -> Result<Option<Vec<u8>>, FusorIgnoreError> {
    let refuse = |reason: String| FusorIgnoreError {
        path: path.to_path_buf(),
        reason,
    };
    let mut flags = libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    if no_follow {
        flags |= libc::O_NOFOLLOW;
    }
    let f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
    {
        Ok(f) => f,
        // Only an absent entry is no patterns: a link whose target is missing is refused, so a
        // broken dotfile link cannot silently drop the user's patterns.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return match fs::symlink_metadata(path) {
                Err(l) if l.kind() == io::ErrorKind::NotFound => Ok(None),
                Ok(m) if m.file_type().is_symlink() => Err(refuse(format!(
                    "is a symbolic link whose target cannot be read: {e}"
                ))),
                Ok(_) => Err(refuse(format!("cannot be opened: {e}"))),
                Err(l) => Err(refuse(format!("cannot be opened: {l}"))),
            };
        }
        Err(e) if no_follow && e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(refuse(
                "is a symbolic link, which is refused in the repository".into(),
            ));
        }
        Err(e) => return Err(refuse(format!("cannot be opened: {e}"))),
    };
    let st = walk::fstat(&f).map_err(|e| refuse(format!("cannot be read: {e}")))?;
    if st.kind != Kind::File {
        return Err(refuse("is not a regular file".into()));
    }
    if st.size > MAX_FILE_BYTES {
        return Err(refuse(format!("is over {MAX_FILE_BYTES} bytes")));
    }
    read_whole(&f, st.size)
        .map(Some)
        .map_err(|e| refuse(format!("cannot be read: {e}")))
}

/// Compiles one generation, rooted at `user_root`: the user's file first, then the repo's,
/// which outranks it as a repo's ignore file outranks `core.excludesFile`.
///
/// With `adding_only` the two files are compiled apart, the repo's without its `!` lines, and
/// a path is listed when either lists it: whatever the repo's file holds, every path the
/// user's file lists alone is still listed.
fn compile(user_root: &Path, sources: Sources, adding_only: bool) -> Generation {
    // Each file with whether its `!` lines are read.
    type Files<'a> = [(&'a Option<Vec<u8>>, bool)];
    let build = |icase: bool, files: &Files| {
        let mut b = GitignoreBuilder::new(rule_text(user_root.as_os_str().as_bytes()));
        let _ = b.case_insensitive(icase);
        for (data, negations) in files {
            if let Some(data) = data {
                add_rules(&mut b, data, *negations);
            }
        }
        b.build().unwrap_or_else(|_| Gitignore::empty())
    };
    let both = |files: &Files| [build(false, files), build(true, files)];
    let matchers = if adding_only {
        let own = both(&[(&sources.user, true)]);
        let added = both(&[(&sources.repo, false)]);
        own.into_iter().chain(added).collect()
    } else {
        both(&[(&sources.user, true), (&sources.repo, true)]).into()
    };
    Generation { sources, matchers }
}

/// How many lines of `data` are negations, as [`add_rules`] reads them.
fn negations(data: &[u8]) -> usize {
    let data = data.strip_prefix("\u{feff}".as_bytes()).unwrap_or(data);
    data.split(|c| *c == b'\n')
        .filter(|line| line.starts_with(b"!"))
        .count()
}

/// The tracked paths of `at` a task or gate checkout leaves out (Ruling S13): every path
/// `ignore` lists, and every `.env`-family path (Ruling S16), sorted.
pub fn checkout_drops(
    h: &HarnessRepo,
    at: &GitSha,
    ignore: Option<&SessionIgnore>,
) -> Result<Vec<PathBuf>, GitError> {
    Ok(h.ls_tree(at)?
        .into_iter()
        .map(|e| e.path)
        .filter(|p| crate::secret::is_env_family(p) || ignore.is_some_and(|i| i.matches(p, false)))
        .collect())
}

/// The ref pinning the filtered commit a checkout pinned as `pin` was built from:
/// `refs/fusor/base/<session>/<task>` gives `refs/fusor/filtered/<session>/<task>`,
/// `refs/fusor/gate/<session>/<n>` gives `refs/fusor/filtered/<session>/g<n>`, and any other
/// `refs/fusor/<rest>` gives `refs/fusor/filtered/other/<rest>`.
pub fn filtered_pin(pin: &str) -> String {
    let rest = pin.strip_prefix("refs/fusor/").unwrap_or(pin);
    if let Some(r) = rest.strip_prefix("base/") {
        return format!("refs/fusor/filtered/{r}");
    }
    if let Some((session, n)) = rest.strip_prefix("gate/").and_then(|r| r.rsplit_once('/')) {
        return format!("refs/fusor/filtered/{session}/g{n}");
    }
    format!("refs/fusor/filtered/other/{rest}")
}

#[cfg(test)]
mod tests {
    use super::filtered_pin;

    #[test]
    fn filtered_pins_follow_the_checkout_pins() {
        assert_eq!(
            filtered_pin("refs/fusor/base/s1/t3"),
            "refs/fusor/filtered/s1/t3"
        );
        assert_eq!(
            filtered_pin("refs/fusor/gate/s1/4"),
            "refs/fusor/filtered/s1/g4"
        );
        assert_eq!(
            filtered_pin("refs/fusor/pin/x"),
            "refs/fusor/filtered/other/pin/x"
        );
    }
}
