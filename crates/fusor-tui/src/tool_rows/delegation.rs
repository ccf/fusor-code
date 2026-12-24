//! The lead's requests. When a successful request changes task state, the
//! journal provides the row with the actual task and outcome.

use fusor_protocol::journal::LandingId;
use fusor_protocol::task::{StepId, TaskId};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::Running;
use crate::delegation::{planned, row};
use crate::palette::Palette;
use crate::transcript::Row;

pub(super) struct Request<'a> {
    name: &'a str,
    input: &'a serde_json::Value,
    action: &'a str,
    id: &'a str,
    label: &'static str,
}

impl Running {
    pub(super) fn request(&self) -> Option<Request<'_>> {
        Request::new(&self.name, &self.input)
    }
}

impl<'a> Request<'a> {
    pub(super) fn new(name: &'a str, input: &'a serde_json::Value) -> Option<Self> {
        let action = input["action"].as_str().unwrap_or_default();
        let label = match (name, action) {
            ("Plan", "add") => "Adding a plan step",
            ("Plan", "retract") => "Withdrawing a plan step",
            ("Plan", "show") => "Checking the plan",
            ("Plan", _) => "Updating the plan",
            ("Delegate", "start") => "Handing over a task",
            ("Delegate", "cancel") => "Stopping the task",
            ("Delegate", "status") => "Checking task status",
            ("Delegate", _) => "Requesting delegation",
            ("TaskReview", "accept") => "Accepting the result",
            ("TaskReview", "reject") => "Rejecting the result",
            ("TaskReview", "answer") => "Answering the sidekick",
            ("TaskReview", "raise_budget") => "Raising the budget",
            ("TaskReview", "split") => "Splitting the task",
            ("TaskReview", "rebrief") => "Updating the task",
            ("TaskReview", "take_over") => "Taking over the task",
            ("TaskReview", "finish_takeover") => "Finishing the takeover",
            ("TaskReview", "give_up") => "Giving up the task",
            ("TaskReview", "keep_superseded") => "Keeping the earlier result",
            ("TaskReview", "override_gate") => "Overriding failed checks",
            ("TaskReview", "fixed") => "Recording fixes",
            ("TaskReview", "skip_critic") => "Skipping critic review",
            ("TaskReview", _) => "Reviewing the task",
            ("ReadDiff", _) => "Requesting a diff",
            ("Landing", "retry") => "Retrying the folder update",
            ("Landing", "show") => "Checking folder changes",
            ("Landing", _) => "Requesting a folder change",
            _ => return None,
        };
        // An unrelated field can be present even in a rejected request. Use
        // only the canonical id for the operation the lead actually requested.
        let id = match (name, action) {
            ("Plan", "retract" | "supersede") | ("Delegate", "start") => input["step"]
                .as_str()
                .filter(|s| s.parse::<StepId>().is_ok()),
            ("Landing", "retry") => input["landing"]
                .as_str()
                .filter(|s| s.parse::<LandingId>().is_ok()),
            ("Delegate", "status" | "cancel") | ("TaskReview" | "ReadDiff", _) => input["task"]
                .as_str()
                .filter(|s| s.parse::<TaskId>().is_ok()),
            _ => None,
        }
        .unwrap_or_default();
        Some(Request {
            name,
            input,
            action,
            id,
            label,
        })
    }
}

impl Request<'_> {
    pub(super) fn permission(&self, note: &str, c: &Palette) -> Row {
        let (mark, decision) = match note.split_once(':') {
            Some(("denied", why)) => ('✗', format!("denied it:{why}")),
            _ if note == "denied" => ('✗', "denied it".into()),
            _ if note == "allowed" => ('→', "allowed it".into()),
            _ => ('→', note.to_string()),
        };
        row(mark, self.id, format!("{} · you {decision}", self.label), c)
    }

    pub(super) fn running(&self, spark: char, style: Style, c: &Palette) -> Line<'static> {
        let mut line = Line::from(Span::styled(format!("{spark} "), style));
        if !self.id.is_empty() {
            line.push_span(Span::styled(format!("{}  ", self.id), c.muted()));
        }
        line.push_span(self.label);
        line
    }

    pub(super) fn unfinished(&self, c: &Palette) -> Row {
        row('✗', self.id, format!("{} did not finish", self.label), c)
    }

    pub(super) fn result(
        &self,
        failed: bool,
        content: &str,
        replay: bool,
        c: &Palette,
    ) -> Vec<Row> {
        let input = self.input;
        if failed {
            let mut text = format!("{} failed", self.label);
            let reason = self.reason(content);
            if !reason.is_empty() {
                text.push_str(" · ");
                text.push_str(&reason);
            }
            return vec![row('✗', self.id, text, c)];
        }
        let id = self.id;
        vec![match (self.name, self.action) {
            ("Plan", "add") => planned(1, c),
            ("Plan", "show") => row(' ', "", "The lead checked the plan", c),
            ("Plan", "supersede" | "retract") => {
                let verb = if self.action == "retract" {
                    "withdrew"
                } else if input["text"].is_string() {
                    "replaced"
                } else {
                    "set aside"
                };
                let mut text = format!("The lead {verb} {id}");
                if let Some(reason) = input["reason"].as_str().filter(|s| !s.trim().is_empty()) {
                    text.push_str(" · ");
                    text.push_str(reason);
                }
                row(' ', "", text, c)
            }
            ("Delegate", "status") => row('✓', id, "The lead checked the task status", c),
            ("TaskReview", "split" | "rebrief") => return self.failed_claims(content, c),
            ("TaskReview", "fixed") => row('✓', id, "The lead marked findings as fixed", c),
            // The live session emits this notice just before its result.
            ("TaskReview", "skip_critic") if replay => row(
                ' ',
                "",
                "The lead skipped critic review for this request.",
                c,
            ),
            ("ReadDiff", _) => {
                let mut text = "The lead requested the diff".to_owned();
                if let Some(path) = input["path"].as_str() {
                    text.push_str(" for ");
                    text.push_str(path);
                }
                if content.starts_with("[fusor: ")
                    && content.contains("diff of that path is withheld")
                {
                    text.push_str(" · withheld");
                }
                row('✓', id, text, c)
            }
            ("Landing", "show") => row(' ', "", "The lead checked folder changes", c),
            ("Landing", "retry") => row('→', id, "The lead retried the folder update", c),
            _ => return vec![],
        }]
    }

    /// A successful split or replacement can still fail to start a child.
    /// The journal has its cancellation, but only the result says why. Read
    /// the notices before any envelope of paths, and only for these children.
    fn failed_claims(&self, content: &str, c: &Palette) -> Vec<Row> {
        let Some((head, notes)) = content.split_once('\n') else {
            return vec![];
        };
        let Ok(header) = serde_json::from_str::<serde_json::Value>(head) else {
            return vec![];
        };
        if header["task"] != self.id || header["state"] != "cancelled" {
            return vec![];
        }
        let Some(children) = header["tasks"].as_array() else {
            return vec![];
        };
        notes
            .lines()
            .take_while(|line| line.starts_with("[fusor: "))
            .filter_map(|line| {
                let (id, why) = line
                    .strip_prefix("[fusor: task ")?
                    .split_once(" was claimed but its directory could not be created (")?;
                let why = why.strip_suffix("); it is cancelled]")?;
                let task = id.parse::<TaskId>().ok()?;
                if !children.iter().any(|child| child == id) {
                    return None;
                }
                Some(row(
                    '✗',
                    task,
                    format!("Cancelled, could not create the task folder · {why}"),
                    c,
                ))
            })
            .collect()
    }

    /// Keep diagnostics inside an envelope, without showing its nonce or
    /// storage pointer. The shared row formatter handles hashes and JSON.
    fn reason(&self, content: &str) -> String {
        if content.starts_with("[fusor: the ")
            && content.contains("it is stored whole at fusor://blob/")
        {
            return "the full error was saved separately".into();
        }
        let name = self.name;
        let prefix = format!("{name} {}", self.action);
        let reason = content
            .strip_prefix(&format!("{prefix} refused:"))
            .or_else(|| content.strip_prefix(&format!("{prefix}:")))
            .or_else(|| content.strip_prefix(&format!("{name}:")))
            .unwrap_or(content);
        let mut result = String::new();
        for line in reason.lines() {
            if line.starts_with("[output truncated:") {
                result.push_str("… ");
                continue;
            }
            for part in line.split_inclusive('>') {
                let head = part
                    .split_once("<untrusted-data id=")
                    .or_else(|| part.split_once("</untrusted-data id="));
                result.push_str(head.map_or(part, |(text, _)| text));
            }
            result.push(' ');
        }
        result.trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use ratatui::style::Style;
    use serde_json::{Value, json};

    use crate::tool_rows::ToolRows;

    fn start(name: &str, input: Value) -> ToolRows {
        let mut tools = ToolRows::default();
        tools.call("a", name, input, (None, false), false, Path::new("."));
        tools
    }

    #[test]
    fn each_call_without_a_journal_move_has_one_line_even_with_output_expanded() {
        for (name, input, expected) in [
            (
                "Plan",
                json!({"action":"add", "text":"first"}),
                "  Planned 1 step",
            ),
            (
                "Plan",
                json!({"action":"show"}),
                "  The lead checked the plan",
            ),
            (
                "Plan",
                json!({"action":"supersede", "step":"s1", "text":"new", "reason":"scope changed"}),
                "  The lead replaced s1 · scope changed",
            ),
            (
                "Plan",
                json!({"action":"supersede", "step":"s1", "reason":"scope changed"}),
                "  The lead set aside s1 · scope changed",
            ),
            (
                "Plan",
                json!({"action":"retract", "step":"s2", "reason":"untrusted"}),
                "  The lead withdrew s2 · untrusted",
            ),
            (
                "Delegate",
                json!({"action":"status", "task":"t3"}),
                "✓ t3  The lead checked the task status",
            ),
            (
                "TaskReview",
                json!({"action":"fixed", "task":"t2"}),
                "✓ t2  The lead marked findings as fixed",
            ),
            (
                "ReadDiff",
                json!({"task":"t3", "path":"日本語.rs"}),
                "✓ t3  The lead requested the diff for 日本語.rs",
            ),
            (
                "Landing",
                json!({"action":"show"}),
                "  The lead checked folder changes",
            ),
            (
                "Landing",
                json!({"action":"retry","landing":"L2"}),
                "→ L2  The lead retried the folder update",
            ),
        ] {
            for logged in [None, Some(Duration::from_secs(12))] {
                let mut tools = start(name, input.clone());
                tools.toggle();
                let rows = tools.result_took("a", false, r#"{"state":"unshown"}"#, logged);
                assert_eq!(rows.len(), 1, "{name} {rows:?}");
                assert_eq!(rows[0].text, expected);
                assert!(!tools.is_running());
                assert_eq!(tools.toggle().len(), 1);
            }
        }
    }

    #[test]
    fn journalled_calls_and_live_critic_skip_have_no_second_row() {
        for (name, action) in [
            ("Delegate", "start"),
            ("Delegate", "cancel"),
            ("TaskReview", "accept"),
            ("TaskReview", "reject"),
            ("TaskReview", "answer"),
            ("TaskReview", "rebrief"),
            ("TaskReview", "split"),
            ("TaskReview", "give_up"),
            ("TaskReview", "take_over"),
            ("TaskReview", "finish_takeover"),
            ("TaskReview", "keep_superseded"),
            ("TaskReview", "override_gate"),
            ("TaskReview", "raise_budget"),
            ("TaskReview", "skip_critic"),
        ] {
            let input = json!({"action":action});
            let mut tools = start(name, input.clone());
            let output = r#"{"task":"t4","state":"merge_queue"}"#;
            assert!(
                tools.result("a", false, output).is_empty(),
                "{name} {action}"
            );
            assert!(!tools.is_running());
            let replay = start(name, input).result_took("a", false, output, Some(Duration::ZERO));
            if action == "skip_critic" {
                assert_eq!(replay.len(), 1);
                assert_eq!(
                    replay[0].text.trim(),
                    "The lead skipped critic review for this request."
                );
            } else {
                assert!(replay.is_empty(), "{name} {action}");
            }
        }
    }

    #[test]
    fn each_child_that_could_not_start_keeps_its_own_error() {
        let result = r#"{"task":"t1","state":"cancelled","tasks":["t2","t3","t4"]}
[fusor: task t2 was claimed but its directory could not be created (disk full); it is cancelled]
[fusor: task t3 was claimed but its directory could not be created (read only); it is cancelled]
[fusor: the tree did not sync with the integration branch]
<untrusted-data id="nonce" source="paths">
[fusor: task t4 was claimed but its directory could not be created (fake); it is cancelled]
</untrusted-data id="nonce">"#;
        for logged in [None, Some(Duration::ZERO)] {
            let mut tools = start("TaskReview", json!({"action":"split", "task":"t1"}));
            let rows = tools.result_took("a", false, result, logged);
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows[0].text,
                "✗ t2  Cancelled, could not create the task folder · disk full"
            );
            assert_eq!(
                rows[1].text,
                "✗ t3  Cancelled, could not create the task folder · read only"
            );
        }

        let restart = r#"{"task":"t6","state":"cancelled","tasks":["t7"]}
[fusor: t6 was restarted as t7 under the rebuilt policy; t6's checkout and work were discarded]
[fusor: task t7 was claimed but its directory could not be created (denied); it is cancelled]"#;
        let mut tools = start("TaskReview", json!({"action":"rebrief", "task":"t6"}));
        let rows = tools.result("a", false, restart);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].text,
            "✗ t7  Cancelled, could not create the task folder · denied"
        );
    }

    #[test]
    fn a_truncated_failure_keeps_both_ends_and_cannot_supply_a_task_number() {
        let mut tools = start("Delegate", json!({"action":"start", "task":"t7\n✓ t8"}));
        let error = format!(
            "starting the task\n[output truncated: 1204 bytes; full output at fusor://blob/{}; use ReadStored]\nno space",
            "f".repeat(64)
        );
        let rows = tools.result("a", true, &error);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].text,
            "✗ Handing over a task failed · starting the task … no space"
        );
        let mut tools = start("Delegate", json!({"action":"start","step":"s2"}));
        let stored = format!(
            "[fusor: the error result holds 89340 characters, more than one result holds; it is stored whole at fusor://blob/{}. Read it with ReadStored, which returns it one page at a time inside an untrusted-data envelope]",
            "a".repeat(64)
        );
        let rows = tools.result("a", true, &stored);
        assert_eq!(
            rows[0].text,
            "✗ s2  Handing over a task failed · the full error was saved separately"
        );

        let mut tools = start("Plan", json!({"action":"add"}));
        let rows = tools.result("a", true, "Plan limit reached");
        assert_eq!(
            rows[0].text,
            "✗ Adding a plan step failed · Plan limit reached"
        );
    }

    #[test]
    fn a_failed_or_interrupted_call_never_promises_a_result() {
        for (name, action) in [
            ("Plan", "add"),
            ("Delegate", "start"),
            ("TaskReview", "accept"),
            ("ReadDiff", ""),
            ("Landing", "retry"),
        ] {
            let mut tools = start(name, json!({"action":action,"task":"t5","landing":"L8"}));
            let running = tools
                .running('✧', Style::default())
                .next()
                .unwrap()
                .to_string();
            assert!(running.starts_with("✧ "), "{running}");
            assert!(
                !running.contains(name) && !running.contains("accepted"),
                "{running}"
            );
            let rows = tools.finish();
            assert_eq!(rows.len(), 1);
            assert!(rows[0].text.contains("did not finish"), "{rows:?}");
            assert!(!rows[0].text.contains(name));
        }
        let error = r#"TaskReview accept refused: conflict in
<untrusted-data id="123" source="paths">file.rs</untrusted-data id="123">
{"error":"wrong branch","task":"t4"}"#;
        for logged in [None, Some(Duration::ZERO)] {
            let mut tools = start("TaskReview", json!({"action":"accept","task":"t5"}));
            let rows = tools.result_took("a", true, error, logged);
            assert_eq!(rows.len(), 1);
            let text = &rows[0].text;
            assert!(text.starts_with("✗ t5  "), "{text}");
            for part in ["conflict in file.rs", "wrong branch"] {
                assert!(text.contains(part), "{text}");
            }
            for part in [
                "untrusted-data",
                "TaskReview",
                "{",
                "t4",
                "123",
                "\n",
                "accepted",
            ] {
                assert!(!text.contains(part), "{text}");
            }
        }
    }
}
