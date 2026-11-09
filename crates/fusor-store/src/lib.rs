//! The append-only session store under the Fusor home directory.
//!
//! Layout under `root` (`~/.fusor`, or `FUSOR_HOME`):
//!
//! ```text
//! store.json                       {"schema": N}
//! sessions/<id>/meta.json          SessionMeta
//! sessions/<id>/live.lock          advisory lock held while the session runs
//! sessions/<id>/log.jsonl          one LogRecord per line
//! sessions/<id>/blobs/<sha256>     content-addressed blobs
//! sessions/<id>/spill/<uuid>       spill files for captured tool output
//! ```
//!
//! Directories are created with mode 0700 and files with mode 0600.

mod blob;
mod gc;
mod log;
mod schema;

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard};

use fusor_protocol::SessionMeta;
use uuid::Uuid;

pub use gc::GcReport;
pub use log::LogRecord;
pub use schema::{Migration, SCHEMA_VERSION, migrate};

/// A session's id: a v7 UUID, so ids sort by creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(Uuid);

impl SessionId {
    fn new() -> Self {
        SessionId(Uuid::now_v7())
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
/// Dropping it releases the lock.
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
#[derive(Debug)]
pub struct LiveLock {
    id: SessionId,
    _file: File,
}

impl LiveLock {
    /// The session this lock is held on.
    pub fn id(&self) -> &SessionId {
        &self.id
    }
}

/// The session store rooted at the Fusor home directory.
#[derive(Debug)]
pub struct SessionStore {
    root: PathBuf,
    /// Open logs, keyed by session, with the next seq and the end of the last good record.
    logs: Mutex<HashMap<SessionId, log::Writer>>,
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
        })
    }

    /// Creates a session directory, writes its `meta.json` and takes its live lock.
    pub fn create_session(&self, meta: &SessionMeta) -> Result<(SessionId, LiveLock), StoreError> {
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
        Ok((id, LiveLock { id, _file: file }))
    }

    fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.root.join("sessions").join(id.to_string())
    }

    fn logs(&self) -> MutexGuard<'_, HashMap<SessionId, log::Writer>> {
        // A panic mid-append leaves at worst a stale entry, which the length check catches.
        self.logs.lock().unwrap_or_else(|e| e.into_inner())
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
