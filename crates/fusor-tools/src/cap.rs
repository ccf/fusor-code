//! Tool output held within bounded memory, and cut to the character cap with the full
//! output stored as a blob.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_protocol::BlobRef;
use fusor_store::{LiveLock, SessionStore};

use crate::{ToolOutput, truncate_chars};

/// Output kept in memory before it spills to a file.
const MEMORY_BYTES: usize = 1024 * 1024;
/// Characters a successful result keeps before the marker.
const SUCCESS_HEAD_CHARS: usize = 2_000;
/// The most bytes a character takes in UTF-8.
const MAX_CHAR_BYTES: usize = 4;

/// Output captured so far: in memory up to 1 MiB, then in a spill file of the session.
pub struct Captured {
    sink: Sink,
    len: u64,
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
            len: 0,
            store: Some((store, lock)),
        }
    }

    /// Output already held in memory, such as a file tool's result. It never spills.
    pub fn in_memory(bytes: Vec<u8>) -> Self {
        Self {
            len: bytes.len() as u64,
            sink: Sink::Memory(bytes),
            store: None,
        }
    }

    /// Appends `bytes`, spilling everything to a file once memory would pass 1 MiB.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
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

    /// The first `n` bytes, or all if fewer.
    fn head(&self, n: usize) -> io::Result<Vec<u8>> {
        match &self.sink {
            Sink::Memory(buf) => Ok(buf[..n.min(buf.len())].to_vec()),
            Sink::Spill(_, path) => read_at(path, 0, n),
        }
    }

    /// The last `n` bytes, or all if fewer.
    fn tail(&self, n: usize) -> io::Result<Vec<u8>> {
        let start = self.len.saturating_sub(n as u64);
        match &self.sink {
            Sink::Memory(buf) => Ok(buf[start as usize..].to_vec()),
            Sink::Spill(_, path) => read_at(path, start, n),
        }
    }

    /// Stores everything captured as a blob of the locked session.
    fn store(&mut self, store: &SessionStore, lock: &LiveLock) -> Result<BlobRef, String> {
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
pub fn cap_output(
    mut captured: Captured,
    is_error: bool,
    cap_chars: usize,
    store: &SessionStore,
    lock: &LiveLock,
) -> ToolOutput {
    let result = |content: String, pointer: Option<BlobRef>| ToolOutput {
        content,
        is_error,
        pointer,
    };
    let fail = |e: io::Error| result(format!("reading the command's output failed: {e}"), None);

    // Every character takes at least one byte, so output within `cap_chars` bytes fits; past
    // `cap_chars * 4` bytes it cannot.
    let len = captured.len();
    if len <= cap_chars.saturating_mul(MAX_CHAR_BYTES) as u64 {
        let bytes = match captured.head(len as usize) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let text = String::from_utf8_lossy(&bytes);
        if text.chars().count() <= cap_chars {
            return result(text.into_owned(), None);
        }
    }

    let (head_chars, tail_chars) = if is_error {
        let head = cap_chars * 2 / 5;
        (head, cap_chars - head)
    } else {
        (SUCCESS_HEAD_CHARS.min(cap_chars), 0)
    };
    let head = match captured.head(head_chars * MAX_CHAR_BYTES) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    // Three bytes more, so a character cut at the start of the read is not among those kept.
    let tail = match captured.tail(tail_chars * MAX_CHAR_BYTES + MAX_CHAR_BYTES - 1) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let head = String::from_utf8_lossy(&head);
    let head = truncate_chars(&head, head_chars);
    let tail = String::from_utf8_lossy(&tail);
    let tail = last_chars(&tail, tail_chars);

    let (marker, pointer) = match captured.store(store, lock) {
        Ok(r) => (
            format!("[output truncated: {len} bytes; full output at {r}; use ReadStored]"),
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
