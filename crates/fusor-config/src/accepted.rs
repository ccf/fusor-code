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

/// How much an allow rule lets through, as a question must know it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Breadth {
    /// A bare tool name: every call of the tool. No parentheses, or parentheses that
    /// hold nothing but whitespace. The name is what a question shows.
    Bare(String),
    /// A pattern that holds a wildcard.
    Wild,
    /// A path, for a tool that works on files. A path can name a directory, and then
    /// covers everything below it; only the disk tells which, and a question does not
    /// ask the disk.
    Path,
    /// Exact text with no wildcard: one command.
    Specific,
}

/// The characters a pattern can use to match more than its own text. The policy's
/// matchers (`fusor-policy/src/rule.rs`) honour `*` in a Bash pattern, in a tool name and
/// in a parameter pattern (`wildcard_match`, with `:*` as a trailing ` *`), and the glob
/// characters `*`, `?`, `[` and `{` in a path (`glob_below`, built with `globset`). A
/// question does not parse a folder's text to tell which matcher a rule would meet: any
/// of the four in any pattern counts, which can only show more.
const WILDCARDS: [char; 4] = ['*', '?', '[', '{'];

/// The tool names whose pattern is a path. The policy matches a path for a rule named
/// `Read` or `Edit` (`Rule::matches_path`), and those two names cover the rest of their
/// families (`family`): `Glob`, `Grep` and `LSP`; `Write` and `NotebookEdit`. A rule
/// named for one of the others with a path approves nothing today, and is shown all the
/// same.
const PATH_TOOLS: [&str; 7] = [
    "Read",
    "Glob",
    "Grep",
    "LSP",
    "Edit",
    "Write",
    "NotebookEdit",
];

fn tool_of(rule: &str) -> &str {
    rule.trim().split('(').next().unwrap_or("").trim()
}

/// The breadth of one allow entry. The text is a folder's, so nothing here trusts its
/// shape: a rule the policy would refuse is still placed.
pub fn breadth(rule: &str) -> Breadth {
    let rule = rule.trim();
    let Some((tool, rest)) = rule.split_once('(') else {
        return Breadth::Bare(rule.to_owned());
    };
    let pattern = rest.strip_suffix(')').unwrap_or(rest).trim();
    if pattern.is_empty() {
        Breadth::Bare(tool.trim().to_owned())
    } else if pattern.contains(WILDCARDS) {
        Breadth::Wild
    } else if PATH_TOOLS.contains(&tool.trim()) {
        Breadth::Path
    } else {
        Breadth::Specific
    }
}

/// Where `shown` puts an allow entry: bare names (Bash, then by name), then wildcard
/// rules (Bash, then the shorter pattern, then by text), then path rules (by tool, then
/// by text), then the specific ones (Bash first, otherwise as the files hold them).
fn place(rule: &str) -> (u8, bool, usize, String) {
    let other = tool_of(rule) != "Bash";
    match breadth(rule) {
        Breadth::Bare(name) => (0, other, 0, name),
        Breadth::Wild => {
            let pattern = rule.split_once('(').map_or("", |(_, p)| p).trim();
            (1, other, pattern.chars().count(), rule.to_owned())
        }
        // The tool is the start of the text, so one comparison orders by both.
        Breadth::Path => (2, false, 0, rule.trim().to_owned()),
        Breadth::Specific => (3, other, 0, String::new()),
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

    /// Unique rules by kind and bytes, from all four folder files.
    pub fn counted(&self) -> BTreeSet<Rule> {
        self.rules().map(|(rule, _)| rule.clone()).collect()
    }

    /// Each rule once, with the highest-precedence file that holds it. The mode is
    /// first. The allow rules follow by `place`: every bare name, every wildcard rule,
    /// every path rule, then the specific ones. A question draws all of the first three
    /// kinds and may count the fourth (`breadth`), so the order a folder wrote its file
    /// in decides nothing but which specific rules are drawn.
    pub fn shown(&self) -> Vec<(Rule, &'static str)> {
        let mut seen = BTreeSet::new();
        let mut shown: Vec<_> = self
            .rules()
            .filter(|(r, _)| seen.insert(*r))
            .map(|(r, file)| (r.clone(), file))
            .collect();
        // Stable, so file order holds among the specific rules.
        shown.sort_by_cached_key(|(rule, _)| match rule {
            Rule::Mode(_) => (0, false, 0, String::new()),
            Rule::Allow(s) => {
                let (tier, other, len, text) = place(s);
                (tier + 1, other, len, text)
            }
        });
        shown
    }
}
