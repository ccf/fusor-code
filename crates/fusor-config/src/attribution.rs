//! Commit and pull-request text, resolved separately so either can be disabled.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::{MergedSettings, ParseReport};

/// Empty strings turn off the respective attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    pub commit: String,
    pub pr: String,
}

impl Default for Attribution {
    fn default() -> Self {
        Self {
            commit: "Co-Authored-By: Fusor <noreply@fusorcode.ai>".into(),
            pr: "🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)".into(),
        }
    }
}

impl MergedSettings {
    pub fn attribution(&self) -> Attribution {
        let mut text = Attribution::default();
        if let Some(value) = self.value.get("attribution") {
            if let Some(commit) = value.get("commit").and_then(Value::as_str) {
                commit.clone_into(&mut text.commit);
            }
            if let Some(pr) = value.get("pr").and_then(Value::as_str) {
                pr.clone_into(&mut text.pr);
            }
        }
        text
    }
}

/// The most trailer lines `commit` may hold.
pub const MAX_TRAILERS: usize = 8;
/// The most characters in one line of either field.
pub const MAX_LINE_CHARS: usize = 200;

/// A character that reorders or separates text without being seen: the direction marks and
/// isolates, and the line and paragraph separators. Prompt escaping uses the same set.
pub fn direction_mark(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Zero-width characters, which hide a difference between two lines that look alike.
fn zero_width(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
}

fn single_line(line: &str) -> bool {
    line.chars().count() <= MAX_LINE_CHARS
        && !line.contains(|c: char| c.is_control() || direction_mark(c) || zero_width(c))
}

/// Preserve the spelling and order of the first occurrence of each trailer.
fn trailers(text: &str) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    if text.split('\n').count() > MAX_TRAILERS {
        return None;
    }
    for line in text.split('\n') {
        let (token, value) = line.split_once(": ")?;
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.trim().is_empty()
            || !single_line(line)
        {
            return None;
        }
        if seen.insert((token.to_ascii_lowercase(), value.trim())) {
            lines.push(line);
        }
    }
    Some(lines.join("\n"))
}

/// Drop an invalid field, or the whole key when it is not an object, so the next file down
/// decides that field. Report each once, with its file.
pub(crate) fn check(value: &mut Value, file: &Path, report: &mut ParseReport) -> bool {
    let Value::Object(fields) = value else {
        report.attribution_warnings.push((
            file.to_owned(),
            "/attribution: expected an object; ignoring it".into(),
        ));
        return false;
    };
    for (field, expected) in [
        (
            "commit",
            "at most 8 `Token: value` trailer lines of at most 200 characters",
        ),
        ("pr", "a single line of at most 200 characters"),
    ] {
        let Some(entry) = fields.get_mut(field) else {
            continue;
        };
        if let Some(text) = entry.as_str() {
            if text.is_empty() || (field == "pr" && single_line(text)) {
                continue;
            }
            if field == "commit"
                && let Some(lines) = trailers(text)
            {
                *entry = Value::String(lines);
                continue;
            }
        }
        report.attribution_warnings.push((
            file.to_owned(),
            format!(
                "/attribution/{field}: expected {expected} without hidden characters, \
                 or an empty string; ignoring it"
            ),
        ));
        fields.remove(field);
    }
    true
}

/// Whether Claude Code settings turn its commit attribution off. Its `attribution.commit`
/// takes precedence over the deprecated `includeCoAuthoredBy`, so a text, which names
/// another tool, is no opt-out even beside `includeCoAuthoredBy: false`.
pub(crate) fn claude_commit_off(settings: &Map<String, Value>) -> bool {
    match settings.get("attribution").and_then(|a| a.get("commit")) {
        Some(Value::String(text)) => text.is_empty(),
        _ => settings.get("includeCoAuthoredBy") == Some(&Value::Bool(false)),
    }
}

/// Managed policy is Claude Code's own file. Keep only its opt-outs, in Fusor's spelling:
/// a managed text names another tool and is neither applied nor reported.
pub(crate) fn managed_opt_outs(settings: &mut Map<String, Value>) {
    let mut off = Map::new();
    if claude_commit_off(settings) {
        off.insert("commit".into(), json!(""));
    }
    if settings.get("attribution").and_then(|a| a.get("pr")) == Some(&json!("")) {
        off.insert("pr".into(), json!(""));
    }
    if off.is_empty() {
        settings.remove("attribution");
    } else {
        settings.insert("attribution".into(), Value::Object(off));
    }
}
