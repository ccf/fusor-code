//! The append-only session log, `sessions/<id>/log.jsonl`: the conversation, one linear
//! request history per session. The record format and torn-tail recovery are in `jsonl`.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use fusor_protocol::LogEvent;
use serde::{Deserialize, Serialize};

use crate::jsonl::{self, Record};
use crate::{LiveLock, SessionId, SessionStore, StoreError};

/// One line of the session log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub schema: u32,
    pub event: LogEvent,
}

impl Record for LogRecord {
    type Body = LogEvent;
    const BODY: &'static str = "event";
    const WHAT: &'static str = "log event";

    fn seq(&self) -> u64 {
        self.seq
    }

    fn schema(&self) -> u32 {
        self.schema
    }
}

impl SessionStore {
    /// Appends one record to the locked session's log, syncs it to disk and returns its seq.
    pub fn append(&self, lock: &LiveLock, ev: &LogEvent) -> Result<u64, StoreError> {
        self.check_lock(lock)?;
        let id = lock.id();
        jsonl::append(&mut self.logs(), id, &self.log_path(id), ev)
    }

    /// The session's log file, for readers that follow it as it grows. Only complete
    /// lines (ending in a newline) are committed records.
    pub fn log_path(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("log.jsonl")
    }

    /// Reads the session's log. A torn final line is dropped; any other bad line is an error.
    pub fn read_log(&self, id: &SessionId) -> Result<Vec<LogRecord>, StoreError> {
        jsonl::read_all(&self.log_path(id), &self.session_dir(id))
    }
}
