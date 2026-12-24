//! Shell substitutions: the commands whose output becomes part of a skill's or command's
//! text. Each one is an ordinary `Bash` call of the session, with its decision, question,
//! limits and record. One that a project supplies also needs a person's
//! approval, unless the `allowed-tools` of its file cover it.

use super::*;
use crate::skill_template::{self, Command, Piece};
use crate::tag_escaped;
use crate::{ApprovalCause, SkillCommand};
use fusor_config::skills::Skill;
use fusor_config::{ContentKind, TrustStore};
use fusor_policy::{
    PermissionMode, Rule, RuleKind, UNATTENDED_PREFIX, is_read_only, split_commands,
};
use fusor_tools::envelope::untrusted;
use serde_json::json;

/// The outputs of one body share the room of one result. Once it is used up, each still
/// gets this many characters and a pointer to the rest.
const MIN_OUTPUT_CHARS: usize = 2_000;
/// What the line that says why a message came back holds of a command and of its output.
const SHOWN_COMMAND: usize = 80;
const SHOWN_OUTPUT: usize = 300;

/// Why a body did not become instructions. Nothing of it is sent.
pub(super) enum Stopped {
    /// `output` is what a failed command printed, redacted.
    Refused {
        why: String,
        output: String,
    },
    Interrupted {
        command: String,
    },
}

impl From<String> for Stopped {
    fn from(why: String) -> Self {
        let output = String::new();
        Self::Refused { why, output }
    }
}

impl Stopped {
    /// One line for the person.
    pub(super) fn line(&self) -> String {
        match self {
            Self::Interrupted { command } => format!("interrupted at {command}"),
            Self::Refused { why, output } => {
                // The rest is for a model.
                let why = why
                    .strip_suffix("; do not retry this command")
                    .unwrap_or(why);
                let output = output.split_whitespace().collect::<Vec<_>>().join(" ");
                match output.char_indices().rev().nth(SHOWN_OUTPUT) {
                    _ if output.is_empty() => why.to_owned(),
                    Some((at, _)) => format!("{why}: …{}", &output[at..]),
                    None => format!("{why}: {output}"),
                }
            }
        }
    }
}

/// A body ready to run.
pub(super) struct Expansion {
    pieces: Vec<Piece>,
    /// Its text as the file has it, which an approval covers.
    body: String,
}

/// What a command needs before it runs.
struct Check {
    /// `Ask` also when only the approval is missing.
    decision: Decision,
    /// The hash to save once the person says yes.
    approve: Option<String>,
}

/// The start of a request that has no message yet.
pub(super) struct EarlyStart {
    /// What the lead hears with the message when no snapshot could be taken.
    pub(super) notice: Option<&'static str>,
}

/// Whether `event`, taken as the session waited for `pause`, begins a new request.
pub(super) fn starts_request(pause: Option<&Pause>, event: &LeadEvent) -> bool {
    event.human
        && match pause {
            Some(Pause::Interrupted) => true,
            Some(Pause::EndTurn) => !event.steering,
            _ => false,
        }
}

/// Whether a skill's own `rules` cover `command`, all but parts that only read.
fn lists(rules: &[Rule], command: &str) -> bool {
    let listed = |c: &_| rules.iter().any(|r| r.matches_command(c, RuleKind::Allow));
    split_commands(command).is_ok_and(|commands| {
        commands.iter().any(listed) && commands.iter().all(|c| listed(c) || is_read_only(c))
    })
}

/// Only for describing a project approval. A literal command needs the
/// settings to allow it. Other values must pass on read-only grounds.
fn would_last(mut policy: Policy, command: &Command, call: ToolCall<'_>) -> bool {
    if command.placeholders.is_empty() {
        return evaluate(&policy, &call) == Decision::Allow;
    }
    // One alternate word cannot cover a list that can add an output file.
    if command.placeholders.iter().any(|p| p == "$ARGUMENTS") {
        return false;
    }
    let Some(other) = command.alternate.as_ref().filter(|s| *s != &command.run) else {
        return false;
    };
    // An unjudged command matches every Bash ask or deny rule, even a
    // wildcard tool name or a rule for a different value.
    let any = fusor_policy::SimpleCommand {
        unjudged: true,
        ..Default::default()
    };
    if policy
        .ask
        .iter()
        .any(|r| r.matches_command(&any, RuleKind::Ask))
        || policy
            .deny
            .iter()
            .any(|r| r.matches_command(&any, RuleKind::Deny))
    {
        return false;
    }
    policy.allow.retain(|r| r.tool != "Bash");
    if policy.mode == PermissionMode::BypassPermissions {
        policy.mode = PermissionMode::Default;
    }
    evaluate(
        &policy,
        &ToolCall {
            input: &json!({"command":other}),
            ..call
        },
    ) == Decision::Allow
}

/// The command as a refusal names it.
fn shown(command: &str) -> String {
    let mut line = command.lines().next().unwrap_or_default().trim_end();
    let cut = line.char_indices().nth(SHOWN_COMMAND).map(|(at, _)| at);
    line = &line[..cut.unwrap_or(line.len())];
    let more = if line.len() < command.len() {
        "…"
    } else {
        ""
    };
    format!("`{line}{more}`")
}

impl Session {
    /// Expand the body, and refuse one with a command that could not run anyway.
    pub(super) fn expansion(&self, skill: &Skill, arguments: &str) -> Result<Expansion, String> {
        let skills = self.skills.as_ref().ok_or("skills unavailable")?;
        let dir = skill.source.parent().ok_or("missing skill directory")?;
        let body = skill.body(&*skills.shared.fs())?;
        let project = skills.shared.catalog().paths().project_root.clone();
        let session = self.lock.id().to_string();
        let names = &skill.arguments;
        let pieces = skill_template::expand(&body, arguments, names, dir, &session, &project)?;
        let expansion = Expansion { pieces, body };
        for piece in &expansion.pieces {
            if let Piece::Command(command) = piece {
                let check = self.check_command(skill, &expansion.body, command, None)?;
                if let Decision::Deny { reason } = check.decision {
                    return Err(reason);
                }
            }
        }
        Ok(expansion)
    }

    /// The ordinary decision for a `Bash` call in the current folder, under the tool lists
    /// of this skill too, joined with the approval that a project's command needs.
    fn check_command(
        &self,
        skill: &Skill,
        body: &str,
        command: &Command,
        details: Option<&mut ApprovalDetails>,
    ) -> Result<Check, String> {
        let name = shown(&command.run);
        let skills = self.skills.as_ref().ok_or("skills unavailable")?;
        if skills.text_only() {
            return Err(format!("{name} did not run, a query runs no commands"));
        }
        let (_, mut policy) = self.call_policies();
        if let Some(setting) = skills.shared.catalog().shell_off(&*skills.shared.fs()) {
            return Err(format!("{name} did not run, {setting} turns this off"));
        }
        if !self.scanner.scan(&command.run).is_empty() {
            return Err("a command in it did not run, it holds a secret".into());
        }
        // Its own list covers its commands, as it does the calls that follow.
        let own = self.skill_rules(skill);
        policy.allow.extend(own.iter().cloned());
        let input = json!({"command":command.run});
        if self.in_mode(&policy, PermissionMode::Plan) {
            return Err(format!("{name} did not run, plan mode is on"));
        }
        let cwd = guard(&self.ctx.cwd).clone();
        let call = ToolCall {
            tool: "Bash",
            input: &input,
            cwd: &cwd,
        };
        let mut decision = self.decide(&policy, "Bash", call);
        if skill.disallowed_tools.iter().any(|t| t == "Bash") {
            decision = Decision::Deny {
                reason: "its own header excludes Bash".into(),
            };
        }
        if policy.unattended
            && let Decision::Ask { reason, .. } = decision
        {
            // `auto` leaves some asks to a reviewer, which the lead does not have.
            let reason = format!("{UNATTENDED_PREFIX}{reason}");
            decision = Decision::Deny { reason };
        }
        // A trust file that cannot be read approves nothing.
        let catalog = skills.shared.catalog();
        let paths = catalog.paths();
        let approve = catalog
            .shell_approval(skill, body, &command.written)
            .filter(|_| !lists(&own, &command.run))
            .filter(|hash| {
                !TrustStore::load(&paths.fusor_dir, &paths.home)
                    .is_ok_and(|t| t.is_content_trusted(ContentKind::SkillCommand, hash))
            });
        let nobody = policy.unattended || self.in_mode(&policy, PermissionMode::DontAsk);
        let kind = skill.kind.name();
        let source = &skill.source;
        let source = source.strip_prefix(&paths.project_root).unwrap_or(source);
        let source = source.display();
        if let Decision::Deny { reason } = &decision {
            let mut why = format!("{name} did not run. permission denied: {reason}");
            if policy.unattended && reason.ends_with("no allow rule matches it") {
                why.push_str(". A Bash rule for it in permissions.allow can permit it");
            }
            if approve.is_some() && nobody {
                why.push_str(". It also needs your approval first, in a chat");
            }
            return Ok(Check {
                decision: Decision::Deny { reason: why },
                approve,
            });
        }
        if approve.is_some() && nobody {
            return Err(format!(
                "{name} did not run. It comes from {source} in this project and needs your \
                 approval first. Run /{} in a chat to give it",
                skill.name
            ));
        }
        let policy_reason = match &decision {
            Decision::Ask { reason, .. } => Some(reason.as_str()),
            _ => None,
        };
        if policy_reason.is_none() && approve.is_none() {
            return Ok(Check { decision, approve });
        }
        let mut reason = format!(
            "its output goes into the {kind} {}, from {source}",
            skill.name
        );
        if approve.is_some() {
            reason.push_str(
                ". This project's command is new or changed. Yes approves it until that file \
                 changes",
            );
            if command.written != command.run {
                reason.push_str(&format!(
                    ", with any values in `{}`",
                    shown(&command.written).trim_matches('`')
                ));
            }
        }
        if let Some(why) = policy_reason {
            reason.push_str(&format!(". {why}"));
        }
        // Only the final check, just before asking, needs the presentation.
        // The earlier check in expansion merely rules out commands that cannot run.
        if let Some(details) = details {
            let role_mode = self.task_role.as_ref().and_then(|r| r.mode);
            *details = if let Some(why) = policy_reason {
                let session = self.overlay.apply(&self.policy, None);
                let mut facts =
                    ApprovalDetails::for_session(&policy, &session, role_mode, &call, why);
                facts.policy_reason = Some(why.to_owned());
                facts
            } else {
                ApprovalDetails {
                    cause: ApprovalCause::Project,
                    multiple: split_commands(&command.run).is_ok_and(|v| v.len() > 1),
                    home: policy.home.clone(),
                    private_copy: policy.worker.is_some() && cwd == policy.project_root,
                    ..Default::default()
                }
            };
            details.skill = Some(SkillCommand {
                name: skill.name.clone(),
                kind,
                file: source.to_string(),
                written: command.written.clone(),
                placeholders: command.placeholders.clone(),
                project: approve.is_some(),
                // The project approval also applies to the lead and later tasks.
                lasts: approve.is_some()
                    && policy_reason.is_none()
                    && role_mode.is_none()
                    && would_last(self.policy.clone(), command, call),
            });
        }
        let class = match decision {
            Decision::Ask { class, .. } if approve.is_none() => class,
            // Only a person can approve what a project supplies.
            _ => AskClass::Person,
        };
        let reason = tag_escaped(&self.scanner.redact(&reason).text);
        Ok(Check {
            decision: Decision::Ask { reason, class },
            approve,
        })
    }

    /// Run the commands of a body in order and put their output in place. The result is the
    /// whole text of the invocation: later uses of it read the log and run nothing.
    pub(super) async fn fill_in(
        &mut self,
        skill: &Skill,
        expansion: Expansion,
        id: &str,
        starts: bool,
        cancel: &CancellationToken,
    ) -> Result<Result<String, Stopped>, StoreError> {
        let mut text = String::new();
        let mut room = self.cfg.cap_chars;
        let mut commands = 0;
        for piece in &expansion.pieces {
            match piece {
                Piece::Text(piece) => {
                    let piece = self.redact(piece.clone(), false)?;
                    let lines = piece.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
                    text.push_str(&lines.map(tag_escaped).collect::<Vec<_>>().join("\n"));
                }
                Piece::Command(command) => {
                    commands += 1;
                    let id = format!("{id}:{commands}");
                    self.ctx.cap_chars = room.max(MIN_OUTPUT_CHARS).min(self.cfg.cap_chars);
                    let body = &expansion.body;
                    let run = self.run_command(skill, body, command, &id, starts, cancel);
                    let run = run.await;
                    self.ctx.cap_chars = self.cfg.cap_chars;
                    match run? {
                        Ok(output) => {
                            room = room.saturating_sub(output.chars().count());
                            text.push_str(&output);
                        }
                        Err(stopped) => return Ok(Err(stopped)),
                    }
                }
            }
        }
        text.truncate(text.strip_suffix('\n').unwrap_or(&text).len());
        Ok(Ok(text))
    }

    /// Decide, ask about and run one command as the lead's own `Bash` calls are. Any end but
    /// success, a non-zero exit included, stops the invocation.
    async fn run_command(
        &mut self,
        skill: &Skill,
        body: &str,
        command: &Command,
        id: &str,
        starts: bool,
        cancel: &CancellationToken,
    ) -> Result<Result<String, Stopped>, StoreError> {
        let name = shown(&command.run);
        let interrupted = || Stopped::Interrupted {
            command: name.clone(),
        };
        if let Some(inbox) = self.inbox.clone() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(Err(interrupted())),
                _ = inbox.before_call() => {}
            }
        }
        // Checked again, as a command before it can have changed the folder, and an answer
        // can have taken a while.
        if (self.skills.as_ref()).is_none_or(|s| {
            let catalog = s.shared.catalog();
            catalog.disabled(&*s.shared.fs(), &skill.name)
        }) {
            return Ok(Err("it was turned off meanwhile".to_owned().into()));
        }
        let mut details = ApprovalDetails::default();
        let Check { decision, approve } =
            match self.check_command(skill, body, command, Some(&mut details)) {
                Ok(check) => check,
                Err(why) => return Ok(Err(why.into())),
            };
        if let Decision::Deny { reason } = decision {
            return Ok(Err(reason.into()));
        }
        let input = json!({"command":command.run});
        let cwd = guard(&self.ctx.cwd).clone();
        let policy = self.overlay.apply(&self.policy, self.task);
        let started = self.clock.now();
        self.log_call(id, "Bash", &input, decision.clone())?;
        let mut out = None;
        if let Decision::Ask { reason, class } = &decision {
            let call = ToolCall {
                tool: "Bash",
                input: &input,
                cwd: &cwd,
            };
            let asked = self.ask_person(call, reason.clone(), *class, details, cancel);
            match asked.await {
                None => out = Some(None),
                Some(answered) => {
                    if let Answer::No { comment } = answered.answer {
                        let refusal = refusal(answered.source, comment);
                        out = Some(Some(ToolOutput::error(refusal)));
                    } else if let Some(hash) = approve {
                        self.save_approval(hash).await;
                    }
                }
            }
        }
        let refused = matches!(out, Some(Some(_)));
        let out = match out {
            Some(out) => out,
            None => {
                if starts {
                    self.start_early().await;
                }
                let input = (&input, cwd.as_path());
                self.execute("Bash", input.0, input.1, policy, &decision, cancel)
                    .await?
            }
        };
        let Some(out) = out else {
            let groups = self.groups.clone();
            let _ = tokio::task::spawn_blocking(move || groups.kill_all()).await;
            let out = ToolOutput::error("interrupted by the user; the call was stopped");
            self.record_result(id, "Bash", &out, None, started)?;
            return Ok(Err(interrupted()));
        };
        self.record_result(id, "Bash", &out, None, started)?;
        if refused {
            return Ok(Err(format!("{name} did not run, {}", out.content).into()));
        }
        if out.is_error {
            return Ok(Err(Stopped::Refused {
                why: format!("{name} failed"),
                output: out.content,
            }));
        }
        if out.untrusted.is_some() {
            return Ok(Ok(out.content));
        }
        let nonces = self.skills.as_ref().map(|s| s.nonces.clone());
        let output = out.content.trim_end_matches('\n');
        Ok(
            match untrusted(&nonces.unwrap_or_default(), "Bash", &[], output) {
                Ok(data) => Ok(data.text),
                Err(_) => Err(withheld_notice("Bash").into()),
            },
        )
    }

    /// The person's yes counts for this run even if it cannot be kept.
    async fn save_approval(&self, hash: String) {
        let Some(paths) = (self.skills.as_ref()).map(|s| s.shared.catalog().paths().clone()) else {
            return;
        };
        // Another writer can hold the file for seconds.
        let saved = tokio::task::spawn_blocking(move || {
            TrustStore::load(&paths.fusor_dir, &paths.home)?
                .trust_content(ContentKind::SkillCommand, &hash)
        });
        let why = match saved.await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        self.show(LiveEvent::CriticNotice(format!(
            "The approval could not be saved, so Fusor will ask again: {why}"
        )));
    }

    /// Capture where a new request starts before its first command runs, so that a review
    /// sees what the command changed. If the message is refused, the start stays for the next
    /// request, as nothing else would show what is left behind. The last request has had its
    /// review by then.
    async fn start_early(&mut self) {
        if self.early.is_some() {
            return;
        }
        self.adopt_critic();
        let notice = self.capture_start().await;
        // An interrupted capture is no start, and the command does not run either.
        if self.changes.is_some() && !self.turn.is_cancelled() {
            self.early = Some(EarlyStart { notice });
        }
    }
}
