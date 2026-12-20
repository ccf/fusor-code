//! Glob: file paths matching a pattern, newest first.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use globset::GlobBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::envelope::{PAGE_RESERVE, page_cap};
use crate::walk::{self, Ignores};
use crate::{Tool, ToolCtx, ToolOutput, parse, takeover};

/// The most paths one result lists.
const MAX_RESULTS: usize = 100;

pub(crate) struct Glob;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
}

#[async_trait]
impl Tool for Glob {
    fn name(&self) -> &'static str {
        "Glob"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Glob".into(),
            description: "Finds files whose path, relative to `path` (default: the working \
                directory), matches a glob such as `**/*.rs` or `src/*.{ts,tsx}`. Returns \
                absolute paths, most recently modified first, at most 100. `.gitignore` is not \
                honoured; `.git/` and secret files are skipped."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "The glob to match."},
                    "path": {"type": "string", "description": "The directory to search."}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Glob", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let root = match ctx.search_root(input.path.as_deref()) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(format!("Glob: {e}")),
        };
        let matcher = match GlobBuilder::new(&input.pattern)
            .literal_separator(true)
            .build()
        {
            Ok(g) => g.compile_matcher(),
            Err(e) => return ToolOutput::error(format!("Glob: {e}")),
        };
        let absolute = Path::new(&input.pattern).is_absolute();
        let mut hits: Vec<(SystemTime, PathBuf)> = walk::files(
            &root,
            Ignores::None,
            &ctx.home,
            &ctx.fusor_dir,
            ctx.search_exclusions("Glob", &root).as_ref(),
            &ctx.cancel,
        )
        .into_iter()
        .filter(|p| {
            let candidate = if absolute {
                p.as_path()
            } else {
                p.strip_prefix(&root).unwrap_or(p)
            };
            matcher.is_match(candidate)
        })
        .map(|p| {
            let mtime = std::fs::symlink_metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (mtime, p)
        })
        .collect();
        hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_string_lossy().cmp(&b.1.to_string_lossy()))
        });
        // A takeover listing of the tasks root (Ruling S34).
        if ctx.searches_taken_over(&root) {
            return enveloped(ctx, &hits);
        }
        if hits.is_empty() && !ctx.is_scout() {
            return ToolOutput::ok("No files found");
        }
        let total = hits.len();
        let paths = listing(&hits);
        let note = if total > MAX_RESULTS {
            format!(
                "(results truncated: {MAX_RESULTS} of {total} shown; narrow the pattern or path)\n"
            )
        } else {
            String::new()
        };
        if let Some(book) = &ctx.evidence {
            let source = format!("Glob {} in {}", input.pattern, root.display());
            return book.search(ctx, source, &paths, note);
        }
        let mut out = String::from_utf8_lossy(&paths).into_owned();
        out.push_str(&note);
        ToolOutput::ok(out)
    }
}

fn listing(hits: &[(SystemTime, PathBuf)]) -> Vec<u8> {
    let mut paths = Vec::new();
    for (_, path) in hits.iter().take(MAX_RESULTS) {
        paths.extend_from_slice(path.as_os_str().as_encoded_bytes());
        paths.push(b'\n');
    }
    paths
}

/// The paths, newest first, inside an envelope sized to a page, at most 100 of them, and the
/// notes about them after it (Ruling S34).
fn enveloped(ctx: &ToolCtx, hits: &[(SystemTime, PathBuf)]) -> ToolOutput {
    let budget = page_cap(ctx.cap_chars()) - PAGE_RESERVE;
    let (mut body, mut chars, mut shown) = (String::new(), 0, 0);
    for (_, p) in hits.iter().take(MAX_RESULTS) {
        let p = p.to_string_lossy();
        let n = p.chars().count() + 1;
        if chars + n > budget {
            break;
        }
        body.push_str(&p);
        body.push('\n');
        chars += n;
        shown += 1;
    }
    let mut notes = Vec::new();
    if hits.is_empty() {
        notes.push("[Glob: no files found]".to_string());
    } else if shown < hits.len() {
        notes.push(format!(
            "[Glob: results truncated: {shown} of {} shown; narrow the pattern or path]",
            hits.len()
        ));
    }
    takeover::wrap(ctx, takeover::FILE, &body, &notes, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn listing_preserves_invalid_path_bytes_for_evidence() {
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"bad\xff"));
        let good = PathBuf::from("honest\u{fffd}");
        let bytes = listing(&[
            (SystemTime::UNIX_EPOCH, bad),
            (SystemTime::UNIX_EPOCH, good),
        ]);
        let mut sample = crate::evidence::Sample::new("Glob".into());
        sample.push_decoded(&bytes, &String::from_utf8_lossy(&bytes), 0);
        assert_eq!(sample.text, "bad\u{fffd}\nhonest\u{fffd}\n");
        assert_eq!(sample.lossy_lines, [1]);
    }
}
