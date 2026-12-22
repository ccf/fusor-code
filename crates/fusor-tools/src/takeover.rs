//! Takeover reads (Ruling S34): while a lead holds a takeover write root, what it reads from
//! the tasks root with Read, Grep, Glob or Bash is sidekick text, and arrives inside an
//! untrusted-data envelope sized under the cap, with trusted notes only after it.
//!
//! Detection is broad: a path counts lexically and with its links resolved, a search counts
//! when it starts in the tasks root or above it, and a command counts when `bash.rs` says it
//! may run there or name a directory above it, or cannot be read.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::cap::Captured;
use crate::envelope::{Cursor, PAGE_RESERVE, page, page_cap, untrusted, withheld_notice};
use crate::{ToolCtx, ToolOutput, lock};

/// The source label of a takeover file read, search or listing.
pub(crate) const FILE: &str = "task_file";
/// The source label of a takeover command's output.
pub(crate) const COMMAND: &str = "task_command";

/// The most bytes a character takes in UTF-8.
const MAX_CHAR_BYTES: usize = 4;

impl ToolCtx {
    /// Sets the lead's takeover write roots (Ruling S34): a task's `work/` during a takeover,
    /// none otherwise. Its session sets them at each call.
    pub fn set_takeover_roots(&self, roots: Vec<PathBuf>) {
        *lock(&self.takeover_roots) = roots;
    }

    /// Whether `name` called with `input` returns its result enveloped as a takeover read,
    /// as the tool itself decides it; for the session's check of Ruling 69.
    pub fn takes_over(&self, name: &str, input: &Value) -> bool {
        let field = |k: &str| input.get(k).and_then(Value::as_str);
        match name {
            "Read" => field("file_path").is_some_and(|p| self.reads_taken_over(&self.resolve(p))),
            "Grep" | "Glob" => self
                .search_root(field("path"))
                .is_ok_and(|r| self.searches_taken_over(&r)),
            "Bash" => field("command").is_some_and(|c| {
                let cwd = lock(&self.cwd).clone();
                self.command_taken_over(c, &cwd)
            }),
            _ => false,
        }
    }

    /// The roots whose contents arrive enveloped, each as given and canonical: the takeover
    /// roots and the tasks root while a takeover root is set; none otherwise.
    fn guarded_roots(&self) -> Vec<PathBuf> {
        let roots = lock(&self.takeover_roots).clone();
        if roots.is_empty() {
            return roots;
        }
        roots
            .into_iter()
            .chain(self.tasks_dir())
            .flat_map(|r| {
                let real = std::fs::canonicalize(&r).ok();
                std::iter::once(r).chain(real)
            })
            .collect()
    }

    /// Whether a read of `path` is a takeover read: `path`, with `.` and `..` removed or
    /// with its links resolved, lies under a guarded root.
    pub(crate) fn reads_taken_over(&self, path: &Path) -> bool {
        let roots = self.guarded_roots();
        forms(path).any(|p| roots.iter().any(|r| p.starts_with(r)))
    }

    /// Whether a search of the canonical `root` is a takeover read: it lies under a guarded
    /// root, or holds one, since the walk would descend into it.
    pub(crate) fn searches_taken_over(&self, root: &Path) -> bool {
        let roots = self.guarded_roots();
        forms(root).any(|p| roots.iter().any(|r| p.starts_with(r) || r.starts_with(&p)))
    }

    /// Whether `command`, run from `cwd`, is a takeover read: it may run in a guarded root,
    /// or names a directory above one, erring toward yes as [`crate::bash`] does.
    pub(crate) fn command_taken_over(&self, command: &str, cwd: &Path) -> bool {
        let roots = self.guarded_roots();
        if roots.is_empty() {
            return false;
        }
        let env = self.parent_env();
        roots
            .iter()
            .any(|r| crate::bash::reaches(command, cwd, r, &env, true))
    }
}

/// `p` with `.` and `..` removed, and `p` with its links resolved if it exists.
fn forms(p: &Path) -> impl Iterator<Item = PathBuf> {
    let mut lexical = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                lexical.pop();
            }
            c => lexical.push(c),
        }
    }
    let real = std::fs::canonicalize(p).ok();
    std::iter::once(lexical).chain(real)
}

/// `body` inside an envelope from `source` drawn from the session's nonces, with each of
/// `notes` on a line of its own after the closing tag. An item that cannot be wrapped is
/// withheld (Ruling 59).
pub(crate) fn wrap(
    ctx: &ToolCtx,
    source: &str,
    body: &str,
    notes: &[String],
    is_error: bool,
) -> ToolOutput {
    let wrapped = match untrusted(ctx.nonces(), source, &[], body) {
        Ok(w) => w,
        Err(e) if e.withheld() => return ToolOutput::error(withheld_notice(source)),
        Err(e) => return ToolOutput::error(e.to_string()),
    };
    let mut content = wrapped.text;
    for note in notes {
        content.push('\n');
        content.push_str(note);
    }
    ToolOutput {
        content,
        is_error,
        pointer: None,
        untrusted: Some(source.to_string()),
    }
}

/// A takeover command's output (Ruling S34): whole inside an envelope when it fits a page.
/// Past a page, the output is stored as a blob labelled `task_command`, so ReadStored reads
/// the rest only inside envelopes, and the first page comes back with a trusted note naming
/// the pointer and where to continue. Cap first, then wrap (Ruling 69).
pub(crate) fn command_output(
    ctx: &ToolCtx,
    mut captured: Captured,
    is_error: bool,
    review: Option<&mut crate::review::RecordedCommand>,
) -> ToolOutput {
    let failed =
        |e: std::io::Error| ToolOutput::error(format!("reading the command's output failed: {e}"));
    // What the redactor still holds back is the output's end: keep it before measuring or
    // storing (Ruling S10).
    if let Err(e) = captured.end_redaction() {
        return failed(e);
    }
    let budget = page_cap(ctx.cap_chars()) - PAGE_RESERVE;
    let len = captured.len();
    let head = match captured.head(budget * MAX_CHAR_BYTES + MAX_CHAR_BYTES) {
        Ok(b) => b,
        Err(e) => return failed(e),
    };
    // As text, the way ReadStored counts it: NUL would make the stored output read as binary.
    let text = String::from_utf8_lossy(&head).replace('\0', "\u{fffd}");
    let p = page(&text, Cursor { line: 1, column: 0 }, budget);
    let whole = p.next.is_none() && head.len() as u64 == len;
    let wrapped = |notes: &[String]| {
        let out = wrap(ctx, COMMAND, p.text, notes, is_error);
        if out.untrusted.is_some()
            && let Some(record) = review
        {
            record.excerpt(p.text, "", !whole);
        }
        out
    };
    if whole {
        return wrapped(&[]);
    }
    let lines = p
        .text
        .strip_suffix('\n')
        .unwrap_or(p.text)
        .matches('\n')
        .count()
        + 1;
    let note = match captured.store(&ctx.store, &ctx.lock) {
        Ok(r) => {
            if let Err(e) = ctx.stored.remember_labelled(&r, COMMAND) {
                return ToolOutput::error(e.to_string());
            }
            let dropped = match captured.dropped() {
                0 => String::new(),
                n => format!(", and {n} bytes past the storage limit were dropped"),
            };
            let rest = match p.next {
                Some(c) => format!(
                    "read the rest with ReadStored from offset {} and column {}",
                    c.line, c.column
                ),
                None => "nothing more was stored".into(),
            };
            let note = format!(
                "[Bash: {len} bytes of output, stored at {r}{dropped}; this is lines 1-{lines}; \
                 {rest}]"
            );
            return ToolOutput {
                pointer: Some(r),
                ..wrapped(&[note])
            };
        }
        Err(e) => format!(
            "[Bash: {len} bytes of output; this is lines 1-{lines}, and storing the rest \
             failed: {e}]"
        ),
    };
    wrapped(&[note])
}
