//! Removal of old sessions.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use fusor_protocol::SessionMeta;

use crate::{SessionId, SessionStore, StoreError};

/// What a gc pass did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GcReport {
    /// Sessions removed, in id (creation) order.
    pub removed: Vec<SessionId>,
    /// Sessions old enough to remove but kept because their live lock is held.
    pub kept_live: Vec<SessionId>,
    pub bytes_freed: u64,
}

impl SessionStore {
    /// Removes sessions whose last activity is more than `max_age` before `now`, except those
    /// whose live lock is held.
    ///
    /// Last activity is the latest of `meta.created_at` and the modification times of the
    /// session directory and its log. Entries in `sessions/` that are not session ids are
    /// left alone.
    pub fn gc(&self, max_age: Duration, now: DateTime<Utc>) -> Result<GcReport, StoreError> {
        let max_age = TimeDelta::from_std(max_age).unwrap_or(TimeDelta::MAX);
        let mut report = GcReport::default();
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<SessionId>().ok())
            else {
                continue;
            };
            let dir = entry.path();
            if !entry.file_type()?.is_dir() || now - last_activity(&dir)? <= max_age {
                continue;
            }
            // Holding the lock while removing keeps the session from being reopened mid-way.
            let lock = match OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join("live.lock"))
            {
                Ok(f) => Some(f),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            if let Some(f) = &lock {
                match f.try_lock() {
                    Ok(()) => {}
                    Err(fs::TryLockError::WouldBlock) => {
                        report.kept_live.push(id);
                        continue;
                    }
                    Err(fs::TryLockError::Error(e)) => return Err(e.into()),
                }
            }
            report.bytes_freed += dir_size(&dir)?;
            fs::remove_dir_all(&dir)?;
            self.logs().remove(&id);
            report.removed.push(id);
        }
        report.removed.sort();
        report.kept_live.sort();
        Ok(report)
    }
}

fn last_activity(dir: &Path) -> io::Result<DateTime<Utc>> {
    let mut last: DateTime<Utc> = fs::metadata(dir)?.modified()?.into();
    if let Ok(m) = fs::metadata(dir.join("log.jsonl")) {
        last = last.max(m.modified()?.into());
    }
    if let Some(meta) = fs::read(dir.join("meta.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<SessionMeta>(&b).ok())
    {
        last = last.max(meta.created_at);
    }
    Ok(last)
}

fn dir_size(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        total += if meta.is_dir() {
            dir_size(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(total)
}
