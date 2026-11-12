//! Removal of old sessions.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use fusor_protocol::SessionMeta;

use crate::{SessionId, SessionStore, StoreError, read_meta};

/// What a gc pass did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GcReport {
    /// Sessions removed, in id (creation) order.
    pub removed: Vec<SessionId>,
    /// Sessions old enough to remove but kept because they are live: their own lock is held,
    /// or, for a child session, its parent's, or, for a parent, a child's.
    pub kept_live: Vec<SessionId>,
    pub bytes_freed: u64,
    /// Sessions skipped because of an error, as (directory name, error message).
    pub errors: Vec<(String, String)>,
}

impl SessionStore {
    /// Removes sessions whose last activity is more than `max_age` before `now`, except live
    /// ones. A session is live while its lock is held; a child session is also live while its
    /// parent's lock is held, and a parent is kept while any child is live.
    ///
    /// gc holds the store's gc lock exclusively for the whole pass, so no child session is
    /// created between its scan and its removals. A session whose meta cannot be read is
    /// kept and reported; while one is live, its parent is unknown, so no session that could
    /// be its parent (any session not known to be a child) is removed.
    ///
    /// Last activity is the latest of `meta.created_at` and the modification times of the
    /// session directory, its log and its journal. Entries in `sessions/` that are not session ids in
    /// canonical form are left alone. An error on one session skips it, records it in
    /// `GcReport::errors` and moves on.
    pub fn gc(&self, max_age: Duration, now: DateTime<Utc>) -> Result<GcReport, StoreError> {
        self.gc_with(max_age, now, || {})
    }

    /// `gc`, running `after_scan` between the scan and the removals, so tests can race it.
    pub(crate) fn gc_with(
        &self,
        max_age: Duration,
        now: DateTime<Utc>,
        after_scan: impl FnOnce(),
    ) -> Result<GcReport, StoreError> {
        let _gc_hold = self.gc_lock(true)?;
        let max_age = TimeDelta::from_std(max_age).unwrap_or(TimeDelta::MAX);
        let mut report = GcReport::default();
        let mut found: Vec<(String, SessionId, PathBuf)> = Vec::new();
        let mut parents: HashMap<SessionId, SessionId> = HashMap::new();
        // Locks of unreadable sessions that were free, held for the pass so none becomes live
        // unseen, and whether any was live.
        let mut pinned: Vec<File> = Vec::new();
        let mut unreadable_live = false;
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // Only the canonical form the store writes, so other names are never removed.
            let Some(id) = SessionId::from_dir_name(&name) else {
                continue;
            };
            let dir = entry.path();
            // Who is whose parent, from each session's meta. A session whose meta cannot be
            // read may be the child of a live lead, so it is kept and reported. One with no
            // meta at all is a creation that crashed before writing it.
            if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                match read_meta(&dir) {
                    Ok(meta) => {
                        if let Some(p) = meta
                            .and_then(|m| m.parent)
                            .and_then(|p| p.session.parse().ok())
                        {
                            parents.insert(id, p);
                        }
                    }
                    Err(e) => {
                        let e = match try_lock(&dir.join("live.lock")) {
                            Ok(Probe::Free(f)) => {
                                pinned.extend(f);
                                e
                            }
                            Ok(Probe::Held) => {
                                unreadable_live = true;
                                format!(
                                    "{e}; the session is live, so no session that may be its \
                                     parent is removed"
                                )
                            }
                            Err(lock_err) => format!("{e}; its lock: {lock_err}"),
                        };
                        report.errors.push((name, e));
                        continue;
                    }
                }
            }
            found.push((name, id, dir));
        }
        let mut children: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
        for (child, parent) in &parents {
            children.entry(*parent).or_default().push(*child);
        }
        after_scan();
        for (name, id, dir) in found {
            let may_be_a_parent = !parents.contains_key(&id);
            let hold_back = unreadable_live && may_be_a_parent;
            let mut related: Vec<SessionId> = parents.get(&id).copied().into_iter().collect();
            related.extend(children.get(&id).into_iter().flatten().copied());
            match self.collect(id, &dir, &related, hold_back, max_age, now) {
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
        drop(pinned);
        Ok(report)
    }

    /// Removes one session if it is old and neither it nor a `related` session (its parent and
    /// its children) is live. `hold_back` counts an old session as live regardless.
    fn collect(
        &self,
        id: SessionId,
        dir: &Path,
        related: &[SessionId],
        hold_back: bool,
        max_age: TimeDelta,
        now: DateTime<Utc>,
    ) -> io::Result<Collected> {
        if !fs::symlink_metadata(dir)?.is_dir() || now - last_activity(dir)? <= max_age {
            return Ok(Collected::Kept);
        }
        if hold_back {
            return Ok(Collected::Live);
        }
        // Holding the locks while removing keeps the session from being reopened mid-way, and
        // its parent or a child from starting meanwhile.
        let mut held = Vec::new();
        for lock in std::iter::once(dir.join("live.lock")).chain(
            related
                .iter()
                .map(|r| self.session_dir(r).join("live.lock")),
        ) {
            match try_lock(&lock)? {
                Probe::Free(f) => held.extend(f),
                Probe::Held => return Ok(Collected::Live),
            }
        }
        let bytes = dir_size(dir)?;
        fs::remove_dir_all(dir)?;
        self.logs().remove(&id);
        self.journals().remove(&id);
        drop(held);
        Ok(Collected::Removed(bytes))
    }
}

enum Probe {
    /// Not held by anyone else: the file, now locked by us, or `None` if there is none.
    Free(Option<File>),
    Held,
}

/// Takes the lock at `path` if it is free.
fn try_lock(path: &Path) -> io::Result<Probe> {
    let f = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Probe::Free(None)),
        Err(e) => return Err(e),
    };
    match f.try_lock() {
        Ok(()) => Ok(Probe::Free(Some(f))),
        Err(fs::TryLockError::WouldBlock) => Ok(Probe::Held),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

enum Collected {
    Kept,
    Live,
    Removed(u64),
}

fn last_activity(dir: &Path) -> io::Result<DateTime<Utc>> {
    let mut last: DateTime<Utc> = fs::metadata(dir)?.modified()?.into();
    for file in ["log.jsonl", "journal.jsonl"] {
        if let Ok(m) = fs::metadata(dir.join(file)) {
            last = last.max(m.modified()?.into());
        }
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
