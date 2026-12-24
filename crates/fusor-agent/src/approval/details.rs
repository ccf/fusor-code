//! Facts for the person reading an approval. The decision, any grant and the log
//! are independent of these facts.

use std::path::PathBuf;

use fusor_policy::{
    GrantScope, Policy, PolicyOverlay, RuleKind, SimpleCommand, ToolCall, denied_class, evaluate,
    is_read_only, resolve_links, split_commands,
};
use fusor_protocol::Decision;
use serde_json::json;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalDetails {
    pub cause: ApprovalCause,
    /// Index in the policy parser's output, only when unambiguous.
    pub part: Option<usize>,
    /// The short name of the command responsible for the question.
    pub name: String,
    pub multiple: bool,
    pub coverage: ApprovalCoverage,
    pub skill: Option<SkillCommand>,
    /// A sidekick in the root of its own working copy.
    pub private_copy: bool,
    pub home: PathBuf,
    pub acceptance: bool,
    /// A policy question inside a larger question, without its outer explanation.
    pub policy_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ApprovalCause {
    #[default]
    Fallback,
    DeniedClass(&'static str),
    Rule(String),
    Uncovered,
    Edit,
    Protected,
    Outside,
    Project,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ApprovalCoverage {
    #[default]
    None,
    All,
    Partial {
        covered: Vec<String>,
        still_ask: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCommand {
    pub name: String,
    pub kind: &'static str,
    pub file: String,
    pub written: String,
    pub placeholders: Vec<String>,
    /// This particular command needs project approval as well as a policy decision.
    pub project: bool,
    /// Whether an ordinary yes would avoid a second question.
    pub lasts: bool,
}

impl ApprovalDetails {
    /// `policy` is the snapshot that produced this ask, including the session's
    /// overlay and any permissions from skills in use.
    pub fn for_call(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> Self {
        Self::describe(policy, call, reason, false)
    }

    /// The supervisor can accept this command but has no grant path for it.
    pub fn acceptance(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> Self {
        Self::describe(policy, call, reason, true)
    }

    fn describe(policy: &Policy, call: &ToolCall<'_>, reason: &str, acceptance: bool) -> Self {
        let mut details = Self {
            home: policy.home.clone(),
            private_copy: policy.worker.is_some() && call.cwd == policy.project_root,
            acceptance,
            ..Self::default()
        };
        if call.tool != "Bash" {
            details.cause = file_cause(policy, call, reason);
            return details;
        }
        let Some(line) = call.input.get("command").and_then(|v| v.as_str()) else {
            return details;
        };
        let Ok(parts) = split_commands(line) else {
            return details;
        };
        details.multiple = parts.len() > 1;
        let mut matches = parts
            .iter()
            .enumerate()
            .filter_map(|(i, c)| command_cause(policy, c, reason).map(|cause| (i, cause)));
        if let Some((i, cause)) = matches.next() {
            details.cause = cause;
            details.name = short_name(&parts[i]);
            // The policy can print the same words for several commands, in
            // particular when it has shortened them. Do not guess a location.
            if matches.next().is_none() {
                details.part = Some(i);
            }
        }
        if !acceptance
            && (details.cause != ApprovalCause::Fallback
                || matches!(evaluate(policy, call), Decision::Ask { reason: actual, .. } if actual == reason))
        {
            details.coverage = coverage(policy, call, line, &parts);
        }
        details
    }

    /// Only the policy portion. Project approval is explained beside the file.
    pub fn explanation(&self, reason: &str) -> String {
        let fallback = self.policy_reason.as_deref().unwrap_or(reason);
        let name = &self.name;
        let why = match &self.cause {
            ApprovalCause::DeniedClass(class) => {
                class_sentence(class, name).unwrap_or_else(|| fallback.to_owned())
            }
            ApprovalCause::Rule(rule) => format!("Your rule {rule} asks about {name}."),
            ApprovalCause::Uncovered => {
                format!("No rule of yours covers {name}, so Fusor asks you.")
            }
            ApprovalCause::Edit => "It edits a file in your folder.".into(),
            ApprovalCause::Protected => "It changes a protected path.".into(),
            ApprovalCause::Outside => "It changes a file outside your folder.".into(),
            ApprovalCause::Project => String::new(),
            ApprovalCause::Fallback => return fallback.to_owned(),
        };
        if self.acceptance {
            format!("This checks a delegated task. {why}")
        } else {
            why
        }
    }
}

fn file_cause(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> ApprovalCause {
    let (tool, field) = match call.tool {
        "Edit" | "Write" => (call.tool, "file_path"),
        "apply_patch" if call.input["type"] == "create_file" => ("Write", "path"),
        "apply_patch" => ("Edit", "path"),
        _ => return ApprovalCause::Fallback,
    };
    let Some(file) = call.input.get(field).and_then(|v| v.as_str()) else {
        return ApprovalCause::Fallback;
    };
    let path = call.cwd.join(file);
    if reason == format!("{} is a protected path", path.display()) {
        return ApprovalCause::Protected;
    }
    if reason
        == format!(
            "{tool} changes {}, outside the task's work directory",
            path.display()
        )
    {
        return ApprovalCause::Outside;
    }
    // Match the whole message: text in a file name can look like a policy reason.
    if reason == format!("{tool} changes {}", path.display())
        && let (Some(actual), Some(root)) =
            (resolve_links(&path), resolve_links(&policy.project_root))
    {
        return if actual.starts_with(root) {
            ApprovalCause::Edit
        } else {
            ApprovalCause::Outside
        };
    }
    ApprovalCause::Fallback
}

fn short_name(c: &SimpleCommand) -> String {
    match &c.argv[..] {
        [tool, op, ..] if tool == "git" && !op.starts_with('-') => format!("{tool} {op}"),
        [tool, ..] => tool.clone(),
        [] => c
            .assignments
            .first()
            .map_or_else(|| "This command".into(), |(key, _)| key.clone()),
    }
}

/// The policy names commands with their words after quote removal and
/// abbreviates long names. Require the whole reason, including the class
/// or matching rule. Any disagreement goes back to the original wording.
fn command_cause(policy: &Policy, c: &SimpleCommand, reason: &str) -> Option<ApprovalCause> {
    let mut shown = if c.argv.is_empty() {
        c.assignments
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        c.argv.join(" ")
    };
    if shown.chars().nth(80).is_some() {
        shown = shown.chars().take(77).collect::<String>() + "...";
    }
    let why = reason.strip_prefix(&format!("`{shown}` "))?;
    let denied = denied_class(c);
    if let Some(class) = denied
        && why == format!("is in the Denied class ({class})")
        && class_sentence(class, "").is_some()
    {
        return Some(ApprovalCause::DeniedClass(class));
    }
    if let Some(r) = policy
        .ask
        .iter()
        .find(|r| r.matches_command(c, RuleKind::Ask))
    {
        let rule = match &r.spec {
            Some(spec) => format!("{}({spec})", r.tool),
            None => r.tool.clone(),
        };
        return (why == format!("matches the ask rule {rule}"))
            .then_some(ApprovalCause::Rule(rule));
    }
    (why == "is not read-only and no allow rule matches it"
        && denied.is_none()
        && !is_read_only(c)
        && !policy
            .allow
            .iter()
            .any(|r| r.matches_command(c, RuleKind::Allow)))
    .then_some(ApprovalCause::Uncovered)
}

fn class_sentence(class: &str, name: &str) -> Option<String> {
    let effect = match class {
        "git push" if name == "git push" => {
            return Some("git push always asks first. It sends your commits to a remote.".into());
        }
        "git push" => "can send commits to a remote",
        "force operation" => "can discard work or history",
        "deploy tool" => "can publish code or change a deployment",
        "a Denied-class tool among more words than are judged" => {
            "names more potentially restricted programs than Fusor can check"
        }
        "a script that cannot all be judged" => "can run a script Fusor cannot check in full",
        "a variable name with a subscript Bash evaluates as code" => {
            "uses a variable subscript that Bash evaluates as code"
        }
        "git with a global option the policy does not know" => {
            "uses a Git option Fusor does not recognise"
        }
        "git subcommand the policy does not know (it may be an alias)" => {
            "may be a Git alias that runs another command"
        }
        "git config that writes a key outside the safe list, opens an editor, or cannot be read" => {
            "uses Git settings Fusor cannot approve automatically"
        }
        "a git option that runs a command" => "can have Git run another command",
        "a variable that makes a program run an editor, pager or other program" => {
            "sets a variable that can make another program run"
        }
        "a command run as another user" => "can run a command as another user",
        "keystrokes typed into a terminal, whose shell runs them" => {
            "can type commands into another terminal"
        }
        _ => return None,
    };
    Some(format!(
        "Fusor asks first because this {name} command {effect}."
    ))
}

/// A fresh overlay on the already effective policy simulates the actual grant.
/// Nothing here is kept, even when the user later accepts.
fn coverage(
    policy: &Policy,
    call: &ToolCall<'_>,
    line: &str,
    parts: &[SimpleCommand],
) -> ApprovalCoverage {
    use ApprovalCoverage as Coverage;
    let trial = PolicyOverlay::new();
    if trial.add_exact(line, GrantScope::Session).is_err() {
        return Coverage::None;
    }
    let after = trial.apply(policy, None);
    if evaluate(&after, call) == Decision::Allow {
        return Coverage::All;
    }
    // Bound the extra evaluations for long lists. Offer no partial promise
    // when it cannot be checked for every part.
    if !(2..=32).contains(&parts.len()) {
        return Coverage::None;
    }
    let source = super::command_parts(line);
    let mut covered = Vec::new();
    let mut still_ask = Vec::new();
    let names = parts.iter().map(short_name).collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        let text = if let Some(p) = source.iter().find(|p| p.index == Some(index)) {
            p.text.trim().to_owned()
        } else {
            // add_exact succeeded, so each word is literal. For lists other
            // than && require that the words alone parse to the same command.
            let text = part.argv.join(" ");
            if !part.assignments.is_empty()
                || !part.redirects.is_empty()
                || !split_commands(&text)
                    .is_ok_and(|parsed| parsed.len() == 1 && parsed[0].argv == part.argv)
            {
                return Coverage::None;
            }
            text
        };
        let input = json!({"command":text});
        let single = ToolCall {
            input: &input,
            ..*call
        };
        let name = if names.iter().filter(|s| **s == names[index]).count() == 1 {
            &names[index]
        } else {
            &text
        };
        match (evaluate(policy, &single), evaluate(&after, &single)) {
            (Decision::Ask { .. }, Decision::Allow) => covered.push(name.clone()),
            (_, Decision::Ask { .. }) => still_ask.push(name.clone()),
            (Decision::Allow, Decision::Allow) => {}
            _ => return Coverage::None,
        }
    }
    if covered.is_empty() || still_ask.is_empty() {
        Coverage::None
    } else {
        Coverage::Partial { covered, still_ask }
    }
}

#[cfg(test)]
mod tests;
