//! Tool output held within bounded memory, and cut to the character cap with the full
//! output stored as a blob.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_protocol::BlobRef;
use fusor_secrets::{Scanner, StreamRedactor};
use fusor_store::{LiveLock, SessionStore};

use crate::review::RecordedCommand;
use crate::{ToolOutput, truncate_chars};

/// Output kept in memory before it spills to a file.
const MEMORY_BYTES: usize = 1024 * 1024;
/// The most output stored for one result; past it, output is counted and dropped.
pub(crate) const STORE_LIMIT: u64 = 64 * 1024 * 1024;
/// Bytes of the stream's end kept once output passes the store limit.
const TAIL_BYTES: usize = 1024 * 1024;
/// Characters a successful result keeps before the marker.
const SUCCESS_HEAD_CHARS: usize = 2_000;
/// The most bytes a character takes in UTF-8.
const MAX_CHAR_BYTES: usize = 4;

/// Output captured so far: in memory up to 1 MiB, then in a spill file of the session, up to
/// a store limit (64 MiB by default). Past the limit the output is still consumed, so the
/// command never blocks on a full pipe, but only counted, with its last 1 MiB kept for the
/// tail of the result. With a scanner, every byte goes through a [`StreamRedactor`] before
/// it is kept, so neither memory nor the spill file ever holds a secret the scanner knows
/// (Ruling S10).
pub struct Captured {
    sink: Sink,
    /// Redacts the output before anything is kept or counted; `None` keeps it as it comes.
    redactor: Option<StreamRedactor>,
    /// Bytes seen, kept or not.
    len: u64,
    limit: u64,
    /// Bytes seen past `limit`.
    dropped: u64,
    /// The end of the dropped bytes: at least the last [`TAIL_BYTES`] of them, at most twice
    /// that.
    rolling: Vec<u8>,
    /// Where to spill; `None` for output that was already in memory.
    store: Option<(Arc<SessionStore>, Arc<LiveLock>)>,
}

enum Sink {
    Memory(Vec<u8>),
    Spill(File, PathBuf),
}

impl Captured {
    /// Empty, spilling to `store` past 1 MiB.
    pub fn new(store: Arc<SessionStore>, lock: Arc<LiveLock>) -> Self {
        Self {
            sink: Sink::Memory(Vec::new()),
            redactor: None,
            len: 0,
            limit: STORE_LIMIT,
            dropped: 0,
            rolling: Vec::new(),
            store: Some((store, lock)),
        }
    }

    /// Output already held in memory, such as a file tool's result. It never spills.
    pub fn in_memory(bytes: Vec<u8>) -> Self {
        Self {
            len: bytes.len() as u64,
            sink: Sink::Memory(bytes),
            redactor: None,
            limit: u64::MAX,
            dropped: 0,
            rolling: Vec::new(),
            store: None,
        }
    }

    /// Redacts everything written from now on with `scanner` before it is kept: the store
    /// limit, the spill and the result's cut then count redacted bytes (Ruling S10). The
    /// redactor records no hits, so a command that prints secrets without end costs no
    /// memory for them.
    pub fn with_scanner(mut self, scanner: &Scanner) -> Self {
        self.redactor = Some(scanner.stream_without_hits());
        self
    }

    /// Appends `bytes`: redacted if there is a scanner, then kept up to the store limit,
    /// spilling everything to a file once memory would pass 1 MiB, and counted past it. The
    /// redactor holds back the bytes a later write could still make part of a secret, until
    /// the next write or [`cap_output`].
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.redactor {
            Some(r) => {
                let out = r.push(bytes);
                self.put(&out)
            }
            None => self.put(bytes),
        }
    }

    /// Ends the redacted stream: keeps what the redactor still held back.
    pub(crate) fn end_redaction(&mut self) -> io::Result<()> {
        match self.redactor.take() {
            Some(r) => {
                let (tail, _) = r.finish();
                self.put(&tail)
            }
            None => Ok(()),
        }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        let room = self.limit.saturating_sub(self.stored());
        let (keep, rest) = bytes.split_at(room.min(bytes.len() as u64) as usize);
        self.keep(keep)?;
        if !rest.is_empty() {
            self.rolling.extend_from_slice(rest);
            if self.rolling.len() > 2 * TAIL_BYTES {
                self.rolling.drain(..self.rolling.len() - TAIL_BYTES);
            }
            self.dropped += rest.len() as u64;
            self.len += rest.len() as u64;
        }
        Ok(())
    }

    /// Bytes kept for the store.
    pub(crate) fn stored(&self) -> u64 {
        self.len - self.dropped
    }

    fn keep(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        match &mut self.sink {
            Sink::Memory(buf)
                if buf.len() + bytes.len() <= MEMORY_BYTES || self.store.is_none() =>
            {
                buf.extend_from_slice(bytes);
            }
            Sink::Memory(buf) => {
                let (store, lock) = self.store.as_ref().expect("checked above");
                let (mut file, path) = store.spill_file(lock).map_err(io::Error::other)?;
                let spilled = file.write_all(buf).and_then(|()| file.write_all(bytes));
                if let Err(e) = spilled {
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                self.sink = Sink::Spill(file, path);
            }
            Sink::Spill(file, _) => file.write_all(bytes)?,
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Stores at most `bytes`; past them, output is counted and only a rolling tail kept.
    pub fn with_limit(mut self, bytes: u64) -> Self {
        self.limit = bytes;
        self
    }

    /// Bytes past the store limit, counted but not kept beyond the rolling tail.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Bytes captured.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the output has spilled to a file.
    pub fn is_spilled(&self) -> bool {
        matches!(self.sink, Sink::Spill(..))
    }

    /// The first `n` stored bytes, or all if fewer.
    pub(crate) fn head(&self, n: usize) -> io::Result<Vec<u8>> {
        match &self.sink {
            Sink::Memory(buf) => Ok(buf[..n.min(buf.len())].to_vec()),
            Sink::Spill(_, path) => read_at(path, 0, n),
        }
    }

    /// The last `n` bytes of the stream, or all that are kept if fewer.
    fn tail(&self, n: usize) -> io::Result<Vec<u8>> {
        let r = &self.rolling;
        if self.dropped == 0 {
            return self.stored_tail(n);
        }
        if r.len() >= n {
            return Ok(r[r.len() - n..].to_vec());
        }
        if r.len() as u64 == self.dropped {
            // Nothing has left the rolling tail, so it follows the stored bytes directly.
            let mut v = self.stored_tail(n - r.len())?;
            v.extend_from_slice(r);
            return Ok(v);
        }
        Ok(r.clone())
    }

    /// The last `n` dropped bytes, or all that are kept if fewer.
    fn dropped_tail(&self, n: usize) -> Vec<u8> {
        self.rolling[self.rolling.len().saturating_sub(n)..].to_vec()
    }

    /// The last `n` stored bytes, or all if fewer.
    fn stored_tail(&self, n: usize) -> io::Result<Vec<u8>> {
        match &self.sink {
            Sink::Memory(buf) => Ok(buf[buf.len().saturating_sub(n)..].to_vec()),
            Sink::Spill(_, path) => {
                let start = self.stored().saturating_sub(n as u64);
                read_at(path, start, n)
            }
        }
    }

    /// Stores everything captured as a blob of the locked session.
    pub(crate) fn store(
        &mut self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> Result<BlobRef, String> {
        match &mut self.sink {
            Sink::Memory(buf) => store.put_blob(lock, buf),
            Sink::Spill(file, path) => {
                file.sync_all().map_err(|e| e.to_string())?;
                store.put_blob_from_file(lock, path)
            }
        }
        .map_err(|e| e.to_string())
    }
}

impl Drop for Captured {
    fn drop(&mut self) {
        if let Sink::Spill(_, path) = &self.sink {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Up to `n` bytes of the file at `path` from `start`. The spill file's own handle is
/// write-only.
fn read_at(path: &Path, start: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(n);
    file.take(n as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// The tool result for `captured` output, cut to `cap_chars` characters.
///
/// Output within the cap is returned whole. Over it, the full output is stored as a blob in
/// the locked session and `pointer` names it. A success keeps the first 2,000 characters (or
/// the cap, if smaller), then the marker
/// `[output truncated: N bytes; full output at fusor://blob/<sha>; use ReadStored]`. A
/// failure keeps 40% of the cap from the head and 60% from the tail, with the marker
/// between, since errors tend to be at the end. Only the kept bytes are read into memory.
/// Output past the store limit is not stored; the marker then gives the stored and dropped
/// byte counts, and the tail still comes from the stream's real end.
pub fn cap_output(
    captured: Captured,
    is_error: bool,
    cap_chars: usize,
    store: &SessionStore,
    lock: &LiveLock,
) -> ToolOutput {
    cap_observed(captured, is_error, cap_chars, store, lock, None, None)
}

/// Take the scout's or critic's excerpt where the actual head, tail and omission are known.
/// Output may itself contain text that looks like a truncation marker.
pub(crate) fn cap_observed(
    mut captured: Captured,
    is_error: bool,
    cap_chars: usize,
    store: &SessionStore,
    lock: &LiveLock,
    sample: Option<&mut crate::evidence::Sample>,
    review: Option<&mut RecordedCommand>,
) -> ToolOutput {
    let result = |content: String, pointer: Option<BlobRef>| ToolOutput {
        content,
        is_error,
        pointer,
        untrusted: None,
    };
    let fail = |e: io::Error| result(format!("reading the command's output failed: {e}"), None);
    if let Err(e) = captured.end_redaction() {
        return fail(e);
    }

    // Every character takes at least one byte, so output within `cap_chars` bytes fits; past
    // `cap_chars * 4` bytes it cannot.
    let len = captured.len();
    let dropped = captured.dropped();
    if dropped == 0 && len <= cap_chars.saturating_mul(MAX_CHAR_BYTES) as u64 {
        let bytes = match captured.head(len as usize) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let text = String::from_utf8_lossy(&bytes);
        if text.chars().count() <= cap_chars {
            if let Some(s) = sample {
                s.push_decoded(&bytes, &text, 0);
            }
            if let Some(record) = review {
                record.excerpt(&text, "", false);
            }
            return result(text.into_owned(), None);
        }
    }

    let (head_chars, tail_chars) = excerpt_chars(is_error, cap_chars);
    let raw_head = match captured.head(head_chars * MAX_CHAR_BYTES) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let head_bytes = raw_head.len() as u64;
    let head = String::from_utf8_lossy(&raw_head);
    // When the store limit is below the head, the head already shows every stored byte, so
    // the tail must come from the dropped bytes alone or it would repeat them.
    let head_has_all_stored =
        dropped > 0 && head_bytes == captured.stored() && head.chars().count() <= head_chars;
    let head = truncate_chars(&head, head_chars);
    // Three bytes more, so a character cut at the start of the read is not among those kept.
    let tail_bytes = tail_chars * MAX_CHAR_BYTES + MAX_CHAR_BYTES - 1;
    let tail = if head_has_all_stored {
        Ok(captured.dropped_tail(tail_bytes))
    } else {
        captured.tail(tail_bytes)
    };
    let raw_tail = match tail {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let decoded_tail = String::from_utf8_lossy(&raw_tail);
    let tail = last_chars(&decoded_tail, tail_chars);

    if let Some(record) = review {
        record.excerpt(head, tail, true);
    }
    if let Some(s) = sample {
        s.push_decoded(&raw_head, head, 0);
        if !head.is_empty() && !tail.is_empty() {
            s.cut_after.push(head.lines().count() as u32);
            if !head.ends_with('\n') {
                s.text.push('\n');
            }
        }
        s.push_decoded(&raw_tail, tail, decoded_tail.len() - tail.len());
        s.omissions
            .push(format!("command output cut from {len} bytes"));
    }
    let (marker, pointer) = match captured.store(store, lock) {
        Ok(r) if dropped == 0 => (
            format!("[output truncated: {len} bytes; full output at {r}; use ReadStored]"),
            Some(r),
        ),
        Ok(r) => (
            format!(
                "[output truncated: {len} bytes; the first {} bytes at {r}, {dropped} bytes \
                 past the storage limit dropped; use ReadStored]",
                r.len
            ),
            Some(r),
        ),
        Err(e) => (
            format!("[output truncated: {len} bytes; storing the full output failed: {e}]"),
            None,
        ),
    };
    let content = if tail_chars == 0 {
        format!("{head}\n{marker}")
    } else {
        format!("{head}\n{marker}\n{tail}")
    };
    result(content, pointer)
}

fn excerpt_chars(is_error: bool, cap_chars: usize) -> (usize, usize) {
    if is_error {
        let head = cap_chars * 2 / 5;
        (head, cap_chars - head)
    } else {
        (SUCCESS_HEAD_CHARS.min(cap_chars), 0)
    }
}

/// Appended status notes sometimes push an otherwise whole result past
/// the session cap. Retain only output the lead can still see after that cut.
pub(crate) fn recap(record: &mut RecordedCommand, out: &ToolOutput, cap: usize) {
    if out.pointer.is_some() || out.untrusted.is_some() || out.content.chars().count() <= cap {
        return;
    }
    let body = std::mem::take(&mut record.output);
    let (head, tail) = excerpt_chars(out.is_error, cap);
    let notes = out
        .content
        .strip_prefix(&body)
        .map_or(tail, |s| s.chars().count());
    record.excerpt(
        truncate_chars(&body, head),
        last_chars(&body, tail.saturating_sub(notes)),
        true,
    );
}

/// The last `n` characters of `s`.
fn last_chars(s: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    match s.char_indices().rev().nth(n - 1) {
        Some((i, _)) => &s[i..],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use fusor_secrets::{KnownSecrets, Scanner};

    use super::*;

    /// A command that prints secrets without end costs Fusor no memory for them: the
    /// output's redactor holds no hit, however many it redacts, and still redacts each.
    #[test]
    fn bash_output_redaction_holds_no_hits() {
        let env = BTreeMap::from([("MY_SECRET".to_owned(), "known-value-0123".to_owned())]);
        let scanner = Scanner::new(KnownSecrets::from_env(&env, &[]));
        let mut captured = Captured::in_memory(Vec::new()).with_scanner(&scanner);
        for _ in 0..10_000 {
            captured.write(b"known-value-0123\n").unwrap();
        }
        let held = captured.redactor.as_ref().map(StreamRedactor::hits_held);
        assert_eq!(held, Some(0));
        captured.end_redaction().unwrap();
        let kept = captured.head(usize::MAX).unwrap();
        assert_eq!(kept, b"[redacted: MY_SECRET]\n".repeat(10_000));
    }
}
