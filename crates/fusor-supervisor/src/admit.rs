//! Brief admission (Ruling 62): one path for `Delegate start`, `TaskReview rebrief` and
//! `TaskReview split`, so a rebrief cannot carry a command a start would refuse.

use std::fmt;

use fusor_agent::{Answer, ApprovalRequest, Asker};
use fusor_policy::{ToolCall, denied_class, evaluate, split_commands};
use fusor_protocol::Decision;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::plan::StepStatus;
use fusor_protocol::task::{StepId, TaskBrief, TaskId, TaskKind};
use serde_json::json;

use crate::supervisor::Supervisor;

/// The tool error for lead text that quotes an issued nonce (Ruling 78).
pub const QUOTES_A_NONCE: &str = "the text quotes an untrusted-data envelope's id; quote the \
     content without its untrusted-data tags";

/// Why a brief was refused: the message the lead gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Supervisor {
    /// Lead-authored text bound for a sidekick, refused when it quotes a nonce this session
    /// issued (Ruling 78).
    pub(crate) fn check_lead_text(&self, text: &str) -> Result<(), Refusal> {
        match self.nonces.find_issued(text) {
            Some(_) => Err(Refusal(QUOTES_A_NONCE.into())),
            None => Ok(()),
        }
    }

    /// Admits `brief` for `step`, in Ruling 62's order: no quoted nonce (Ruling 78); the base
    /// policy rebuilt if a policy file changed (Ruling 87); the step is Active, not
    /// security-sensitive and not lead-owned; the circuit breaker allows the kind; an Edit
    /// has an acceptance command and a Query none; free disk (Ruling 63); the sidekick
    /// policy builds (a capability rule that does not parse refuses the brief); and
    /// acceptance admission (Ruling 14), which may ask the approver.
    pub async fn admit_brief(&self, step: StepId, brief: &TaskBrief) -> Result<(), Refusal> {
        self.admit_for(step, brief, brief.kind == TaskKind::Edit)
            .await
    }

    pub(crate) async fn admit_for(
        &self,
        step: StepId,
        brief: &TaskBrief,
        private: bool,
    ) -> Result<(), Refusal> {
        let text = serde_json::to_string(brief).unwrap_or_default();
        self.check_lead_text(&text)?;
        // A brief is admitted under the policy files as they are now (Ruling 87).
        self.ensure_policy().await.map_err(Refusal)?;
        let plan = self.plan();
        let Some(s) = plan.step(step) else {
            return Err(Refusal(format!(
                "there is no step {step}; add it with Plan first"
            )));
        };
        if s.status != StepStatus::Active {
            return Err(Refusal(format!("step {step} is not active")));
        }
        if s.security_sensitive {
            return Err(Refusal(format!(
                "step {step} is security-sensitive; do it yourself rather than delegating it"
            )));
        }
        if s.lead_owned {
            return Err(Refusal(format!("step {step} is yours since a takeover")));
        }
        let kind = kind_name(brief.kind);
        let taken = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .takeovers
            .get(kind)
            .copied()
            .unwrap_or(0);
        if taken >= self.limits.circuit_breaker_takeovers {
            return Err(Refusal(format!(
                "delegation of {kind} tasks is stopped: {taken} of them were taken over in this \
                 session"
            )));
        }
        match brief.kind {
            TaskKind::Edit if brief.acceptance.is_empty() => {
                return Err(Refusal(
                    "an edit brief needs at least one acceptance command".into(),
                ));
            }
            TaskKind::Query if !brief.acceptance.is_empty() => {
                return Err(Refusal(
                    "a query brief takes no acceptance commands; its findings are checked \
                     against the evidence instead"
                        .into(),
                ));
            }
            _ => {}
        }
        if !private {
            self.scout_policy(&crate::supervisor::lock(&self.base_policy), brief)
                .map_err(|e| Refusal(format!("the brief's capabilities: {e}")))?;
            return Ok(());
        }
        match self.free_bytes() {
            Ok(free) if free < self.limits.min_free_bytes => {
                self.copy_unavailable("There is too little space for a private copy.");
                return Err(Refusal(format!(
                    "the tasks root's filesystem has {free} bytes free, below the {} a task \
                     needs",
                    self.limits.min_free_bytes
                )));
            }
            Ok(_) => {}
            Err(e) => {
                self.copy_unavailable("A private copy is unavailable here.");
                return Err(Refusal(self.wrapped_error(
                    "Ask a live question or make the edits yourself",
                    &e,
                )));
            }
        }
        let next = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            TaskId(st.next_task)
        };
        self.worker_policy(next, &brief.capabilities)
            .map_err(|e| Refusal(format!("the brief's capabilities: {e}")))?;
        self.admit_acceptance(brief).await
    }

    /// Ruling 14: each acceptance command against the lead's deny rules and the Denied class,
    /// then, unless an allow rule covers it or it appears verbatim in a human message, the
    /// approver once (refused outright when unattended).
    async fn admit_acceptance(&self, brief: &TaskBrief) -> Result<(), Refusal> {
        let base = self
            .base_policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut policy = self.lead_overlay.apply(&base, None);
        let unattended = policy.unattended;
        // Judged as if attended, so an Ask stays an Ask and only a real Deny refuses.
        policy.unattended = false;
        let cwd = self.paths.project_root.clone();
        let mut asked: Vec<&str> = Vec::new();
        for a in &brief.acceptance {
            let c = a.command.as_str();
            let cmds = split_commands(c).map_err(|_| {
                Refusal(format!(
                    "acceptance command `{c}` cannot be parsed, so whether it is in the denied \
                     class cannot be checked"
                ))
            })?;
            if let Some(class) = cmds.iter().find_map(denied_class) {
                return Err(Refusal(format!(
                    "acceptance command `{c}` is in the denied class ({class}); it is never run"
                )));
            }
            let input = json!({ "command": c });
            let call = ToolCall {
                tool: "Bash",
                input: &input,
                cwd: &cwd,
            };
            let decision = evaluate(&policy, &call);
            let (reason, class) = match decision {
                Decision::Allow => continue,
                Decision::Deny { reason } => {
                    return Err(Refusal(format!(
                        "acceptance command `{c}` is denied: {reason}"
                    )));
                }
                Decision::Ask { reason, class } => (reason, class),
            };
            let typed = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .human
                .iter()
                .any(|h| typed(h, c));
            if typed || asked.contains(&c) {
                continue;
            }
            if unattended {
                return Err(Refusal(format!(
                    "acceptance command `{c}` needs approval and nobody can give it in this \
                     run; an allow rule for it admits it"
                )));
            }
            // The lead waits on this answer, so its takeover clocks stop meanwhile.
            let pending = self.lead_ask_pending();
            let answered = self
                .approver
                .ask(ApprovalRequest {
                    details: fusor_agent::ApprovalDetails::acceptance(&policy, &call, &reason),
                    tool: "Bash".into(),
                    input,
                    cwd: cwd.clone(),
                    reason: format!("acceptance command for a delegated task: {reason}"),
                    asker: Asker::Lead,
                    class,
                })
                .await;
            drop(pending);
            let _ = self.journal_approval(c, &answered);
            match answered.answer {
                Answer::Yes | Answer::YesRule { .. } => asked.push(c),
                Answer::No { comment } => {
                    return Err(Refusal(format!(
                        "acceptance command `{c}` was not approved{}",
                        comment.map(|c| format!(": {c}")).unwrap_or_default()
                    )));
                }
            }
        }
        Ok(())
    }

    fn journal_approval(&self, command: &str, a: &fusor_agent::Answered) -> Result<(), ()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.append(
            &mut st,
            &JournalEntry::Approval {
                task: None,
                command: command.to_owned(),
                answer: a.record(),
                exec_key: None,
            },
        )
        .map_err(|_| ())
    }
}

/// Whether `command` appears verbatim, as a whole command, in human message `text`: as a
/// whole line (after a leading `$ ` prompt) or as a whole backtick-quoted span, each trimmed
/// (review m2). A command that is only part of a line or span, such as `rm -rf /` in
/// `rm -rf /tmp/x`, does not count.
pub(crate) fn typed(text: &str, command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let line = text.lines().any(|l| {
        let l = l.trim();
        l == command || l.strip_prefix("$ ").is_some_and(|r| r.trim() == command)
    });
    let span = text
        .split('`')
        .skip(1)
        .step_by(2)
        .any(|s| s.trim() == command);
    line || span
}

/// A task kind's name, as the circuit breaker counts it (Ruling 62).
pub(crate) fn kind_name(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Edit => "edit",
        TaskKind::Query => "query",
    }
}

#[cfg(test)]
mod tests {
    use super::typed;

    #[test]
    fn typed_matches_whole_commands_only() {
        assert!(typed("please run\nsh check.sh\nthanks", "sh check.sh"));
        assert!(typed("$ sh check.sh", "sh check.sh"));
        assert!(typed("use `sh check.sh` as the gate", "sh check.sh"));
        assert!(!typed("run sh check.sh now", "sh check.sh"));
        assert!(!typed("`sh check.sh --all`", "sh check.sh"));
        assert!(!typed("rm -rf /tmp/x", "rm -rf /"));
        assert!(!typed("anything", ""));
    }
}
