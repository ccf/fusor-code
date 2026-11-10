//! The append-only session log, `sessions/<id>/log.jsonl`.
//!
//! A record is committed once its line, newline included, is on disk. A crash mid-append
//! leaves a torn final line: bytes after the last newline, or a final line that is not JSON.
//! Reads drop it, and the next append truncates the file back to the end of the last good
//! record before writing. A terminated line that is valid JSON but not a readable record was
//! committed, so it is `NewerSchema` or `Corrupt` and is never dropped; so is a bad line
//! followed by another line.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use chrono::{DateTime, Utc};
use fusor_protocol::LogEvent;
use serde::{Deserialize, Serialize};

use crate::{LiveLock, SCHEMA_VERSION, SessionId, SessionStore, StoreError, fsync_dir};

/// One line of the session log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub schema: u32,
    pub event: LogEvent,
}

/// The serialized form of a record being appended, borrowing its event.
#[derive(Serialize)]
struct RecordOut<'a> {
    seq: u64,
    ts: DateTime<Utc>,
    schema: u32,
    event: &'a LogEvent,
}

/// An open log and where the next record goes.
#[derive(Debug)]
pub(crate) struct Writer {
    file: File,
    next_seq: u64,
    /// The end of the last good record, which is the file's length after recovery.
    end: u64,
}

impl Writer {
    /// Opens or creates the log, scans it and truncates a torn final line.
    fn recover(path: &Path) -> Result<Self, StoreError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            // The log may be new: make its directory entry durable.
            fsync_dir(path.parent().expect("log has a parent"))?;
        }
        let scan = scan(&file, path, false)?;
        if len > scan.end {
            file.set_len(scan.end)?;
            file.sync_all()?;
        }
        Ok(Writer {
            file,
            next_seq: scan.next_seq,
            end: scan.end,
        })
    }
}

struct Scan {
    records: Vec<LogRecord>,
    next_seq: u64,
    end: u64,
}

/// Parses the log, keeping the records if `keep` is set.
fn scan(file: &File, path: &Path, keep: bool) -> Result<Scan, StoreError> {
    let mut reader = BufReader::new(file);
    let mut out = Scan {
        records: Vec::new(),
        next_seq: 0,
        end: 0,
    };
    let mut line = Vec::new();
    // A line that failed to parse: an error only if another line follows it.
    let mut bad: Option<String> = None;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if let Some(msg) = bad.take() {
            return Err(StoreError::Corrupt(msg));
        }
        if line.last() != Some(&b'\n') {
            // Unterminated, so the append that wrote it never finished.
            break;
        }
        let rec = match serde_json::from_slice::<LogRecord>(&line) {
            Ok(rec) => rec,
            Err(e) => match serde_json::from_slice::<serde_json::Value>(&line) {
                // Valid JSON on a terminated line is a committed record, never a torn write:
                // a newer Fusor's record, or a damaged one. Refuse it rather than drop it.
                Ok(v) => {
                    let schema = v.get("schema").and_then(serde_json::Value::as_u64);
                    if let Some(found) = schema.filter(|s| *s > u64::from(SCHEMA_VERSION)) {
                        return Err(StoreError::NewerSchema {
                            found: u32::try_from(found).unwrap_or(u32::MAX),
                            supported: SCHEMA_VERSION,
                        });
                    }
                    return Err(StoreError::Corrupt(format!(
                        "{}: record for seq {} does not parse: {e}",
                        path.display(),
                        out.next_seq
                    )));
                }
                Err(_) => {
                    bad = Some(format!(
                        "{}: line for seq {} is not JSON: {e}",
                        path.display(),
                        out.next_seq
                    ));
                    continue;
                }
            },
        };
        if rec.schema > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema {
                found: rec.schema,
                supported: SCHEMA_VERSION,
            });
        }
        if rec.seq != out.next_seq {
            return Err(StoreError::Corrupt(format!(
                "{}: expected seq {}, found {}",
                path.display(),
                out.next_seq,
                rec.seq
            )));
        }
        out.next_seq += 1;
        out.end += n as u64;
        if keep {
            out.records.push(rec);
        }
    }
    Ok(out)
}

impl SessionStore {
    /// Appends one record to the locked session's log, syncs it to disk and returns its seq.
    pub fn append(&self, lock: &LiveLock, ev: &LogEvent) -> Result<u64, StoreError> {
        let id = lock.id();
        let path = self.log_path(id);
        let mut logs = self.logs();
        // Something other than this writer changed the file, such as a torn line left by a
        // crashed process: scan it again rather than write after it.
        if let Some(w) = logs.get(id)
            && w.file.metadata()?.len() != w.end
        {
            logs.remove(id);
        }
        let w = match logs.get_mut(id) {
            Some(w) => w,
            None => logs.entry(*id).or_insert(Writer::recover(&path)?),
        };
        let seq = w.next_seq;
        let mut line = serde_json::to_vec(&RecordOut {
            seq,
            ts: Utc::now(),
            schema: SCHEMA_VERSION,
            event: ev,
        })
        .map_err(|e| StoreError::Corrupt(format!("serializing log event: {e}")))?;
        line.push(b'\n');
        if let Err(e) = w
            .file
            .write_all_at(&line, w.end)
            .and_then(|()| w.file.sync_data())
        {
            // The file may now hold part or all of the line. Cut it back so a retry neither
            // glues onto it nor duplicates it; if that fails too, the next append recovers.
            let _ = w.file.set_len(w.end).and_then(|()| w.file.sync_data());
            logs.remove(id);
            return Err(e.into());
        }
        w.end += line.len() as u64;
        w.next_seq += 1;
        Ok(seq)
    }

    /// The session's log file, for readers that follow it as it grows. Only complete
    /// lines (ending in a newline) are committed records.
    pub fn log_path(&self, id: &SessionId) -> std::path::PathBuf {
        self.session_dir(id).join("log.jsonl")
    }

    /// Reads the session's log. A torn final line is dropped; any other bad line is an error.
    pub fn read_log(&self, id: &SessionId) -> Result<Vec<LogRecord>, StoreError> {
        let path = self.log_path(id);
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound && self.session_dir(id).is_dir() => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e.into()),
        };
        Ok(scan(&file, &path, true)?.records)
    }
}
