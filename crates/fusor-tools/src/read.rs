//! Read: a text file's lines, numbered from 1.

use std::fs::{File, Metadata};
use std::io::{self, BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use fusor_protocol::evidence::FileIdentity;
use sha2::{Digest, Sha256};

use crate::evidence::Sample;

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::read_stored::{self, Paging};
use crate::{CAP_CHARS, Tool, ToolCtx, ToolOutput, parse, regular_file, takeover, truncate_chars};

/// Lines returned when no `limit` is given.
const DEFAULT_LIMIT: u64 = 2_000;
/// Files larger than this need `offset` or `limit`.
const MAX_WHOLE_BYTES: u64 = 256 * 1024;
/// A NUL byte in this many leading bytes marks a file binary.
pub(crate) const SNIFF_BYTES: u64 = 8 * 1024;
/// Characters kept from each line; the rest is cut.
const MAX_LINE_CHARS: usize = 2_000;
/// Room left under the cap for the truncation note.
const NOTE_ROOM: usize = 200;

pub(crate) struct Read;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    offset: Option<u64>,
    limit: Option<u64>,
    column: Option<u64>,
}

#[async_trait]
impl Tool for Read {
    fn name(&self) -> &'static str {
        "Read"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Read".into(),
            description: "Reads a text file and returns its lines numbered from 1, like `cat -n`. \
                Returns at most 2000 lines from `offset` (a 1-based line number) unless `limit` \
                says otherwise. Files over 256 KiB need `offset` or `limit`. Binary files are \
                refused. Lines over 2000 characters are cut. A relative path resolves against \
                the working directory. During a takeover, a file under the tasks root returns \
                unnumbered inside an `<untrusted-data>` envelope, one page at a time; the note \
                after it gives the `offset` and `column` to continue from."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "The file to read."},
                    "offset": {"type": "integer", "minimum": 1, "description": "The line number to start from."},
                    "limit": {"type": "integer", "minimum": 1, "description": "How many lines to return."},
                    "column": {"type": "integer", "minimum": 0, "description": "For an enveloped read: the characters of the `offset` line to skip, as the continuation note gives."}
                },
                "required": ["file_path"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Read", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let path = ctx.resolve(&input.file_path);
        let canonical = match std::fs::canonicalize(&path) {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(format!("Read: {}: {e}", path.display())),
        };
        // A takeover read of a task's file (Ruling S34).
        if ctx.reads_taken_over(&path) {
            return match read_enveloped(ctx, &canonical, &input) {
                Ok((out, meta)) => {
                    if !out.is_error {
                        ctx.mark_read(canonical, &meta);
                    }
                    out
                }
                Err(msg) => ToolOutput::error(format!("Read: {}: {msg}", path.display())),
            };
        }
        if input.column.is_some() {
            return ToolOutput::error(format!(
                "Read: {}: `column` applies only to an enveloped read",
                path.display()
            ));
        }
        if let Some(book) = &ctx.evidence {
            let mut sample = Sample::new(path.to_string_lossy().into_owned());
            return match observe(ctx, &canonical, &input, &mut sample, book.max_bytes) {
                Ok(text) => book.record(ctx, sample, ToolOutput::ok(text)),
                Err(msg) => ToolOutput::error(format!("Read: {}: {msg}", path.display())),
            };
        }
        match read(&canonical, input.offset, input.limit) {
            Ok((text, meta)) => {
                ctx.mark_read(canonical, &meta);
                ToolOutput::ok(text)
            }
            Err(msg) => ToolOutput::error(format!("Read: {}: {msg}", path.display())),
        }
    }
}

/// One page of the file at `path` from the input's `offset` and `column`, unnumbered inside
/// an untrusted-data envelope with a trusted note after it (Rulings S34 and 84), and the
/// metadata of the file it was read from. No line is cut and no whole-read limit applies:
/// only the page is held in memory. Bytes that are not UTF-8 are replaced as a plain Read
/// replaces them, and the page and its column count the replaced text (PR #78 bot round 1).
/// The replaced text is then redacted as one stream before any page is cut (Ruling S10), so
/// a page that starts inside a private key holds none of it, and columns count the redacted
/// text the lead reads.
fn read_enveloped(
    ctx: &ToolCtx,
    path: &Path,
    input: &Input,
) -> Result<(ToolOutput, Metadata), String> {
    if input.limit == Some(0) {
        return Err("`limit` must be at least 1".into());
    }
    let (file, meta) = open_text(path)?;
    let paging = Paging {
        tool: "Read",
        of: "the file",
        whole: "the file",
    };
    let out = read_stored::read_enveloped(
        ctx,
        &mut read_stored::redacted(ctx, Lossy::new(BufReader::new(&file))),
        takeover::FILE,
        (input.offset, input.column, input.limit),
        &paging,
    )?;
    Ok((out, meta))
}

/// `inner`'s bytes as UTF-8, each invalid sequence replaced by U+FFFD as
/// [`String::from_utf8_lossy`] replaces it, decoded a chunk at a time.
struct Lossy<R> {
    inner: R,
    /// Decoded bytes, read from `pos`.
    out: Vec<u8>,
    pos: usize,
    /// The start of a sequence cut by the end of a chunk, at most 3 bytes.
    carry: Vec<u8>,
}

impl<R: BufRead> Lossy<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            out: Vec::new(),
            pos: 0,
            carry: Vec::new(),
        }
    }
}

impl<R: BufRead> io::Read for Lossy<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = {
            let have = self.fill_buf()?;
            let n = have.len().min(buf.len());
            buf[..n].copy_from_slice(&have[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Lossy<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.pos >= self.out.len() {
            self.out.clear();
            self.pos = 0;
            let chunk = self.inner.fill_buf()?;
            let eof = chunk.is_empty();
            if eof && self.carry.is_empty() {
                break;
            }
            let n = chunk.len();
            self.carry.extend_from_slice(chunk);
            self.inner.consume(n);
            let mut at = 0;
            while at < self.carry.len() {
                match std::str::from_utf8(&self.carry[at..]) {
                    Ok(_) => {
                        self.out.extend_from_slice(&self.carry[at..]);
                        at = self.carry.len();
                    }
                    Err(e) => {
                        let good = at + e.valid_up_to();
                        self.out.extend_from_slice(&self.carry[at..good]);
                        match e.error_len() {
                            Some(bad) => at = good + bad,
                            // Cut by the chunk's end: wait for the rest.
                            None if !eof => {
                                at = good;
                                break;
                            }
                            None => at = self.carry.len(),
                        }
                        if at > good {
                            self.out.extend_from_slice("\u{fffd}".as_bytes());
                        }
                    }
                }
            }
            self.carry.drain(..at);
        }
        Ok(&self.out[self.pos..])
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

/// The file digest covers exactly the descriptor used for the excerpt. Large
/// files can still be paged through the streaming redactor without buffering
/// them or claiming a full-file freshness check.
fn observe(
    ctx: &ToolCtx,
    path: &Path,
    input: &Input,
    sample: &mut Sample,
    max_bytes: u64,
) -> Result<String, String> {
    if input.limit == Some(0) {
        return Err("`limit` must be at least 1".into());
    }
    let (file, meta) = open_text(path)?;
    check_whole_read(WholeRead::File, meta.len(), input.offset, input.limit)?;
    let hashed_bytes = meta.len().min(max_bytes);
    let mut prefix = Vec::new();
    (&file)
        .take(hashed_bytes)
        .read_to_end(&mut prefix)
        .map_err(|e| e.to_string())?;
    if prefix.len() as u64 != hashed_bytes {
        return Err("file changed during the read, try again".into());
    }
    if meta.len() > hashed_bytes {
        sample
            .omissions
            .push(format!("digest covers only the first {hashed_bytes} bytes"));
    }
    sample.file = Some(FileIdentity {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        sha256: Sha256::digest(&prefix).into(),
        hashed_bytes,
    });
    // Continue through the same file after the prefix, redacting across
    // the boundary before selecting any lines or truncating their display.
    let input_bytes = prefix.as_slice().chain(BufReader::new(file));
    // The redactor accepts bytes. Decode each displayed line afterwards so
    // read-ahead and multiline redactions cannot misplace a decoding loss.
    let mut reader = read_stored::redacted(ctx, input_bytes);
    numbered_page(
        &mut reader,
        input.offset,
        input.limit,
        ctx.cap_chars,
        Some(sample),
    )
}

/// The numbered lines, and the metadata of the file they were read from.
fn read(
    path: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<(String, Metadata), String> {
    if limit == Some(0) {
        return Err("`limit` must be at least 1".into());
    }
    let (file, meta) = open_text(path)?;
    check_whole_read(WholeRead::File, meta.len(), offset, limit)?;
    let text = numbered_lines(&mut BufReader::new(&file), offset, limit)?;
    Ok((text, meta))
}

/// The regular file at `path`, opened, and its metadata, rewound after checking that its
/// first 8 KiB hold no NUL byte.
fn open_text(path: &Path) -> Result<(File, Metadata), String> {
    if std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err("is a directory; use Glob to list it".into());
    }
    regular_file(path)?;
    let file = File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let mut head = Vec::new();
    (&file)
        .take(SNIFF_BYTES)
        .read_to_end(&mut head)
        .map_err(|e| e.to_string())?;
    check_text(&head)?;
    (&file)
        .seek(SeekFrom::Start(0))
        .map_err(|e| e.to_string())?;
    Ok((file, meta))
}

/// Up to `limit` lines (default 2,000) from line `offset` (default 1) of `reader`, numbered
/// like `cat -n`, with long lines cut and the whole kept under the character cap.
pub(crate) fn numbered_lines(
    reader: &mut impl BufRead,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<String, String> {
    numbered_page(reader, offset, limit, CAP_CHARS, None)
}

pub(crate) fn numbered_page(
    reader: &mut impl BufRead,
    offset: Option<u64>,
    limit: Option<u64>,
    cap: usize,
    mut sample: Option<&mut Sample>,
) -> Result<String, String> {
    let start = offset.unwrap_or(1).max(1);
    if let Some(s) = sample.as_mut() {
        s.start_line = u32::try_from(start).map_err(|_| "`offset` is too large")?;
        if start > 1 {
            s.omissions
                .push(format!("earlier lines before {start} omitted"));
        }
    }
    let cap = cap.min(CAP_CHARS);
    let page = if sample.is_some() {
        crate::evidence::body_cap(cap)
    } else {
        cap - NOTE_ROOM
    };
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let end = start.saturating_add(limit);

    let mut out = String::new();
    let mut chars = 0;
    let mut n: u64 = 0;
    let mut line = Vec::new();
    while n + 1 < end {
        if !next_line(reader, &mut line).map_err(|e| e.to_string())? {
            break;
        }
        n += 1;
        if n < start {
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        let mut entry = format!("{n:>6}\t");
        let width = MAX_LINE_CHARS.min(page.saturating_sub(entry.len() + 1));
        let cut = truncate_chars(text, width);
        entry.push_str(cut);
        if cut.len() < text.len() && width == MAX_LINE_CHARS && page >= MAX_LINE_CHARS + 48 {
            entry.push_str(" [line cut at 2000 characters]");
        }
        entry.push('\n');
        let len = entry.chars().count();
        if chars + len > page {
            let note = format!("[output cut at {cap} characters; continue with offset {n}]\n");
            if let Some(s) = sample.as_mut() {
                s.omissions.push(format!("cut before line {n}"));
                if note.len() > page.saturating_sub(chars) {
                    return Ok(out);
                }
            }
            out.push_str(&note);
            return Ok(out);
        }
        if let Some(s) = sample.as_mut() {
            s.text.push_str(cut);
            s.text.push('\n');
            // A literal U+FFFD is valid text. An invalid sequence beyond
            // this line's display cut does not affect the visible prefix.
            if std::str::from_utf8(&line).is_err_and(|e| e.valid_up_to() < cut.len()) {
                if s.lossy_lines.is_empty() {
                    s.omissions
                        .push("invalid UTF-8 replaced, affected lines cannot be quoted".into());
                }
                s.lossy_lines
                    .push(u32::try_from(n).map_err(|_| "line number is too large")?);
            }
            if cut.len() < text.len() {
                if s.cut_after.is_empty() {
                    s.omissions.push("long lines cut".into());
                }
                s.cut_after
                    .push(u32::try_from(n).map_err(|_| "line number is too large")?);
            }
        }
        chars += len;
        out.push_str(&entry);
    }
    if let Some(s) = sample
        && !reader.fill_buf().map_err(|e| e.to_string())?.is_empty()
    {
        s.omissions.push(format!("later lines after {n} omitted"));
    }
    if out.is_empty() {
        if n == 0 && start == 1 {
            return Ok("(the file is empty)\n".into());
        }
        if n < start {
            return Ok(format!(
                "(no lines from offset {start}; the file has {n} lines)\n"
            ));
        }
    }
    Ok(out)
}

/// An error if the first 8 KiB of `head` hold a NUL byte.
pub(crate) fn check_text(head: &[u8]) -> Result<(), String> {
    if head[..head.len().min(SNIFF_BYTES as usize)].contains(&0) {
        return Err("binary file (NUL byte in the first 8 KiB); not read".into());
    }
    Ok(())
}

/// What a whole read is reading, which decides the advice when it is too large.
#[derive(Clone, Copy)]
pub(crate) enum WholeRead {
    /// A file on disk, which Grep can also search.
    File,
    /// Stored tool output, which only ReadStored can read.
    StoredOutput,
}

/// An error if `len` bytes is too much to read whole and neither `offset` nor `limit` is given.
pub(crate) fn check_whole_read(
    what: WholeRead,
    len: u64,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<(), String> {
    if len > MAX_WHOLE_BYTES && offset.is_none() && limit.is_none() {
        return Err(match what {
            WholeRead::File => format!(
                "file is {len} bytes, over the 256 KiB limit for a whole read; pass `offset` \
                 and `limit` to read part of it, or use Grep to find the lines you need"
            ),
            WholeRead::StoredOutput => format!(
                "stored output is {len} bytes, over the 256 KiB limit for a whole read; pass \
                 `offset` and `limit` to read part of it"
            ),
        });
    }
    Ok(())
}

/// Reads the next line into `buf` without its `\n`, keeping at most 4 bytes per kept
/// character (`MAX_LINE_CHARS * 4` bytes) and discarding the rest, so a huge line costs no
/// more memory than a short one. Returns `false` at end of file.
fn next_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<bool> {
    const KEEP: usize = MAX_LINE_CHARS * 4 + 4;
    buf.clear();
    let mut any = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(any);
        }
        any = true;
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        let room = KEEP.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..take.min(room)]);
        reader.consume(if done { take + 1 } else { take });
        if done {
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Read as _};

    use super::Lossy;

    /// The decoded text is `String::from_utf8_lossy`'s, however the chunks cut it.
    #[test]
    fn lossy_matches_from_utf8_lossy_at_any_chunk_size() {
        let cases: [&[u8]; 6] = [
            b"ok\n\xff\n",
            b"a\x80b\xc0\x80c\xe2\x82d\xc3\xa9\xf0\x9f\x98\x80e",
            b"\xe2\x82",
            b"\xf0\x9f\x98",
            b"\xed\xa0\x80\xf4\x90\x80\x80",
            b"",
        ];
        for bytes in cases {
            for cap in 1..=5 {
                let mut text = String::new();
                Lossy::new(BufReader::with_capacity(cap, bytes))
                    .read_to_string(&mut text)
                    .unwrap();
                assert_eq!(text, String::from_utf8_lossy(bytes), "{bytes:?} at {cap}");
            }
        }
    }
}
