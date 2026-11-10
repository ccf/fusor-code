//! Write: create or replace a file.

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Tool, ToolCtx, ToolOutput, parse};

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
        // A dangling link counts as existing: writing through it would create its target.
        if std::fs::symlink_metadata(&path).is_ok() {
            let canonical = match std::fs::canonicalize(&path) {
                Ok(p) => p,
                Err(e) => return fail(&e),
            };
            if canonical.is_dir() {
                return fail(&"is a directory");
            }
            if !ctx.has_read(&canonical) {
                return fail(&"the file exists; Read it before overwriting it");
            }
        } else if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return fail(&e);
        }
        if let Err(e) = std::fs::write(&path, &input.content) {
            return fail(&e);
        }
        match std::fs::canonicalize(&path) {
            Ok(canonical) => ctx.mark_read(canonical),
            Err(e) => return fail(&e),
        }
        ToolOutput::ok(format!(
            "Wrote {} bytes to {}",
            input.content.len(),
            path.display()
        ))
    }
}
