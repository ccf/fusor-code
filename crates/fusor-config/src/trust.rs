//! Tree grants, rules accepted for individual folders, and trusted content hashes.
//!
//! Persisted at `trust.json` in the Fusor home (`~/.fusor`, or `FUSOR_HOME`) as
//!
//! ```text
//! { "dirs": ["<canonical path>", ...], "content": { "<kind>": ["<sha256>", ...] },
//!   "folders": { "<canonical path>": { "rules": [["allow", "Read"], ...] } } }
//! ```
//!
//! Trusting a directory trusts everything under it, never anything above it. Paths are
//! compared after canonicalization, component by component and byte for byte: a queried
//! path is resolved (symlinks and `..`) before lookup, and stored entries are matched as
//! written, never re-resolved, so a symlink swapped in later cannot carry trust to another
//! directory. On a case-insensitive volume (the macOS default) canonicalizing returns the
//! on-disk case, so a differently-cased spelling of a trusted directory is trusted; on a
//! case-sensitive volume it names a different directory and is not.
//!
//! Writers hold `trust.lock` across the read and atomic replacement. Readers take no lock.
//! The file is written atomically with mode 0600, under a directory created with mode
//! 0700. A file that cannot be read or does not parse, that lists `/`, the home directory
//! or an ancestor of it, that others can write or that sits in a directory others can
//! write, or that the current user does not own along with its directory, is an error
//! from `load`, never an empty or partial store, so it cannot fail open.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::Rule;
use crate::settings::{REPO_ALLOWED_MODES, TrustState};

const TRUST_FILE: &str = "trust.json";
const LOCK_WAIT: Duration = Duration::from_secs(5);

const MAX_RULES: usize = 200;
const MAX_RULE_BYTES: usize = 16 * 1024;

/// Errors from the trust store.
#[derive(Debug)]
pub enum TrustError {
    /// `path` could not be read, resolved or written.
    Io { path: PathBuf, source: io::Error },
    /// `trust.json` does not parse or holds an invalid entry. It is left as it is.
    Corrupt { path: PathBuf, reason: String },
    /// `trust.json` or its directory (`path`) is writable by group or others, or is not
    /// owned by the current user, so someone else could have added trust.
    Insecure { path: PathBuf, reason: String },
    /// A content hash that is not 64 lowercase hex digits.
    InvalidHash(String),
    /// `dir` is `/`, the home directory or an ancestor of it. Trusting it would trust
    /// every repo cloned below, including through a stray `~/.git`.
    TooBroad { dir: PathBuf },
    /// The accepted set exceeds the rule count or total allow text limit.
    TooManyRules { dir: PathBuf, count: usize },
    /// Another writer held the lock for the whole wait.
    Busy { path: PathBuf, waited: Duration },
    /// `trust.lock` (`path`) is not the current user's, or others can open it, so anyone
    /// could hold it and stop every write. Nothing was written.
    InsecureLock { path: PathBuf, reason: String },
    /// `dir` was given as a resolved path and no longer resolves to itself: a link or
    /// another directory has taken its place. Nothing was written.
    Moved { dir: PathBuf },
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Corrupt { path, reason } => write!(
                f,
                "{} is corrupt, so nothing is trusted: {reason}",
                path.display()
            ),
            Self::Insecure { path, reason } => {
                write!(f, "{} {reason}, so nothing is trusted", path.display())
            }
            Self::InvalidHash(h) => write!(f, "{h:?} is not a lowercase hex SHA-256"),
            Self::TooManyRules { dir, count } => write!(
                f,
                "{} has more rules than Fusor remembers ({count} rules, limit {MAX_RULES} and 16 KiB of rule text)",
                dir.display()
            ),
            Self::Busy { path, waited } => write!(
                f,
                "{}; if none is running, remove {}",
                busy_message(path, *waited),
                path.display()
            ),
            Self::InsecureLock { path, reason } => write!(
                f,
                "{p} {reason}, so nothing was written. Make it yours alone (`chmod 600 {p}`), \
                 or remove it if no fusor is running.",
                p = path.display()
            ),
            Self::Moved { dir } => write!(
                f,
                "{} is no longer the folder it was, so it was not remembered",
                dir.display()
            ),
            Self::TooBroad { dir } => write!(
                f,
                "refusing to trust {}: it is the root, the home directory or above it, \
                 which would trust every repo below",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for TrustError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> TrustError + '_ {
    move |source| TrustError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Kinds of repo-supplied content trusted by hash rather than by directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Hook,
    McpServer,
    Gate,
    SetupCommand,
    Profile,
    SkillCommand,
}

impl ContentKind {
    /// The key under `content` in `trust.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::McpServer => "mcp_server",
            Self::Gate => "gate",
            Self::SetupCommand => "setup_command",
            Self::Profile => "profile",
            Self::SkillCommand => "skill_command",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FolderRecord {
    pub rules: BTreeSet<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Tree,
    Folder { rules: BTreeSet<Rule> },
    None,
}

impl Lookup {
    /// A tree grant needs no comparison.
    pub fn is_tree(&self) -> bool {
        matches!(self, Self::Tree)
    }

    /// Only a single-folder record carries rules, possibly an empty set.
    pub fn rules(&self) -> Option<&BTreeSet<Rule>> {
        match self {
            Self::Folder { rules } => Some(rules),
            _ => None,
        }
    }
}

/// One stored path, including paths that no longer exist.
pub struct Entry {
    pub path: PathBuf,
    pub trust: Lookup,
}

/// A Fusor home that someone else could change: see [`TrustStore::open_home`].
#[derive(Debug, PartialEq, Eq)]
pub struct OpenHome {
    /// The permission bits.
    pub mode: u32,
    /// Whether group or others can write it.
    pub writable: bool,
    /// Its owner, when that is not the current user.
    pub owner: Option<u32>,
}

/// What the locked read found and what still covers the folder.
pub struct Forgotten {
    pub removed: bool,
    pub parent: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
struct Contents {
    dirs: Vec<PathBuf>,
    /// Keyed by kind name, so kinds a newer Fusor wrote survive a rewrite.
    content: BTreeMap<String, BTreeSet<String>>,
    folders: BTreeMap<PathBuf, FolderRecord>,
}

/// The persisted trust, loaded from and written back to `trust.json`.
#[derive(Debug, Clone)]
pub struct TrustStore {
    file: PathBuf,
    /// `ConfigPaths::home`, canonicalized when it resolves.
    home: PathBuf,
    contents: Contents,
    lock_wait: Duration,
}

impl TrustStore {
    /// Loads `trust.json` from `fusor_dir`. `home` is `ConfigPaths::home`: a stored entry
    /// that is `/`, `home` or an ancestor of it makes the file invalid. A missing file
    /// trusts nothing. On any error the caller must treat every directory as untrusted
    /// (`TrustView::run_grant_only` still serves `--trust`); the file is left untouched.
    pub fn load(fusor_dir: &Path, home: &Path) -> Result<Self, TrustError> {
        let file = fusor_dir.join(TRUST_FILE);
        let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        let euid = rustix::process::geteuid().as_raw();
        let contents = read_file(&file, &home, euid)?.unwrap_or_default();
        Ok(Self {
            file,
            home,
            contents,
            lock_wait: LOCK_WAIT,
        })
    }

    /// What lets someone else change `fusor_dir`, if anything does: the mode bits for
    /// group or others, or another owner. ACLs are not read. A launch is not stopped for
    /// it while the directory holds no trust file, since settings are read from it all the
    /// same; the caller warns. A directory that is missing or cannot be read gives `None`.
    pub fn open_home(fusor_dir: &Path) -> Option<OpenHome> {
        open_home_as(fusor_dir, rustix::process::geteuid().as_raw())
    }

    /// Whether `dir` is trusted: its canonical path is a listed directory or lies under
    /// one. Callers must pass `ConfigPaths::project_root`, not the working directory,
    /// because settings and instructions are read from the project root, which can be an
    /// ancestor of the working directory. A path that cannot be resolved is untrusted.
    pub fn state_for(&self, dir: &Path) -> TrustState {
        state_for(self.contents.dirs.iter().map(PathBuf::as_path), dir)
    }

    /// Trusts `dir` and its descendants, and writes `trust.json` before returning. Entries
    /// another process added since `load` are kept. On error nothing changes.
    ///
    /// Refuses (`TooBroad`) `/`, the home directory given to `load` and every ancestor of
    /// it.
    pub fn trust_dir(&mut self, dir: &Path) -> Result<(), TrustError> {
        let canonical = self.directory(dir)?;
        self.update(|next| {
            if !next.dirs.contains(&canonical) {
                next.dirs.push(canonical);
            }
            ((), true)
        })
    }

    fn directory(&self, dir: &Path) -> Result<PathBuf, TrustError> {
        self.resolved(fs::canonicalize(dir).map_err(io_err(dir))?)
    }

    /// `dir` as the caller resolved it earlier, and only while it still resolves to
    /// itself. A path that has since become a link, or holds one, is `Moved`: it is
    /// never followed to the directory it leads to now.
    fn unmoved(&self, dir: &Path) -> Result<PathBuf, TrustError> {
        if fs::canonicalize(dir).map_err(io_err(dir))? != dir {
            return Err(TrustError::Moved {
                dir: dir.to_path_buf(),
            });
        }
        self.resolved(dir.to_path_buf())
    }

    fn resolved(&self, canonical: PathBuf) -> Result<PathBuf, TrustError> {
        if too_broad(&canonical, &self.home) {
            return Err(TrustError::TooBroad { dir: canonical });
        }
        if !canonical.is_dir() {
            return Err(TrustError::Io {
                path: canonical,
                source: io::Error::from(io::ErrorKind::NotADirectory),
            });
        }
        if canonical.to_str().is_none() {
            return Err(TrustError::Io {
                path: canonical,
                source: io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
            });
        }
        Ok(canonical)
    }

    /// Resolve only the query. A saved tree grant always takes precedence.
    pub fn lookup(&self, folder: &Path) -> Lookup {
        match fs::canonicalize(folder) {
            Ok(path) => self.lookup_resolved(&path),
            Err(_) => Lookup::None,
        }
    }

    fn lookup_resolved(&self, folder: &Path) -> Lookup {
        if self.contents.dirs.iter().any(|d| folder.starts_with(d)) {
            Lookup::Tree
        } else if let Some(record) = self.contents.folders.get(folder) {
            Lookup::Folder {
                rules: record.rules.clone(),
            }
        } else {
            Lookup::None
        }
    }

    /// List stored paths once each, without resolving them again.
    pub fn entries(&self) -> Vec<Entry> {
        self.contents
            .dirs
            .iter()
            .chain(self.contents.folders.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|path| Entry {
                path: path.clone(),
                trust: self.lookup_resolved(path),
            })
            .collect()
    }

    /// Replace one folder's record with the rules accepted for that folder alone.
    /// `folder` is resolved here. An answer to a question uses `remember_resolved`.
    pub fn remember(&mut self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), TrustError> {
        let dir = self.directory(folder)?;
        self.record(dir, rules, false).map(|_| ())
    }

    /// `remember` for a path the caller resolved before it asked: the record's key is
    /// `folder` exactly. If `folder` no longer resolves to itself the answer is `Moved`
    /// and nothing is written, so what was on screen is the only path ever recorded.
    pub fn remember_resolved(
        &mut self,
        folder: &Path,
        rules: &BTreeSet<Rule>,
    ) -> Result<(), TrustError> {
        let dir = self.unmoved(folder)?;
        self.record(dir, rules, false).map(|_| ())
    }

    /// `remember_resolved`, but only over a record the file still holds under the lock.
    /// `false` when there is none, and then nothing is written: a folder forgotten
    /// while a question about its new rules was up stays forgotten.
    pub fn replace_resolved(
        &mut self,
        folder: &Path,
        rules: &BTreeSet<Rule>,
    ) -> Result<bool, TrustError> {
        let dir = self.unmoved(folder)?;
        self.record(dir, rules, true)
    }

    /// Whether the record was written. `replace` writes only over an existing record.
    fn record(
        &mut self,
        dir: PathBuf,
        rules: &BTreeSet<Rule>,
        replace: bool,
    ) -> Result<bool, TrustError> {
        if record_limit(rules).is_some() {
            return Err(TrustError::TooManyRules {
                dir,
                count: rules.len(),
            });
        }
        validate_mode(rules).map_err(|reason| TrustError::Io {
            path: dir.clone(),
            source: io::Error::new(io::ErrorKind::InvalidInput, reason),
        })?;
        let record = FolderRecord {
            rules: rules.clone(),
        };
        self.update(|next| {
            if replace && !next.folders.contains_key(&dir) {
                return (false, false);
            }
            next.folders.insert(dir, record);
            (true, true)
        })
    }

    /// Remove both grants at this exact project root. The caller supplies the stored
    /// path as written when the project has gone away.
    pub fn forget(&mut self, folder: &Path) -> Result<Forgotten, TrustError> {
        self.update(|next| {
            let before = next.dirs.len();
            next.dirs.retain(|d| d != folder);
            let removed = next.folders.remove(folder).is_some() || next.dirs.len() != before;
            let parent = next
                .dirs
                .iter()
                .filter(|d| folder.starts_with(d))
                .max_by_key(|d| d.components().count())
                .cloned();
            (Forgotten { removed, parent }, removed)
        })
    }

    /// Intersect the record still on disk with the rules seen at this project root.
    pub fn narrow(&mut self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), TrustError> {
        self.update(|next| {
            let Some(record) = next.folders.get_mut(folder) else {
                return ((), false);
            };
            let before = record.rules.len();
            record.rules.retain(|rule| rules.contains(rule));
            ((), record.rules.len() != before)
        })
    }

    /// The persisted trust alone.
    pub fn view(&self) -> TrustView {
        TrustView {
            dirs: self.contents.dirs.clone(),
            run_grant: None,
        }
    }

    /// The persisted trust plus `dir` and its descendants, for this run only (`--trust`).
    /// Writes nothing. If `dir` cannot be resolved, nothing is granted.
    pub fn with_run_grant(&self, dir: &Path) -> TrustView {
        TrustView {
            dirs: self.contents.dirs.clone(),
            run_grant: fs::canonicalize(dir).ok(),
        }
    }

    /// Whether content of `kind` with this SHA-256 (lowercase hex) has been trusted.
    pub fn is_content_trusted(&self, kind: ContentKind, sha256: &str) -> bool {
        self.contents
            .content
            .get(kind.as_str())
            .is_some_and(|hashes| hashes.contains(sha256))
    }

    /// Trusts content of `kind` with this SHA-256 (lowercase hex), and writes `trust.json`
    /// before returning. On error nothing changes.
    pub fn trust_content(&mut self, kind: ContentKind, sha256: &str) -> Result<(), TrustError> {
        if !is_sha256(sha256) {
            return Err(TrustError::InvalidHash(sha256.to_string()));
        }
        self.update(|next| {
            next.content
                .entry(kind.as_str().to_string())
                .or_default()
                .insert(sha256.to_string());
            ((), true)
        })
    }

    #[cfg(feature = "test-util")]
    pub fn set_lock_wait(&mut self, wait: Duration) {
        self.lock_wait = wait;
    }

    /// Apply one change to the locked read. The closure returns its answer and whether
    /// to write. Even a no-op forget or narrow adopts the current file.
    fn update<T>(
        &mut self,
        change: impl FnOnce(&mut Contents) -> (T, bool),
    ) -> Result<T, TrustError> {
        let dir = self.file.parent().expect("trust.json has a parent");
        let euid = rustix::process::geteuid().as_raw();
        let lock = lock_within(dir, self.lock_wait, euid)?;
        let mut next = read_file(&self.file, &self.home, euid)?.unwrap_or_default();
        let (answer, write) = change(&mut next);
        if write {
            // The mode may have changed while we waited, even on the first write.
            check_directory(dir, euid)?;
            self.save(&next)?;
        }
        drop(lock);
        self.contents = next;
        Ok(answer)
    }

    fn save(&self, next: &Contents) -> Result<(), TrustError> {
        let mut doc = json!({ "dirs": next.dirs, "content": next.content });
        for (path, record) in &next.folders {
            let rules: Vec<_> = record
                .rules
                .iter()
                .map(|r| match r {
                    Rule::Allow(s) => ["allow", s.as_str()],
                    Rule::Mode(m) => ["mode", *m],
                })
                .collect();
            let key = path.to_str().expect("checked UTF-8");
            doc["folders"][key] = json!({"rules": rules});
        }
        let mut bytes = serde_json::to_vec_pretty(&doc).expect("JSON values serialize");
        bytes.push(b'\n');
        write_atomic(&self.file, &bytes).map_err(io_err(&self.file))
    }
}

/// Persisted trust, optionally plus a one-run grant, as handed to the loaders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustView {
    dirs: Vec<PathBuf>,
    run_grant: Option<PathBuf>,
}

impl TrustView {
    /// Trust for `dir` and its descendants for this run only, without reading
    /// `trust.json`, so `--trust` works even when that file is broken. If `dir` cannot be
    /// resolved, nothing is granted.
    pub fn run_grant_only(dir: &Path) -> Self {
        Self {
            dirs: Vec::new(),
            run_grant: fs::canonicalize(dir).ok(),
        }
    }

    /// Trust for `dir` and its descendants for this run only, where the caller resolved
    /// `dir` earlier and asked about that path. It is taken as given and never resolved
    /// again, so a link put in its place since then carries the grant nowhere.
    pub fn resolved_grant(dir: &Path) -> Self {
        Self {
            dirs: Vec::new(),
            run_grant: Some(dir.to_path_buf()),
        }
    }

    /// Whether `dir` is trusted by a persisted directory or the run grant, with the same
    /// rule and the same requirement as `TrustStore::state_for`: pass the project root.
    pub fn state_for(&self, dir: &Path) -> TrustState {
        state_for(
            self.dirs
                .iter()
                .chain(&self.run_grant)
                .map(PathBuf::as_path),
            dir,
        )
    }

    /// `state_for` as a function, for `load_launch_instructions`.
    pub fn as_fn(&self) -> impl Fn(&Path) -> TrustState + '_ {
        move |dir| self.state_for(dir)
    }
}

fn state_for<'a>(mut trusted: impl Iterator<Item = &'a Path>, dir: &Path) -> TrustState {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return TrustState::Untrusted;
    };
    if trusted.any(|t| canonical.starts_with(t)) {
        TrustState::Trusted
    } else {
        TrustState::Untrusted
    }
}

/// Whether trusting `dir` would trust `/`, `home` or an ancestor of `home`: the rule
/// [`TrustStore::trust_dir`] applies. Pass both canonical, as `trust_dir` does; the
/// comparison is by component and does not resolve anything.
pub fn too_broad(dir: &Path, home: &Path) -> bool {
    dir.parent().is_none() || home.starts_with(dir)
}

struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A forked child may still hold a duplicate descriptor.
        let _ = self.0.unlock();
    }
}

fn open_home_as(dir: &Path, euid: u32) -> Option<OpenHome> {
    let meta = fs::metadata(dir).ok()?;
    let found = OpenHome {
        mode: meta.mode() & 0o777,
        writable: meta.mode() & 0o022 != 0,
        owner: (meta.uid() != euid).then(|| meta.uid()),
    };
    (found.writable || found.owner.is_some()).then_some(found)
}

/// An existing lock file is used only when it is `euid`'s and no one else can open it:
/// whoever can open it can hold the lock, and every write would then give up.
fn check_lock(path: &Path, meta: &fs::Metadata, euid: u32) -> Result<(), TrustError> {
    let reason = if meta.uid() != euid {
        format!("is owned by uid {}, not the current uid {euid}", meta.uid())
    } else if meta.mode() & 0o077 != 0 {
        format!(
            "has mode {:o}, which others can read or write",
            meta.mode() & 0o777
        )
    } else {
        return Ok(());
    };
    Err(TrustError::InsecureLock {
        path: path.to_owned(),
        reason,
    })
}

fn lock_within(dir: &Path, wait: Duration, euid: u32) -> Result<Lock, TrustError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io_err(dir))?;
    check_directory(dir, euid)?;
    let path = dir.join("trust.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(&path)
        .map_err(io_err(&path))?;
    // On the handle, so it is the file that gets locked.
    check_lock(&path, &file.metadata().map_err(io_err(&path))?, euid)?;
    match try_within(wait, || file.try_lock()) {
        Ok(()) => Ok(Lock(file)),
        Err(TryLockError::Error(e)) => Err(io_err(&path)(e)),
        Err(TryLockError::WouldBlock) => Err(TrustError::Busy { path, waited: wait }),
    }
}

fn busy_message(path: &Path, waited: Duration) -> String {
    format!(
        "waited {} seconds for the lock on {}: another fusor may be writing, so try again",
        waited.as_secs_f64(),
        path.display()
    )
}

/// Hold a shared lock on the opened Fusor home while reading both settings files.
pub fn lock_settings_shared(dir: &File, path: &Path) -> io::Result<()> {
    settings_lock(path, || dir.try_lock_shared())
}

/// Hold the exclusive directory lock across both settings file replacements.
pub fn lock_settings_exclusive(dir: &File, path: &Path) -> io::Result<()> {
    settings_lock(path, || dir.try_lock())
}

fn settings_lock(path: &Path, attempt: impl Fn() -> Result<(), TryLockError>) -> io::Result<()> {
    try_within(LOCK_WAIT, attempt).map_err(|err| match err {
        TryLockError::Error(e) => e,
        // This handle names the directory itself. Never suggest removing it.
        TryLockError::WouldBlock => {
            io::Error::new(io::ErrorKind::TimedOut, busy_message(path, LOCK_WAIT))
        }
    })
}

fn try_within(
    wait: Duration,
    attempt: impl Fn() -> Result<(), TryLockError>,
) -> Result<(), TryLockError> {
    let start = Instant::now();
    loop {
        match attempt() {
            Err(TryLockError::WouldBlock) => {
                let remaining = wait.saturating_sub(start.elapsed());
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
                if start.elapsed() >= wait {
                    return Err(TryLockError::WouldBlock);
                }
            }
            result => return result,
        }
    }
}

fn check_mode(path: &Path, meta: &fs::Metadata) -> Result<(), TrustError> {
    if meta.mode() & 0o022 != 0 {
        return Err(TrustError::Insecure {
            path: path.to_owned(),
            reason: format!("has mode {:o}, which others can write", meta.mode() & 0o777),
        });
    }
    Ok(())
}

fn check_directory(dir: &Path, euid: u32) -> Result<(), TrustError> {
    let meta = fs::metadata(dir).map_err(io_err(dir))?;
    check_mode(dir, &meta)?;
    if let Some(reason) = owner_problem(meta.uid(), euid, euid) {
        return Err(TrustError::Insecure {
            path: dir.join(TRUST_FILE),
            reason,
        });
    }
    Ok(())
}

/// The file's own mode and owner, once its directory has passed [`check_directory`].
fn check_file(path: &Path, meta: &fs::Metadata, euid: u32) -> Result<(), TrustError> {
    check_mode(path, meta)?;
    if let Some(reason) = owner_problem(euid, meta.uid(), euid) {
        return Err(TrustError::Insecure {
            path: path.to_owned(),
            reason,
        });
    }
    Ok(())
}

/// A missing file grants nothing, even in a group-writable home. Check the directory
/// before opening any existing file, and independently before creating the lock.
fn read_file(path: &Path, home: &Path, euid: u32) -> Result<Option<Contents>, TrustError> {
    if !path.try_exists().map_err(io_err(path))? {
        return Ok(None);
    }
    check_directory(path.parent().expect("trust.json has a parent"), euid)?;
    let mut file = match File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path)(e)),
    };
    let meta = file.metadata().map_err(io_err(path))?;
    check_file(path, &meta, euid)?;
    if !meta.is_file() {
        return Err(io_err(path)(io::Error::other("not a regular file")));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io_err(path))?;
    parse(&bytes, home)
        .map(Some)
        .map_err(|reason| TrustError::Corrupt {
            path: path.to_path_buf(),
            reason,
        })
}

/// Why a set of rules does not fit one folder's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordLimit {
    /// More rules than a record holds. A mode counts as one.
    Rules { count: usize, limit: usize },
    /// More text than a record holds. Only the text of allow rules counts.
    Bytes { bytes: usize, limit: usize },
}

/// Whether `rules` fit one folder's record, and why not. The store refuses, and a
/// question does not offer to remember, exactly the sets this gives a reason for.
pub fn record_limit(rules: &BTreeSet<Rule>) -> Option<RecordLimit> {
    let count = rules.len();
    if count > MAX_RULES {
        return Some(RecordLimit::Rules {
            count,
            limit: MAX_RULES,
        });
    }
    let bytes = rules
        .iter()
        .map(|rule| match rule {
            Rule::Allow(text) => text.len(),
            Rule::Mode(_) => 0,
        })
        .sum();
    (bytes > MAX_RULE_BYTES).then_some(RecordLimit::Bytes {
        bytes,
        limit: MAX_RULE_BYTES,
    })
}

fn validate_mode(rules: &BTreeSet<Rule>) -> Result<(), &'static str> {
    let mut seen = false;
    for rule in rules {
        if let Rule::Mode(m) = rule {
            if seen || *m == "default" || !REPO_ALLOWED_MODES.contains(m) {
                return Err("invalid or conflicting folder mode");
            }
            seen = true;
        }
    }
    Ok(())
}

fn parse_record(record: &Value) -> Result<FolderRecord, &'static str> {
    let entries = record
        .get("rules")
        .and_then(Value::as_array)
        .ok_or("missing or invalid folder rules")?;
    let mut rules = BTreeSet::new();
    for entry in entries {
        let Some([kind, text]) = entry.as_array().map(Vec::as_slice) else {
            return Err("invalid folder rule");
        };
        let text = text.as_str().ok_or("invalid folder rule text")?;
        rules.insert(match kind.as_str() {
            Some("allow") => Rule::Allow(text.to_owned()),
            Some("mode") => Rule::Mode(
                REPO_ALLOWED_MODES
                    .iter()
                    .copied()
                    .find(|m| *m == text)
                    .ok_or("unknown folder mode")?,
            ),
            _ => return Err("unknown folder rule kind"),
        });
    }
    validate_mode(&rules)?;
    if record_limit(&rules).is_some() {
        return Err("folder rules exceed the storage limit");
    }
    Ok(FolderRecord { rules })
}

fn parse(bytes: &[u8], home: &Path) -> Result<Contents, String> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let doc = doc.as_object().ok_or("the top level is not an object")?;

    let stored_path = |kind: &str, path: &str| {
        let dir = PathBuf::from(path);
        let plain = dir
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        if !dir.is_absolute() || !plain {
            return Err(format!(
                "{kind} entry {path:?} is not an absolute, resolved path"
            ));
        }
        if too_broad(&dir, home) {
            return Err(format!(
                "{kind} entry {path:?} is the root, the home directory or above it"
            ));
        }
        Ok(dir)
    };
    let mut dirs = Vec::new();
    for entry in array(doc, "dirs")? {
        let path = entry
            .as_str()
            .ok_or_else(|| format!("dirs entry {entry} is not a string"))?;
        dirs.push(stored_path("dirs", path)?);
    }
    let mut folders = BTreeMap::new();
    if let Some(records) = doc.get("folders") {
        for (path, record) in records.as_object().ok_or("folders is not an object")? {
            // Two spellings of one path (`/a/b` and `/a/b/`) are one folder with two
            // records: neither is taken, since which one a person meant is not known.
            let folder = stored_path("folders", path)?;
            if folders.insert(folder, parse_record(record)?).is_some() {
                return Err(format!("folders entry {path:?} names a folder twice"));
            }
        }
    }

    let mut content = BTreeMap::new();
    let empty = Map::new();
    let kinds = match doc.get("content") {
        None => &empty,
        Some(v) => v.as_object().ok_or("content is not an object")?,
    };
    for kind in kinds.keys() {
        let mut hashes = BTreeSet::new();
        for hash in array(kinds, kind)? {
            match hash.as_str() {
                Some(h) if is_sha256(h) => hashes.insert(h.to_string()),
                _ => return Err(format!("content.{kind} entry {hash} is not a SHA-256")),
            };
        }
        content.insert(kind.clone(), hashes);
    }
    Ok(Contents {
        dirs,
        content,
        folders,
    })
}

/// The array at `key`, or an empty one when it is absent.
fn array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    match obj.get(key) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| format!("{key} is not an array")),
    }
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Writes `bytes` to `path` through a synced mode 0600 temporary file and a rename, so
/// readers see either the old file or the whole new one. Once the rename has succeeded
/// the write stands: a failure to sync the directory afterwards is logged, not returned.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().expect("trust.json has a parent");
    let (mut file, tmp) = loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{TRUST_FILE}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => break (file, tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if let Err(e) = File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!(dir = %dir.display(), error = %e, "trust.json written, but syncing its directory failed");
    }
    Ok(())
}

/// Why `trust.json` (owned by `file_uid`) in a directory owned by `dir_uid` cannot be
/// trusted by a process running as `euid`, if it cannot. Both must be the process's own:
/// anyone who could create the directory could otherwise plant a private-looking file.
fn owner_problem(dir_uid: u32, file_uid: u32, euid: u32) -> Option<String> {
    if dir_uid != euid {
        Some(format!(
            "is in a directory owned by uid {dir_uid}, not the current uid {euid}"
        ))
    } else if file_uid != euid {
        Some(format!(
            "is owned by uid {file_uid}, not the current uid {euid}"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::{TrustError, check_directory, check_file, check_lock, open_home_as, owner_problem};

    /// A private Fusor home holding a private `trust.json` and `trust.lock`, and the uid
    /// that owns them.
    fn private_home() -> (tempfile::TempDir, std::path::PathBuf, u32) {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".fusor");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["trust.json", "trust.lock"] {
            std::fs::write(dir.join(name), "{}").unwrap();
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let uid = std::fs::metadata(&dir).unwrap().uid();
        (home, dir, uid)
    }

    #[test]
    fn a_directory_a_file_or_a_lock_owned_by_someone_else_is_refused() {
        let (home, dir, uid) = private_home();
        let (file, lock) = (dir.join("trust.json"), dir.join("trust.lock"));
        let other = uid + 1;
        let meta = |p: &std::path::Path| std::fs::metadata(p).unwrap();

        check_directory(&dir, uid).unwrap();
        let err = check_directory(&dir, other).unwrap_err();
        assert!(matches!(&err, TrustError::Insecure { reason, .. }
            if *reason == format!("is in a directory owned by uid {uid}, not the current uid {other}")));

        check_file(&file, &meta(&file), uid).unwrap();
        let err = check_file(&file, &meta(&file), other).unwrap_err();
        assert!(matches!(&err, TrustError::Insecure { path, reason }
            if *path == file && *reason == format!("is owned by uid {uid}, not the current uid {other}")));

        check_lock(&lock, &meta(&lock), uid).unwrap();
        let err = check_lock(&lock, &meta(&lock), other).unwrap_err();
        assert!(matches!(&err, TrustError::InsecureLock { path, reason }
            if *path == lock && *reason == format!("is owned by uid {uid}, not the current uid {other}")));

        // Every read and every write makes these checks with the uid it is given.
        assert!(matches!(
            super::read_file(&file, home.path(), other),
            Err(TrustError::Insecure { .. })
        ));
        assert!(super::read_file(&file, home.path(), uid).unwrap().is_some());
        let wait = std::time::Duration::from_millis(10);
        assert!(matches!(
            super::lock_within(&dir, wait, other),
            Err(TrustError::Insecure { .. })
        ));
        assert!(super::lock_within(&dir, wait, uid).is_ok());
    }

    #[test]
    fn a_home_others_can_write_or_that_someone_else_owns_is_open() {
        let (_home, dir, uid) = private_home();
        assert_eq!(open_home_as(&dir, uid), None);
        assert_eq!(open_home_as(&dir.join("missing"), uid), None);
        let open = open_home_as(&dir, uid + 1).unwrap();
        assert_eq!(
            (open.mode, open.writable, open.owner),
            (0o700, false, Some(uid))
        );
        for (mode, writable) in [(0o755, false), (0o750, false), (0o770, true), (0o702, true)] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            let open = open_home_as(&dir, uid);
            assert_eq!(open.is_some(), writable, "{mode:o}");
            if let Some(open) = open {
                assert_eq!((open.mode, open.writable, open.owner), (mode, true, None));
            }
        }
    }

    #[test]
    fn the_first_save_rechecks_the_directory_under_the_lock() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".fusor");
        let mut store = super::TrustStore::load(&dir, home.path()).unwrap();
        let result = store.update(|_| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
            ((), true)
        });
        assert!(matches!(result, Err(super::TrustError::Insecure { .. })));
        assert!(!dir.join("trust.json").exists());
    }

    #[test]
    fn the_file_and_its_directory_must_be_owned_by_the_current_user() {
        assert_eq!(owner_problem(501, 501, 501), None);
        // Another user owns both: they could have planted the home and the file.
        assert!(owner_problem(502, 502, 501).is_some());
        assert!(owner_problem(501, 502, 501).is_some());
        assert!(owner_problem(502, 501, 501).is_some());
        // Root gets no exemption.
        assert!(owner_problem(501, 501, 0).is_some());
    }
}
