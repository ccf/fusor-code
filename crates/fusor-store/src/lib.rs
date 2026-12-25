//! The append-only session store under the Fusor home directory.
//!
//! Layout under `root` (`~/.fusor`, or `FUSOR_HOME`):
//!
//! ```text
//! store.json                       {"schema": N}
//! skill-usage/<project hash>.json  recent skill names for listing priority
//! skill-usage/<project hash>.lock  serializes updates from concurrent leads
//! sessions/<id>/meta.json          SessionMeta
//! sessions/<id>/live.lock          advisory lock held while the session runs
//! sessions/<id>/log.jsonl          one LogRecord per line
//! sessions/<id>/journal.jsonl      one JournalRecord per line
//! sessions/<id>/blobs/<sha256>     content-addressed blobs
//! sessions/<id>/spill/<uuid>       spill files for captured tool output
//! sessions/<id>/spill/scout-index-* temporary Git indexes for live scouts
//! ```
//!
//! Directories are created with mode 0700 and files with mode 0600.

mod blob;
mod gc;
mod journal;
mod jsonl;
mod log;
mod schema;
mod skill_usage;

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard};

use fusor_protocol::{CacheIntent, CacheTier, SessionMeta};
use uuid::Uuid;

pub use gc::GcReport;
pub use journal::JournalRecord;
pub use log::LogRecord;
pub use schema::{Migration, SCHEMA_VERSION, migrate};

/// Directory names reserved for the private index of one scout command.
pub const SCOUT_INDEX_PREFIX: &str = "scout-index-";

/// A session's id: a v7 UUID, so ids sort by creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(Uuid);

impl SessionId {
    fn new() -> Self {
        SessionId(Uuid::now_v7())
    }

    /// The last 12 hex characters of the id: its low 48 bits, which are random bits and the
    /// low bits of the per-millisecond counter, so they differ even within a millisecond
    /// (Ruling 75). Landing addresses and temp names use it.
    pub fn tag(&self) -> String {
        let simple = self.0.simple().to_string();
        simple[simple.len() - 12..].to_owned()
    }

    /// Parses a directory name, accepting only the canonical form the store writes.
    fn from_dir_name(name: &str) -> Option<Self> {
        name.parse::<SessionId>()
            .ok()
            .filter(|id| id.to_string() == name)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(SessionId)
    }
}

/// Errors from the session store.
#[derive(Debug)]
pub enum StoreError {
    /// The store, or a log record, was written by a newer Fusor.
    NewerSchema {
        found: u32,
        supported: u32,
    },
    Io(io::Error),
    /// Stored data that does not parse or does not match its address.
    Corrupt(String),
    /// The session's live lock is held: another process, or this one, has it open.
    OpenElsewhere(SessionId),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NewerSchema { found, supported } => write!(
                f,
                "session store schema {found} is newer than the supported schema {supported}"
            ),
            StoreError::Io(e) => write!(f, "session store I/O error: {e}"),
            StoreError::Corrupt(msg) => write!(f, "session store is corrupt: {msg}"),
            StoreError::OpenElsewhere(id) => write!(f, "session {id} is open elsewhere"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// The advisory lock on `sessions/<id>/live.lock`, held while the session runs.
/// Dropping it releases the lock with an explicit `flock(LOCK_UN)`, so a descriptor duplicated
/// from it (as a forked child inherits one) does not keep the session locked (Ruling 88).
///
/// Every write to a session takes its `LiveLock`, so nothing can write to a session that gc
/// may remove: gc removes only sessions whose lock it can take itself. Reads take the id.
///
/// ```compile_fail
/// # use fusor_store::SessionStore;
/// # use fusor_protocol::{LogEvent, SessionMeta, SessionOutcome};
/// # fn f(store: &SessionStore, meta: &SessionMeta, ev: &LogEvent) {
/// let (id, _lock) = store.create_session(meta).unwrap();
/// store.append(&id, ev).unwrap(); // a bare id cannot write
/// # }
/// ```
///
/// ```no_run
/// # use fusor_store::SessionStore;
/// # use fusor_protocol::{LogEvent, SessionMeta, SessionOutcome};
/// # fn f(store: &SessionStore, meta: &SessionMeta, ev: &LogEvent) {
/// let (id, lock) = store.create_session(meta).unwrap();
/// store.append(&lock, ev).unwrap();
/// store.read_log(&id).unwrap();
/// # }
/// ```
///
/// A lock records its session directory, and a store refuses a lock taken under another root.
#[derive(Debug)]
pub struct LiveLock {
    id: SessionId,
    dir: PathBuf,
    file: File,
}

impl LiveLock {
    /// The session this lock is held on.
    pub fn id(&self) -> &SessionId {
        &self.id
    }

    /// The lock's descriptor, for tests that duplicate it.
    #[cfg(any(test, feature = "test-util"))]
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.file)
    }
}

impl Drop for LiveLock {
    fn drop(&mut self) {
        // The flock belongs to the open file description, which any duplicate of the
        // descriptor shares; closing ours alone would not release it.
        let _ = self.file.unlock();
    }
}

/// The session store rooted at the Fusor home directory.
#[derive(Debug)]
pub struct SessionStore {
    root: PathBuf,
    /// Open logs, keyed by session, with the next seq and the end of the last good record.
    logs: Mutex<HashMap<SessionId, jsonl::Writer<LogRecord>>>,
    /// Open journals, kept the same way.
    journals: Mutex<HashMap<SessionId, jsonl::Writer<JournalRecord>>>,
}

/// Read existing session metadata and journals without creating files, repairing
/// permissions or migrating the store. No writable store handle escapes.
pub struct SessionHistory(SessionStore);

impl SessionHistory {
    pub fn read(root: &Path) -> Result<Self, StoreError> {
        schema::check(root, SCHEMA_VERSION)?;
        Ok(Self(SessionStore::at(root)))
    }

    pub fn sessions(&self) -> Result<SessionList, StoreError> {
        self.0.sessions()
    }

    pub fn read_journal(&self, id: &SessionId) -> Result<Vec<JournalRecord>, StoreError> {
        self.0.read_journal(id)
    }
}

impl SessionStore {
    /// Opens the store at `root`, creating it if needed and migrating it forward.
    ///
    /// A store with a newer schema is refused before anything on disk changes. `sessions/` is
    /// always made mode 0700; `root` is made 0700 only if this call creates it.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let found = schema::check(root, SCHEMA_VERSION)?;
        if !root.try_exists()? {
            create_private_dir_all(root)?;
            fs::set_permissions(root, Permissions::from_mode(0o700))?;
        }
        let sessions = root.join("sessions");
        create_private_dir(&sessions)?;
        fs::set_permissions(&sessions, Permissions::from_mode(0o700))?;
        schema::init(root, found)?;
        Ok(Self::at(root))
    }

    fn at(root: &Path) -> Self {
        SessionStore {
            root: root.to_path_buf(),
            logs: Mutex::new(HashMap::new()),
            journals: Mutex::new(HashMap::new()),
        }
    }

    /// Creates a session directory, writes its `meta.json` and takes its live lock.
    ///
    /// A child session (`meta.parent` set) is refused: it is made by `create_child_session`.
    pub fn create_session(&self, meta: &SessionMeta) -> Result<(SessionId, LiveLock), StoreError> {
        if let Some(parent) = &meta.parent {
            return Err(StoreError::Corrupt(format!(
                "a child session of {} must be created with its parent's lock",
                parent.session
            )));
        }
        self.create(meta)
    }

    /// Creates a child session (a sidekick attempt) of the session whose lock is `parent`.
    ///
    /// The parent's held lock is what keeps gc from removing the parent: gc removes a session
    /// only while holding its lock, and before removing it looks again, under that lock, for
    /// children created since its scan. So this never waits on gc. `parent` must be a lock
    /// from this store on the session `meta.parent` names.
    pub fn create_child_session(
        &self,
        parent: &LiveLock,
        meta: &SessionMeta,
    ) -> Result<(SessionId, LiveLock), StoreError> {
        self.check_lock(parent)?;
        match &meta.parent {
            Some(p) if p.session == parent.id.to_string() => {}
            Some(p) => {
                return Err(StoreError::Corrupt(format!(
                    "child meta names parent {}, but the lock is on session {}",
                    p.session, parent.id
                )));
            }
            None => {
                return Err(StoreError::Corrupt(format!(
                    "a child session of {} needs a meta that names its parent",
                    parent.id
                )));
            }
        }
        self.create(meta)
    }

    fn create(&self, meta: &SessionMeta) -> Result<(SessionId, LiveLock), StoreError> {
        self.create_with(meta, |_| {})
    }

    /// `create`, running `after_open` with the new lock file's path before it is locked, so
    /// tests can take it first.
    fn create_with(
        &self,
        meta: &SessionMeta,
        after_open: impl FnOnce(&Path),
    ) -> Result<(SessionId, LiveLock), StoreError> {
        let id = SessionId::new();
        let dir = self.session_dir(&id);
        create_private_dir(&dir)?;
        // Lock before anything else so gc never sees the session unlocked.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("live.lock"))?;
        after_open(&dir.join("live.lock"));
        // Never wait: the file is brand new, so a holder is gc probing it, and a creator must
        // not stall behind gc.
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(StoreError::Io(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("the new session {id}'s lock was taken before its creator took it"),
                )));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        write_meta(&dir, meta)?;
        create_private_dir(&dir.join("blobs"))?;
        create_private_dir(&dir.join("spill"))?;
        fsync_dir(&dir)?;
        fsync_dir(&self.root.join("sessions"))?;
        Ok((id, LiveLock { id, dir, file }))
    }

    /// Probe the writer lock without entering recovery or discarding private
    /// indexes. Concurrent readers can probe together. An old session without
    /// a lock file cannot have a live writer.
    pub fn is_live(&self, id: &SessionId) -> Result<bool, StoreError> {
        let file = match File::open(self.session_dir(id).join("live.lock")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match file.try_lock_shared() {
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
            Ok(()) => {
                file.unlock()?;
                Ok(false)
            }
        }
    }

    /// Takes the live lock of an existing session, to write to it again. `None` when another
    /// holder has it. Once locked, discard index copies a crash left behind.
    ///
    /// gc removes a session while holding its lock, so once the lock is taken this checks
    /// that the lock file is still the one in the session directory; a session removed
    /// meanwhile is `Corrupt`, as is one with no lock file.
    pub fn lock_session(&self, id: &SessionId) -> Result<Option<LiveLock>, StoreError> {
        self.lock_session_with(id, || {})
    }

    /// `lock_session`, running `between` after the lock file is opened and before it is
    /// locked, so tests can race it.
    fn lock_session_with(
        &self,
        id: &SessionId,
        between: impl FnOnce(),
    ) -> Result<Option<LiveLock>, StoreError> {
        let dir = self.session_dir(id);
        let path = dir.join("live.lock");
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::Corrupt(format!(
                    "session {id} has no lock file at {}",
                    path.display()
                )));
            }
            Err(e) => return Err(e.into()),
        };
        between();
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let held = file.metadata()?;
        match fs::metadata(&path) {
            Ok(m) if m.dev() == held.dev() && m.ino() == held.ino() => {}
            Ok(_) => {
                return Err(StoreError::Corrupt(format!(
                    "session {id} was replaced while it was being locked"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::Corrupt(format!(
                    "session {id} was removed while it was being locked"
                )));
            }
            Err(e) => return Err(e.into()),
        }
        let lock = LiveLock { id: *id, dir, file };
        gc::discard_scout_indexes(&lock.dir)?;
        Ok(Some(lock))
    }

    /// Resume opens the lead, but a scout's private index belongs to its child
    /// session. Check these only on resume, not on every lead lock acquisition.
    pub fn discard_child_scout_indexes(&self, lead: &LiveLock) -> Result<(), StoreError> {
        self.check_lock(lead)?;
        for child in self.children(lead.id())?.ids {
            if !gc::scout_indexes(&self.session_dir(&child))?.is_empty() {
                // A live child keeps its index. The lead lock prevents gc from
                // removing this child between the scan and taking its lock.
                drop(self.lock_session(&child)?);
            }
        }
        Ok(())
    }

    /// Every session with a `meta.json`, in id (creation) order, and the entries whose meta
    /// could not be read. Names in `sessions/` that are not canonical session ids, and
    /// sessions still being created (no `meta.json` yet), are skipped.
    pub fn sessions(&self) -> Result<SessionList, StoreError> {
        let mut list = SessionList::default();
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(id) = SessionId::from_dir_name(&name) else {
                continue;
            };
            match read_meta(&entry.path()) {
                Ok(Some(meta)) => list.sessions.push((id, meta)),
                Ok(None) if self.log_path(&id).is_file() => list.orphan_logs.push(id),
                Ok(None) => {}
                Err(e) => list.unreadable.push((name, e)),
            }
        }
        list.orphan_logs.sort();
        list.sessions.sort_by_key(|(id, _)| *id);
        list.unreadable.sort();
        Ok(list)
    }

    /// The child sessions (sidekick attempts) of `parent`, in id order, and the sessions whose
    /// meta could not be read, any of which may be a child too.
    pub fn children(&self, parent: &SessionId) -> Result<Children, StoreError> {
        let list = self.sessions()?;
        let parent = parent.to_string();
        let unreadable = list.unreadable_ids();
        Ok(Children {
            ids: list
                .sessions
                .into_iter()
                .filter(|(_, m)| m.parent.as_ref().is_some_and(|p| p.session == parent))
                .map(|(id, _)| id)
                .collect(),
            unreadable,
        })
    }

    /// The newest session with no parent: what "the latest session" means (Ruling 35).
    ///
    /// Unreadable sessions are skipped, unless one is newer than the lead found (or there is
    /// no lead): it may be the real latest lead, and silently resuming an older session is
    /// worse than failing, so that is `Corrupt`.
    pub fn latest_lead(&self) -> Result<Option<SessionId>, StoreError> {
        let list = self.sessions()?;
        let lead = list
            .sessions
            .iter()
            .rev()
            .find(|(_, m)| m.parent.is_none())
            .map(|(id, _)| *id);
        if let Some((name, err)) = list
            .unreadable
            .iter()
            .rev()
            .find(|(name, _)| SessionId::from_dir_name(name).is_some_and(|u| Some(u) > lead))
        {
            return Err(StoreError::Corrupt(format!(
                "session {name}, newer than any readable lead session, cannot be read: {err}"
            )));
        }
        Ok(lead)
    }

    /// The newest lead session started in the project at `root`: what `fusor --continue`
    /// reopens. Roots are compared in canonical form, so another spelling of the same folder
    /// matches. Unlike [`SessionStore::latest_lead`], a session whose meta cannot be read is
    /// skipped: its folder is unknown, so it may well be another project's.
    pub fn latest_lead_in(&self, root: &Path) -> Result<Option<SessionId>, StoreError> {
        let root = canonical(root);
        Ok(self
            .sessions()?
            .sessions
            .iter()
            .rev()
            .find(|(_, m)| m.parent.is_none() && canonical(&m.project_root) == root)
            .map(|(id, _)| *id))
    }

    /// The meta of session `id`.
    pub fn meta(&self, id: &SessionId) -> Result<SessionMeta, StoreError> {
        match read_meta(&self.session_dir(id)) {
            Ok(Some(m)) => Ok(m),
            Ok(None) => Err(StoreError::Corrupt(format!(
                "session {id} has no meta.json"
            ))),
            Err(e) => Err(StoreError::Corrupt(e)),
        }
    }

    /// Records a new session's final cache intent and tier before `SessionStarted`.
    pub fn set_initial_cache(
        &self,
        lock: &LiveLock,
        intent: CacheIntent,
        tier: CacheTier,
    ) -> Result<SessionMeta, StoreError> {
        self.check_lock(lock)?;
        let mut meta = self.meta(lock.id())?;
        meta.cache_intent = intent;
        meta.cache_tier = tier;
        write_meta(&lock.dir, &meta)?;
        Ok(meta)
    }

    fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.root.join("sessions").join(id.to_string())
    }

    /// Refuses a lock taken on a session directory outside this store's root.
    fn check_lock(&self, lock: &LiveLock) -> Result<(), StoreError> {
        let ours = self.session_dir(&lock.id);
        if lock.dir == ours || same_dir(&lock.dir, &ours) {
            return Ok(());
        }
        Err(StoreError::Corrupt(format!(
            "the lock on session {} was taken in {}, not in this store at {}",
            lock.id,
            lock.dir.display(),
            self.root.display()
        )))
    }

    fn logs(&self) -> MutexGuard<'_, HashMap<SessionId, jsonl::Writer<LogRecord>>> {
        // A panic mid-append leaves at worst a stale entry, which the length check catches.
        self.logs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn journals(&self) -> MutexGuard<'_, HashMap<SessionId, jsonl::Writer<JournalRecord>>> {
        self.journals.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// An `flock` that gc holds on a session's lock file. Like `LiveLock`, it unlocks explicitly
/// on drop, so a duplicated descriptor does not keep it held (Ruling 88).
#[derive(Debug)]
pub(crate) struct Flock(File);

impl Flock {
    #[cfg(test)]
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.0)
    }
}

impl Drop for Flock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The sessions `SessionStore::sessions` could read, and the ones it could not.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionList {
    /// In id (creation) order.
    pub sessions: Vec<(SessionId, SessionMeta)>,
    /// Entries whose meta could not be read, as (directory name, error message).
    pub unreadable: Vec<(String, String)>,
    /// A log exists but meta.json is gone. Keep these separate from both
    /// lists above so recovery and budget checks still see the same sessions.
    pub orphan_logs: Vec<SessionId>,
}

impl SessionList {
    pub fn unreadable_ids(&self) -> Vec<SessionId> {
        self.unreadable
            .iter()
            .filter_map(|(name, _)| SessionId::from_dir_name(name))
            .collect()
    }
}

/// A session's children, and the sessions whose meta could not be read, so a caller summing
/// over the children can say how many it could not check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Children {
    /// In id (creation) order.
    pub ids: Vec<SessionId>,
    pub unreadable: Vec<SessionId>,
}

/// `p` canonical, or as given when it cannot be resolved (a folder since removed).
fn canonical(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn write_meta(dir: &Path, meta: &SessionMeta) -> Result<(), StoreError> {
    let json = serde_json::to_vec_pretty(meta)
        .map_err(|e| StoreError::Corrupt(format!("serializing session meta: {e}")))?;
    write_atomic(&dir.join("meta.json"), &json)?;
    Ok(())
}

/// Reads a session directory's `meta.json`: `None` if it has none yet, an error message if it
/// cannot be read or parsed (a stray file named like a session included).
fn read_meta(dir: &Path) -> Result<Option<SessionMeta>, String> {
    let path = dir.join("meta.json");
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether two paths name the same existing directory, however they are spelled.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.is_dir() && a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Creates a directory with mode 0700. An existing directory is left as it is.
fn create_private_dir(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        r => r,
    }
}

/// Creates a directory and its missing parents, each with mode 0700.
fn create_private_dir_all(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Creates a new, uniquely named mode 0600 file in `dir`.
fn create_temp_file(dir: &Path, prefix: &str) -> io::Result<(File, PathBuf)> {
    let path = dir.join(format!("{prefix}{}", Uuid::now_v7().simple()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((file, path))
}

/// Writes `bytes` to `path` through a synced temporary file and a rename, so readers see
/// either the old file or the whole new one.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().expect("store paths have a parent");
    let (mut file, tmp) = create_temp_file(dir, ".tmp-")?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    fsync_dir(dir)
}

/// Syncs a directory so entries just created or renamed in it survive a crash.
fn fsync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::Timestamp;

    #[test]
    fn tags_of_ids_made_in_the_same_millisecond_differ() {
        let ms = |id: &SessionId| id.to_string()[..13].to_owned();
        let (a, b) = loop {
            let a = SessionId::new();
            let b = SessionId::new();
            if ms(&a) == ms(&b) {
                break (a, b);
            }
        };
        assert_ne!(a, b);
        assert_ne!(a.tag(), b.tag());
        assert_eq!(a.tag().len(), 12);
        assert!(a.to_string().ends_with(&a.tag()));
    }

    /// A session meta created at `created_at`, a child of `parent` if given.
    fn test_meta(created_at: &str, parent: Option<&SessionId>) -> SessionMeta {
        let mut v = serde_json::json!({
            "created_at": created_at,
            "cwd": "/work",
            "project_root": "/work",
            "model": { "provider": "anthropic", "model": "m" },
            "effort": "medium",
            "cache_ttl": "1h",
            "unattended": true,
            "fusor_version": "0.0.1"
        });
        if let Some(p) = parent {
            v["parent"] =
                serde_json::json!({ "session": p.to_string(), "task": "t1", "attempt": 1 });
            v["role"] = serde_json::json!("sidekick");
        }
        serde_json::from_value(v).unwrap()
    }

    const OLD: &str = "2026-01-01T00:00:00Z";
    const MONTH: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);

    #[test]
    fn skill_usage_keeps_only_recent_lead_invocations_and_cannot_break_append() {
        use serde_json::json;

        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let root = Path::new("/work");
        let (id, lead) = store.create_session(&test_meta(OLD, None)).unwrap();
        let (_, child) = store
            .create_child_session(&lead, &test_meta(OLD, Some(&id)))
            .unwrap();
        let usage = tmp.path().join("skill-usage");
        let place = |lock: &LiveLock, name: &str, count| {
            let placements: Vec<_> = (0..count)
                .map(|i| {
                    json!({
                        "block":i, "paths":[], "skill":{
                            "kind":"invocation", "name":name, "id":format!("skill-{i}"),
                            "source":"local", "version":"v1", "disallowed_tools":[]
                        }
                    })
                })
                .collect();
            let event = serde_json::from_value(json!({
                "type":"history_message", "instructions":placements,
                "message":{"role":"system", "content":vec![json!({"type":"text", "text":"body"}); count]}
            })).unwrap();
            store.append(lock, &event).unwrap();
        };
        place(&child, "other", 1);
        assert!(!usage.exists());
        fs::write(&usage, "unavailable").unwrap();
        place(&lead, "unrecorded", 1);
        assert_eq!(store.read_log(&id).unwrap().len(), 1);
        fs::remove_file(&usage).unwrap();
        place(&lead, "older", 256);
        place(&lead, "new", 1);
        let counts = store.skill_usage(root);
        assert_eq!(counts.len(), 2);
        assert_eq!(counts["older"], 255);
        assert_eq!(counts["new"], 1);
    }

    fn later() -> Timestamp {
        Timestamp::now() + time::SignedDuration::days(365)
    }

    /// An old lead, idle, with the lock released.
    fn old_idle_lead(store: &SessionStore) -> SessionId {
        let (lead, lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        drop(lock);
        lead
    }

    fn lock_is_held(path: &Path) -> bool {
        matches!(
            File::open(path).unwrap().try_lock(),
            Err(TryLockError::WouldBlock)
        )
    }

    #[test]
    fn a_child_created_after_gc_scanned_keeps_its_parent() {
        // gc has scanned and found the lead childless. A child created now holds the lead's
        // lock while it is created; once the lead lets go, the running child still keeps it.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lead = old_idle_lead(&store);
        let mut child = None;
        let report = store
            .gc_with(MONTH, later(), || {
                let lead_lock = store.lock_session(&lead).unwrap().expect("lead is idle");
                let created = store
                    .create_child_session(&lead_lock, &test_meta(OLD, Some(&lead)))
                    .unwrap();
                // The child's creation took the lead's lock: gc cannot take it meanwhile.
                assert!(lock_is_held(&store.session_dir(&lead).join("live.lock")));
                drop(lead_lock);
                child = Some(created);
            })
            .unwrap();
        let (child, _child_lock) = child.unwrap();
        assert!(store.session_dir(&lead).exists(), "{report:?}");
        assert!(store.session_dir(&child).exists());
        assert!(report.kept_live.contains(&lead), "{report:?}");
    }

    #[test]
    fn a_child_cannot_be_created_for_a_removed_parent() {
        // Creating a child needs the parent's lock, which gc held while removing it.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lead = old_idle_lead(&store);
        let report = store.gc(MONTH, later()).unwrap();
        assert_eq!(report.removed, vec![lead]);
        assert!(matches!(
            store.lock_session(&lead),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(
            fs::read_dir(store.root.join("sessions")).unwrap().count(),
            0
        );
    }

    #[test]
    fn gc_pins_an_unreadable_session_for_the_whole_pass() {
        // A free unreadable session cannot be relocked between gc's scan and its removals,
        // so it cannot become a live child of a lead gc is about to remove.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let (lead, lead_lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        let (child, child_lock) = store
            .create_child_session(&lead_lock, &test_meta(OLD, Some(&lead)))
            .unwrap();
        drop(child_lock);
        drop(lead_lock);
        fs::write(store.session_dir(&child).join("meta.json"), b"{").unwrap();
        let mut probed = false;
        let report = store
            .gc_with(MONTH, later(), || {
                assert!(store.lock_session(&child).unwrap().is_none());
                probed = true;
            })
            .unwrap();
        assert!(probed);
        // Free at scan time, so the lead is not held back, and the pin ends with the pass.
        assert_eq!(report.removed, vec![lead]);
        assert!(store.lock_session(&child).unwrap().is_some());
    }

    /// Finishes by hand a child creation whose directory already exists: the child's lock,
    /// taken and returned, then its meta.
    fn finish_child(store: &SessionStore, child: &SessionId, lead: &SessionId) -> File {
        let dir = store.session_dir(child);
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("live.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let meta = serde_json::to_vec(&test_meta(OLD, Some(lead))).unwrap();
        fs::write(dir.join("meta.json"), meta).unwrap();
        lock
    }

    #[test]
    fn a_child_whose_directory_predates_the_scan_keeps_its_parent() {
        // The scan sees the child's directory before its meta is written. The creation then
        // finishes and the lead lets go: the rescan must still find the running child.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let (lead, lead_lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        let child = SessionId::new();
        fs::create_dir(store.session_dir(&child)).unwrap();
        let mut child_lock = None;
        let mut lead_lock = Some(lead_lock);
        let report = store
            .gc_with(MONTH, later(), || {
                child_lock = Some(finish_child(&store, &child, &lead));
                drop(lead_lock.take());
            })
            .unwrap();
        assert!(store.session_dir(&lead).exists(), "{report:?}");
        assert!(report.kept_live.contains(&lead), "{report:?}");
        drop(child_lock);
    }

    #[test]
    fn rescan_ignores_a_new_session_without_meta() {
        // Under the candidate's lock no child of it can be mid-creation, so a session dir
        // with no meta yet (another lead being created) neither keeps the candidate nor is
        // locked by gc.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lead = old_idle_lead(&store);
        let other = SessionId::new();
        let mut other_lock = None;
        let report = store
            .gc_with(MONTH, later(), || {
                let dir = store.session_dir(&other);
                fs::create_dir(&dir).unwrap();
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join("live.lock"))
                    .unwrap();
                f.try_lock().unwrap();
                other_lock = Some(f);
            })
            .unwrap();
        assert_eq!(report.removed, vec![lead]);
        drop(other_lock);

        // And gc does not take a free one's lock either: its creator is never kept waiting.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lead = old_idle_lead(&store);
        let fresh = SessionId::new();
        let report = store
            .gc_with(MONTH, later(), || {
                let dir = store.session_dir(&fresh);
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("live.lock"), b"").unwrap();
            })
            .unwrap();
        assert_eq!(report.removed, vec![lead]);
    }

    #[test]
    fn rescan_does_not_lock_a_directory_without_meta() {
        // Probe gc's locks while it removes the candidate.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let _lead = old_idle_lead(&store);
        let fresh = SessionId::new();
        let lock_path = store.session_dir(&fresh).join("live.lock");
        let mut probed = None;
        store
            .gc_with_hooks(
                MONTH,
                later(),
                || {
                    fs::create_dir(store.session_dir(&fresh)).unwrap();
                    fs::write(&lock_path, b"").unwrap();
                },
                || probed = Some(lock_is_held(&lock_path)),
            )
            .unwrap();
        assert_eq!(probed, Some(false), "gc held a meta-less session's lock");
    }

    #[test]
    fn create_fails_rather_than_waits_when_its_new_lock_is_taken() {
        // Not scoped: if create blocks, the test fails on the timeout instead of hanging.
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(SessionStore::open(tmp.path()).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let creator = std::sync::Arc::clone(&store);
        std::thread::spawn(move || {
            let mut taken = None;
            let r = creator.create_with(&test_meta(OLD, None), |path| {
                let f = File::open(path).unwrap();
                f.try_lock().unwrap();
                taken = Some(f);
            });
            tx.send(r.map(|(id, _)| id)).unwrap();
        });
        let r = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("create blocked on a taken lock");
        assert!(
            matches!(r, Err(StoreError::Io(ref e)) if e.kind() == io::ErrorKind::WouldBlock),
            "{r:?}"
        );
    }

    #[test]
    fn gc_session_locks_unlock_even_when_their_fd_was_duplicated() {
        use std::os::fd::BorrowedFd;
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lead = old_idle_lead(&store);
        let path = store.session_dir(&lead).join("live.lock");
        let held = gc::try_lock(&path).unwrap();
        let gc::Probe::Free(Some(lock)) = held else {
            panic!("lock is free");
        };
        let dup = unsafe { BorrowedFd::borrow_raw(lock.as_raw_fd()) }
            .try_clone_to_owned()
            .unwrap();
        drop(lock);
        assert!(!lock_is_held(&path));
        drop(dup);
    }

    #[test]
    fn lock_session_rechecks_a_directory_removed_while_locking() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let meta: SessionMeta = serde_json::from_value(serde_json::json!({
            "created_at": "2026-11-12T00:00:00Z",
            "cwd": "/work",
            "project_root": "/work",
            "model": { "provider": "anthropic", "model": "m" },
            "effort": "medium",
            "cache_ttl": "1h",
            "unattended": true,
            "fusor_version": "0.0.1"
        }))
        .unwrap();
        let (id, lock) = store.create_session(&meta).unwrap();
        drop(lock);
        let dir = store.session_dir(&id);
        // gc took the lock, removed the session and let go, all after our open.
        let r = store.lock_session_with(&id, || fs::remove_dir_all(&dir).unwrap());
        assert!(matches!(r, Err(StoreError::Corrupt(_))), "{r:?}");

        // Removed and recreated in place: the lock we hold is on the old file.
        let (id, lock) = store.create_session(&meta).unwrap();
        drop(lock);
        let path = store.session_dir(&id).join("live.lock");
        let r = store.lock_session_with(&id, || {
            fs::remove_file(&path).unwrap();
            fs::write(&path, b"").unwrap();
        });
        assert!(matches!(r, Err(StoreError::Corrupt(_))), "{r:?}");
    }
}
