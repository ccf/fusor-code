//! apply_patch: OpenAI's file-edit tool. One call is one operation on one file, with a V4A
//! diff (see [`crate::patch`]). The policy judges `create_file` as Write and `update_file`
//! and `delete_file` as Edit, on the operation's path (Ruling P7).

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::edits::Original;
use crate::patch::{apply_update, create_contents};
use crate::{Tool, ToolCtx, ToolOutput, parse, regular_file};

/// The largest file apply_patch loads, as for Edit.
const MAX_PATCH_BYTES: u64 = crate::MAX_FILE_BYTES;

pub(crate) struct ApplyPatch;

#[derive(Deserialize)]
struct Input {
    #[serde(rename = "type")]
    op: Op,
    path: String,
    #[serde(default)]
    diff: String,
}

#[derive(Deserialize, Clone, Copy)]
enum Op {
    #[serde(rename = "create_file")]
    Create,
    #[serde(rename = "update_file")]
    Update,
    #[serde(rename = "delete_file")]
    Delete,
}

#[async_trait]
impl Tool for ApplyPatch {
    fn name(&self) -> &'static str {
        "apply_patch"
    }

    /// The schema matters where the tool is offered as a function, such as through
    /// OpenRouter (Ruling P6); OpenAI's own API offers it natively.
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "apply_patch".into(),
            description: "Creates, updates or deletes one file. `create_file` takes the \
                whole file as a V4A diff of `+` lines; `update_file` takes V4A hunks, each \
                starting with `@@` (optionally followed by a line to find first) and holding \
                ` ` context, `-` removed and `+` added lines; `delete_file` takes no diff. \
                A hunk whose context does not match fails the call and changes nothing."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "type": {"type": "string", "enum": ["create_file", "update_file", "delete_file"]},
                    "path": {"type": "string", "description": "The file, relative to the working directory."},
                    "diff": {"type": "string", "description": "The V4A diff; empty for delete_file."}
                },
                "required": ["type", "path"],
                "additionalProperties": false
            }),
        }
    }

    fn canonical(&self, input: &Value) -> Option<Vec<(&'static str, Value)>> {
        // An input the tool would refuse names no call: its own error reaches the model.
        let Ok(i) = serde_json::from_value::<Input>(input.clone()) else {
            return Some(Vec::new());
        };
        let tool = match i.op {
            Op::Create => "Write",
            Op::Update | Op::Delete => "Edit",
        };
        Some(vec![(tool, json!({"file_path": i.path}))])
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("apply_patch", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let path = ctx.resolve(&input.path);
        let done = match input.op {
            Op::Create => create(ctx, &path, &input.diff).map(|()| "Created"),
            Op::Update => update(ctx, &path, &input.diff).map(|()| "Updated"),
            Op::Delete => delete(ctx, &path).map(|()| "Deleted"),
        };
        match done {
            Ok(verb) => ToolOutput::ok(format!("{verb} {}", input.path)),
            Err(msg) => ToolOutput::error(format!("apply_patch: {}: {msg}", input.path)),
        }
    }
}

fn create(ctx: &ToolCtx, path: &Path, diff: &str) -> Result<(), String> {
    let content = create_contents(diff)?;
    let (canonical, meta) = crate::write::write(ctx, path, content.as_bytes())?;
    ctx.mark_read(canonical, &meta);
    Ok(())
}

fn update(ctx: &ToolCtx, path: &Path, diff: &str) -> Result<(), String> {
    let canonical = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let meta = regular_file(&canonical)?;
    if meta.len() > MAX_PATCH_BYTES {
        return Err(format!(
            "the file is {} bytes, too large to patch (the limit is 16 MiB)",
            meta.len()
        ));
    }
    let mut bytes = Vec::new();
    File::open(&canonical)
        .and_then(|f| f.take(MAX_PATCH_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "the file is not valid UTF-8".to_string())?;
    let updated = apply_update(&text, diff)?;
    let written = crate::write::replace_existing(
        ctx,
        path,
        &canonical,
        &meta,
        Some(text.as_bytes()),
        updated.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    ctx.mark_read(canonical, &written);
    Ok(())
}

fn delete(ctx: &ToolCtx, path: &Path) -> Result<(), String> {
    regular_file(path)?;
    ctx.with_edit(path, Original::Delete, None, || std::fs::remove_file(path))
        .map_err(|e| e.to_string())
}
