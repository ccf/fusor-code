//! What the `allowed-tools` of a skill or command lets its use do without a question: an
//! ordinary allow rule for each entry.

use std::path::Path;

use fusor_config::skills::Skill;
use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{LEAD_TOOLS, Rule, denied_class, parse_rule, split_commands};

/// Tools that take a rule by name, besides the lead's own.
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

/// How many commands, or files of one kind, a brief text names.
const NAMED: usize = 3;

/// The rules of `skill` in the project at `root`, and the entries that grant nothing.
pub(crate) fn of(skill: &Skill, root: &Path) -> (Vec<Rule>, Vec<String>) {
    let (mut rules, mut ignored) = (Vec::new(), Vec::new());
    if skill.list_ignored {
        return (rules, ignored);
    }
    for entry in &skill.allowed_tools {
        match rule(entry, skill.source.parent(), root) {
            Some(rule) => rules.push(rule),
            None => ignored.push(entry.clone()),
        }
    }
    (rules, ignored)
}

/// `None` for an entry that no call here could match.
fn rule(entry: &str, dir: Option<&Path>, root: &Path) -> Option<Rule> {
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: root.to_owned(),
    };
    let mut rule = parse_rule(entry, origin).ok()?;
    // Each names the tool that edits files, which some models have in another form.
    if matches!(rule.tool.as_str(), "MultiEdit" | "apply_patch") {
        rule.tool = "Edit".into();
    }
    let tool = rule.tool.as_str();
    if let Some(spec) = &mut rule.spec {
        if tool == "Bash" {
            for (name, path) in [
                ("${CLAUDE_SKILL_DIR}", dir),
                ("${CLAUDE_PROJECT_DIR}", Some(root)),
            ] {
                if let Some(path) = path.and_then(Path::to_str) {
                    *spec = spec.replace(name, path);
                }
            }
        }
        // With nothing before its last wildcard a pattern matches no command.
        let start = spec.strip_suffix(":*").or_else(|| spec.strip_suffix(" *"));
        let blank = start.unwrap_or(spec).trim().is_empty();
        let plain =
            !spec.contains("${") && !spec.contains(char::is_control) && !(tool == "Bash" && blank);
        (matches!(tool, "Bash" | "Read" | "Edit") && plain).then_some(rule)
    } else {
        (TOOLS.contains(&tool) || LEAD_TOOLS.contains(&tool)).then_some(rule)
    }
}

/// The words of a `Bash` pattern before its wildcard.
fn stem(spec: &str) -> &str {
    spec.trim_end_matches([':', '*', ' '])
}

/// What `rules` let run, for a person, as "git add, npm test, edit files".
pub(crate) fn all(rules: &[Rule]) -> Option<String> {
    tools(rules, usize::MAX)
}

/// The same with a long list cut, for one or two rows of a chat.
pub(crate) fn brief(rules: &[Rule]) -> Option<String> {
    tools(rules, NAMED)
}

fn tools(rules: &[Rule], most: usize) -> Option<String> {
    let specs = |tools: &[&str]| -> Vec<Option<&str>> {
        let named = rules.iter().filter(|r| tools.contains(&r.tool.as_str()));
        named.map(|r| r.spec.as_deref()).collect()
    };
    let mut parts = Vec::new();
    let mut commands = Vec::new();
    for spec in specs(&["Bash"]) {
        let stem = spec.map_or("", stem);
        // These ask whatever rule there is.
        if split_commands(stem).is_ok_and(|cs| cs.iter().any(|c| denied_class(c).is_some())) {
            continue;
        }
        // A script goes by its file name.
        let (program, rest) = stem.split_once(' ').unwrap_or((stem, ""));
        let program = program.rsplit('/').next().unwrap_or(program);
        commands.push(format!("{program} {rest}").trim_end().to_owned());
    }
    if commands.iter().any(String::is_empty) {
        parts.push("any command".to_owned());
    } else {
        parts.extend(few(commands, most, " commands"));
    }
    let mut files = |verb: &str, found: Vec<Option<&str>>| {
        if found.contains(&None) {
            parts.push(format!("{verb} files"));
        } else if !found.is_empty() {
            let named = found.into_iter().flatten().map(str::to_owned).collect();
            parts.push(format!("{verb} {}", few(named, most, "").join(" and ")));
        }
    };
    files("edit", specs(&["Edit"]));
    if !specs(&["Edit"]).contains(&None) {
        files("write", specs(&["Write"]));
    }
    files("read", specs(&["Read", "Glob", "Grep"]));
    if !specs(&["Skill"]).is_empty() {
        parts.push("use other skills".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// `items`, each once, with those over `most` as a count: "4 more commands".
fn few(items: Vec<String>, most: usize, noun: &str) -> Vec<String> {
    let mut once: Vec<String> = Vec::new();
    for item in items {
        if !once.contains(&item) {
            once.push(item);
        }
    }
    let more = once.len().saturating_sub(most);
    // A count of one would take the place of what it counts.
    if more > 1 {
        once.truncate(most);
        once.push(format!("{more} more{noun}"));
    }
    once
}

const LIST_IGNORED: &str = "allowed-tools is ignored, managed settings allow only their own rules";

/// The entries of `skill` that grant nothing, as a reason for the person.
pub fn ignored_tools(skill: &Skill, root: &Path) -> Option<String> {
    if skill.list_ignored && !skill.allowed_tools.is_empty() {
        return Some(LIST_IGNORED.into());
    }
    let (_, ignored) = of(skill, root);
    (!ignored.is_empty()).then(|| format!("ignored in allowed-tools: {}", ignored.join(", ")))
}

/// What the list of `skill` means, in a row or two.
pub(crate) fn about(skill: &Skill, root: &Path) -> String {
    if skill.list_ignored && !skill.allowed_tools.is_empty() {
        return format!("{LIST_IGNORED}.");
    }
    let (rules, ignored) = of(skill, root);
    let mut out = brief(&rules).map_or_else(String::new, |t| format!("Without asking: {t}."));
    if !ignored.is_empty() {
        let space = if out.is_empty() { "" } else { " " };
        out.push_str(&format!(
            "{space}{} ignored, see fusor config.",
            ignored.len()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(entries: &[&str]) -> Vec<Rule> {
        let (dir, root) = (Path::new("/home/me/skills/x"), Path::new("/repo"));
        let rules = entries.iter().filter_map(|e| rule(e, Some(dir), root));
        rules.collect()
    }

    fn written(rule: &Rule) -> String {
        match &rule.spec {
            Some(spec) => format!("{}({spec})", rule.tool),
            None => rule.tool.clone(),
        }
    }

    #[test]
    fn entries_become_rules_or_grant_nothing() {
        for (entry, expected) in [
            ("Bash", Some("Bash")),
            ("Bash(*)", Some("Bash")),
            ("Bash(git:*)", Some("Bash(git:*)")),
            (
                "Bash(${CLAUDE_SKILL_DIR}/run.sh ${CLAUDE_PROJECT_DIR} *)",
                Some("Bash(/home/me/skills/x/run.sh /repo *)"),
            ),
            ("MultiEdit", Some("Edit")),
            ("apply_patch", Some("Edit")),
            ("Edit(src/**)", Some("Edit(src/**)")),
            ("Plan", Some("Plan")),
            // The matcher accepts these forms and never matches them.
            ("Write(src/**)", None),
            ("Skill(name:x)", None),
            ("Bash(${CLAUDE_PLUGIN_ROOT}/run.sh)", None),
            ("WebFetch", None),
            ("mcp__docs__search", None),
            ("*", None),
            ("Bash(git", None),
            ("Bash(git\n*)", None),
            ("Bash(:*)", None),
            ("Bash( *)", None),
            ("Bash(*:*)", Some("Bash(*:*)")),
            ("Bash(**)", Some("Bash(**)")),
            ("3", None),
        ] {
            let expected: Vec<_> = expected.into_iter().map(str::to_owned).collect();
            let rules: Vec<_> = read(&[entry]).iter().map(written).collect();
            assert_eq!(rules, expected, "{entry}");
        }
    }

    #[test]
    fn a_list_reads_as_what_runs_without_asking() {
        for (entries, expected) in [
            (&["Bash(git:*)", "Bash(node *)"][..], Some("git, node")),
            (
                &["Bash(git add:*)", "Bash(npm test)", "Bash(git add *)"],
                Some("git add, npm test"),
            ),
            (
                &["Bash", "Bash(ls *)", "Edit", "Write"],
                Some("any command, edit files"),
            ),
            (&["Bash(*:*)"], Some("any command")),
            (&["Bash(${CLAUDE_SKILL_DIR}/run.sh *)"], Some("run.sh")),
            (
                &["Read", "Grep", "Edit(docs/**)", "Edit(*.md)", "Skill"],
                Some("edit docs/** and *.md, read files, use other skills"),
            ),
            (&["Bash(git push:*)", "Bash(git log:*)"], Some("git log")),
            // A push asks whatever rule there is, and these never ask.
            (&["Bash(git push:*)", "Plan", "WebFetch"], None),
        ] {
            let rules = read(entries);
            assert_eq!(all(&rules).as_deref(), expected, "{entries:?}");
            assert_eq!(brief(&rules), all(&rules));
        }
    }

    #[test]
    fn a_long_list_is_cut_and_still_says_what_else_it_holds() {
        let list = |n: usize| {
            let commands = (0..n).map(|i| format!("Bash(c{i} *)"));
            let entries: Vec<_> = commands.chain(["Edit".into()]).collect();
            read(&entries.iter().map(String::as_str).collect::<Vec<_>>())
        };
        for (n, expected) in [
            (4, "c0, c1, c2, c3, edit files"),
            (5, "c0, c1, c2, 2 more commands, edit files"),
        ] {
            assert_eq!(brief(&list(n)).unwrap(), expected);
        }
        assert_eq!(all(&list(5)).unwrap(), "c0, c1, c2, c3, c4, edit files");
    }
}
