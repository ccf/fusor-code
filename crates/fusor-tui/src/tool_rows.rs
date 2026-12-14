//! Tool calls as rows: one per call with what it acts on, a running or done mark and how long
//! it took, then its output collapsed to a few lines, or the diff of a file it changed.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::diff;
use crate::transcript::{Kind, Row, tool_label};

/// The output lines a finished call shows before "… n more lines".
pub const PREVIEW: usize = 5;

/// A call still running.
struct Running {
    id: String,
    name: String,
    label: String,
    input: Value,
    before: Option<String>,
    /// The file existed before the call, whether or not `before` holds it.
    existing: bool,
    /// The call was asked about, and its prompt showed the diff.
    asked: bool,
    started: Instant,
}

/// The rows the last call that hid output did not show, for Ctrl+O.
struct Hidden {
    label: String,
    rows: Vec<Row>,
}

/// The tool calls running, and what the last finished one left out.
#[derive(Default)]
pub struct ToolRows {
    running: Vec<Running>,
    last: Option<Hidden>,
    /// Ctrl+O was pressed: output is shown in full until it is pressed again.
    expanded: bool,
}

impl ToolRows {
    /// A call started: shown running in the live region until its result. `before` is the
    /// file it acts on as it was before the call, and whether that file existed; `asked` says
    /// it was asked about. Only a file-changing call's prompt showed a diff, which its result
    /// then does not show again.
    pub fn call(
        &mut self,
        id: &str,
        name: &str,
        input: Value,
        (before, existing): (Option<String>, bool),
        asked: bool,
        cwd: &Path,
    ) {
        self.running.push(Running {
            id: id.to_owned(),
            name: name.to_owned(),
            label: tool_label(name, &input, cwd),
            input,
            before,
            existing,
            asked: asked && diff::has_diff(name),
            started: Instant::now(),
        });
    }

    /// A call's result, as the rows to commit: its row with a mark and the time it took,
    /// then the diff of a file it changed, or its output collapsed to [`PREVIEW`] lines. A
    /// result for no running call commits nothing.
    pub fn result(&mut self, id: &str, is_error: bool, content: &str) -> Vec<Row> {
        self.result_took(id, is_error, content, None)
    }

    /// [`ToolRows::result`], with the logged duration for a replayed call. Only live
    /// calls can leave hidden rows for Ctrl+O to reveal.
    pub fn result_took(
        &mut self,
        id: &str,
        is_error: bool,
        content: &str,
        logged_duration: Option<Duration>,
    ) -> Vec<Row> {
        let Some(n) = self.running.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        let call = self.running.remove(n);
        let took = elapsed(logged_duration.unwrap_or_else(|| call.started.elapsed()));
        let (mark, kind) = if is_error {
            ("✗", Kind::ToolErr)
        } else {
            ("✓", Kind::ToolOk)
        };
        let mut rows = vec![Row::new(kind, format!("{mark} {} · {took}", call.label))];
        let (shown, hidden, what) = if is_error {
            output(content)
        } else if !call.asked
            && let Some(row) = diff::too_large(
                &call.name,
                &call.input,
                call.before.as_deref(),
                call.existing,
            )
        {
            (vec![row], Vec::new(), String::new())
        } else if !call.asked
            && let Some((path, lines)) =
                diff::for_call(&call.name, &call.input, call.before.as_deref())
        {
            let (shown, rest) = diff::rows(&path, &lines);
            let n = rest.len();
            (shown, rest, plural(n, "more diff line"))
        } else if call.asked || quiet(&call.name) {
            (Vec::new(), Vec::new(), String::new())
        } else {
            output(content)
        };
        rows.extend(shown);
        // Output that hides nothing leaves an earlier call's promise standing. While
        // expanded nothing is held: Ctrl+O showed it.
        if self.expanded {
            rows.extend(hidden);
        } else if !hidden.is_empty() && logged_duration.is_some() {
            rows.push(Row::new(
                Kind::Note,
                format!("  … {what} in the session log"),
            ));
        } else if !hidden.is_empty() {
            rows.push(Row::new(
                Kind::Note,
                format!("  … {what} (Ctrl+O shows them)"),
            ));
            self.last = Some(Hidden {
                label: call.label,
                rows: hidden,
            });
        }
        rows
    }

    /// Ctrl+O: switches between collapsed and full output. Expanding also shows, once, what
    /// the last call that hid output left out. Lines already in the scrollback stay as they are.
    pub fn toggle(&mut self) -> Vec<Row> {
        self.expanded = !self.expanded;
        if !self.expanded {
            return vec![Row::new(
                Kind::Note,
                format!("tool output collapsed to {PREVIEW} lines (Ctrl+O shows it in full)"),
            )];
        }
        let mut rows = vec![Row::new(
            Kind::Note,
            "tool output shown in full (Ctrl+O collapses it)",
        )];
        if let Some(h) = self.last.take() {
            rows.push(Row::new(Kind::Note, format!("the rest of {}:", h.label)));
            rows.extend(h.rows);
        }
        rows
    }

    /// The running calls' labels with how long each has run, oldest first.
    pub fn running(&self) -> impl Iterator<Item = String> + '_ {
        self.running
            .iter()
            .map(|c| format!("{} · {}", c.label, seconds(c.started.elapsed())))
    }

    pub fn is_running(&self) -> bool {
        !self.running.is_empty()
    }

    /// Every call still running, as unfinished rows.
    pub fn finish(&mut self) -> Vec<Row> {
        std::mem::take(&mut self.running)
            .into_iter()
            .map(|c| Row::new(Kind::ToolErr, format!("· {} (did not finish)", c.label)))
            .collect()
    }
}

/// Tools whose successful output is not shown: what they read the model reads, not the
/// person.
fn quiet(name: &str) -> bool {
    matches!(
        name,
        "Read" | "ReadStored" | "Write" | "Edit" | "apply_patch"
    )
}

/// `content` as output rows: the first [`PREVIEW`] lines, the rest, and the count of the rest.
fn output(content: &str) -> (Vec<Row>, Vec<Row>, String) {
    let content = content.trim_end_matches('\n');
    let mut lines: Vec<Row> = if content.trim().is_empty() {
        Vec::new()
    } else {
        content
            .lines()
            .map(|l| Row::new(Kind::Output, format!("  {l}")))
            .collect()
    };
    let rest = lines.split_off(lines.len().min(PREVIEW));
    let n = rest.len();
    (lines, rest, plural(n, "more line"))
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// How long a call has run, to the second, as the live region redraws once a second.
fn seconds(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

/// How long something took, for a person: `0.4s`, `12s`, `3m 05s`.
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s < 10 {
        format!("{:.1}s", d.as_secs_f64())
    } else if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn texts(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.text.clone()).collect()
    }

    fn bash(t: &mut ToolRows, id: &str) {
        t.call(
            id,
            "Bash",
            json!({"command": "seq 12"}),
            (None, false),
            false,
            Path::new("/r"),
        );
    }

    #[test]
    fn long_output_collapses_to_five_lines() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=12).map(|i| format!("{i}\n")).collect();
        let rows = texts(&t.result("t1", false, &out));
        assert!(rows[0].starts_with("✓ Bash  seq 12 · "), "{rows:?}");
        assert_eq!(
            rows[1..],
            [
                "  1",
                "  2",
                "  3",
                "  4",
                "  5",
                "  … 7 more lines (Ctrl+O shows them)"
            ]
        );
        // Short output is shown whole, with no count.
        bash(&mut t, "t2");
        assert_eq!(texts(&t.result("t2", false, "ok\n"))[1..], ["  ok"]);
    }

    #[test]
    fn ctrl_o_expands_the_last_output() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=8).map(|i| format!("{i}\n")).collect();
        t.result("t1", false, &out);
        let rows = texts(&t.toggle());
        assert_eq!(
            rows,
            [
                "tool output shown in full (Ctrl+O collapses it)",
                "the rest of Bash  seq 12:",
                "  6",
                "  7",
                "  8"
            ]
        );
        // While expanded, the next output shows whole.
        bash(&mut t, "t2");
        assert_eq!(t.result("t2", false, &out).len(), 1 + 8);
        // And collapsed again after a second Ctrl+O.
        assert!(texts(&t.toggle())[0].starts_with("tool output collapsed"));
        bash(&mut t, "t3");
        assert_eq!(t.result("t3", false, &out).len(), 1 + 5 + 1);
    }

    #[test]
    fn failing_command_shows_its_output() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Bash",
            json!({"command": "false"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        let rows = t.result("t1", true, "exit code 1\nboom\n");
        assert!(rows[0].text.starts_with("✗ Bash  false · "));
        assert_eq!(rows[0].kind, Kind::ToolErr);
        assert_eq!(texts(&rows)[1..], ["  exit code 1", "  boom"]);
    }

    #[test]
    fn a_read_shows_only_its_row() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Read",
            json!({"file_path": "/r/a.rs"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        assert_eq!(t.result("t1", false, "1\tfn a() {}\n").len(), 1);
    }

    /// An approved command was asked about, but its prompt showed no diff: its output shows
    /// as usual, and Ctrl+O shows the rest.
    #[test]
    fn an_asked_command_shows_its_output() {
        let mut t = ToolRows::default();
        t.call(
            "t1",
            "Bash",
            json!({"command": "seq 12"}),
            (None, false),
            true,
            Path::new("/r"),
        );
        let out: String = (1..=12).map(|i| format!("{i}\n")).collect();
        let rows = texts(&t.result("t1", false, &out));
        assert_eq!(rows.len(), 1 + 5 + 1, "{rows:?}");
        assert_eq!(texts(&t.toggle()).len(), 2 + 7);
    }

    /// Output Ctrl+O promised stays until it is shown, though later calls hide nothing.
    #[test]
    fn hidden_output_waits_for_ctrl_o() {
        let mut t = ToolRows::default();
        bash(&mut t, "t1");
        let out: String = (1..=8).map(|i| format!("{i}\n")).collect();
        t.result("t1", false, &out);
        bash(&mut t, "t2");
        t.result("t2", false, "ok\n");
        t.call(
            "t3",
            "Read",
            json!({"file_path": "/r/a.rs"}),
            (None, false),
            false,
            Path::new("/r"),
        );
        t.result("t3", false, "1\tfn a() {}\n");
        assert_eq!(
            texts(&t.toggle())[1..],
            ["the rest of Bash  seq 12:", "  6", "  7", "  8"]
        );
    }

    #[test]
    fn elapsed_reads_naturally() {
        assert_eq!(elapsed(Duration::from_millis(400)), "0.4s");
        assert_eq!(elapsed(Duration::from_secs(12)), "12s");
        assert_eq!(elapsed(Duration::from_secs(185)), "3m 05s");
    }
}
