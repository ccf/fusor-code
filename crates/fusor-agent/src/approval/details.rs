//! Facts for the person reading an approval. The decision, any grant and the log
//! are independent of these facts.

use std::ops::Range;
use std::path::PathBuf;

use fusor_policy::{
    GrantScope, Policy, PolicyOverlay, RuleKind, SimpleCommand, ToolCall, denied_class, evaluate,
    is_read_only, resolve_links, split_commands,
};
use fusor_protocol::Decision;
use fusor_secrets::Scanner;
use serde_json::json;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalDetails {
    pub cause: ApprovalCause,
    /// Index in the policy parser's output, only when unambiguous.
    pub part: Option<usize>,
    /// The short name of the command responsible for the question.
    pub name: String,
    pub multiple: bool,
    /// A plain push with no option or deletion/force refspec.
    pub plain_push: bool,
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
    /// An exact grant may help, but its effect cannot be named reliably.
    Unnamed,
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
    /// The project command needs no policy approval, including with an alternate
    /// value in every placeholder.
    pub lasts: bool,
}

impl ApprovalDetails {
    /// Only these display fields are scrubbed here. The reviewer and journal
    /// continue to receive their original reason, exactly as before.
    pub(crate) fn redact(&mut self, scanner: &Scanner, reason: &str) {
        let clean = |s: &mut String| *s = scanner.redact(s).text;
        if let ApprovalCause::Rule(rule) = &mut self.cause {
            clean(rule);
        }
        clean(&mut self.name);
        if let ApprovalCoverage::Partial { covered, still_ask } = &mut self.coverage {
            for name in covered.iter_mut().chain(still_ask) {
                clean(name);
            }
        }
        if let Some(skill) = &mut self.skill {
            clean(&mut skill.name);
            clean(&mut skill.file);
            clean(&mut skill.written);
            for placeholder in &mut skill.placeholders {
                clean(placeholder);
            }
        }
        if let Some(why) = &mut self.policy_reason {
            *why = crate::tag_escaped(&scanner.redact(why).text);
        } else if self.cause == ApprovalCause::Fallback {
            let redacted = scanner.redact(reason);
            if !redacted.hits.is_empty() {
                self.policy_reason = Some(redacted.text);
            }
        }
    }

    /// `policy` is the snapshot that produced this ask, including the session's
    /// overlay and any permissions from skills in use.
    pub fn for_call(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> Self {
        Self::for_session(policy, policy, call, reason)
    }

    /// Temporary skill rules help explain today's decision, but will be
    /// gone when the person relies on the lasting grant in a later request.
    pub(crate) fn for_session(
        policy: &Policy,
        lasting: &Policy,
        call: &ToolCall<'_>,
        reason: &str,
    ) -> Self {
        Self::describe(policy, Some(lasting), call, reason)
    }

    /// The supervisor can accept this command but has no grant path for it.
    pub fn acceptance(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> Self {
        Self::describe(policy, None, call, reason)
    }

    fn describe(
        policy: &Policy,
        lasting: Option<&Policy>,
        call: &ToolCall<'_>,
        reason: &str,
    ) -> Self {
        let mut details = Self {
            home: policy.home.clone(),
            private_copy: policy.worker.is_some() && call.cwd == policy.project_root,
            acceptance: lasting.is_none(),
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
            let push = details.cause == ApprovalCause::DeniedClass("git push");
            details.name = short_name(&parts[i]);
            // The policy can print the same words for several commands, in
            // particular when it has shortened them. Do not guess a location.
            if matches.next().is_none() {
                details.part = Some(i);
                let part = &parts[i];
                details.plain_push = push
                    && !part.non_literal
                    && matches!(&part.argv[..], [git, op, args @ ..] if git == "git" && op == "push"
                        && args.iter().all(|word| !word.starts_with(['-', ':', '+'])));
            }
        }
        // add_exact deduplicates against earlier rules, so bound the trial
        // independently of the shorter limit for naming individual parts.
        if let Some(lasting) = lasting
            && parts.len() <= 256
            && (details.cause != ApprovalCause::Fallback
                || matches!(evaluate(policy, call), Decision::Ask { reason: actual, .. } if actual == reason))
        {
            details.coverage = coverage(lasting, call, line, &parts);
        }
        details
    }

    /// Only the policy portion. Project approval is explained beside the file.
    pub fn explanation(&self, reason: &str) -> String {
        self.explanation_with_name(reason).0
    }

    /// The byte range is recorded as the sentence is built. The same text
    /// can appear in a rule, in "Fusor", or elsewhere in the sentence.
    pub fn explanation_with_name(&self, reason: &str) -> (String, Option<Range<usize>>) {
        let fallback = || {
            (
                self.policy_reason.as_deref().unwrap_or(reason).to_owned(),
                None,
            )
        };
        let mut why = if self.acceptance {
            String::from("This checks a delegated task. ")
        } else {
            String::new()
        };
        let mut range = None;
        let mut named = |before: &str, after: &str| {
            why.push_str(before);
            let start = why.len();
            why.push_str(&self.name);
            range = Some(start..why.len());
            why.push_str(after);
        };
        match &self.cause {
            ApprovalCause::DeniedClass("git push") => named(
                "",
                if self.plain_push {
                    " always asks first. It sends your commits to a remote."
                } else {
                    " always asks first. It can change a remote."
                },
            ),
            ApprovalCause::DeniedClass(class) => {
                let Some(effect) = class_effect(class) else {
                    return fallback();
                };
                named(
                    "Fusor asks first because this ",
                    &format!(" command {effect}."),
                );
            }
            ApprovalCause::Rule(rule) => named(&format!("Your rule {rule} asks about "), "."),
            ApprovalCause::Uncovered => named("No rule of yours covers ", ", so Fusor asks you."),
            ApprovalCause::Edit => why.push_str("It edits a file in your folder."),
            ApprovalCause::Protected => why.push_str("It changes a protected path."),
            ApprovalCause::Outside => why.push_str("It changes a file outside your folder."),
            ApprovalCause::Project => {}
            ApprovalCause::Fallback => return fallback(),
        }
        (why, range)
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
    if reason == format!("{tool} changes {}", path.display()) {
        // Deleting a link removes its directory entry, not its target.
        let changed = if call.tool == "apply_patch" && call.input["type"] == "delete_file" {
            let Some(parent) = path.parent().filter(|_| path.file_name().is_some()) else {
                return ApprovalCause::Fallback;
            };
            parent
        } else {
            &path
        };
        let (Some(actual), Some(root)) =
            (resolve_links(changed), resolve_links(&policy.project_root))
        else {
            return ApprovalCause::Fallback;
        };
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
        [tool, args @ ..] if tool == "git" => {
            // For display only. Skip global flags and their separate values
            // so neither a directory nor the class label names the command.
            let mut words = args.iter();
            while let Some(word) = words.next() {
                match word.as_str() {
                    "-C" | "-c" | "--config-env" | "--git-dir" | "--work-tree" | "--namespace"
                    | "--super-prefix" | "--attr-source" | "--list-cmds" => {
                        words.next();
                    }
                    flag if flag.starts_with('-') => {}
                    "lfs" | "subtree" | "p4" | "svn" => {
                        if let Some(action) = words.find(|s| !s.starts_with('-')) {
                            return format!("git {word} {action}");
                        }
                        return format!("git {word}");
                    }
                    _ => return format!("git {word}"),
                }
            }
            tool.clone()
        }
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
        && class_effect(class).is_some()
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

fn class_effect(class: &str) -> Option<&'static str> {
    Some(match class {
        "git push" => "can change a remote",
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
    })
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
    let Ok(grants) = trial.add_exact(line, GrantScope::Session) else {
        return Coverage::None;
    };
    // Even an exact allow can be ineligible to match (git reflog, for
    // instance). Only a new, matching permission could help on a repeat.
    if !parts.iter().zip(grants).any(|(part, grant)| {
        let allowed = |r: &fusor_policy::Rule| r.matches_command(part, RuleKind::Allow);
        allowed(&grant)
            && !is_read_only(part)
            && denied_class(part).is_none()
            && !policy
                .ask
                .iter()
                .any(|r| r.matches_command(part, RuleKind::Ask))
            && !policy.allow.iter().any(allowed)
    }) {
        return Coverage::None;
    }

    if parts.len() > 32 {
        return Coverage::Unnamed;
    }
    let after = trial.apply(policy, None);
    if parts.len() == 1 {
        return if evaluate(&after, call) == Decision::Allow {
            Coverage::All
        } else {
            Coverage::None
        };
    }

    // The full choice explicitly promises each command separately.
    // Check those calls even if the whole line would be allowed.
    let source = super::command_parts(line);
    let mut covered = Vec::new();
    let mut still_ask = Vec::new();
    let names = parts.iter().map(short_name).collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        let Some(slice) = source.iter().find(|p| p.index == Some(index)) else {
            // Do not reconstruct a command from argv.
            return Coverage::Unnamed;
        };
        let text = slice.text.trim().to_owned();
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
            (_, Decision::Ask { reason, .. }) => {
                // A task's limits may be absent for the lead and other tasks.
                // Only these two reasons also survive widening to the session.
                if !matches!(
                    command_cause(&after, part, &reason),
                    Some(ApprovalCause::DeniedClass(_) | ApprovalCause::Rule(_))
                ) {
                    return Coverage::Unnamed;
                }
                still_ask.push(name.clone());
            }
            (Decision::Allow, Decision::Allow) => {}
            _ => return Coverage::Unnamed,
        }
    }
    if covered.is_empty() {
        Coverage::None
    } else if still_ask.is_empty() {
        if evaluate(&after, call) == Decision::Allow {
            Coverage::All
        } else {
            Coverage::Unnamed
        }
    } else {
        Coverage::Partial { covered, still_ask }
    }
}

#[cfg(test)]
mod tests;
