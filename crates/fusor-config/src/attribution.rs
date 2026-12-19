//! Commit and pull-request text, resolved separately so either can be disabled.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};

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

fn single_line(line: &str) -> bool {
    !line.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

/// Preserve the spelling and order of the first occurrence of each trailer.
fn trailers(text: &str) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let (token, value) = line.split_once(": ")?;
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.trim().is_empty()
            || !single_line(value)
        {
            return None;
        }
        if seen.insert((token.to_ascii_lowercase(), value.trim())) {
            lines.push(line);
        }
    }
    Some(lines.join("\n"))
}

/// Keep invalid fields as null until the merge so they select the built-in
/// default even if a lower file names a different author.
pub(crate) fn check(value: &mut Value, file: &Path, report: &mut ParseReport) {
    let Value::Object(fields) = value else {
        report.attribution_warnings.push((
            file.to_owned(),
            "/attribution: expected an object; using the defaults".into(),
        ));
        *value = json!({"commit":null,"pr":null});
        return;
    };
    for (field, expected) in [
        ("commit", "Token: value trailer lines"),
        ("pr", "a single line"),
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
                "/attribution/{field}: expected {expected} or an empty string; using the default"
            ),
        ));
        *entry = Value::Null;
    }
}
