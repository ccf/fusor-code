//! Grep: regex search over file contents, honouring `.gitignore`.

use std::path::Path;

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use globset::{GlobBuilder, GlobMatcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::Lossy;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::walk::{self, Ignores};
use crate::{CAP_CHARS, Tool, ToolCtx, ToolOutput, parse, truncate_chars};

/// Room left under the cap for the closing notes.
const NOTE_ROOM: usize = 400;
/// Characters kept from each matching line in `content` mode.
const MAX_LINE_CHARS: usize = 2_000;

pub(crate) struct Grep;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    FilesWithMatches,
    Content,
    Count,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    output_mode: Mode,
    #[serde(rename = "-i", default)]
    case_insensitive: bool,
    #[serde(default)]
    multiline: bool,
}

#[async_trait]
impl Tool for Grep {
    fn name(&self) -> &'static str {
        "Grep"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Grep".into(),
            description: "Searches file contents for a regular expression (Rust regex \
                syntax) under `path` (default: the working directory), honouring \
                `.gitignore`. `glob` filters files, such as `*.rs` or `src/**/*.{ts,tsx}`. \
                `output_mode` is `files_with_matches` (default: matching file paths), \
                `content` (`path:line:text`) or `count` (`path:matching lines`). `-i` ignores \
                case; `multiline` lets `.` and the pattern span lines. Binary and secret files \
                are skipped."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "The regular expression."},
                    "path": {"type": "string", "description": "The file or directory to search."},
                    "glob": {"type": "string", "description": "Only search files matching this glob."},
                    "output_mode": {
                        "type": "string",
                        "enum": ["files_with_matches", "content", "count"],
                        "default": "files_with_matches"
                    },
                    "-i": {"type": "boolean", "description": "Ignore case."},
                    "multiline": {"type": "boolean", "description": "Let matches span lines."}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Grep", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        match grep(ctx, &input) {
            Ok(out) => ToolOutput::ok(out),
            Err(e) => ToolOutput::error(format!("Grep: {e}")),
        }
    }
}

fn grep(ctx: &ToolCtx, input: &Input) -> Result<String, String> {
    let root = ctx.search_root(input.path.as_deref())?;
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(input.case_insensitive)
        .multi_line(input.multiline)
        .dot_matches_new_line(input.multiline)
        .build(&input.pattern)
        .map_err(|e| e.to_string())?;
    let filter = match &input.glob {
        Some(g) => Some(
            GlobBuilder::new(g)
                .literal_separator(true)
                .build()
                .map_err(|e| e.to_string())?
                .compile_matcher(),
        ),
        None => None,
    };
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .multi_line(input.multiline)
        .binary_detection(BinaryDetection::quit(0))
        .build();

    let mut files = walk::files(
        &root,
        Ignores::Honour,
        &ctx.home,
        &ctx.fusor_dir,
        &ctx.cancel,
    );
    files.sort();
    let mut out = String::new();
    let mut chars = 0;
    let mut errors = Vec::new();
    let mut cut = false;
    for file in files {
        if ctx.cancel.is_cancelled() {
            break;
        }
        if let Some(f) = &filter
            && !glob_matches(f, input.glob.as_deref().unwrap_or(""), &root, &file)
        {
            continue;
        }
        let budget = CAP_CHARS - NOTE_ROOM - chars;
        let (entry, full) = match search(&mut searcher, &matcher, &file, input.output_mode, budget)
        {
            Ok(Some(e)) => e,
            Ok(None) => continue,
            Err(e) => {
                errors.push(format!("{}: {e}", file.display()));
                continue;
            }
        };
        chars += entry.chars().count();
        out.push_str(&entry);
        if !full {
            cut = true;
            break;
        }
    }
    if out.is_empty() && !cut {
        out.push_str("No files found\n");
    }
    if cut {
        out.push_str(&format!(
            "(output cut at {CAP_CHARS} characters; narrow the pattern, path or glob)\n"
        ));
    }
    if !errors.is_empty() {
        let note = format!(
            "({} files could not be read: {})\n",
            errors.len(),
            errors.join("; ")
        );
        out.push_str(truncate_chars(&note, NOTE_ROOM / 2));
    }
    Ok(out)
}

/// A glob with a `/` matches the path relative to the root; one without matches the name.
fn glob_matches(m: &GlobMatcher, glob: &str, root: &Path, file: &Path) -> bool {
    if glob.contains('/') {
        m.is_match(file.strip_prefix(root).unwrap_or(file))
    } else {
        file.file_name().is_some_and(|n| m.is_match(n))
    }
}

/// What `file` contributes to the output in `mode`, at most `budget` characters, and
/// whether that is all of it; `None` if nothing matches.
fn search(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    file: &Path,
    mode: Mode,
    budget: usize,
) -> std::io::Result<Option<(String, bool)>> {
    let name = file.to_string_lossy();
    let mut lines = String::new();
    let mut used = 0;
    let mut full = true;
    let mut count = 0u64;
    searcher.search_path(
        matcher,
        file,
        Lossy(|n, text| {
            count += 1;
            match mode {
                Mode::FilesWithMatches => return Ok(false),
                Mode::Count => {}
                Mode::Content => {
                    for (i, line) in text.lines().enumerate() {
                        let line = truncate_chars(line, MAX_LINE_CHARS);
                        let entry = format!("{name}:{}:{line}\n", n + i as u64);
                        let len = entry.chars().count();
                        if used + len > budget {
                            full = false;
                            return Ok(false);
                        }
                        used += len;
                        lines.push_str(&entry);
                    }
                }
            }
            Ok(true)
        }),
    )?;
    if count == 0 {
        return Ok(None);
    }
    let entry = match mode {
        Mode::FilesWithMatches => format!("{name}\n"),
        Mode::Count => format!("{name}:{count}\n"),
        Mode::Content => return Ok(Some((lines, full))),
    };
    if entry.chars().count() > budget {
        return Ok(Some((String::new(), false)));
    }
    Ok(Some((entry, true)))
}
