//! The conversation as it is shown: rows finished and waiting to go into the terminal's
//! scrollback and the streaming tail of the lead's answer.

use std::path::Path;

use ratatui::text::Line;
use serde_json::Value;

use crate::markdown::Markdown;

/// What a row is, which sets how it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The person's message.
    User,
    /// The lead's answer.
    Assistant,
    /// A finished tool call that succeeded.
    ToolOk,
    /// A finished tool call that failed or was denied.
    ToolErr,
    /// A tool call's output or diff, under its row.
    Output,
    /// Something Fusor says, such as how the session ended.
    Note,
    /// An approval prompt written out in full.
    Prompt,
    Blank,
}

/// One finished line of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub text: String,
    /// The row in styled pieces, drawn in place of the kind's one style, such as an
    /// answer's rendered markdown or a highlighted diff line; `text` is its plain text.
    /// `None` for most.
    pub line: Option<Line<'static>>,
}

impl Row {
    pub fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            line: None,
        }
    }

    /// A row drawn in styled pieces, such as a markdown line or a highlighted diff line.
    pub fn styled(kind: Kind, line: impl Into<Line<'static>>) -> Self {
        let line = line.into();
        Self {
            kind,
            text: line.spans.iter().map(|s| s.content.as_ref()).collect(),
            line: Some(line),
        }
    }
}

/// The transcript. Text is committed only up to its last newline; the rest stays in the tail,
/// drawn in the live region, until a newline or the end of its block finishes it.
#[derive(Debug, Default)]
pub struct Transcript {
    /// Finished rows not yet written to the scrollback.
    pending: Vec<Row>,
    tail: String,
    /// The answer's markdown, rendered as its lines complete.
    md: Markdown,
    /// Whether anything was committed yet, so the first message has no blank row above it.
    started: bool,
    /// Rows of the answer committed since the current request was sent, which a retry of the
    /// request leaves in the scrollback from the failed attempt.
    attempt_rows: usize,
}

impl Transcript {
    /// The person's message, a blank row above it.
    pub fn user(&mut self, text: &str) {
        self.finish_tail();
        self.attempt_rows = 0;
        self.blank();
        for (i, line) in text.lines().enumerate() {
            let mark = if i == 0 { "› " } else { "  " };
            self.push(Row::new(Kind::User, format!("{mark}{line}")));
        }
        self.blank();
    }

    /// A piece of the lead's answer.
    pub fn delta(&mut self, text: &str) {
        self.tail.push_str(text);
        while let Some(i) = self.tail.find('\n') {
            let line: String = self.tail.drain(..=i).collect();
            let rows = self.md.line(line.trim_end_matches('\n'));
            self.push_answer(rows);
        }
    }

    /// The request failed with `class` and is sent again, so its answer streams again from
    /// the start: the unfinished tail is dropped, and the lines the failed attempt already
    /// committed are marked as such, worded by why it failed.
    pub fn retrying(&mut self, class: &fusor_protocol::ErrorClass) {
        use fusor_protocol::ErrorClass;
        self.end_attempt(match class {
            ErrorClass::Dropped => "connection dropped, retrying",
            ErrorClass::Overloaded => "the provider is overloaded, retrying",
            ErrorClass::RateLimited { .. } => "rate limited, retrying",
            _ => "the request failed, retrying",
        });
    }

    /// The request hit a rate limit and is sent again after `wait_line`'s wait: the attempt
    /// ends here, as for `retrying`, and the wait is noted below it. The retry that follows
    /// then finds nothing left to mark.
    pub fn rate_limit_wait(&mut self, wait_line: &str) {
        self.end_attempt("rate limited");
        self.push(Row::new(Kind::Note, wait_line));
    }

    /// Drops the failed attempt's unfinished tail and marks the lines it committed.
    fn end_attempt(&mut self, why: &str) {
        self.tail.clear();
        self.md = Markdown::default();
        let n = std::mem::take(&mut self.attempt_rows);
        let above = match n {
            0 => return,
            1 => "the line above is".to_owned(),
            n => format!("the {n} lines above are"),
        };
        self.push(Row::new(
            Kind::Note,
            format!("{why}: {above} from the failed attempt"),
        ));
    }

    /// The request's answer arrived in full: its rows are no longer an attempt's.
    pub fn attempt_done(&mut self) {
        self.attempt_rows = 0;
    }

    /// A content block ended: its last line is finished, newline or not.
    pub fn block_done(&mut self) {
        self.finish_tail();
    }

    /// Rows from elsewhere, such as a finished tool call's, committed after the tail.
    pub fn rows(&mut self, rows: Vec<Row>) {
        self.finish_tail();
        for r in rows {
            self.push(r);
        }
    }

    /// Rows the person asked for, such as a tool's output Ctrl+O shows, committed as they
    /// are: an answer line half streamed stays whole in the live tail, and its block, such
    /// as an open code fence, goes on under them.
    pub fn aside(&mut self, rows: Vec<Row>) {
        for r in rows {
            self.push(r);
        }
    }

    /// A note from outside the lead's answer, such as a task's journal entry or the answer
    /// to a sidekick's prompt, which may come while the lead streams: committed as
    /// [`Transcript::aside`] commits, leaving the answer's tail and block as they are.
    pub fn aside_note(&mut self, text: &str) {
        self.push(Row::new(Kind::Note, text));
    }

    /// The person interrupted the lead. Lines of an answer cut short are already in the
    /// scrollback, but the lead never got them.
    pub fn interrupted(&mut self) {
        let cut = !self.tail.is_empty() || self.md.holding() || self.attempt_rows > 0;
        self.finish_tail();
        self.attempt_rows = 0;
        self.push(Row::new(
            Kind::Note,
            if cut {
                "interrupted · the lead does not see the unfinished answer above"
            } else {
                "interrupted"
            },
        ));
    }

    /// A line from Fusor itself.
    pub fn note(&mut self, text: &str) {
        self.finish_tail();
        self.push(Row::new(Kind::Note, text));
    }

    /// An approval prompt in full: its lines, the first a heading. A sidekick may ask while
    /// the lead streams, so the answer's tail and block are left as they are.
    pub fn prompt_card(&mut self, lines: &[String]) {
        for (i, l) in lines.iter().enumerate() {
            let text = if i == 0 {
                format!("? {l}")
            } else {
                format!("  {l}")
            };
            self.push(Row::new(Kind::Prompt, text));
        }
    }

    /// Commits the tail.
    pub fn finish(&mut self) {
        self.finish_tail();
    }

    /// The finished rows not yet written, oldest first.
    pub fn take_pending(&mut self) -> Vec<Row> {
        std::mem::take(&mut self.pending)
    }

    /// The unfinished last line of the answer.
    #[cfg(test)]
    pub fn tail(&self) -> &str {
        &self.tail
    }

    /// The live part of the answer as it renders now: lines held back, such as a table
    /// still arriving, then the unfinished last line.
    pub fn live_lines(&self) -> Vec<Line<'static>> {
        self.md.preview(&self.tail)
    }

    /// Ends the answer's block: the tail and any held lines are committed.
    fn finish_tail(&mut self) {
        let mut rows = Vec::new();
        if !self.tail.is_empty() {
            let line = std::mem::take(&mut self.tail);
            rows = self.md.line(&line);
        }
        rows.extend(self.md.finish());
        self.push_answer(rows);
    }

    fn push_answer(&mut self, rows: Vec<Line<'static>>) {
        for line in rows {
            self.attempt_rows += 1;
            self.push(Row::styled(Kind::Assistant, line));
        }
    }

    fn blank(&mut self) {
        if self.started {
            self.push(Row::new(Kind::Blank, ""));
        }
    }

    fn push(&mut self, row: Row) {
        self.started = true;
        self.pending.push(row);
    }
}

/// A tool call as one row: its name, two spaces, and what it acts on, such as
/// `Read  src/lib.rs`. A path under `cwd` is shown relative to it.
pub fn tool_label(name: &str, input: &Value, cwd: &Path) -> String {
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    let arg = match name {
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => field("file_path")
            .or_else(|| field("notebook_path"))
            .map(|p| relative(p, cwd)),
        "apply_patch" => field("path").map(|p| relative(p, cwd)),
        "Bash" => field("command").map(|c| c.lines().next().unwrap_or("").to_owned()),
        "Glob" | "Grep" => field("pattern").map(str::to_owned),
        "WebFetch" => field("url").map(str::to_owned),
        _ => None,
    };
    match arg {
        Some(a) => format!("{name}  {a}"),
        None => name.to_owned(),
    }
}

fn relative(p: &str, cwd: &Path) -> String {
    Path::new(p)
        .strip_prefix(cwd)
        .map_or_else(|_| p.to_owned(), |r| r.display().to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn texts(t: &mut Transcript) -> Vec<String> {
        t.take_pending().into_iter().map(|r| r.text).collect()
    }

    #[test]
    fn text_commits_by_complete_lines() {
        let mut t = Transcript::default();
        t.delta("one\ntw");
        assert_eq!(texts(&mut t), ["one"]);
        assert_eq!(t.tail(), "tw");
        t.delta("o\nthr");
        assert_eq!(texts(&mut t), ["two"]);
        t.block_done();
        assert_eq!(texts(&mut t), ["thr"]);
        assert_eq!(t.tail(), "");
    }

    #[test]
    fn answer_rows_are_rendered_markdown_and_tables_wait() {
        let mut t = Transcript::default();
        t.delta("# Title\nsee `x`\n| a | b |\n|---|---|\n| 1 |");
        let rows = t.take_pending();
        let shown: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(shown, ["# Title", "see x"]);
        assert!(rows.iter().all(|r| r.line.is_some()));
        // The table and the half-typed row are live, not committed.
        let live: Vec<String> = t
            .live_lines()
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(live, ["a │ b", "──┼──", "| 1 |"]);
        // The block's end commits the whole table.
        t.block_done();
        assert_eq!(texts(&mut t), ["a │ b", "──┼──", "1"]);
        assert!(t.live_lines().is_empty());
    }

    #[test]
    fn tool_rows_name_what_they_act_on() {
        let cwd = Path::new("/repo");
        assert_eq!(
            tool_label("Read", &json!({"file_path": "/repo/src/lib.rs"}), cwd),
            "Read  src/lib.rs"
        );
        assert_eq!(
            tool_label("Bash", &json!({"command": "cargo test\necho"}), cwd),
            "Bash  cargo test"
        );
        assert_eq!(tool_label("Task", &json!({}), cwd), "Task");
    }
}
