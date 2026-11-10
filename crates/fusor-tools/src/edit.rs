//! Edit: replace an exact string in a file.

use std::io::Write as _;

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Tool, ToolCtx, ToolOutput, open_truncate, parse, regular_file};

pub(crate) struct Edit;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for Edit {
    fn name(&self) -> &'static str {
        "Edit"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Edit".into(),
            description: "Replaces `old_string` with `new_string` in a file read earlier in \
                this session with Read. `old_string` must occur exactly once unless \
                `replace_all` is true. In a file with CRLF line endings, `\\n` in both strings \
                matches and writes CRLF. The file must be UTF-8."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "The file to edit."},
                    "old_string": {"type": "string", "description": "The exact text to replace."},
                    "new_string": {"type": "string", "description": "The replacement text."},
                    "replace_all": {"type": "boolean", "default": false, "description": "Replace every occurrence."}
                },
                "required": ["file_path", "old_string", "new_string"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Edit", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let path = ctx.resolve(&input.file_path);
        match edit(ctx, &path, &input) {
            Ok(n) => ToolOutput::ok(format!(
                "Replaced {n} occurrence{} in {}",
                if n == 1 { "" } else { "s" },
                path.display()
            )),
            Err(msg) => ToolOutput::error(format!("Edit: {}: {msg}", path.display())),
        }
    }
}

fn edit(ctx: &ToolCtx, path: &std::path::Path, input: &Input) -> Result<usize, String> {
    if input.old_string.is_empty() {
        return Err("`old_string` is empty; use Write to create a file".into());
    }
    if input.old_string == input.new_string {
        return Err("`old_string` and `new_string` are the same".into());
    }
    let canonical = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let meta = regular_file(&canonical)?;
    ctx.check_fresh(&canonical, &meta)?;
    let bytes = std::fs::read(&canonical).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "the file is not valid UTF-8".to_string())?;

    let (mut old, mut new) = (input.old_string.clone(), input.new_string.clone());
    if text.contains("\r\n") {
        // A CRLF file: new lines are always written as CRLF, and `old_string` matches in
        // CRLF form if it can, else as given.
        new = to_crlf(&new);
        let crlf = to_crlf(&old);
        if text.contains(&crlf) {
            old = crlf;
        }
    }
    let count = text.matches(&old).count();
    if count == 0 {
        return Err("`old_string` not found in the file".into());
    }
    if count > 1 && !input.replace_all {
        return Err(format!(
            "`old_string` occurs {count} times; add context to make it unique or set \
             `replace_all`"
        ));
    }
    let updated = if input.replace_all {
        text.replace(&old, &new)
    } else {
        text.replacen(&old, &new, 1)
    };
    let mut file = open_truncate(&canonical).map_err(|e| e.to_string())?;
    file.write_all(updated.as_bytes())
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    ctx.mark_read(canonical, &meta);
    Ok(count)
}

/// `s` with every line ending written as CRLF.
fn to_crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}
