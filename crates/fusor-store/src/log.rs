//! The append-only session log, `sessions/<id>/log.jsonl`: the conversation, one linear
//! request history per session. The record format and torn-tail recovery are in `jsonl`.

use std::path::PathBuf;

use fusor_protocol::journal::PlanCause;
use fusor_protocol::{LogEvent, SessionOutcome, Timestamp};
use serde::{Deserialize, Serialize};

use crate::jsonl::{self, Record};
use crate::{LiveLock, SessionId, SessionStore, StoreError};

/// One line of the session log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub seq: u64,
    pub ts: Timestamp,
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

    fn write_schema(body: &LogEvent) -> u32 {
        match body {
            LogEvent::RoleDisabled { .. } => 8,
            LogEvent::ReplyReleased { .. }
            | LogEvent::ModelTurn { draft: Some(_), .. }
            | LogEvent::CriticChanged { .. }
            | LogEvent::CriticStarted { .. }
            | LogEvent::CriticRequested { .. }
            | LogEvent::CriticFinished { .. }
            | LogEvent::CriticSkipped { .. }
            | LogEvent::CriticFixed { .. }
            | LogEvent::CriticCall { .. }
            | LogEvent::HistoryMessage {
                review: Some(_), ..
            } => 7,
            LogEvent::ScoutObservation { .. } => 5,
            LogEvent::CompactionStarted { model: Some(_), .. }
            | LogEvent::ModelTurn {
                compaction: Some(_),
                ..
            }
            | LogEvent::ProviderError {
                compaction: Some(_),
                ..
            }
            | LogEvent::HistoryReplaced { id: Some(_), .. }
            | LogEvent::CompactionClosed { .. } => 4,
            LogEvent::ModelTurn {
                request, billing, ..
            } if billing.is_some() || request.max_tokens.is_none() => 3,
            LogEvent::ProviderError { class, billing, .. }
                if billing.is_some() || PlanCause::of(class).is_some() =>
            {
                3
            }
            LogEvent::SessionEnded {
                outcome: SessionOutcome::Paused { class } | SessionOutcome::Failed { class },
            } if PlanCause::of(class).is_some() => 3,
            _ => 2,
        }
    }
}

impl SessionStore {
    /// Appends one record to the locked session's log, syncs it to disk and returns its seq.
    pub fn append(&self, lock: &LiveLock, ev: &LogEvent) -> Result<u64, StoreError> {
        self.check_lock(lock)?;
        let id = lock.id();
        let seq = jsonl::append(&mut self.logs(), id, &self.log_path(id), ev)?;
        if let LogEvent::HistoryMessage {
            instructions: Some(placements),
            ..
        } = ev
        {
            // The log has committed. A cache failure must never cause an append retry.
            let _ = self.record_skill_usage(id, placements);
        }
        Ok(seq)
    }

    /// The session's log file, for readers that follow it as it grows. Only complete
    /// lines (ending in a newline) are committed records.
    pub fn log_path(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("log.jsonl")
    }

    /// Offset immediately after the last committed record. A resumed
    /// stream starts here, even when the next append repairs a torn line.
    pub fn log_end(&self, id: &SessionId) -> Result<u64, StoreError> {
        self.read_log_with_end(id).map(|(_, offset)| offset)
    }

    /// Capture the exact stream boundary in the same read as the records
    /// used for recovery, before any recovery writes repair a torn tail.
    pub fn read_log_with_end(&self, id: &SessionId) -> Result<(Vec<LogRecord>, u64), StoreError> {
        self.read_log_from(id, 0)
    }

    /// Follow the committed log from a previous read's end, as for
    /// [`Self::read_journal_from`]. Leave a torn tail for the next read.
    pub fn read_log_from(
        &self,
        id: &SessionId,
        offset: u64,
    ) -> Result<(Vec<LogRecord>, u64), StoreError> {
        jsonl::read_from(&self.log_path(id), &self.session_dir(id), offset)
    }

    /// Reads the session's log. A torn final line is dropped; any other bad line is an error.
    pub fn read_log(&self, id: &SessionId) -> Result<Vec<LogRecord>, StoreError> {
        jsonl::read_all(&self.log_path(id), &self.session_dir(id))
    }
}
