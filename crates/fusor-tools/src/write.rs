//! Write: create or replace a file.

use std::fs::Metadata;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::edits::Original;
use crate::{Tool, ToolCtx, ToolOutput, parse, regular_file, replace_file};

pub(crate) struct Write;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    content: String,
}

#[async_trait]
impl Tool for Write {
    fn name(&self) -> &'static str {
        "Write"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Write".into(),
            description: "Writes `content` to a file, creating missing parent directories. \
                Replacing an existing file requires reading it with Read first in this \
                session. Prefer Edit for changes to an existing file."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "The file to write."},
                    "content": {"type": "string", "description": "The whole new contents."}
                },
                "required": ["file_path", "content"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Write", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let path = ctx.resolve(&input.file_path);
        let fail = |e: &dyn std::fmt::Display| {
            ToolOutput::error(format!("Write: {}: {e}", path.display()))
        };
        let written = match write(ctx, &path, input.content.as_bytes()) {
            Ok(w) => w,
            Err(e) => return fail(&e),
        };
        ctx.mark_read(written.0, &written.1);
        ToolOutput::ok(format!(
            "Wrote {} bytes to {}",
            input.content.len(),
            path.display()
        ))
    }
}

/// Writes `content` to `path`, returning the canonical path and its metadata afterwards.
pub(crate) fn write(
    ctx: &ToolCtx,
    path: &Path,
    content: &[u8],
) -> Result<(PathBuf, Metadata), String> {
    // A dangling link counts as existing: writing through it would create its target.
    let meta = if std::fs::symlink_metadata(path).is_ok() {
        let canonical = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
        if canonical.is_dir() {
            return Err("is a directory".into());
        }
        let meta = regular_file(&canonical)?;
        ctx.check_fresh(&canonical, &meta)?;
        replace_existing(ctx, path, &canonical, &meta, None, content)
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        ctx.with_edit(path, Original::Create, Some(content), || {
            replace_file(path, content, None)
        })
    }
    .map_err(|e| e.to_string())?;
    let canonical = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    Ok((canonical, meta))
}

/// Write needs a separate read for the fallback. Edit and apply_patch already
/// have the original bytes and can use exactly what they matched against.
pub(crate) fn replace_existing(
    ctx: &ToolCtx,
    path: &Path,
    canonical: &Path,
    meta: &Metadata,
    loaded: Option<&[u8]>,
    content: &[u8],
) -> std::io::Result<Metadata> {
    let original = match loaded {
        Some(bytes) => Original::Loaded(canonical, bytes),
        None => Original::Overwrite(canonical),
    };
    let mode = meta.permissions().mode() & 0o7777;
    ctx.with_edit(path, original, Some(content), || {
        replace_file(canonical, content, Some(mode))
    })
}
