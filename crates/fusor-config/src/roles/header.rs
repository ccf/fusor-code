//! Reads the header of a role file. Unlike a skill's header it can hold limits that nothing
//! else enforces, so a value that is not understood withholds the role. Reasons name the
//! field and never its value.

use serde_json::json;
use yaml_rust2::Yaml;

use super::Limits;
use crate::settings::effort_of;
use crate::skills::header::{Lines, NOT_TEXT, mapping, rules, text};
use fusor_protocol::Effort;

/// What a role's `tools` can list. `Report` is left out, since it always works.
const TOOLS: [&str; 8] = [
    "Bash",
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Skill",
    "ReadStored",
];

/// The names that `PermissionMode::parse` in fusor-policy reads, as it writes them.
const MODES: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
];

/// Fields that Fusor knows and that give a role nothing.
const IGNORED: [&str; 6] = [
    "mcpServers",
    "memory",
    "omitClaudeMd",
    "background",
    "initialPrompt",
    "color",
];

/// The most characters in a name, as in Claude Code.
const MAX_NAME: usize = 256;

pub(super) struct Header {
    pub description: String,
    pub limits: Limits,
    pub mode: Option<&'static str>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub max_turns: Option<u32>,
    pub skills: Vec<String>,
    pub worktree: bool,
    pub ignored_tools: Vec<String>,
    pub notice: Option<String>,
}

/// What a file turned out to be.
pub(super) enum File {
    /// Without a `name`, kept beside the roles for people.
    Documentation,
    /// With a name that no role can have.
    Misnamed,
    /// A role, or why it cannot be used. The name is `None` when it cannot be told.
    Role(Option<String>, Result<Box<Header>, String>),
}

pub(super) fn read(file: &str) -> File {
    let doc = match Lines::new(file.as_bytes()).frontmatter() {
        Ok(None) => return File::Documentation,
        Ok(Some(raw)) => mapping(&raw),
        Err(why) => Err(why),
    };
    let doc = match doc {
        Ok(doc) => doc,
        Err(why) => return File::Role(name_line(file), Err(why)),
    };
    let name = match &doc["name"] {
        Yaml::BadValue | Yaml::Null => return File::Documentation,
        Yaml::String(s) if s.trim().is_empty() => return File::Documentation,
        Yaml::String(s) => s.trim(),
        _ => return File::Role(name_line(file), Err("expected a string for name".into())),
    };
    if name.starts_with('-')
        || name.contains(|c: char| c == ':' || c.is_control())
        || name.chars().count() > MAX_NAME
    {
        return File::Misnamed;
    }
    File::Role(Some(name.to_owned()), fields(&doc).map(Box::new))
}

/// The name in a header that does not parse, so that a broken role keeps its place.
fn name_line(file: &str) -> Option<String> {
    let mut lines = file.lines().skip(1).take_while(|l| l.trim_end() != "---");
    let value = lines.find_map(|l| l.strip_prefix("name:"))?;
    let value = value.split(" #").next().unwrap_or(value).trim();
    let name = value.trim_matches(['"', '\'']).trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn fields(doc: &Yaml) -> Result<Header, String> {
    let description = text(doc, "description")?
        .filter(|s| !s.is_empty())
        .ok_or("missing description")?;
    if doc["hooks"] != Yaml::BadValue {
        return Err("role hooks are not supported yet".into());
    }
    let mode = match text(doc, "permissionMode")? {
        None => None,
        Some(mode) if mode.eq_ignore_ascii_case("manual") => Some("default"),
        Some(mode) => Some(
            MODES
                .into_iter()
                .find(|m| m.eq_ignore_ascii_case(&mode))
                .ok_or("unknown permissionMode")?,
        ),
    };
    let max_turns = match &doc["maxTurns"] {
        Yaml::BadValue => None,
        value => Some(
            value
                .as_i64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("expected a positive whole number for maxTurns")?,
        ),
    };
    let worktree = match text(doc, "isolation")?.as_deref() {
        None => false,
        Some("worktree") => true,
        Some(_) => return Err("unsupported isolation".into()),
    };
    let effort = match text(doc, "effort")? {
        None => None,
        Some(effort) => Some(effort_of(&json!(effort)).ok_or("unknown effort")?),
    };
    let (limits, ignored_tools) = limits(doc)?;
    let mut ignored: Vec<_> = IGNORED
        .into_iter()
        .filter(|key| doc[*key] != Yaml::BadValue)
        .collect();
    let mut skills = rules(&doc["skills"]);
    if skills.iter().any(|s| s == NOT_TEXT) {
        skills.retain(|s| s != NOT_TEXT);
        ignored.push("an entry of skills that is not text");
    }
    Ok(Header {
        description,
        limits,
        mode,
        model: text(doc, "model")?.filter(|m| !m.is_empty() && m != "inherit"),
        effort,
        max_turns,
        skills,
        worktree,
        ignored_tools,
        notice: (!ignored.is_empty()).then(|| format!("ignored {}", ignored.join(", "))),
    })
}

/// The tools a role is limited to, and the entries that change nothing here.
fn limits(doc: &Yaml) -> Result<(Limits, Vec<String>), String> {
    let mut ignored = Vec::new();
    let mut disallowed = Vec::new();
    for entry in rules(&doc["disallowedTools"]) {
        // Whatever the pattern, the whole tool goes, as in Claude Code.
        let (name, pattern) = entry.split_once('(').unwrap_or((&entry, ")"));
        if entry == NOT_TEXT || !pattern.ends_with(')') {
            return Err("cannot read disallowedTools".into());
        }
        let known = TOOLS.contains(&name) || name == "apply_patch";
        if let Some(name) = known.then_some(name).or(edits(name)) {
            add(&mut disallowed, name);
        } else if name.contains('*') && !name.starts_with("mcp__") {
            return Err("unsupported wildcard in disallowedTools".into());
        } else {
            ignored.push(entry);
        }
    }
    if doc["tools"] == Yaml::BadValue {
        let limits = Limits {
            tools: None,
            disallowed,
        };
        return Ok((limits, ignored));
    }
    let (mut tools, mut unused) = (Vec::new(), Vec::new());
    for entry in rules(&doc["tools"]) {
        let (name, pattern) = match entry.split_once('(') {
            Some((name, _)) => (name, true),
            None => (entry.as_str(), false),
        };
        let known = TOOLS.contains(&name) || name == "apply_patch" || edits(name).is_some();
        if pattern && (known || name.is_empty()) {
            return Err("a pattern in tools cannot be kept, list the whole tool".into());
        }
        if name == "apply_patch" {
            // A patch is judged as the calls it makes, so it is listed as them.
            add(&mut tools, "Write");
            add(&mut tools, "Edit");
        } else if known {
            add(&mut tools, edits(name).unwrap_or(name));
        } else if name != "Report" {
            unused.push(entry);
        }
    }
    tools.retain(|tool| !disallowed.contains(tool));
    if tools.is_empty() {
        return Err("tools leaves no tool that Fusor has".into());
    }
    unused.append(&mut ignored);
    let limits = Limits {
        tools: Some(tools),
        disallowed,
    };
    Ok((limits, unused))
}

/// Another name of `Edit`, which a skill's `allowed-tools` accepts too.
fn edits(name: &str) -> Option<&'static str> {
    (name == "MultiEdit").then_some("Edit")
}

fn add(tools: &mut Vec<String>, name: &str) {
    if !tools.iter().any(|t| t == name) {
        tools.push(name.to_owned());
    }
}
