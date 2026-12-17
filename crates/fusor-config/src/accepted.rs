//! Inspecting a folder's permissions without applying any of its settings.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::fs::NotBounded;
use crate::settings::{FOLDER_SETTINGS_CAP, REPO_ALLOWED_MODES, read_object, sanitise};
use crate::{ConfigPaths, PROJECT_SETTINGS_FILES, ParseReport, ReadFs};

/// An allow entry as written, or the effective mode in Fusor's spelling.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    Allow(String),
    Mode(&'static str),
}

/// A move between files does not change a rule. Compare whole, unescaped values.
pub fn new_rules<'a>(now: &'a BTreeSet<Rule>, accepted: &BTreeSet<Rule>) -> Vec<&'a Rule> {
    now.iter()
        .filter(|rule| !accepted.contains(*rule))
        .collect()
}

/// Rules that the folder no longer has.
pub fn removed_rules<'a>(now: &BTreeSet<Rule>, accepted: &'a BTreeSet<Rule>) -> Vec<&'a Rule> {
    new_rules(accepted, now)
}

/// In settings precedence order: the first file that names a mode decides it.
pub struct FolderRules {
    files: Vec<(&'static str, Vec<Rule>)>,
    /// Read errors and diagnostics for the two permission keys inspected here.
    pub report: ParseReport,
    /// The files that are there and were not read at all, each with why: no permission,
    /// not a regular file, over the cap, invalid JSON, no object at the top. A file with
    /// an entry of the wrong type was read, and is not one of these.
    pub unread: Vec<(&'static str, String)>,
}

/// Use the same bounded read and per-scope refusals as a trusted load.
pub fn folder_rules(paths: &ConfigPaths, fs: &dyn ReadFs) -> FolderRules {
    let mut report = ParseReport::default();
    let mut files = Vec::new();
    let mut unread = Vec::new();
    for (scope, name) in PROJECT_SETTINGS_FILES {
        let path = paths.project_root.join(name);
        let errors = report.file_errors.len();
        let Some(mut obj) = read_object(fs, &path, scope, &mut report) else {
            // A missing file reports nothing.
            unread.extend(
                report.file_errors[errors..]
                    .iter()
                    .map(|(_, e)| (name, e.clone())),
            );
            continue;
        };
        // Avoid building a diagnostic path for every leaf of unrelated, untrusted objects.
        obj.retain(|k, _| k == "permissions");
        if let Some(Value::Object(p)) = obj.get_mut("permissions") {
            p.retain(|k, _| k == "allow" || k == "defaultMode");
        }
        sanitise(&mut obj, scope, &path, &mut report);
        let Some(perms) = obj.get("permissions") else {
            continue;
        };
        let mut rules: Vec<_> = perms
            .get("allow")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| Rule::Allow(s.into()))
            .collect();
        let mode = perms
            .get("defaultMode")
            .and_then(Value::as_str)
            .and_then(|value| {
                REPO_ALLOWED_MODES
                    .iter()
                    .copied()
                    .find(|m| m.eq_ignore_ascii_case(value))
            });
        if let Some(mode) = mode {
            rules.push(Rule::Mode(mode));
        }
        files.push((name, rules));
    }
    FolderRules {
        files,
        report,
        unread,
    }
}

/// The first of the folder's settings files that exists and is not a regular file within
/// the cap, with why, through the same one open as a load. Code that reads these files
/// with a plain read must not be reached while there is one: a pipe would hold it for ever.
/// A file that cannot be opened at all is not one of these.
pub fn folder_settings_not_plain(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
) -> Option<(&'static str, String)> {
    PROJECT_SETTINGS_FILES.iter().find_map(|(_, name)| {
        let read = fs.read_bounded(&paths.project_root.join(name), FOLDER_SETTINGS_CAP);
        let e = read.err().filter(NotBounded::is)?;
        Some((*name, e.to_string()))
    })
}

/// How much an allow rule lets through, for the order a question shows rules in: a bare
/// tool name first, then a pattern with `*` (the shorter the pattern, the more it
/// matches), then the rest. `Bash` comes before other tools within each. The text is a
/// folder's, so nothing here trusts its shape: a rule the policy would refuse is still
/// placed.
fn breadth(rule: &str) -> (u8, bool, usize) {
    let rule = rule.trim();
    let (tool, pattern) = match rule.split_once('(') {
        None => (rule, ""),
        Some((tool, rest)) => (tool, rest.strip_suffix(')').unwrap_or(rest).trim()),
    };
    let other = tool.trim() != "Bash";
    if pattern.is_empty() {
        (0, other, 0)
    } else if pattern.contains('*') {
        (1, other, pattern.chars().count())
    } else {
        (2, other, 0)
    }
}

impl FolderRules {
    /// Every file counts, `.claude/settings.local.json` included: nothing tells a file
    /// that is the person's own from one a repository put there.
    fn rules(&self) -> impl Iterator<Item = (&Rule, &'static str)> {
        let mut mode_seen = false;
        self.files
            .iter()
            .flat_map(|(name, rules)| rules.iter().map(|r| (r, *name)))
            .filter(move |(r, _)| match r {
                Rule::Allow(_) => true,
                // An explicit default masks lower modes even though it grants nothing.
                Rule::Mode(m) => !std::mem::replace(&mut mode_seen, true) && *m != "default",
            })
    }

    /// Unique rules by kind and bytes, from all three files.
    pub fn counted(&self) -> BTreeSet<Rule> {
        self.rules().map(|(rule, _)| rule.clone()).collect()
    }

    /// Each rule once, with the highest-precedence file that holds it. The mode is
    /// first. The allow rules follow, broadest first (`breadth`), and in the files'
    /// order where two are as broad: a folder chooses the order of its file, and must
    /// not be able to put a wide rule below what a question has room to show.
    pub fn shown(&self) -> Vec<(Rule, &'static str)> {
        let mut seen = BTreeSet::new();
        let mut shown: Vec<_> = self
            .rules()
            .filter(|(r, _)| seen.insert(*r))
            .map(|(r, file)| (r.clone(), file))
            .collect();
        // Stable, so file order holds within a key.
        shown.sort_by_key(|(rule, _)| match rule {
            Rule::Mode(_) => (0, false, 0),
            Rule::Allow(s) => {
                let (tier, other, len) = breadth(s);
                (tier + 1, other, len)
            }
        });
        shown
    }
}
