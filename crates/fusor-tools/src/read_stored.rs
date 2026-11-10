//! ReadStored: numbered lines from output this session stored in place of a full result.

use std::io::{self, BufReader};

use async_trait::async_trait;
use fusor_protocol::{BlobRef, ToolSpec};
use fusor_store::{SessionId, SessionStore};
use serde::Deserialize;
use serde_json::{Value, json};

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
                or `limit`."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pointer": {"type": "string", "description": "The fusor://blob/<sha256> pointer from a truncated result."},
                    "offset": {"type": "integer", "minimum": 1, "description": "The line number to start from."},
                    "limit": {"type": "integer", "minimum": 1, "description": "How many lines to return."}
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
            Ok(text) => ToolOutput::ok(text),
            Err(msg) => ToolOutput::error(format!("ReadStored: {}: {msg}", input.pointer)),
        }
    }
}

fn read(ctx: &ToolCtx, input: &Input) -> Result<String, String> {
    if input.limit == Some(0) {
        return Err("`limit` must be at least 1".into());
    }
    // Only blobs this session's tool results pointed to: their length comes from there, and
    // they are read from this session's own store.
    let r = input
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
    check_whole_read(WholeRead::StoredOutput, r.len, input.offset, input.limit)?;
    numbered_lines(
        &mut BufReader::with_capacity(CHUNK as usize, blob),
        input.offset,
        input.limit,
    )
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
