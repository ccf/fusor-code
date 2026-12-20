//! Removal of old sessions.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fusor_protocol::{SessionMeta, Timestamp, timestamp};
use time::SignedDuration;

use crate::{Flock, SCOUT_INDEX_PREFIX, SessionId, SessionStore, StoreError, read_meta};

/// What a gc pass did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GcReport {
    /// Sessions removed, in id (creation) order.
    pub removed: Vec<SessionId>,
    /// Sessions old enough to remove but kept because they are live: their own lock is held,
    /// or, for a child session, its parent's, or, for a parent, a child's.
    pub kept_live: Vec<SessionId>,
    /// Includes abandoned scout indexes removed from retained sessions.
    pub bytes_freed: u64,
    /// Sessions skipped because of an error, as (directory name, error message).
    pub errors: Vec<(String, String)>,
}

impl SessionStore {
    /// Removes sessions whose last activity is more than `max_age` before `now`, except live
    /// ones. A session is live while its lock is held; a child session is also live while its
    /// parent's lock is held, and a parent is kept while any child is live.
    /// Also discard abandoned scout indexes from idle sessions of any age.
    ///
    /// A child is created only under its parent's lock, so once gc holds a session's lock no
    /// new child of it can appear; gc then looks for children created since its scan before
    /// removing it. A session whose meta cannot be read is kept and reported; while one is
    /// live, or its lock cannot be probed, its parent is unknown, so no session that could be
    /// its parent (any session not known to be a child) is removed. A free one stays locked
    /// by gc for the whole pass, so it cannot become live unseen.
    ///
    /// Last activity is the latest of `meta.created_at` and the modification times of the
    /// session directory, its log and its journal. Entries in `sessions/` that are not session ids in
    /// canonical form are left alone. An error on one session skips it, records it in
    /// `GcReport::errors` and moves on.
    pub fn gc(&self, max_age: Duration, now: Timestamp) -> Result<GcReport, StoreError> {
        self.gc_with(max_age, now, || {})
    }

    /// `gc`, running `after_scan` between the scan and the removals, so tests can race it.
    pub(crate) fn gc_with(
        &self,
        max_age: Duration,
        now: Timestamp,
        after_scan: impl FnOnce(),
    ) -> Result<GcReport, StoreError> {
        self.gc_with_hooks(max_age, now, after_scan, || {})
    }

    /// `gc_with`, also running `before_remove` just before each removal, with the session's
    /// locks held, so tests can probe them.
    pub(crate) fn gc_with_hooks(
        &self,
        max_age: Duration,
        now: Timestamp,
        after_scan: impl FnOnce(),
        mut before_remove: impl FnMut(),
    ) -> Result<GcReport, StoreError> {
        let age = Age {
            max: timestamp::from_std(max_age).unwrap_or(SignedDuration::milliseconds(i64::MAX)),
            now,
        };
        let mut report = GcReport::default();
        let mut found: Vec<(String, SessionId, PathBuf)> = Vec::new();
        let mut parents: HashMap<SessionId, SessionId> = HashMap::new();
        // Locks of unreadable sessions that were free, held for the pass so none becomes live
        // unseen, and whether any was live.
        let mut pinned: Vec<Flock> = Vec::new();
        let mut unreadable_live = false;
        // Every session whose meta the scan read, or found unreadable (those are pinned or held
        // back). One with no meta yet is left out, so the rescan looks at it again.
        let mut scanned: HashSet<SessionId> = HashSet::new();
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
                    // A directory with no meta yet stays unscanned, so the rescan reads it again.
                    Ok(None) => {}
                    Ok(Some(meta)) => {
                        scanned.insert(id);
                        if let Some(p) = meta.parent.and_then(|p| p.session.parse().ok()) {
                            parents.insert(id, p);
                        }
                    }
                    Err(e) => {
                        scanned.insert(id);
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
                            Err(lock_err) => {
                                // Whether it runs cannot be told: count it as live.
                                unreadable_live = true;
                                format!(
                                    "{e}; its lock cannot be probed ({lock_err}), so no \
                                     session that may be its parent is removed"
                                )
                            }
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
            let candidate = Candidate {
                id,
                dir: &dir,
                related: &related,
                hold_back,
            };
            match self.collect(&candidate, &scanned, age, &mut before_remove) {
                Ok(Collected::Kept(bytes)) => report.bytes_freed += bytes,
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

    /// Removes one session if it is old and neither it nor a related session (its parent and
    /// its children, known or created since the scan) is live.
    fn collect(
        &self,
        candidate: &Candidate<'_>,
        scanned: &HashSet<SessionId>,
        age: Age,
        before_remove: &mut dyn FnMut(),
    ) -> io::Result<Collected> {
        let Candidate {
            id,
            dir,
            related,
            hold_back,
        } = *candidate;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Ok(Collected::Kept(0));
        }
        let old = age.now - last_activity(dir)? > age.max;
        if !old && (!scanned.contains(&id) || scout_indexes(dir)?.is_empty()) {
            return Ok(Collected::Kept(0));
        }
        let live = if old {
            Collected::Live
        } else {
            Collected::Kept(0)
        };
        if hold_back {
            return Ok(live);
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
                // No session lock: only the existing whole-session cleanup
                // for expired, incomplete creations is safe.
                Probe::Free(None) if !old && held.is_empty() => return Ok(Collected::Kept(0)),
                Probe::Free(f) => held.extend(f),
                Probe::Held => return Ok(live),
            }
        }
        if !old {
            // Recheck the spill directory under the locks. This removes only
            // the session's own temporary indexes, never the session itself.
            return Ok(Collected::Kept(discard_scout_indexes(dir)?));
        }
        // A child created since the scan was created under this session's lock, which is now
        // ours, so the children are final: look for any the scan missed. This reads the
        // sessions directory once per removal, O(N^2) over a pass.
        for (_, child_dir) in self.unscanned(scanned)? {
            match read_meta(&child_dir) {
                Ok(Some(m))
                    if m.parent
                        .as_ref()
                        .is_none_or(|p| p.session != id.to_string()) =>
                {
                    continue;
                }
                // No meta: a creation still writing it, which cannot be a child of ours, since
                // a child is created whole under our lock. Neither keep nor lock it, so its
                // creator never waits on gc.
                Ok(None) => continue,
                // Unreadable, or naming us: it may be a running child.
                Ok(Some(_)) | Err(_) => {}
            }
            match try_lock(&child_dir.join("live.lock"))? {
                Probe::Free(f) => held.extend(f),
                Probe::Held => return Ok(Collected::Live),
            }
        }
        before_remove();
        let bytes = dir_size(dir)?;
        fs::remove_dir_all(dir)?;
        self.logs().remove(&id);
        self.journals().remove(&id);
        drop(held);
        Ok(Collected::Removed(bytes))
    }
}

impl SessionStore {
    /// Session directories that were not in gc's scan.
    fn unscanned(&self, scanned: &HashSet<SessionId>) -> io::Result<Vec<(SessionId, PathBuf)>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(SessionId::from_dir_name)
            else {
                continue;
            };
            if !scanned.contains(&id) && entry.file_type()?.is_dir() {
                out.push((id, entry.path()));
            }
        }
        Ok(out)
    }
}

/// A session gc may remove.
struct Candidate<'a> {
    id: SessionId,
    dir: &'a Path,
    /// Its parent and its known children.
    related: &'a [SessionId],
    /// Count it as live if it is old, because an unreadable live session may be its child.
    hold_back: bool,
}

/// How old a session must be for gc to remove it: last activity more than `max` before `now`.
#[derive(Clone, Copy)]
struct Age {
    max: SignedDuration,
    now: Timestamp,
}

pub(crate) enum Probe {
    /// Not held by anyone else: the lock, now ours, or `None` if there is no lock file.
    Free(Option<Flock>),
    Held,
}

/// Takes the lock at `path` if it is free.
pub(crate) fn try_lock(path: &Path) -> io::Result<Probe> {
    let f = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Probe::Free(None)),
        Err(e) => return Err(e),
    };
    match f.try_lock() {
        Ok(()) => Ok(Probe::Free(Some(Flock(f)))),
        Err(fs::TryLockError::WouldBlock) => Ok(Probe::Held),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

enum Collected {
    Kept(u64),
    Live,
    Removed(u64),
}

/// Only real directories directly under a session's real spill directory
/// belong to this cleanup. A missing spill directory is valid in older stores.
pub(crate) fn scout_indexes(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let spill = dir.join("spill");
    let lock = dir.join("live.lock");
    for (path, is_dir) in [(dir, true), (&spill, true), (&lock, false)] {
        match fs::symlink_metadata(path) {
            Ok(meta) if (is_dir && meta.is_dir()) || (!is_dir && meta.is_file()) => {}
            Ok(_) => return Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
    }
    let mut indexes = Vec::new();
    for entry in fs::read_dir(spill)? {
        let entry = entry?;
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(SCOUT_INDEX_PREFIX.as_bytes())
            && entry.file_type()?.is_dir()
        {
            indexes.push(entry.path());
        }
    }
    Ok(indexes)
}

/// The caller holds the session's live lock. Directory entries and
/// remove_dir_all do not follow links within the abandoned directory.
pub(crate) fn discard_scout_indexes(dir: &Path) -> io::Result<u64> {
    let mut bytes = 0;
    for path in scout_indexes(dir)? {
        bytes += dir_size(&path)?;
        fs::remove_dir_all(path)?;
    }
    Ok(bytes)
}

fn last_activity(dir: &Path) -> io::Result<Timestamp> {
    let mut last: Timestamp = fs::metadata(dir)?.modified()?.into();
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
