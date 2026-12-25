//! Append-only files of `{seq, ts, schema, <body>}` records, one per line, shared by the session
//! log and the journal.
//!
//! A record is committed once its line, newline included, is on disk. A crash mid-append
//! leaves a torn final line: bytes after the last newline, or a final line that is not JSON.
//! Reads drop it, and the next append truncates the file back to the end of the last good
//! record before writing. A terminated line that is valid JSON but not a readable record was
//! committed, so it is `NewerSchema` or `Corrupt` and is never dropped; so is a bad line
//! followed by another line.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::marker::PhantomData;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use fusor_protocol::Timestamp;
use serde::de::DeserializeOwned;
use serde::ser::{Serialize, SerializeStruct, Serializer};

use crate::{SCHEMA_VERSION, SessionId, StoreError, fsync_dir};

/// A record type stored one per line.
pub(crate) trait Record: DeserializeOwned {
    /// What a record carries besides its header.
    type Body: Serialize + ?Sized;
    /// The key the body is stored under.
    const BODY: &'static str;
    /// What the body is called in error messages.
    const WHAT: &'static str;

    fn seq(&self) -> u64;
    fn schema(&self) -> u32;
    fn write_schema(body: &Self::Body) -> u32;
}

/// The serialized form of a record being appended, borrowing its body.
struct RecordOut<'a, T: ?Sized> {
    seq: u64,
    ts: Timestamp,
    schema: u32,
    key: &'static str,
    body: &'a T,
}

impl<T: Serialize + ?Sized> Serialize for RecordOut<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("Record", 4)?;
        st.serialize_field("seq", &self.seq)?;
        st.serialize_field("ts", &self.ts)?;
        st.serialize_field("schema", &self.schema)?;
        st.serialize_field(self.key, self.body)?;
        st.end()
    }
}

/// An open file and where the next record goes.
#[derive(Debug)]
pub(crate) struct Writer<R> {
    file: File,
    next_seq: u64,
    /// The end of the last good record, which is the file's length after recovery.
    end: u64,
    _record: PhantomData<fn() -> R>,
}

impl<R: Record> Writer<R> {
    /// Opens or creates the file, scans it and truncates a torn final line.
    fn recover(path: &Path, supported: u32) -> Result<Self, StoreError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            // The file may be new: make its directory entry durable.
            fsync_dir(path.parent().expect("record files have a parent"))?;
        }
        let scan = scan::<R>(&file, path, false, 0, supported)?;
        if len > scan.end {
            file.set_len(scan.end)?;
            file.sync_all()?;
        }
        Ok(Writer {
            file,
            next_seq: scan.next_seq,
            end: scan.end,
            _record: PhantomData,
        })
    }
}

/// Appends one record to the session's file at `path`, syncs it and returns its seq and time.
/// `writers` caches the open file between appends.
pub(crate) fn append<R: Record>(
    writers: &mut HashMap<SessionId, Writer<R>>,
    id: &SessionId,
    path: &Path,
    body: &R::Body,
) -> Result<(u64, Timestamp), StoreError> {
    // Something other than this writer changed the file, such as a torn line left by a
    // crashed process: scan it again rather than write after it.
    if let Some(w) = writers.get(id)
        && w.file.metadata()?.len() != w.end
    {
        writers.remove(id);
    }
    let w = match writers.get_mut(id) {
        Some(w) => w,
        None => writers
            .entry(*id)
            .or_insert(Writer::recover(path, SCHEMA_VERSION)?),
    };
    let seq = w.next_seq;
    let ts = Timestamp::now();
    let mut line = serde_json::to_vec(&RecordOut {
        seq,
        ts,
        schema: R::write_schema(body),
        key: R::BODY,
        body,
    })
    .map_err(|e| StoreError::Corrupt(format!("serializing {}: {e}", R::WHAT)))?;
    line.push(b'\n');
    if let Err(e) = w
        .file
        .write_all_at(&line, w.end)
        .and_then(|()| w.file.sync_data())
    {
        // The file may now hold part or all of the line. Cut it back so a retry neither
        // glues onto it nor duplicates it; if that fails too, the next append recovers.
        let _ = w.file.set_len(w.end).and_then(|()| w.file.sync_data());
        writers.remove(id);
        return Err(e.into());
    }
    w.end += line.len() as u64;
    w.next_seq += 1;
    Ok((seq, ts))
}

struct Scan<R> {
    records: Vec<R>,
    next_seq: u64,
    end: u64,
}

/// Parses the file from byte `from`, the start of a record, keeping the records if `keep` is
/// set. `end` is a byte offset in the file. From the start the first seq must be 0; from
/// elsewhere the first record read sets it.
fn scan<R: Record>(
    file: &File,
    path: &Path,
    keep: bool,
    from: u64,
    supported: u32,
) -> Result<Scan<R>, StoreError> {
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(from))?;
    let mut out = Scan {
        records: Vec::new(),
        next_seq: 0,
        end: from,
    };
    let mut first = from > 0;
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
        let rec = match serde_json::from_slice::<R>(&line) {
            Ok(rec) => rec,
            Err(e) => match serde_json::from_slice::<serde_json::Value>(&line) {
                // Valid JSON on a terminated line is a committed record, never a torn write:
                // a newer Fusor's record, or a damaged one. Refuse it rather than drop it.
                Ok(v) => {
                    let schema = v.get("schema").and_then(serde_json::Value::as_u64);
                    if let Some(found) = schema.filter(|s| *s > u64::from(supported)) {
                        return Err(StoreError::NewerSchema {
                            found: u32::try_from(found).unwrap_or(u32::MAX),
                            supported,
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
        if rec.schema() > supported {
            return Err(StoreError::NewerSchema {
                found: rec.schema(),
                supported,
            });
        }
        if std::mem::take(&mut first) {
            out.next_seq = rec.seq();
        }
        if rec.seq() != out.next_seq {
            return Err(StoreError::Corrupt(format!(
                "{}: expected seq {}, found {}",
                path.display(),
                out.next_seq,
                rec.seq()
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

/// Reads every committed record of the file at `path` in session directory `dir`. A missing
/// file in an existing session is empty; a torn final line is dropped.
pub(crate) fn read_all<R: Record>(path: &Path, dir: &Path) -> Result<Vec<R>, StoreError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir.is_dir() => {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e.into()),
    };
    Ok(scan::<R>(&file, path, true, 0, SCHEMA_VERSION)?.records)
}

/// The committed records of the file at `path` after byte `from`, which is 0 or an offset a
/// previous call returned, and the offset to read from next. As [`read_all`], a torn final
/// line is not read: the offset stays before it.
pub(crate) fn read_from<R: Record>(
    path: &Path,
    dir: &Path,
    from: u64,
) -> Result<(Vec<R>, u64), StoreError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if from == 0 && e.kind() == std::io::ErrorKind::NotFound && dir.is_dir() => {
            return Ok((Vec::new(), 0));
        }
        Err(e) => return Err(e.into()),
    };
    // A cursor only advances over complete lines. Repairing a torn tail
    // can never remove the committed prefix it has already seen.
    match file.metadata()?.len().cmp(&from) {
        std::cmp::Ordering::Less => {
            return Err(StoreError::Corrupt(format!(
                "{}: missing committed records before byte {from}",
                path.display()
            )));
        }
        std::cmp::Ordering::Equal => return Ok((Vec::new(), from)),
        std::cmp::Ordering::Greater => {}
    }
    let scan = scan::<R>(&file, path, true, from, SCHEMA_VERSION)?;
    Ok((scan.records, scan.end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JournalRecord, LogRecord};
    use fusor_protocol::journal::{JournalEntry, LandingId};
    use fusor_protocol::{LogEvent, SessionOutcome};

    #[test]
    fn version_six_refuses_critic_events_and_delivery_even_with_a_torn_tail() {
        use fusor_protocol::critic::Work;
        use fusor_protocol::task::TaskId;
        use fusor_protocol::{Message, Role};
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::SessionStore::open(root).unwrap();
        let refused = |err| {
            assert!(matches!(
                err,
                StoreError::NewerSchema {
                    found: 7,
                    supported: 6
                }
            ));
        };
        assert!(matches!(
            crate::schema::check(root, 6),
            Err(StoreError::NewerSchema {
                found: SCHEMA_VERSION,
                supported: 6
            })
        ));
        let path = root.join("log.jsonl");
        for event in [
            LogEvent::CriticSkipped {
                work: Work::Task(TaskId(1)),
                reason: "dismissed".into(),
            },
            LogEvent::HistoryMessage {
                message: Message {
                    role: Role::User,
                    content: vec![],
                },
                skill_catalog: None,
                instructions: None,
                typed: None,
                review: Some(1),
            },
        ] {
            let record = LogRecord {
                seq: 0,
                ts: Timestamp::now(),
                schema: LogRecord::write_schema(&event),
                event,
            };
            let bytes = format!("{}\n{{", serde_json::to_string(&record).unwrap());
            fs::write(&path, &bytes).unwrap();
            assert_eq!(read_all::<LogRecord>(&path, root).unwrap(), [record]);
            refused(
                scan::<LogRecord>(&File::open(&path).unwrap(), &path, true, 0, 6)
                    .err()
                    .unwrap(),
            );
            refused(Writer::<LogRecord>::recover(&path, 6).unwrap_err());
            assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
        }
    }

    #[test]
    fn version_three_refuses_linked_compaction() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let marker = root.join("store.json");
        fs::write(&marker, br#"{"schema":3}"#).unwrap();
        crate::SessionStore::open(root).unwrap();
        let refused = |err| {
            assert!(matches!(
                err,
                StoreError::NewerSchema {
                    found: 4,
                    supported: 3
                }
            ));
        };
        assert!(matches!(
            crate::schema::check(root, 3),
            Err(StoreError::NewerSchema {
                found: SCHEMA_VERSION,
                supported: 3
            })
        ));
        assert_eq!(fs::read(&marker).unwrap(), br#"{"schema":10}"#);

        // Copy a committed line and a torn tail. Test both paths in the
        // scanner: a readable event with new fields and an unknown variant.
        let path = root.join("log.jsonl");
        for (event, readable) in [
            (
                r#"{"type":"provider_error","class":"dropped","attempt":1,"compaction":{"id":7,"messages":2}}"#,
                true,
            ),
            (r#"{"type":"unknown_event"}"#, false),
        ] {
            let line =
                format!(r#"{{"seq":0,"ts":"2026-12-18T00:00:00Z","schema":4,"event":{event}}}"#);
            assert_eq!(serde_json::from_str::<LogRecord>(&line).is_ok(), readable);
            let bytes = format!("{line}\n{{");
            fs::write(&path, &bytes).unwrap();
            let file = File::open(&path).unwrap();
            refused(scan::<LogRecord>(&file, &path, true, 0, 3).err().unwrap());
            refused(Writer::<LogRecord>::recover(&path, 3).unwrap_err());
            assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
        }
    }

    // Exercise both the borrowed representation used by append and the owned
    // record that readers can serialize again.
    fn check_line<R: Record + Serialize>(ts: &str, body: &R::Body, expected: &str) {
        let record = RecordOut {
            seq: 7,
            ts: serde_json::from_str(ts).unwrap(),
            schema: R::write_schema(body),
            key: R::BODY,
            body,
        };
        let line = serde_json::to_string(&record).unwrap();
        assert_eq!(line, expected);
        let read: R = serde_json::from_str(&line).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), line);
    }

    #[test]
    fn log_timestamp_bytes() {
        check_line::<LogRecord>(
            r#""2024-03-01T01:00:00.5+02:00""#,
            &LogEvent::SessionEnded {
                outcome: SessionOutcome::Completed,
            },
            r#"{"seq":7,"ts":"2024-02-29T23:00:00.500Z","schema":2,"event":{"type":"session_ended","outcome":"completed"}}"#,
        );
    }

    #[test]
    fn landing_journal_timestamp_bytes() {
        check_line::<JournalRecord>(
            r#""2026-11-09t12:00:00.12340000000z""#,
            &JournalEntry::Landed {
                landing: LandingId(2),
                fallback: vec![],
                stage_kept: None,
                not_landed: vec![],
            },
            r#"{"seq":7,"ts":"2026-11-09T12:00:00.123400Z","schema":2,"entry":{"type":"landed","landing":"L2"}}"#,
        );
    }
}
