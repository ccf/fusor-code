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
    /// Sessions skipped because of an error, as (directory name, error message).
    pub errors: Vec<(String, String)>,
}

impl SessionStore {
    /// Removes sessions whose last activity is more than `max_age` before `now`, except those
    /// whose live lock is held.
    ///
    /// Last activity is the latest of `meta.created_at` and the modification times of the
    /// session directory and its log. Entries in `sessions/` that are not session ids in
    /// canonical form are left alone. An error on one session skips it, records it in
    /// `GcReport::errors` and moves on.
    pub fn gc(&self, max_age: Duration, now: DateTime<Utc>) -> Result<GcReport, StoreError> {
        let max_age = TimeDelta::from_std(max_age).unwrap_or(TimeDelta::MAX);
        let mut report = GcReport::default();
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // Only the canonical form the store writes, so other names are never removed.
            let Some(id) = name
                .parse::<SessionId>()
                .ok()
                .filter(|id| id.to_string() == name)
            else {
                continue;
            };
            match self.collect(id, &entry.path(), max_age, now) {
                Ok(Collected::Kept) => {}
                Ok(Collected::Live) => report.kept_live.push(id),
                Ok(Collected::Removed(bytes)) => {
                    report.removed.push(id);
                    report.bytes_freed += bytes;
                }
                Err(e) => report.errors.push((name, e.to_string())),
            }
        }
        report.removed.sort();
        report.kept_live.sort();
        report.errors.sort();
        Ok(report)
    }

    /// Removes one session if it is old and not live.
    fn collect(
        &self,
        id: SessionId,
        dir: &Path,
        max_age: TimeDelta,
        now: DateTime<Utc>,
    ) -> io::Result<Collected> {
        if !fs::symlink_metadata(dir)?.is_dir() || now - last_activity(dir)? <= max_age {
            return Ok(Collected::Kept);
        }
        // Holding the lock while removing keeps the session from being reopened mid-way.
        let lock = match OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("live.lock"))
        {
            Ok(f) => Some(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(f) = &lock {
            match f.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Ok(Collected::Live),
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        let bytes = dir_size(dir)?;
        fs::remove_dir_all(dir)?;
        self.logs().remove(&id);
        Ok(Collected::Removed(bytes))
    }
}

enum Collected {
    Kept,
    Live,
    Removed(u64),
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
