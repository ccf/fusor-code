//! The decision says whether the call could run. Only refusals of an
//! approval are recorded as text alone.

use super::*;

impl ToolRows {
    pub(super) fn error(&self, call: &Running, content: &str, took: &str) -> Vec<Row> {
        let dim = self.colours.muted();
        let content = redacted(content, self.scanner.as_ref());
        let blocked = call.denied.is_some() || call.asked && fusor_agent::refused(&content);
        let (mut header, detail) = if blocked {
            let mut header = call.header('×', dim) + Span::styled(" · ", dim);
            header.push_span("blocked");
            (header, reason(call, &content))
        } else if crate::resume::interrupted(&content) {
            let header = call.header('×', dim) + Span::styled(" · ", dim);
            (header + Span::raw("stopped"), content)
        } else {
            let red = diff::colours(diff::Change::Removed, self.colours.background).0;
            let mut header = call.header('✗', red) + Span::styled(" · ", dim);
            let (state, detail) = if call.name == "Bash" {
                failure(&content)
            } else {
                ("failed".to_owned(), content)
            };
            header.push_span(Span::styled(state, red));
            (header, detail)
        };
        header.push_span(Span::styled(took.to_owned(), dim));
        let mut rows = vec![Row::styled(Kind::ToolErr, self.checked(header))];
        // The result combines stdout and stderr. An arbitrary line in the
        // middle may be the only diagnostic, with no recognisable prefix.
        rows.extend(output_rows(&detail, self.scanner.as_ref(), true));
        rows
    }
}

fn reason(call: &Running, content: &str) -> String {
    if let Some(denial) = &call.denied {
        let reason = denial.trim();
        let reason = if reason.is_empty() {
            content
                .strip_prefix("permission denied: ")
                .unwrap_or(content)
        } else {
            reason
        };
        // Only replace the subject when the header identifies it. A
        // subcommand, redirect or path may be the part that was blocked.
        let arg = call.argument.trim();
        let quoted = format!("`{arg}`");
        if let Some((subject, rule)) = reason.split_once(" matches the deny rule ")
            && (subject == arg
                || subject == call.name
                || subject == quoted
                || call.input["file_path"].as_str() == Some(subject)
                || call.input["path"].as_str() == Some(subject))
        {
            return format!("Your deny rule {rule} matches it. It did not run.");
        }
        if !arg.is_empty() && call.name == "Bash" {
            if let Some(rest) = reason.strip_prefix(&quoted) {
                return format!("This command{rest}");
            }
            if reason == format!("plan mode runs only read-only commands; {quoted} is not one") {
                return "Plan mode allows only read-only commands.".into();
            }
            return reason.replace(&quoted, "this command");
        }
        return reason.to_owned();
    }
    let reason = content.trim_end();
    let reason = reason
        .strip_suffix("; do not retry this command")
        .unwrap_or(reason);
    for (prefix, plain) in [
        ("denied by the user", "You declined it"),
        ("denied by the reviewer", "The reviewer declined it"),
        ("denied up front", "It was declined in advance"),
        (
            "not run: nobody can approve this now",
            "Nobody could approve it",
        ),
    ] {
        if let Some(rest) = reason.strip_prefix(prefix) {
            return format!("{plain}{rest}");
        }
    }
    reason.to_owned()
}

/// The shell appends its exit status after the combined output. Only the
/// final line in that exact format is metadata. Earlier lines belong to the
/// program, even when they also mention an exit code.
fn failure(content: &str) -> (String, String) {
    let trimmed = content.trim_end();
    let (prefix, last) = trimmed.rsplit_once('\n').unwrap_or(("", trimmed));
    let (state, detail) = if let Some(code) = last.strip_prefix("exit code: ")
        && let Ok(n) = code.parse::<u8>()
        && n != 0
    {
        (format!("failed, exit code {n}"), prefix)
    } else {
        ("failed".to_owned(), trimmed)
    };
    let detail = detail
        .lines()
        .map(|line| {
            line.strip_prefix("/bin/bash: ")
                .filter(|s| s.starts_with("line "))
                .unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n");
    (state, detail)
}
