//! Grep: regex search over file contents, honouring `.gitignore`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use globset::{GlobBuilder, GlobMatcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::Bytes;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::envelope::{PAGE_RESERVE, page_cap};
use crate::walk::{self, Ignores};
use crate::{CAP_CHARS, Tool, ToolCtx, ToolOutput, parse, takeover, truncate_chars};

/// Room left under the cap for the closing notes.
const NOTE_ROOM: usize = 4_000;
/// The most unreadable files the error note names.
const MAX_ERRORS: usize = 20;
/// The most one file's search may buffer: a longer line, or a larger file in multiline
/// mode, is reported as unreadable rather than read into memory.
const HEAP_LIMIT: usize = 64 << 20;
/// The compiled size limits of the regex and its lazy DFA.
const REGEX_SIZE_LIMIT: usize = 10 << 20;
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
        let root = match ctx.search_root(input.path.as_deref()) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(format!("Grep: {e}")),
        };
        // A takeover search of the tasks root is sized to a page and enveloped (Ruling S34).
        let enveloped = ctx.searches_taken_over(&root);
        let cap = if enveloped {
            page_cap(ctx.cap_chars()) - PAGE_RESERVE
        } else {
            CAP_CHARS
        };
        let source = ctx.evidence.as_ref().map(|book| {
            (
                book,
                format!("Grep {} in {}", input.pattern, root.display()),
            )
        });
        let job = Job {
            scanner: source.as_ref().map(|_| {
                ctx.scanner()
                    .cloned()
                    .unwrap_or_else(fusor_secrets::Scanner::empty)
            }),
            input,
            ignored: ctx.search_exclusions("Grep", &root),
            root,
            home: ctx.home.clone(),
            fusor_dir: ctx.fusor_dir.clone(),
            cancel: ctx.cancel.clone(),
            cap,
        };
        // The walk and search block, so they run off the async workers.
        match tokio::task::spawn_blocking(move || grep(&job, HEAP_LIMIT)).await {
            Ok(Ok(found)) if enveloped => found.enveloped(ctx, cap),
            Ok(Ok(found)) => {
                if let Some((book, source)) = source {
                    let mut notes = error_note(&found.errors, found.note_room);
                    if found.cut {
                        notes.push_str("[search output cut]");
                    }
                    return book.search(ctx, source, &found.matches, notes);
                }
                ToolOutput::ok(found.plain())
            }
            Ok(Err(e)) => ToolOutput::error(format!("Grep: {e}")),
            Err(e) => ToolOutput::error(format!("Grep: the search failed: {e}")),
        }
    }
}

/// One search, owning what it needs to run on a blocking thread.
struct Job {
    scanner: Option<fusor_secrets::Scanner>,
    input: Input,
    /// The canonical file or directory searched.
    root: PathBuf,
    home: PathBuf,
    fusor_dir: PathBuf,
    /// The session's `.fusorignore` matcher: listed files are never opened.
    ignored: Option<std::sync::Arc<dyn fusor_policy::IgnoredPaths>>,
    cancel: CancellationToken,
    /// The most characters the output holds, notes included.
    cap: usize,
}

/// What a search found: the matching entries, whether they were cut at the cap, and the
/// files that could not be read.
struct Found {
    matches: Vec<u8>,
    cut: bool,
    errors: Vec<String>,
    /// The characters the error lines may take.
    note_room: usize,
}

impl Found {
    /// The output as one text: the entries, then the notes (M0's form).
    fn plain(self) -> String {
        let mut out = String::from_utf8_lossy(&self.matches).into_owned();
        if out.is_empty() && !self.cut {
            out.push_str("No files found\n");
        }
        if self.cut {
            out.push_str(&format!(
                "(output cut at {CAP_CHARS} characters; narrow the pattern, path or glob)\n"
            ));
        }
        out.push_str(&error_note(&self.errors, self.note_room));
        out
    }

    /// The entries and the unreadable files' lines inside an envelope, and the notes about
    /// them after it (Ruling S34).
    fn enveloped(self, ctx: &ToolCtx, cap: usize) -> ToolOutput {
        let (lines, shown) = error_lines(&self.errors, self.note_room);
        let mut notes = Vec::new();
        if self.matches.is_empty() && !self.cut && self.errors.is_empty() {
            notes.push("[Grep: no files found]".to_string());
        }
        if self.cut {
            notes.push(format!(
                "[Grep: output cut at {cap} characters; narrow the pattern, path or glob]"
            ));
        }
        if !self.errors.is_empty() {
            notes.push(format!(
                "[Grep: {} files could not be read; the last {shown} lines of the data name \
                 {}]",
                self.errors.len(),
                if shown == self.errors.len() {
                    "them"
                } else {
                    "some of them"
                }
            ));
        }
        let mut text = String::from_utf8_lossy(&self.matches).into_owned();
        text.push_str(&lines);
        takeover::wrap(ctx, takeover::FILE, &text, &notes, false)
    }
}

/// Runs `job`, letting the searcher buffer at most `heap_limit` bytes of one file.
fn grep(job: &Job, heap_limit: usize) -> Result<Found, String> {
    let input = &job.input;
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(input.case_insensitive)
        .multi_line(input.multiline)
        .dot_matches_new_line(input.multiline)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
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
        // A scout must see the original bytes. Automatic BOM decoding
        // can replace malformed UTF-16 before even a byte sink sees it.
        .bom_sniffing(job.scanner.is_none())
        .line_number(true)
        .multi_line(input.multiline)
        .binary_detection(BinaryDetection::quit(0))
        .heap_limit(Some(heap_limit))
        .build();
    // A glob with a `/` matches paths relative to the directory searched, or to the
    // directory holding the file searched.
    let base = if job.root.is_file() {
        job.root.parent().unwrap_or(&job.root)
    } else {
        &job.root
    };

    let mut files = walk::files(
        &job.root,
        Ignores::Honour,
        &job.home,
        &job.fusor_dir,
        job.ignored.as_ref(),
        &job.cancel,
    );
    files.sort();
    let note_room = NOTE_ROOM.min(job.cap / 4);
    let mut out = Vec::new();
    let mut chars = 0;
    let mut errors = Vec::new();
    let mut cut = false;
    for file in files {
        if job.cancel.is_cancelled() {
            break;
        }
        if let Some(f) = &filter
            && !glob_matches(f, input.glob.as_deref().unwrap_or(""), base, &file)
        {
            continue;
        }
        let budget = job.cap - note_room - chars;
        let (entry, full) = match search(
            &mut searcher,
            &matcher,
            &file,
            input.output_mode,
            budget,
            job.scanner.as_ref(),
        ) {
            Ok(Some(e)) => e,
            Ok(None) => continue,
            Err(e) => {
                errors.push(format!("{}: {e}", file.display()));
                continue;
            }
        };
        chars += String::from_utf8_lossy(&entry).chars().count();
        out.extend_from_slice(&entry);
        if !full {
            cut = true;
            break;
        }
    }
    Ok(Found {
        matches: out,
        cut,
        errors,
        note_room,
    })
}

/// The files that could not be read, one line each: whole entries only, at most 20 of them
/// and at most `room - 100` characters; and how many it shows.
fn error_lines(errors: &[String], room: usize) -> (String, usize) {
    let mut lines = String::new();
    let mut shown = 0;
    for e in errors.iter().take(MAX_ERRORS) {
        let line = format!("  {e}\n");
        if lines.chars().count() + line.chars().count() > room.saturating_sub(100) {
            break;
        }
        lines.push_str(&line);
        shown += 1;
    }
    (lines, shown)
}

/// The files that could not be read: whole entries only, at most 20 of them and at most
/// `room` characters, then a count of the rest. Empty when there are none.
fn error_note(errors: &[String], room: usize) -> String {
    if errors.is_empty() {
        return String::new();
    }
    let mut note = format!("{} files could not be read:\n", errors.len());
    let mut shown = 0;
    for e in errors.iter().take(MAX_ERRORS) {
        let line = format!("  {e}\n");
        if note.chars().count() + line.chars().count() > room - 100 {
            break;
        }
        note.push_str(&line);
        shown += 1;
    }
    if shown < errors.len() {
        note.push_str(&format!("  and {} more\n", errors.len() - shown));
    }
    note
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
    scanner: Option<&fusor_secrets::Scanner>,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let name = file.as_os_str().as_encoded_bytes();
    let name_chars = file.to_string_lossy().chars().count();
    let mut lines = Vec::new();
    let mut used = 0;
    let mut full = true;
    let mut count = 0u64;
    let sink = Bytes(|n, text: &[u8]| {
        count += 1;
        match mode {
            Mode::FilesWithMatches => return Ok(false),
            Mode::Count => {}
            Mode::Content => {
                for (i, line) in text.split_inclusive(|&b| b == b'\n').enumerate() {
                    let line = line
                        .strip_suffix(b"\r\n")
                        .or_else(|| line.strip_suffix(b"\n"))
                        .unwrap_or(line);
                    let (line, chars) = line_prefix(line);
                    let number = format!(":{}:", n + i as u64);
                    let len = name_chars + number.len() + chars + 1;
                    if used + len > budget {
                        full = false;
                        return Ok(false);
                    }
                    used += len;
                    lines.extend_from_slice(name);
                    lines.extend_from_slice(number.as_bytes());
                    lines.extend_from_slice(line);
                    lines.push(b'\n');
                }
            }
        }
        Ok(true)
    });
    if let Some(scanner) = scanner {
        // Scan from the beginning so a selected line in a multi-line secret
        // cannot slip through with its header outside the search output.
        let input = crate::read_stored::Redacting::new(std::fs::File::open(file)?, scanner);
        searcher.search_reader(matcher, input, sink)?;
    } else {
        searcher.search_path(matcher, file, sink)?;
    }
    if count == 0 {
        return Ok(None);
    }
    let suffix = match mode {
        Mode::FilesWithMatches => "\n".to_owned(),
        Mode::Count => format!(":{count}\n"),
        Mode::Content => return Ok(Some((lines, full))),
    };
    if name_chars + suffix.len() > budget {
        return Ok(Some((Vec::new(), false)));
    }
    lines.extend_from_slice(name);
    lines.extend_from_slice(suffix.as_bytes());
    Ok(Some((lines, true)))
}

/// The original bytes of the first MAX_LINE_CHARS displayed characters.
/// Each invalid sequence will become one replacement character, but the
/// evidence recorder needs the bytes to distinguish it from a literal one.
fn line_prefix(line: &[u8]) -> (&[u8], usize) {
    let (mut bytes, mut chars) = (0, 0);
    for chunk in line.utf8_chunks() {
        let valid = truncate_chars(chunk.valid(), MAX_LINE_CHARS - chars);
        bytes += valid.len();
        chars += valid.chars().count();
        if chars == MAX_LINE_CHARS {
            break;
        }
        if !chunk.invalid().is_empty() {
            bytes += chunk.invalid().len();
            chars += 1;
        }
    }
    (&line[..bytes], chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(root: PathBuf, input: Value) -> Job {
        Job {
            scanner: None,
            input: serde_json::from_value(input).unwrap(),
            home: root.join("home"),
            fusor_dir: root.join("fusor"),
            ignored: None,
            root,
            cancel: CancellationToken::new(),
            cap: CAP_CHARS,
        }
    }

    #[test]
    fn a_line_over_the_heap_limit_is_reported_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        // One 2 MiB line against a 1 MiB limit.
        let mut long = "x".repeat(2 << 20);
        long.push_str("needle\n");
        std::fs::write(root.join("long.txt"), long).unwrap();
        std::fs::write(root.join("short.txt"), "needle\n").unwrap();
        for mode in ["files_with_matches", "content", "count"] {
            let out = grep(
                &job(
                    root.clone(),
                    json!({"pattern": "needle", "output_mode": mode}),
                ),
                1 << 20,
            )
            .unwrap()
            .plain();
            assert!(out.contains("short.txt"), "{mode}: {out}");
            assert!(out.contains("1 files could not be read"), "{mode}: {out}");
            assert!(out.contains("long.txt: "), "{mode}: {out}");
            assert!(out.len() < 1000, "{mode}: {}", out.len());
        }
        // With the default limit the same file is searched.
        let out = grep(&job(root.clone(), json!({"pattern": "needle"})), HEAP_LIMIT)
            .unwrap()
            .plain();
        assert!(out.contains("long.txt\n"), "{out}");
        assert!(!out.contains("could not be read"), "{out}");
    }
}
