//! The supervisor's journal, `sessions/<id>/journal.jsonl`: a second append-only file per
//! session with its own seq, the same record shape as the log and the same torn-tail
//! recovery (see `jsonl`).

use fusor_protocol::Timestamp;
use fusor_protocol::journal::{BranchState, JournalEntry};
use serde::{Deserialize, Serialize};

use crate::jsonl::{self, Record};
use crate::{LiveLock, SessionId, SessionStore, StoreError};

/// One line of the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecord {
    pub seq: u64,
    pub ts: Timestamp,
    pub schema: u32,
    pub entry: JournalEntry,
}

impl Record for JournalRecord {
    type Body = JournalEntry;
    const BODY: &'static str = "entry";
    const WHAT: &'static str = "journal entry";

    fn seq(&self) -> u64 {
        self.seq
    }

    fn schema(&self) -> u32 {
        self.schema
    }

    fn write_schema(body: &JournalEntry) -> u32 {
        match body {
            JournalEntry::TaskClaimed { role: Some(_), .. } => 10,
            JournalEntry::TaskClaimed { brief, .. } if !brief.skills.is_empty() => 9,
            JournalEntry::CriticPending { .. } | JournalEntry::TakeoverReview { .. } => 7,
            JournalEntry::TaskClaimed { brief, .. } if brief.skip_critic => 7,
            JournalEntry::SnapshotProgress { .. }
            | JournalEntry::ScoutInit {
                identity: Some(_), ..
            }
            | JournalEntry::ScoutInit {
                branch: Some(_), ..
            }
            | JournalEntry::SessionInit {
                branch: BranchState::Folder { .. },
                ..
            }
            | JournalEntry::LandingIntent {
                branch: BranchState::Folder { .. },
                ..
            } => 6,
            JournalEntry::CopyUnavailable { .. }
            | JournalEntry::ScoutInit { .. }
            | JournalEntry::ScoutChecked { .. } => 5,
            JournalEntry::TaskClaimed { envelope, .. } if envelope.base_sha.is_none() => 5,
            JournalEntry::TaskResult { result, .. } if result.base_sha.is_none() => 5,
            JournalEntry::PlanAccessStopped { .. } | JournalEntry::PlanAccessAnswer { .. } => 3,
            _ => 2,
        }
    }
}

impl SessionStore {
    /// Appends one entry to the locked session's journal, syncs it to disk and returns its seq.
    /// The caller must not start the effect the entry describes until this returns `Ok`.
    pub fn journal_append(&self, lock: &LiveLock, e: &JournalEntry) -> Result<u64, StoreError> {
        self.check_lock(lock)?;
        let id = lock.id();
        jsonl::append(&mut self.journals(), id, &self.journal_path(id), e).map(|(seq, _)| seq)
    }

    /// Reads the session's journal. A torn final line is dropped; any other bad line is an
    /// error. A session that never journalled has an empty journal.
    pub fn read_journal(&self, id: &SessionId) -> Result<Vec<JournalRecord>, StoreError> {
        jsonl::read_all(&self.journal_path(id), &self.session_dir(id))
    }

    /// The session's journal entries after byte `offset` (0, or an offset this returned
    /// before) and the offset after them, so a poll reads only what is new (Ruling T9). As
    /// [`SessionStore::read_journal`], a torn final line is not read. A missing journal
    /// is empty only at the start. Losing a previously read prefix is a read error.
    pub fn read_journal_from(
        &self,
        id: &SessionId,
        offset: u64,
    ) -> Result<(Vec<JournalRecord>, u64), StoreError> {
        jsonl::read_from(&self.journal_path(id), &self.session_dir(id), offset)
    }

    fn journal_path(&self, id: &SessionId) -> std::path::PathBuf {
        self.session_dir(id).join("journal.jsonl")
    }
}
