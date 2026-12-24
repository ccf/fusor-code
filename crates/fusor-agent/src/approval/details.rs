//! Facts for the person reading an approval. The decision, any grant and the log
//! are independent of these facts.

use std::ops::Range;
use std::path::PathBuf;

use fusor_policy::{
    GrantScope, PermissionMode, Policy, PolicyOverlay, RuleKind, SimpleCommand, ToolCall,
    denied_class, evaluate, is_read_only, resolve_links, split_commands,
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
        Self::for_session(policy, policy, None, call, reason)
    }

    /// Temporary skill rules help explain today's decision, but will be
    /// gone when the person relies on the lasting grant in a later request.
    pub(crate) fn for_session(
        policy: &Policy,
        lasting: &Policy,
        role: Option<PermissionMode>,
        call: &ToolCall<'_>,
        reason: &str,
    ) -> Self {
        Self::describe(policy, Some(lasting), role, call, reason)
    }

    /// The supervisor can accept this command but has no grant path for it.
    pub fn acceptance(policy: &Policy, call: &ToolCall<'_>, reason: &str) -> Self {
        Self::describe(policy, None, None, call, reason)
    }

    fn describe(
        policy: &Policy,
        lasting: Option<&Policy>,
        role: Option<PermissionMode>,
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
        // Both modes share the rules above. A fallback reason may come
        // from the role alone, for example if the session bypasses asks.
        let asked = |p: &Policy| matches!(evaluate(p, call), Decision::Ask { reason: actual, .. } if actual == reason);
        // add_exact deduplicates against earlier rules, so bound the trial
        // independently of the shorter limit for naming individual parts.
        if let Some(lasting) = lasting
            && parts.len() <= 256
            && (details.cause != ApprovalCause::Fallback
                || asked(policy)
                || role.is_some_and(|mode| {
                    asked(&Policy {
                        mode,
                        ..policy.clone()
                    })
                }))
        {
            details.coverage = coverage(lasting, role, call, line, &parts);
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
        // Only policy can see through wrappers and executable paths.
        [_, ..] if denied_class(c) == Some("git push") => "git push".into(),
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

/// Only after add_exact accepts the narrow grammar: quotes are entire
/// single-quoted words with no escapes. Keep redirects like 2>&1 intact.
fn quoted_parts(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        if c == '\'' {
            quoted = !quoted;
        }
        if quoted || i < start {
            continue;
        }
        let len = match c {
            ';' | '|' => 1,
            '&' if line[i..].starts_with("&&") => 2,
            _ => continue,
        };
        parts.push(line[start..i].trim());
        start = i + len;
    }
    parts.push(line[start..].trim());
    parts.retain(|s| !s.is_empty());
    parts
}

/// A fresh overlay on the already effective policy simulates the actual grant.
/// Nothing here is kept, even when the user later accepts.
fn coverage(
    policy: &Policy,
    role: Option<PermissionMode>,
    call: &ToolCall<'_>,
    line: &str,
    parts: &[SimpleCommand],
) -> ApprovalCoverage {
    use ApprovalCoverage as Coverage;
    let trial = PolicyOverlay::new();
    let Ok(grants) = trial.add_exact(line, GrantScope::Session) else {
        return Coverage::None;
    };
    let after = trial.apply(policy, None);
    // A widened grant also goes to the lead, without the task's role.
    // Keep both readings. Only promise a name if the two agree both
    // before and after the grant.
    let role = role.map(|mode| {
        let before = Policy {
            mode,
            ..policy.clone()
        };
        let after = trial.apply(&before, None);
        (before, after)
    });
    let check = |call: &ToolCall<'_>| {
        let before = evaluate(policy, call);
        let granted = evaluate(&after, call);
        let Some((other, next)) = &role else {
            return (before, granted, true);
        };
        let other = evaluate(other, call);
        let next = evaluate(next, call);
        let agree = before == other && granted == next;
        let both = |a, b| {
            if a == Decision::Allow || matches!(b, Decision::Deny { .. }) {
                b
            } else {
                a
            }
        };
        (both(before, other), both(granted, next), agree)
    };
    if parts.len() == 1 {
        return match check(call) {
            (Decision::Ask { .. }, Decision::Allow, true) => Coverage::All,
            (Decision::Ask { .. }, Decision::Allow, false) => Coverage::Unnamed,
            _ => Coverage::None,
        };
    }

    // add_exact accepted the narrow grammar. Its only separators are
    // &&, ||, | and ;. A cut inside a quoted word gives extra pieces.
    let mut written: Vec<_> = line
        .split("&&")
        .flat_map(|s| s.split([';', '|']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if grants.len() != parts.len() {
        return Coverage::None;
    }
    let same_words = |i: usize| grants[i].spec == Some(parts[i].argv.join(" "));
    if written.len() != parts.len() {
        use RuleKind::{Allow, Ask};
        // Without reliable slices, only offer matching words and name no parts.
        if !(0..parts.len()).all(same_words) {
            return Coverage::None;
        }
        if role.is_none() {
            return if parts.iter().any(|p| {
                !is_read_only(p)
                    && denied_class(p).is_none()
                    && !policy.ask.iter().any(|r| r.matches_command(p, Ask))
                    && !policy.allow.iter().any(|r| r.matches_command(p, Allow))
            }) {
                Coverage::Unnamed
            } else {
                Coverage::None
            };
        }
        // With a role, check even the unnamed parts under both modes.
        written = quoted_parts(line);
        if written.len() != parts.len() {
            return Coverage::None;
        }
    }
    let mut named =
        parts.len() <= 32 && super::command_parts(line).iter().all(|s| s.index.is_some());
    let mut covered = Vec::new();
    let mut still_ask = Vec::new();
    for (index, &text) in written.iter().enumerate() {
        let input = json!({"command":text});
        let single = ToolCall {
            input: &input,
            ..*call
        };
        let (before, granted, agree) = check(&single);
        named &= agree;
        match (before, granted) {
            (Decision::Ask { .. }, Decision::Allow) => covered.push(index),
            (_, Decision::Ask { reason, .. }) => {
                // The wrapper can still ask while the grant silently
                // permits the command inside it on its own.
                let part = &parts[index];
                if !same_words(index) {
                    return Coverage::None;
                }
                // A task's limits may be absent for the lead and other tasks.
                // Only these two reasons also survive widening to the session.
                named = named
                    && matches!(
                        command_cause(&after, part, &reason),
                        Some(ApprovalCause::DeniedClass(_) | ApprovalCause::Rule(_))
                    );
                still_ask.push(index);
            }
            (Decision::Allow, Decision::Allow) => {}
            _ => return Coverage::None,
        }
    }
    if covered.is_empty() {
        Coverage::None
    } else if !named {
        Coverage::Unnamed
    } else if still_ask.is_empty() {
        if matches!(check(call), (_, Decision::Allow, true)) {
            Coverage::All
        } else {
            Coverage::Unnamed
        }
    } else {
        let names = parts.iter().map(short_name).collect::<Vec<_>>();
        let label = |i: usize| {
            if !same_words(i)
                && let Some(words) = &grants[i].spec
            {
                words.clone()
            } else if names.iter().filter(|s| **s == names[i]).count() == 1 {
                names[i].clone()
            } else {
                written[i].to_owned()
            }
        };
        Coverage::Partial {
            covered: covered.into_iter().map(label).collect(),
            still_ask: still_ask.into_iter().map(label).collect(),
        }
    }
}

#[cfg(test)]
mod tests;
