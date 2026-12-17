//! Inspecting a folder's permissions without applying any of its settings.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::fs::NotBounded;
use crate::settings::{FOLDER_SETTINGS_CAP, REPO_ALLOWED_MODES, read_object, sanitise};
use crate::{ConfigPaths, PROJECT_SETTINGS_FILES, ParseReport, ReadFs, Scope};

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

/// In settings precedence order, so leaving out the local file can reveal another mode.
pub struct FolderRules {
    files: Vec<(Scope, &'static str, Vec<Rule>)>,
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
        files.push((scope, name, rules));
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

impl FolderRules {
    fn rules(&self, local: bool) -> impl Iterator<Item = (&Rule, &'static str)> {
        let mut mode_seen = false;
        self.files
            .iter()
            .filter(move |(scope, _, _)| local || *scope != Scope::Local)
            .flat_map(|(_, name, rules)| rules.iter().map(|r| (r, *name)))
            .filter(move |(r, _)| match r {
                Rule::Allow(_) => true,
                // An explicit default masks lower modes even though it grants nothing.
                Rule::Mode(m) => !std::mem::replace(&mut mode_seen, true) && *m != "default",
            })
    }

    /// Unique rules by kind and bytes. The caller decides if the local file counts.
    pub fn counted(&self, local: bool) -> BTreeSet<Rule> {
        self.rules(local).map(|(rule, _)| rule.clone()).collect()
    }

    /// Include local rules and name the highest-precedence file for each rule.
    pub fn shown(&self) -> Vec<(Rule, &'static str)> {
        let mut seen = BTreeSet::new();
        let mut shown: Vec<_> = self
            .rules(true)
            .filter(|(r, _)| seen.insert(*r))
            .map(|(r, file)| (r.clone(), file))
            .collect();
        // Git cannot run before trust. Show the mode that will count if the local
        // file is untracked too, even when a local default masks it.
        if let Some((mode, file)) = self.rules(false).find(|(r, _)| matches!(r, Rule::Mode(_)))
            && seen.insert(mode)
        {
            shown.insert(0, (mode.clone(), file));
        }
        shown.sort_by_key(|(rule, _)| match rule {
            Rule::Allow(s) if s == "Bash" || s.starts_with("Bash(") => 0,
            Rule::Allow(_) => 1,
            Rule::Mode(_) => 2,
        });
        shown
    }
}
