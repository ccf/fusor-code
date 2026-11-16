//! The conversation as it is shown: rows finished and waiting to go into the terminal's
//! scrollback, the streaming tail of the lead's answer, and the tool calls still running.

use std::path::Path;

use serde_json::Value;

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
}

impl Row {
    fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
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
    /// Tool calls shown as running: id and label.
    running: Vec<(String, String)>,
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
            self.push_answer(line.trim_end_matches('\n'));
        }
    }

    /// The request failed and is sent again, so its answer streams again from the start: the
    /// unfinished tail is dropped, and the lines the failed attempt already committed are
    /// marked as such.
    pub fn retrying(&mut self) {
        self.end_attempt("connection dropped, retrying");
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

    /// A tool call started: shown running in the live region until its result.
    pub fn tool_call(&mut self, id: &str, label: String) {
        self.finish_tail();
        self.running.push((id.to_owned(), label));
    }

    /// A tool call's result: its row is committed with a mark, and for a failure the first
    /// line of why.
    pub fn tool_result(&mut self, id: &str, is_error: bool, content: &str) {
        let label = match self.running.iter().position(|(i, _)| i == id) {
            Some(n) => self.running.remove(n).1,
            None => return,
        };
        let row = if is_error {
            let why = content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            Row::new(Kind::ToolErr, format!("✗ {label} — {}", why.trim()))
        } else {
            Row::new(Kind::ToolOk, format!("✓ {label}"))
        };
        self.push(row);
    }

    /// The person interrupted the lead. Lines of an answer cut short are already in the
    /// scrollback, but the lead never got them.
    pub fn interrupted(&mut self) {
        let cut = !self.tail.is_empty() || self.attempt_rows > 0;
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

    /// An approval prompt in full: its lines, the first a heading.
    pub fn prompt_card(&mut self, lines: &[String]) {
        self.finish_tail();
        for (i, l) in lines.iter().enumerate() {
            let text = if i == 0 {
                format!("? {l}")
            } else {
                format!("  {l}")
            };
            self.push(Row::new(Kind::Prompt, text));
        }
    }

    /// Commits everything still live: the tail, and running tool calls as unfinished.
    pub fn finish(&mut self) {
        self.finish_tail();
        for (_, label) in std::mem::take(&mut self.running) {
            self.push(Row::new(
                Kind::ToolErr,
                format!("· {label} (did not finish)"),
            ));
        }
    }

    /// The finished rows not yet written, oldest first.
    pub fn take_pending(&mut self) -> Vec<Row> {
        std::mem::take(&mut self.pending)
    }

    /// The unfinished last line of the answer.
    pub fn tail(&self) -> &str {
        &self.tail
    }

    /// The labels of the tool calls still running, oldest first.
    pub fn running(&self) -> impl Iterator<Item = &str> {
        self.running.iter().map(|(_, l)| l.as_str())
    }

    fn finish_tail(&mut self) {
        if !self.tail.is_empty() {
            let line = std::mem::take(&mut self.tail);
            self.push_answer(&line);
        }
    }

    fn push_answer(&mut self, line: &str) {
        self.attempt_rows += 1;
        self.push(Row::new(Kind::Assistant, line));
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
