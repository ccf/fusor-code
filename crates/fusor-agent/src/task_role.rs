//! The instructions and limits of a role for one attempt at a task.

use fusor_config::roles::{Limits, Role};
use fusor_config::{InstructionFile, LoadReason};
use fusor_policy::PermissionMode;
use fusor_protocol::Decision;

#[derive(Clone)]
pub struct TaskRole {
    pub(crate) body: Option<InstructionFile>,
    pub(crate) max_turns: Option<u32>,
    pub(crate) mode: Option<PermissionMode>,
    limits: Limits,
    skills: bool,
}

impl TaskRole {
    /// The caller supplies the body it read from the same file as the header.
    pub fn new(role: &Role, body: String) -> Result<Self, String> {
        let mode = role
            .mode
            .map(|name| PermissionMode::parse(name).ok_or("unknown role permission mode"))
            .transpose()?;
        Ok(Self {
            body: (!body.trim().is_empty()).then(|| InstructionFile {
                path: role.source.clone(),
                scope: role.scope,
                text: body,
                reason: LoadReason::SessionStart,
            }),
            max_turns: role.max_turns,
            mode,
            limits: role.limits.clone(),
            skills: !role.skills.is_empty(),
        })
    }

    pub(crate) fn excludes(&self, tool: &str) -> bool {
        self.limits.disallowed.iter().any(|t| t == tool)
    }

    pub(crate) fn permits(&self, tool: &str) -> bool {
        !self.excludes(tool)
            && (tool == "ReadStored"
                || (tool == "Skill" && self.skills)
                || self
                    .limits
                    .tools
                    .as_ref()
                    .is_none_or(|tools| tools.iter().any(|t| t == tool)))
    }

    pub(crate) fn denied() -> Decision {
        Decision::Deny {
            reason: "the task's role leaves this tool out".into(),
        }
    }
}
