//! The ChatGPT sign-in record. Plain reads need no lock because writers replace
//! the whole file at once.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fusor_git::{TasksRoot, task_fs};
use fusor_protocol::Timestamp;
use serde_json::{Map, Value, json};

use crate::credentials::write_whole_via;

// Git's secret-file check owns the names, so a snapshot can never capture either file.
pub(crate) const FILE: &str = fusor_git::secret::TOKEN_FILE_NAMES[0];
pub(crate) const TMP_FILE: &str = fusor_git::secret::TOKEN_FILE_NAMES[1];
pub(crate) const LOCK_FILE: &str = "chatgpt-auth.lock";
pub(crate) const HOST_ID_FILE: &str = "host-id";
pub(crate) const ISSUER: &str = "https://auth.openai.com";
pub(crate) const VERSION: u64 = 1;
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(45);

pub(crate) fn path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(FILE)
}

pub(crate) fn tmp_path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(TMP_FILE)
}

pub(crate) fn lock_path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(LOCK_FILE)
}

pub(crate) fn host_id_path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(HOST_ID_FILE)
}

#[derive(Clone, PartialEq)]
pub(crate) enum State {
    None,
    SignedIn,
    Ended,
    SignedOut,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Account {
    pub(crate) sub: String,
    pub(crate) email: Option<String>,
}

// Neither tokens nor a record containing them may be printed with Debug.
#[derive(Clone, PartialEq)]
pub(crate) struct Tokens {
    pub(crate) access_token: String,
    pub(crate) refresh_token: String,
    pub(crate) scope: String,
    pub(crate) expires_at: Timestamp,
    pub(crate) earliest_refresh_at: Timestamp,
    pub(crate) refresh_issued_at: Timestamp,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Record {
    pub(crate) state: State,
    pub(crate) account: Option<Account>,
    pub(crate) clients: BTreeMap<String, String>,
    pub(crate) pending_client: Option<String>,
    pub(crate) plan_usage: bool,
    pub(crate) notice_shown: bool,
    pub(crate) tokens: Option<Tokens>,
}

#[derive(Debug)]
pub(crate) enum StoreError {
    Exposed { path: PathBuf, mode: u32 },
    Newer { path: PathBuf, version: u64 },
    Damaged { path: PathBuf },
    DirectoryWithContents { path: PathBuf },
    ForeignIssuer { path: PathBuf },
    LockTimeout { path: PathBuf, waited: Duration },
    Io { path: PathBuf, error: io::Error },
}

impl StoreError {
    pub(crate) fn is_transient(&self) -> bool {
        matches!(self, Self::LockTimeout { .. })
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exposed { path, mode } => write!(
                f,
                "{p} has mode {mode:03o}, so group or others can read it. To protect the file, run `chmod 600 {p}`",
                p = path.display()
            ),
            Self::Newer {
                path,
                version: _version,
            } => write!(
                f,
                "{} uses a newer sign-in format. To continue, upgrade Fusor, or run \
                 fusor logout --forget and sign in again",
                path.display()
            ),
            Self::Damaged { path } => write!(
                f,
                "{} is damaged. To sign in again, run fusor logout --forget, then fusor login",
                path.display()
            ),
            Self::DirectoryWithContents { path } => write!(
                f,
                "{} is a directory with contents. Remove the directory yourself before signing in again.",
                path.display()
            ),
            Self::ForeignIssuer { path } => write!(
                f,
                "{} belongs to another issuer. To sign in again, run fusor logout --forget, then fusor login",
                path.display()
            ),
            Self::LockTimeout { path, waited } => write!(
                f,
                "waited {} seconds for the lock on {}",
                waited.as_secs_f64(),
                path.display()
            ),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

/// Only a directory with contents needs manual removal. Anchor the lookup
/// in the Fusor home so a link swapped in at the record name is never followed.
pub(super) fn non_regular(fusor_dir: &Path, meta: &fs::Metadata) -> StoreError {
    let path = path(fusor_dir);
    if !meta.is_dir() {
        return StoreError::Damaged { path };
    }
    match TasksRoot::open(fusor_dir)
        .and_then(|root| task_fs::read_dir_names(&root, &root.path().join(FILE)))
    {
        Ok(names) if names.is_empty() => StoreError::Damaged { path },
        Ok(_) => StoreError::DirectoryWithContents { path },
        Err(error) => StoreError::Io { path, error },
    }
}

/// Check permissions on the same file we read, even if a writer renames a
/// replacement into place. A plain load never touches the temporary.
pub(crate) fn load(fusor_dir: &Path) -> Result<Option<Record>, StoreError> {
    let path = path(fusor_dir);
    let io = |error| StoreError::Io {
        path: path.clone(),
        error,
    };
    // Reject links and special files up front. Opening a FIFO could block on a writer.
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
        Ok(meta) if !meta.is_file() => return Err(non_regular(fusor_dir, &meta)),
        Ok(_) => {}
    }
    let opened = TasksRoot::open(fusor_dir)
        .and_then(|root| task_fs::open_read(&root, root.path(), Path::new(FILE)));
    let metadata = match &opened {
        Ok(file) => file.metadata(),
        // The owner may lack read permission while others have it.
        Err(_) => fs::symlink_metadata(&path),
    }
    .map_err(io)?;
    if !metadata.is_file() {
        return Err(non_regular(fusor_dir, &metadata));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(StoreError::Exposed { path, mode });
    }
    let mut file = opened.map_err(io)?;
    let mut text = String::new();
    if let Err(e) = file.read_to_string(&mut text) {
        return Err(if e.kind() == io::ErrorKind::InvalidData {
            StoreError::Damaged { path }
        } else {
            io(e)
        });
    }
    parse(&path, &text).map(Some)
}

fn parse(path: &Path, text: &str) -> Result<Record, StoreError> {
    let damaged = || StoreError::Damaged {
        path: path.to_owned(),
    };
    let Ok(Value::Object(mut fields)) = serde_json::from_str(text) else {
        return Err(damaged());
    };
    // A future version need not have any of today's other fields.
    let Some(Value::Number(number)) = fields.remove("version") else {
        return Err(damaged());
    };
    let version = match number.as_u64() {
        Some(0) => return Err(damaged()),
        Some(version) => version,
        // Not a u64: a fraction, a negative, or too large. Only a number above this
        // version can come from a later Fusor. Rounding up keeps 1.5 above 1, and the
        // cast saturates.
        None => match number.as_f64() {
            Some(float) if float > VERSION as f64 => float.ceil() as u64,
            _ => return Err(damaged()),
        },
    };
    if version > VERSION {
        return Err(StoreError::Newer {
            path: path.to_owned(),
            version,
        });
    }
    let Some(Value::String(issuer)) = fields.remove("issuer") else {
        return Err(damaged());
    };
    if issuer != ISSUER {
        return Err(StoreError::ForeignIssuer {
            path: path.to_owned(),
        });
    }
    parse_fields(fields).ok_or_else(damaged)
}

fn string(value: Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s),
        _ => None,
    }
}

// Consume every required field, including explicit nulls. Leftover fields
// would be silently lost the next time the record is written.
fn parse_fields(mut fields: Map<String, Value>) -> Option<Record> {
    let state = match fields.remove("state")?.as_str()? {
        "none" => State::None,
        "signed_in" => State::SignedIn,
        "ended" => State::Ended,
        "signed_out" => State::SignedOut,
        _ => return None,
    };
    let account = match fields.remove("account")? {
        Value::Null => None,
        Value::Object(mut account) => {
            let sub = string(account.remove("sub")?)?;
            let email = match account.remove("email")? {
                Value::Null => None,
                value => Some(string(value)?),
            };
            if !account.is_empty() {
                return None;
            }
            Some(Account { sub, email })
        }
        _ => return None,
    };
    let Value::Object(clients) = fields.remove("clients")? else {
        return None;
    };
    let clients = clients
        .into_iter()
        .map(|(sub, id)| Some((sub, string(id)?)))
        .collect::<Option<_>>()?;
    let pending_client = match fields.remove("pending_client")? {
        Value::Null => None,
        value => Some(string(value)?),
    };
    let plan_usage = fields.remove("plan_usage")?.as_bool()?;
    let notice_shown = fields.remove("notice_shown")?.as_bool()?;
    let tokens = match fields.remove("tokens")? {
        Value::Null if state != State::SignedIn => None,
        Value::Object(tokens) if state == State::SignedIn && account.is_some() => {
            Some(parse_tokens(tokens)?)
        }
        _ => return None,
    };
    fields.is_empty().then_some(Record {
        state,
        account,
        clients,
        pending_client,
        plan_usage,
        notice_shown,
        tokens,
    })
}

fn parse_tokens(mut fields: Map<String, Value>) -> Option<Tokens> {
    let tokens = Tokens {
        access_token: string(fields.remove("access_token")?)?,
        refresh_token: string(fields.remove("refresh_token")?)?,
        scope: string(fields.remove("scope")?)?,
        expires_at: fields.remove("expires_at")?.as_str()?.parse().ok()?,
        earliest_refresh_at: fields
            .remove("earliest_refresh_at")?
            .as_str()?
            .parse()
            .ok()?,
        refresh_issued_at: fields.remove("refresh_issued_at")?.as_str()?.parse().ok()?,
    };
    fields.is_empty().then_some(tokens)
}

fn render(record: &Record) -> String {
    let state = match record.state {
        State::None => "none",
        State::SignedIn => "signed_in",
        State::Ended => "ended",
        State::SignedOut => "signed_out",
    };
    let account = record
        .account
        .as_ref()
        .map(|a| json!({"sub": a.sub, "email": a.email}));
    let tokens = record.tokens.as_ref().map(|t| {
        json!({
            "access_token": t.access_token,
            "refresh_token": t.refresh_token,
            "expires_at": t.expires_at.rfc3339_seconds(),
            "earliest_refresh_at": t.earliest_refresh_at.rfc3339_seconds(),
            "refresh_issued_at": t.refresh_issued_at.rfc3339_seconds(),
            "scope": t.scope,
        })
    });
    let value = json!({
        "version": VERSION,
        "issuer": ISSUER,
        "state": state,
        "account": account,
        "clients": record.clients,
        "pending_client": record.pending_client,
        "plan_usage": record.plan_usage,
        "notice_shown": record.notice_shown,
        "tokens": tokens,
    });
    format!("{value:#}\n")
}

/// Exclusive access for a read followed by a change to the record.
pub(crate) struct Locked {
    file: File,
    fusor_dir: PathBuf,
}

impl Drop for Locked {
    fn drop(&mut self) {
        // A forked child may still hold a duplicate descriptor.
        let _ = self.file.unlock();
    }
}

pub(crate) fn lock(fusor_dir: &Path) -> Result<Locked, StoreError> {
    lock_within(fusor_dir, LOCK_WAIT)
}

pub(crate) fn lock_within(fusor_dir: &Path, wait: Duration) -> Result<Locked, StoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(fusor_dir)
        .map_err(|error| StoreError::Io {
            path: fusor_dir.to_owned(),
            error,
        })?;
    let path = lock_path(fusor_dir);
    let io = |error| StoreError::Io {
        path: path.clone(),
        error,
    };
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(io)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(Locked {
                    file,
                    fusor_dir: fusor_dir.to_owned(),
                });
            }
            Err(TryLockError::Error(e)) => return Err(io(e)),
            Err(TryLockError::WouldBlock) => {
                let remaining = wait.saturating_sub(start.elapsed());
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
                if start.elapsed() >= wait {
                    return Err(StoreError::LockTimeout { path, waited: wait });
                }
            }
        }
    }
}

impl Locked {
    /// The temporary may be left over from an interrupted write. Never read it.
    pub(crate) fn load(&self) -> Result<Option<Record>, StoreError> {
        remove_if_present(tmp_path(&self.fusor_dir))?;
        load(&self.fusor_dir)
    }

    pub(crate) fn write(&self, record: &Record) -> Result<(), StoreError> {
        // Even a caller that skipped the read must not replace an unreadable sign-in.
        load(&self.fusor_dir)?;
        let path = path(&self.fusor_dir);
        let tmp = tmp_path(&self.fusor_dir);
        let text = render(record);
        // Never write what load would refuse: only forget could remove it again. The
        // fault is the caller's, not the file's, and the text names no field value.
        if parse(&path, &text).is_err() {
            let error = io::Error::new(
                io::ErrorKind::InvalidInput,
                "refused to write a sign-in record that could not be loaded again",
            );
            return Err(StoreError::Io { path, error });
        }
        write_whole_via(&path, &tmp, text.as_bytes(), 0o600)
            .map_err(|error| StoreError::Io { path, error })
    }

    /// Keep a newly issued client ID even if the subsequent exchange fails.
    pub(crate) fn set_pending_client(&self, client_id: &str) -> Result<(), StoreError> {
        let mut record = self.load()?.unwrap_or(Record {
            state: State::None,
            account: None,
            clients: BTreeMap::new(),
            pending_client: None,
            plan_usage: false,
            notice_shown: false,
            tokens: None,
        });
        record.pending_client = Some(client_id.to_owned());
        self.write(&record)
    }

    /// A refusal must not overwrite a sign-out or a newer token pair.
    pub(crate) fn end_if_holds(
        &self,
        refused_refresh_token: &str,
        drop_client: bool,
    ) -> Result<bool, StoreError> {
        let Some(mut record) = self.load()? else {
            return Ok(false);
        };
        if record.state != State::SignedIn
            || record
                .tokens
                .as_ref()
                .is_none_or(|tokens| tokens.refresh_token != refused_refresh_token)
        {
            return Ok(false);
        }
        record.state = State::Ended;
        record.tokens = None;
        if drop_client && let Some(account) = &record.account {
            record.clients.remove(&account.sub);
        }
        self.write(&record)?;
        Ok(true)
    }

    /// Discard even an unreadable record under the lock already held, keeping the
    /// host ID and the lock file. Leave the temporary alone if the record is
    /// a directory with contents.
    pub(crate) fn forget(self) -> Result<bool, StoreError> {
        let path = path(&self.fusor_dir);
        // Neither operation follows links. Only remove_dir decides emptiness,
        // so even a file added since the last load is protected.
        let removal = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir(&path),
            Ok(_) => fs::remove_file(&path),
            Err(error) => Err(error),
        };
        let removed = match removal {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
                return Err(StoreError::DirectoryWithContents { path });
            }
            Err(error) => return Err(StoreError::Io { path, error }),
        };
        remove_if_present(tmp_path(&self.fusor_dir))?;
        Ok(removed)
    }

    /// Return the removed tokens so the caller can compare them to the ones it revoked.
    pub(crate) fn sign_out(&self) -> Result<Option<Tokens>, StoreError> {
        let Some(mut record) = self.load()? else {
            return Ok(None);
        };
        if record.state == State::None {
            return Ok(None);
        }
        let tokens = record.tokens.take();
        record.state = State::SignedOut;
        self.write(&record)?;
        Ok(tokens)
    }
}

/// [`Locked::forget`] for a caller that holds no lock. Calling it while this
/// process holds one waits out the whole lock timeout.
pub(crate) fn forget(fusor_dir: &Path) -> Result<bool, StoreError> {
    // Check the lock last to catch a writer that started during these checks.
    // Never unlink a lock another writer may have open.
    if [FILE, TMP_FILE, LOCK_FILE].into_iter().all(|name| {
        fs::symlink_metadata(fusor_dir.join(name))
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }) {
        return Ok(false);
    }
    lock(fusor_dir)?.forget()
}

fn remove_if_present(path: PathBuf) -> Result<bool, StoreError> {
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StoreError::Io { path, error }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const ACCESS: &str = "fake-access-token";
    const REFRESH: &str = "fake-refresh-token";

    fn empty_record() -> Record {
        Record {
            state: State::None,
            account: None,
            clients: BTreeMap::new(),
            pending_client: None,
            plan_usage: false,
            notice_shown: false,
            tokens: None,
        }
    }

    fn signed_in() -> Record {
        Record {
            state: State::SignedIn,
            account: Some(Account {
                sub: "first".into(),
                email: Some("first@example.test".into()),
            }),
            clients: BTreeMap::from([("first".into(), "fake-client".into())]),
            pending_client: None,
            plan_usage: true,
            notice_shown: true,
            tokens: Some(Tokens {
                access_token: ACCESS.into(),
                refresh_token: REFRESH.into(),
                scope: "chatgpt.tokens.use.direct".into(),
                expires_at: "2026-12-15T12:00:00Z".parse().unwrap(),
                earliest_refresh_at: "2026-12-15T11:30:00Z".parse().unwrap(),
                refresh_issued_at: "2026-12-15T11:00:00Z".parse().unwrap(),
            }),
        }
    }

    fn plant(file: &Path, text: &str, mode: u32) {
        fs::write(file, text).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode(file: &Path) -> u32 {
        fs::metadata(file).unwrap().permissions().mode() & 0o777
    }

    enum Fault {
        Exposed,
        Damaged,
        Newer,
        ForeignIssuer,
    }

    fn unreadable() -> [(String, u32, Fault); 5] {
        let valid = render(&signed_in());
        let mut missing_tokens: Value = serde_json::from_str(&valid).unwrap();
        missing_tokens["tokens"] = Value::Null;
        let mut newer: Value = serde_json::from_str(&valid).unwrap();
        newer["version"] = 2.into();
        let mut foreign: Value = serde_json::from_str(&valid).unwrap();
        foreign["issuer"] = "https://example.test".into();
        [
            (valid, 0o644, Fault::Exposed),
            (
                format!("not JSON {ACCESS} {REFRESH}"),
                0o600,
                Fault::Damaged,
            ),
            (missing_tokens.to_string(), 0o600, Fault::Damaged),
            (newer.to_string(), 0o600, Fault::Newer),
            (foreign.to_string(), 0o600, Fault::ForeignIssuer),
        ]
    }

    #[test]
    fn an_unreadable_record_is_refused_and_names_its_own_remedy() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        for (text, permissions, fault) in unreadable() {
            plant(&file, &text, permissions);
            let err = load(dir.path()).err().unwrap();
            let message = err.to_string();
            assert!(message.contains(&file.display().to_string()));
            assert!(!message.contains(ACCESS) && !message.contains(REFRESH));
            let forget = "run fusor logout --forget, then fusor login";
            match (fault, err) {
                (Fault::Exposed, StoreError::Exposed { mode: 0o644, .. }) => {
                    assert!(message.contains("644") && message.contains("group or others"));
                    assert!(message.ends_with(&format!("run `chmod 600 {}`", file.display())));
                }
                (Fault::Newer, StoreError::Newer { version: 2, .. }) => {
                    assert!(message.ends_with(
                        "upgrade Fusor, or run fusor logout --forget and sign in again"
                    ));
                }
                (Fault::Damaged, StoreError::Damaged { .. })
                | (Fault::ForeignIssuer, StoreError::ForeignIssuer { .. }) => {
                    assert!(message.ends_with(forget));
                }
                _ => panic!("wrong record error"),
            }
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
            assert_eq!(mode(&file), permissions);
        }
        // Recognise a future version before looking for today's fields, without
        // echoing even the version from the file in the message.
        let future = json!({"version": u64::MAX});
        plant(&file, &future.to_string(), 0o600);
        let err = load(dir.path()).err().unwrap();
        assert!(matches!(
            err,
            StoreError::Newer {
                version: u64::MAX,
                ..
            }
        ));
        assert!(!err.to_string().contains(&u64::MAX.to_string()));

        // Exposure takes precedence even when the owner cannot open the file.
        plant(&file, "not JSON", 0o044);
        assert!(matches!(
            load(dir.path()),
            Err(StoreError::Exposed { mode: 0o044, .. })
        ));
    }

    #[test]
    fn a_non_regular_record_is_damaged_without_waiting_for_a_writer() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        let damaged = || {
            let root = dir.path().to_owned();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(load(&root).err()).unwrap());
            let err = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("record read blocked")
                .unwrap();
            assert!(matches!(err, StoreError::Damaged { .. }), "{err}");
            assert!(
                err.to_string()
                    .ends_with("run fusor logout --forget, then fusor login")
            );
        };
        assert!(
            std::process::Command::new("mkfifo")
                .args(["-m", "600"])
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        damaged();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        damaged();
        fs::remove_dir(&file).unwrap();
        let target = dir.path().join("target");
        plant(&target, &render(&signed_in()), 0o600);
        std::os::unix::fs::symlink(&target, &file).unwrap();
        damaged();
    }

    #[test]
    fn a_record_round_trips_and_an_absent_one_is_none() {
        let dir = TempDir::new().unwrap();
        assert!(load(dir.path()).unwrap().is_none());
        assert!(load(&dir.path().join("missing")).unwrap().is_none());
        let file = path(dir.path());
        let mut pending = empty_record();
        pending.pending_client = Some("fake-pending".into());
        for record in [signed_in(), pending] {
            let text = render(&record);
            assert!(text.ends_with('\n'));
            assert!(parse(&file, &text).unwrap() == record);
        }
        let mut fractional = signed_in();
        fractional.tokens.as_mut().unwrap().expires_at =
            "2026-12-15T12:00:00.123Z".parse().unwrap();
        assert!(parse(&file, &render(&fractional)).unwrap() == signed_in());
    }

    #[test]
    fn an_unknown_key_is_damaged_and_not_dropped() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        for parent in ["", "/account", "/tokens"] {
            let mut value: Value = serde_json::from_str(&render(&signed_in())).unwrap();
            value.pointer_mut(parent).unwrap()["extra"] = true.into();
            plant(&file, &value.to_string(), 0o600);
            assert!(matches!(load(dir.path()), Err(StoreError::Damaged { .. })));
        }
    }

    #[test]
    fn a_missing_key_is_damaged_and_not_defaulted() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        plant(
            &file,
            r#"{"version":1,"issuer":"https://auth.openai.com","state":"none"}"#,
            0o600,
        );
        assert!(matches!(load(dir.path()), Err(StoreError::Damaged { .. })));

        let full = render(&empty_record());
        let mut missing: Value = serde_json::from_str(&full).unwrap();
        missing.as_object_mut().unwrap().remove("notice_shown");
        plant(&file, &missing.to_string(), 0o600);
        assert!(matches!(load(dir.path()), Err(StoreError::Damaged { .. })));
        let mut invalid: Value = serde_json::from_str(&full).unwrap();
        invalid["clients"]["first"] = 123.into();
        plant(&file, &invalid.to_string(), 0o600);
        assert!(matches!(load(dir.path()), Err(StoreError::Damaged { .. })));

        plant(&file, &full, 0o600);
        assert!(load(dir.path()).unwrap() == Some(empty_record()));
    }

    #[test]
    fn forget_with_nothing_to_remove_creates_no_lock() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        assert!(!forget(&home).unwrap());
        assert!(!home.exists());
        fs::create_dir(&home).unwrap();
        assert!(!forget(&home).unwrap());
        assert!(!lock_path(&home).exists());

        plant(&tmp_path(&home), "stray", 0o600);
        assert!(!forget(&home).unwrap());
        assert!(!tmp_path(&home).exists());
    }

    #[test]
    fn forget_deletes_a_record_it_cannot_read() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        assert!(!forget(home).unwrap());
        for (text, permissions, _) in unreadable() {
            plant(&path(home), &text, permissions);
            plant(&tmp_path(home), "stray", 0o600);
            assert!(forget(home).unwrap());
            assert!(!path(home).exists());
            assert!(!tmp_path(home).exists());
            assert!(lock_path(home).exists());
        }
    }

    #[test]
    fn forget_unlinks_special_entries_and_removes_an_empty_record_directory() {
        use std::os::unix::{fs::symlink, net::UnixListener};

        // Keep the socket name within the Unix path limit even with a long TMPDIR.
        let dir = TempDir::new_in("/tmp").unwrap();
        let home = dir.path();
        let file = path(home);
        let removed = || {
            let root = home.to_owned();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let remedy = load(&root).err().unwrap().to_string();
                assert!(remedy.contains("fusor logout --forget"));
                tx.send(forget(&root)).unwrap();
            });
            assert!(
                rx.recv_timeout(Duration::from_secs(3))
                    .expect("forget blocked")
                    .unwrap()
            );
            assert_eq!(
                file.symlink_metadata().unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        };
        let elsewhere = TempDir::new().unwrap();
        let target = elsewhere.path().join("keep");
        symlink(&target, &file).unwrap();
        removed();
        fs::write(&target, "untouched").unwrap();
        symlink(&target, &file).unwrap();
        removed();
        symlink(elsewhere.path(), &file).unwrap();
        removed();
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
        let _socket = UnixListener::bind(&file).unwrap();
        removed();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        removed();
        fs::create_dir(&file).unwrap();
        removed();
    }

    #[test]
    fn a_record_directory_with_contents_is_left_for_the_person_to_remove() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let file = path(home);
        fs::create_dir(&file).unwrap();
        let child = file.join(".keep");
        fs::write(&child, "untouched").unwrap();
        plant(&tmp_path(home), "stray", 0o600);
        let read = load(home).err().unwrap().to_string();
        let refused = forget(home).unwrap_err().to_string();
        assert_eq!(fs::read_to_string(child).unwrap(), "untouched");
        assert_eq!(fs::read_to_string(tmp_path(home)).unwrap(), "stray");
        assert_eq!(read, refused);
        assert!(read.contains(&file.display().to_string()));
        assert!(read.contains("directory with contents") && read.contains("Remove"));
        assert!(!read.contains("--forget") && !read.contains(".keep"));
    }

    #[test]
    fn a_stray_temporary_file_is_removed_and_never_read() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let mut signed_out = empty_record();
        signed_out.state = State::SignedOut;
        plant(&path(home), &render(&signed_out), 0o600);
        let tmp = tmp_path(home);
        let stray = render(&signed_in());
        plant(&tmp, &stray, 0o600);

        assert!(load(home).unwrap() == Some(signed_out.clone()));
        assert_eq!(fs::read_to_string(&tmp).unwrap(), stray);
        let locked = lock(home).unwrap();
        assert!(locked.load().unwrap() == Some(signed_out));
        assert!(!tmp.exists());

        fs::remove_file(path(home)).unwrap();
        plant(&tmp, &stray, 0o600);
        assert!(locked.load().unwrap().is_none());
        assert!(!tmp.exists());
    }

    #[test]
    fn a_lock_held_too_long_is_a_transient_error() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let held = lock(home).unwrap();
        held.write(&signed_in()).unwrap();
        let wait = Duration::from_millis(150);
        let start = Instant::now();
        let err = lock_within(home, wait).err().unwrap();
        assert!(start.elapsed() >= wait);
        assert!(matches!(err, StoreError::LockTimeout { .. }));
        assert!(err.is_transient());
        assert!(
            err.to_string()
                .contains(&lock_path(home).display().to_string())
        );
        assert!(err.to_string().contains("0.15 seconds"));
        assert!(load(home).unwrap() == Some(signed_in()));
        drop(held);
        assert!(lock_within(home, wait).is_ok());
        assert!(!StoreError::Damaged { path: path(home) }.is_transient());
    }

    #[test]
    fn a_pending_client_is_written_without_touching_the_sign_in() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        let locked = lock(dir.path()).unwrap();
        let client = "fake-new-client";
        let mut expected = empty_record();
        expected.pending_client = Some(client.into());
        locked.set_pending_client(client).unwrap();
        assert!(locked.load().unwrap() == Some(expected));

        let mut record = signed_in();
        record.pending_client = Some("fake-old-client".into());
        locked.write(&record).unwrap();
        locked.set_pending_client(client).unwrap();
        record.pending_client = Some(client.into());
        assert!(locked.load().unwrap() == Some(record));

        for (text, permissions, _) in unreadable() {
            plant(&file, &text, permissions);
            let expected = locked.load().err().unwrap();
            let error = locked.set_pending_client(client).err().unwrap();
            assert_eq!(
                std::mem::discriminant(&error),
                std::mem::discriminant(&expected)
            );
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
            assert_eq!(mode(&file), permissions);
        }
    }

    #[test]
    fn a_sign_in_is_ended_only_while_it_still_holds_the_refused_token() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        let locked = lock(dir.path()).unwrap();
        assert!(!locked.end_if_holds(REFRESH, true).unwrap());
        assert!(!file.exists());

        let mut record = signed_in();
        record.clients.insert("second".into(), "fake-second".into());
        record.pending_client = Some("fake-pending".into());
        let mut signed_out = record.clone();
        signed_out.state = State::SignedOut;
        signed_out.tokens = None;
        for (before, refused) in [
            (empty_record(), REFRESH),
            (signed_out, REFRESH),
            (record.clone(), "fake-other-refresh"),
        ] {
            locked.write(&before).unwrap();
            let bytes = fs::read(&file).unwrap();
            assert!(!locked.end_if_holds(refused, true).unwrap());
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }

        for drop_client in [false, true] {
            locked.write(&record).unwrap();
            assert!(locked.end_if_holds(REFRESH, drop_client).unwrap());
            let mut expected = record.clone();
            expected.state = State::Ended;
            expected.tokens = None;
            if drop_client {
                expected.clients.remove("first");
            }
            assert!(locked.load().unwrap() == Some(expected));
            let text = fs::read_to_string(&file).unwrap();
            assert!(!text.contains(ACCESS) && !text.contains(REFRESH));
            assert!(!locked.end_if_holds(REFRESH, true).unwrap());
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn the_host_id_and_client_ids_survive_sign_out() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let host = host_id_path(home);
        fs::write(&host, b"fake-host-id").unwrap();
        let mut record = signed_in();
        record.clients.insert("second".into(), "fake-second".into());
        record.pending_client = Some("fake-pending".into());
        let locked = lock(home).unwrap();
        locked.write(&record).unwrap();

        assert!(locked.sign_out().unwrap() == record.tokens.take());
        record.state = State::SignedOut;
        assert!(locked.load().unwrap() == Some(record));
        let text = fs::read_to_string(path(home)).unwrap();
        assert!(!text.contains(ACCESS) && !text.contains(REFRESH));
        assert_eq!(fs::read(&host).unwrap(), b"fake-host-id");
        drop(locked);

        assert!(forget(home).unwrap());
        assert!(!path(home).exists());
        assert_eq!(fs::read(&host).unwrap(), b"fake-host-id");
    }

    #[test]
    fn sign_out_writes_nothing_without_a_sign_in() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let locked = lock(home).unwrap();
        assert!(locked.sign_out().unwrap().is_none());
        assert!(!path(home).exists());
        let mut record = empty_record();
        record.pending_client = Some("fake-pending".into());
        locked.write(&record).unwrap();
        assert!(locked.sign_out().unwrap().is_none());
        assert!(locked.load().unwrap() == Some(record.clone()));

        record.state = State::Ended;
        locked.write(&record).unwrap();
        assert!(locked.sign_out().unwrap().is_none());
        record.state = State::SignedOut;
        assert!(locked.load().unwrap() == Some(record));
    }

    #[test]
    fn a_written_record_has_mode_0600_and_leaves_no_temporary() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("parent/fusor");
        let locked = lock(&home).unwrap();
        assert_eq!(mode(home.parent().unwrap()), 0o700);
        assert_eq!(mode(&home), 0o700);
        assert_eq!(mode(&lock_path(&home)), 0o600);
        locked.write(&signed_in()).unwrap();
        assert_eq!(mode(&path(&home)), 0o600);
        assert!(!tmp_path(&home).exists());
        assert!(load(&home).unwrap() == Some(signed_in()));
    }

    #[test]
    fn a_write_never_replaces_a_record_it_cannot_read() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let file = path(home);
        for (text, permissions, _) in unreadable() {
            plant(&file, &text, permissions);
            let expected = load(home).err().unwrap();
            let locked = lock(home).unwrap();
            let check_refusal = |err: StoreError| {
                assert_eq!(
                    std::mem::discriminant(&err),
                    std::mem::discriminant(&expected)
                );
                assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
                assert_eq!(mode(&file), permissions);
                assert!(!tmp_path(home).exists());
            };
            check_refusal(locked.write(&empty_record()).err().unwrap());
            check_refusal(locked.sign_out().err().unwrap());
            drop(locked);

            assert!(forget(home).unwrap());
            let locked = lock(home).unwrap();
            locked.write(&empty_record()).unwrap();
            assert!(locked.load().unwrap() == Some(empty_record()));
            locked.write(&signed_in()).unwrap();
            assert!(locked.load().unwrap() == Some(signed_in()));
        }
    }

    #[test]
    fn a_record_that_would_not_load_is_never_written() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let file = path(home);
        let locked = lock(home).unwrap();
        locked.write(&signed_in()).unwrap();
        let before = fs::read(&file).unwrap();

        let mut no_account = signed_in();
        no_account.account = None;
        let mut no_tokens = signed_in();
        no_tokens.tokens = None;
        let with_tokens = |state| {
            let mut record = signed_in();
            record.state = state;
            record
        };
        for record in [
            no_account,
            no_tokens,
            with_tokens(State::Ended),
            with_tokens(State::SignedOut),
            with_tokens(State::None),
        ] {
            let err = locked.write(&record).err().unwrap();
            let message = err.to_string();
            let StoreError::Io { error, .. } = err else {
                panic!("the file on disk is not at fault");
            };
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(!message.contains(ACCESS) && !message.contains(REFRESH));
            assert!(!message.contains("first") && !message.contains("fake-client"));
            assert_eq!(fs::read(&file).unwrap(), before);
            assert!(!tmp_path(home).exists());
            assert!(locked.load().unwrap() == Some(signed_in()));
        }
    }

    #[test]
    fn forget_works_under_a_lock_already_held() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let locked = lock(home).unwrap();
        locked.write(&signed_in()).unwrap();
        plant(&tmp_path(home), "stray", 0o600);
        let start = Instant::now();
        assert!(locked.forget().unwrap());
        assert!(start.elapsed() < LOCK_WAIT);
        assert!(!path(home).exists());
        assert!(!tmp_path(home).exists());
        // The lock is released, and with nothing left neither form finds a record.
        assert!(!lock_within(home, Duration::ZERO).unwrap().forget().unwrap());
        assert!(!forget(home).unwrap());
    }

    #[test]
    fn forget_removes_the_record_even_when_the_temporary_will_not_go() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let locked = lock(home).unwrap();
        locked.write(&signed_in()).unwrap();
        drop(locked);
        let tmp = tmp_path(home);
        fs::create_dir(&tmp).unwrap();

        let err = forget(home).err().unwrap();
        assert!(matches!(&err, StoreError::Io { path, .. } if *path == tmp));
        assert!(!path(home).exists());
        assert!(tmp.is_dir());
    }

    #[test]
    fn a_version_too_large_to_count_is_newer_not_damaged() {
        let dir = TempDir::new().unwrap();
        let file = path(dir.path());
        let record = |version: &str| {
            render(&signed_in()).replacen("\"version\": 1,", &format!("\"version\": {version},"), 1)
        };
        // Neither fits a u64, and each is greater than this version.
        for version in ["99999999999999999999999", "1e30", "2.0", "1.5"] {
            let text = record(version);
            assert!(text.contains(version));
            plant(&file, &text, 0o600);
            let err = load(dir.path()).err().unwrap();
            assert!(matches!(err, StoreError::Newer { .. }), "{version}");
            let message = err.to_string();
            assert!(message.contains("upgrade Fusor"));
            assert!(!message.contains(version));
            assert!(!message.contains(ACCESS) && !message.contains(REFRESH));
        }
        // No Fusor wrote these: version 1 is the integer 1.
        for version in ["1.0", "0.5", "-2", "-1e30", "\"2\""] {
            plant(&file, &record(version), 0o600);
            let err = load(dir.path()).err().unwrap();
            assert!(matches!(err, StoreError::Damaged { .. }), "{version}");
        }
    }

    #[test]
    fn the_file_names_are_the_ones_git_treats_as_secret() {
        assert_eq!([FILE, TMP_FILE], fusor_git::secret::TOKEN_FILE_NAMES);
        assert_eq!(FILE, "chatgpt-auth.json");
        assert_eq!(TMP_FILE, "chatgpt-auth.json.tmp");
    }
}
