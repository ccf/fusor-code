//! ReadStored: numbered lines from output this session stored in place of a full result.
//!
//! A blob labelled as untrusted text (Ruling 69) reads differently: its text comes back
//! unnumbered inside a fresh untrusted-data envelope, paged under the cap by
//! [`page`] with a trusted note saying where to continue (Ruling 84).
//!
//! Every blob is read through the scanner as one stream from its start, before any line or
//! page is cut from it (Ruling S10), so offsets and columns count the redacted text: a page
//! cut from the middle of a private key would otherwise hold its base64 lines with no
//! header for a later redaction to start from.

use std::io::{self, BufRead, BufReader};

use async_trait::async_trait;
use fusor_protocol::{BlobRef, ToolSpec};
use fusor_store::{SessionId, SessionStore};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::envelope::{
    Cursor, MAX_NOTE_CHARS, PAGE_RESERVE, page, page_cap, untrusted, withheld_notice,
};
use crate::read::{SNIFF_BYTES, WholeRead, check_text, check_whole_read, numbered_lines};
use crate::{Tool, ToolCtx, ToolOutput, parse};

/// Bytes fetched from the blob per read.
const CHUNK: u64 = 64 * 1024;

pub(crate) struct ReadStored;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pointer: String,
    offset: Option<u64>,
    limit: Option<u64>,
    column: Option<u64>,
}

#[async_trait]
impl Tool for ReadStored {
    fn name(&self) -> &'static str {
        "ReadStored"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ReadStored".into(),
            description: "Reads the full output of an earlier tool call that was truncated, \
                given the `fusor://blob/...` pointer from its result. Returns its lines \
                numbered from 1, with the same limits as Read: at most 2000 lines from \
                `offset` unless `limit` says otherwise, and output over 256 KiB needs `offset` \
                or `limit`. Output that holds untrusted text returns unnumbered inside an \
                `<untrusted-data>` envelope, one page at a time; the note after it gives the \
                `offset` and `column` to continue from."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pointer": {"type": "string", "description": "The fusor://blob/<sha256> pointer from a truncated result."},
                    "offset": {"type": "integer", "minimum": 1, "description": "The line number to start from."},
                    "limit": {"type": "integer", "minimum": 1, "description": "How many lines to return."},
                    "column": {"type": "integer", "minimum": 0, "description": "For enveloped output: the characters of the `offset` line to skip, as the continuation note gives."}
                },
                "required": ["pointer"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("ReadStored", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        match read(ctx, &input) {
            Ok(out) => out,
            Err(msg) => ToolOutput::error(format!("ReadStored: {}: {msg}", input.pointer)),
        }
    }
}

fn read(ctx: &ToolCtx, input: &Input) -> Result<ToolOutput, String> {
    if input.limit == Some(0) {
        return Err("`limit` must be at least 1".into());
    }
    // Only blobs this session's tool results pointed to: their length comes from there, and
    // they are read from this session's own store.
    let (r, label) = input
        .pointer
        .strip_prefix("fusor://blob/")
        .and_then(|sha| ctx.stored_blob(sha))
        .ok_or("not a pointer from a tool result in this session")?;
    let blob = BlobReader {
        store: &ctx.store,
        id: ctx.lock.id(),
        r: &r,
        pos: 0,
    };
    let head = blob.fetch(0, SNIFF_BYTES).map_err(|e| e.to_string())?;
    check_text(&head)?;
    let mut reader = redacted(ctx, blob);
    let Some(source) = label else {
        if input.column.is_some() {
            return Err("`column` applies only to enveloped output".into());
        }
        check_whole_read(WholeRead::StoredOutput, r.len, input.offset, input.limit)?;
        if let Some(book) = &ctx.evidence {
            let mut sample = crate::evidence::Sample::new(input.pointer.clone());
            let text = crate::read::numbered_page(
                &mut reader,
                input.offset,
                input.limit,
                ctx.cap_chars,
                Some(&mut sample),
            )?;
            return Ok(book.record(ctx, sample, ToolOutput::ok(text)));
        }
        return numbered_lines(&mut reader, input.offset, input.limit).map(ToolOutput::ok);
    };
    let of = r.to_string();
    let paging = Paging {
        tool: "ReadStored",
        of: &of,
        whole: "the stored output",
    };
    read_enveloped(
        ctx,
        &mut reader,
        &source,
        (input.offset, input.column, input.limit),
        &paging,
    )
}

/// What a paged read names in its trusted note.
pub(crate) struct Paging<'a> {
    /// The tool, which starts the note.
    pub tool: &'a str,
    /// What was read: a pointer, or "the file".
    pub of: &'a str,
    /// What the end is the end of.
    pub whole: &'a str,
}

/// One page of `reader`'s text from `offset` and `column`, up to `limit` lines, wrapped with
/// a fresh nonce as untrusted data from `source` and followed by a trusted note, at most
/// `page_cap(cap_chars)` characters in all. Only the page and one character past it are held
/// in memory.
pub(crate) fn read_enveloped(
    ctx: &ToolCtx,
    reader: &mut impl BufRead,
    source: &str,
    (offset, column, limit): (Option<u64>, Option<u64>, Option<u64>),
    paging: &Paging<'_>,
) -> Result<ToolOutput, String> {
    let start = offset.unwrap_or(1).max(1);
    let line0 = u32::try_from(start).map_err(|_| "`offset` is too large")?;
    let col0 = u32::try_from(column.unwrap_or(0)).map_err(|_| "`column` is too large")?;
    let budget = page_cap(ctx.cap_chars()) - PAGE_RESERVE;

    let io = |e: io::Error| e.to_string();
    let skipped = skip_lines(reader, start - 1).map_err(io)?;
    if skipped < start - 1 || (start > 1 && reader.fill_buf().map_err(io)?.is_empty()) {
        return Err(format!(
            "offset {start} is past the end of {}",
            paging.whole
        ));
    }
    skip_chars(reader, col0.into())?;
    let (bytes, eof) = window(reader, budget, limit).map_err(io)?;
    let window =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", paging.whole))?;

    // The window holds one character more than a page, or runs to the end or the limit, so
    // its first page is the blob's page at the cursor.
    let p = page(&window, Cursor { line: 1, column: 0 }, budget);
    let next = match p.next {
        Some(c) if c.line == 1 => Some(Cursor {
            line: line0,
            column: col0.saturating_add(c.column),
        }),
        Some(c) => Some(Cursor {
            line: line0.saturating_add(c.line - 1),
            column: c.column,
        }),
        None if eof => None,
        None => {
            debug_assert!(limit.is_some(), "a page consumed its whole window");
            let lines = window.matches('\n').count() as u32;
            Some(Cursor {
                line: line0.saturating_add(lines),
                column: 0,
            })
        }
    };

    let wrapped = match untrusted(ctx.nonces(), source, &[], p.text) {
        Ok(w) => w,
        Err(e) if e.withheld() => return Ok(ToolOutput::error(withheld_notice(source))),
        Err(e) => return Err(e.to_string()),
    };
    let body = p.text.strip_suffix('\n').unwrap_or(p.text);
    let last = line0.saturating_add(body.matches('\n').count() as u32);
    let from = if col0 > 0 {
        format!(" from column {col0}")
    } else {
        String::new()
    };
    let rest = match next {
        Some(c) => format!(
            "more remains: continue with offset {} and column {}",
            c.line, c.column
        ),
        None => format!("end of {}", paging.whole),
    };
    let note = format!(
        "\n[{}: lines {line0}-{last}{from} of {}; {rest}]",
        paging.tool, paging.of
    );
    debug_assert!(note.chars().count() <= MAX_NOTE_CHARS);
    let content = wrapped.text + &note;
    debug_assert!(content.chars().count() <= page_cap(ctx.cap_chars()));
    Ok(ToolOutput {
        content,
        is_error: false,
        pointer: None,
        untrusted: Some(source.to_string()),
    })
}

/// Whether `b` starts a UTF-8 character.
fn char_start(b: u8) -> bool {
    b & 0xC0 != 0x80
}

/// Reads past `n` newlines, or to the end; returns how many it passed.
fn skip_lines(r: &mut impl BufRead, n: u64) -> io::Result<u64> {
    let mut done = 0;
    while done < n {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let used = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => {
                done += 1;
                i + 1
            }
            None => buf.len(),
        };
        r.consume(used);
    }
    Ok(done)
}

/// Reads past `k` characters of the current line, or fails if it has fewer.
fn skip_chars(r: &mut impl BufRead, k: u64) -> Result<(), String> {
    let past = || format!("column {k} is past the end of its line");
    let mut seen = 0;
    loop {
        let buf = r.fill_buf().map_err(|e| e.to_string())?;
        if buf.is_empty() {
            return if seen == k { Ok(()) } else { Err(past()) };
        }
        let mut used = buf.len();
        let mut done = false;
        for (i, &b) in buf.iter().enumerate() {
            if !char_start(b) {
                continue;
            }
            if seen == k {
                (used, done) = (i, true);
                break;
            }
            if b == b'\n' {
                return Err(past());
            }
            seen += 1;
        }
        r.consume(used);
        if done {
            return Ok(());
        }
    }
}

/// The bytes from the cursor up to `budget + 1` characters, the end of the `limit`-th line,
/// or the end, whichever comes first, and whether the end was reached.
fn window(r: &mut impl BufRead, budget: usize, limit: Option<u64>) -> io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let (mut chars, mut lines) = (0, 0);
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok((out, true));
        }
        let mut used = buf.len();
        let mut full = false;
        for (i, &b) in buf.iter().enumerate() {
            if char_start(b) {
                if chars > budget || limit.is_some_and(|l| lines >= l) {
                    (used, full) = (i, true);
                    break;
                }
                chars += 1;
            }
            out.push(b);
            if b == b'\n' {
                lines += 1;
            }
        }
        r.consume(used);
        if full {
            return Ok((out, false));
        }
    }
}

/// `inner` read through `ctx`'s scanner, or the built-in rules when it has none, as one
/// stream from its start: every page or line cut from it is cut from the redacted text.
pub(crate) fn redacted<R: io::Read>(ctx: &ToolCtx, inner: R) -> BufReader<Redacting<R>> {
    let redacting = match ctx.scanner() {
        Some(s) => Redacting::new(inner, s),
        None => Redacting::new(inner, &fusor_secrets::Scanner::empty()),
    };
    BufReader::with_capacity(CHUNK as usize, redacting)
}

/// Reads `inner` through a redactor that never records a hit, so what it gives is the
/// redaction of the whole of `inner`, however it is cut afterwards, in bounded memory.
pub(crate) struct Redacting<R> {
    inner: R,
    /// `None` once `inner` ended and the redactor finished.
    redactor: Option<fusor_secrets::StreamRedactor>,
    chunk: Vec<u8>,
    /// Redacted bytes not yet given, from `pos`.
    out: Vec<u8>,
    pos: usize,
}

impl<R> Redacting<R> {
    pub(crate) fn new(inner: R, scanner: &fusor_secrets::Scanner) -> Self {
        Redacting {
            inner,
            redactor: Some(scanner.stream_without_hits()),
            chunk: vec![0; CHUNK as usize],
            out: Vec::new(),
            pos: 0,
        }
    }
}

impl<R: io::Read> io::Read for Redacting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.out.len() {
            let Some(redactor) = self.redactor.as_mut() else {
                return Ok(0);
            };
            let n = self.inner.read(&mut self.chunk)?;
            self.out = if n == 0 {
                let r = self.redactor.take().expect("not finished");
                r.finish().0
            } else {
                redactor.push(&self.chunk[..n])
            };
            self.pos = 0;
        }
        let n = buf.len().min(self.out.len() - self.pos);
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Reads a blob front to back in ranges, so a large blob is never held whole.
struct BlobReader<'a> {
    store: &'a SessionStore,
    id: &'a SessionId,
    r: &'a BlobRef,
    pos: u64,
}

impl BlobReader<'_> {
    fn fetch(&self, start: u64, n: u64) -> io::Result<Vec<u8>> {
        let end = start.saturating_add(n).min(self.r.len);
        self.store
            .get_blob(self.id, self.r, Some(start..end))
            .map_err(io::Error::other)
    }
}

impl io::Read for BlobReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.r.len {
            return Ok(0);
        }
        let bytes = self.fetch(self.pos, (buf.len() as u64).min(CHUNK))?;
        buf[..bytes.len()].copy_from_slice(&bytes);
        self.pos += bytes.len() as u64;
        Ok(bytes.len())
    }
}
