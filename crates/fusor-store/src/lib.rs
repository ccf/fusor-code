//! The append-only session store under the Fusor home directory.
//!
//! Layout under `root` (`~/.fusor`, or `FUSOR_HOME`):
//!
//! ```text
//! store.json                       {"schema": N}
//! gc.lock                          held exclusively by gc, shared while a child is created
//! sessions/<id>/meta.json          SessionMeta
//! sessions/<id>/live.lock          advisory lock held while the session runs
//! sessions/<id>/log.jsonl          one LogRecord per line
//! sessions/<id>/journal.jsonl      one JournalRecord per line
//! sessions/<id>/blobs/<sha256>     content-addressed blobs
//! sessions/<id>/spill/<uuid>       spill files for captured tool output
//! ```
//!
//! Directories are created with mode 0700 and files with mode 0600.

mod blob;
mod gc;
mod journal;
mod jsonl;
mod log;
mod schema;

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard};

use fusor_protocol::SessionMeta;
use uuid::Uuid;

pub use gc::GcReport;
pub use journal::JournalRecord;
pub use log::LogRecord;
pub use schema::{Migration, SCHEMA_VERSION, migrate};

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

impl SessionStore {
    /// Opens the store at `root`, creating it if needed and migrating it forward.
    ///
    /// A store with a newer schema is refused before anything on disk changes. `sessions/` is
    /// always made mode 0700; `root` is made 0700 only if this call creates it.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let found = schema::check(root)?;
        if !root.try_exists()? {
            create_private_dir_all(root)?;
            fs::set_permissions(root, Permissions::from_mode(0o700))?;
        }
        let sessions = root.join("sessions");
        create_private_dir(&sessions)?;
        fs::set_permissions(&sessions, Permissions::from_mode(0o700))?;
        schema::init(root, found)?;
        Ok(SessionStore {
            root: root.to_path_buf(),
            logs: Mutex::new(HashMap::new()),
            journals: Mutex::new(HashMap::new()),
        })
    }

    /// Creates a session directory, writes its `meta.json` and takes its live lock.
    ///
    /// A child session (`meta.parent` set) is created under a shared hold of the store's gc
    /// lock, and only while its parent's session still exists, so gc can never remove a parent
    /// between seeing it childless and removing it. A child of a removed parent is `Corrupt`.
    pub fn create_session(&self, meta: &SessionMeta) -> Result<(SessionId, LiveLock), StoreError> {
        self.create_session_with(meta, || {})
    }

    /// `create_session`, running `before_create` after a child's parent is checked and before
    /// the child is created, so tests can race it.
    fn create_session_with(
        &self,
        meta: &SessionMeta,
        before_create: impl FnOnce(),
    ) -> Result<(SessionId, LiveLock), StoreError> {
        let _gc_hold = match &meta.parent {
            Some(parent) => {
                let hold = self.gc_lock(false)?;
                let gone = || {
                    StoreError::Corrupt(format!(
                        "parent session {} of a new child session does not exist",
                        parent.session
                    ))
                };
                let id = SessionId::from_dir_name(&parent.session).ok_or_else(gone)?;
                if !fs::symlink_metadata(self.session_dir(&id).join("live.lock"))
                    .is_ok_and(|m| m.is_file())
                {
                    return Err(gone());
                }
                Some(hold)
            }
            None => None,
        };
        before_create();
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
        file.lock()?;
        let json = serde_json::to_vec_pretty(meta)
            .map_err(|e| StoreError::Corrupt(format!("serializing session meta: {e}")))?;
        write_atomic(&dir.join("meta.json"), &json)?;
        create_private_dir(&dir.join("blobs"))?;
        create_private_dir(&dir.join("spill"))?;
        fsync_dir(&dir)?;
        fsync_dir(&self.root.join("sessions"))?;
        Ok((id, LiveLock { id, dir, file }))
    }

    /// Takes the live lock of an existing session, to write to it again. `None` when another
    /// holder has it.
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
        Ok(Some(LiveLock { id: *id, dir, file }))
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
                Ok(None) => {}
                Err(e) => list.unreadable.push((name, e)),
            }
        }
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

    /// Takes the store's gc lock: exclusive for gc, shared while a child session is created.
    /// Blocks until it is free.
    fn gc_lock(&self, exclusive: bool) -> io::Result<StoreLock> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.root.join("gc.lock"))?;
        if exclusive {
            file.lock()?;
        } else {
            file.lock_shared()?;
        }
        Ok(StoreLock { file })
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

/// A hold of the store's gc lock. Like `LiveLock`, it unlocks explicitly on drop, so a
/// duplicated descriptor does not keep it held (Ruling 88).
struct StoreLock {
    file: File,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// The sessions `SessionStore::sessions` could read, and the ones it could not.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionList {
    /// In id (creation) order.
    pub sessions: Vec<(SessionId, SessionMeta)>,
    /// Entries whose meta could not be read, as (directory name, error message).
    pub unreadable: Vec<(String, String)>,
}

impl SessionList {
    fn unreadable_ids(&self) -> Vec<SessionId> {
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

    fn later() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + chrono::Duration::days(365)
    }

    #[test]
    fn a_child_created_while_gc_waits_keeps_its_parent() {
        // The child's creation has checked its parent and is about to create the child when
        // gc runs: gc must wait, then see the child.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let (lead, lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        drop(lock);
        let (child, _child_lock) = std::thread::scope(|s| {
            let created = store.create_session_with(&test_meta(OLD, Some(&lead)), || {
                let gc = s.spawn(|| store.gc(MONTH, later()).unwrap());
                std::thread::sleep(std::time::Duration::from_millis(300));
                // Left running: it finishes once the creation lets go.
                drop(gc);
            });
            created.unwrap()
        });
        assert!(store.session_dir(&lead).exists(), "gc removed the parent");
        assert!(store.session_dir(&child).exists());
    }

    #[test]
    fn a_child_cannot_be_created_between_gc_scan_and_removal() {
        // gc has scanned and found the lead childless; a child created now must not end up
        // with its parent removed.
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let (lead, lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        drop(lock);
        let child_meta = test_meta(OLD, Some(&lead));
        std::thread::scope(|s| {
            let mut creator = None;
            store
                .gc_with(MONTH, later(), || {
                    creator = Some(s.spawn(|| store.create_session(&child_meta)));
                    std::thread::sleep(std::time::Duration::from_millis(300));
                })
                .unwrap();
            let created = creator.unwrap().join().unwrap();
            match created {
                Ok((child, _lock)) => {
                    assert!(store.session_dir(&child).exists());
                    assert!(store.session_dir(&lead).exists(), "child orphaned by gc");
                }
                Err(StoreError::Corrupt(msg)) => {
                    assert!(!store.session_dir(&lead).exists());
                    assert!(msg.contains(&lead.to_string()), "{msg}");
                }
                Err(e) => panic!("unexpected error {e:?}"),
            }
        });
    }

    #[test]
    fn a_child_of_a_removed_parent_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let (lead, lock) = store.create_session(&test_meta(OLD, None)).unwrap();
        drop(lock);
        fs::remove_dir_all(store.session_dir(&lead)).unwrap();
        let before = fs::read_dir(store.root.join("sessions")).unwrap().count();
        assert!(matches!(
            store.create_session(&test_meta(OLD, Some(&lead))),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(
            fs::read_dir(store.root.join("sessions")).unwrap().count(),
            before
        );
    }

    #[test]
    fn gc_lock_unlocks_even_when_its_fd_was_duplicated() {
        use std::os::fd::{AsRawFd, BorrowedFd};
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let lock = store.gc_lock(true).unwrap();
        let dup = unsafe { BorrowedFd::borrow_raw(lock.file.as_raw_fd()) }
            .try_clone_to_owned()
            .unwrap();
        drop(lock);
        let f = File::open(store.root.join("gc.lock")).unwrap();
        assert!(f.try_lock().is_ok());
        assert_eq!(mode_of(&store.root.join("gc.lock")), 0o600);
        drop(dup);
    }

    fn mode_of(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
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
