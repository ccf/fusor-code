//! The permission policy that every tool call passes through.
//!
//! [`evaluate`] decides Allow, Ask or Deny from permission rules in Claude Code format,
//! the permission mode, the Denied class, secret and protected paths, and a parse of Bash
//! commands. With no OS sandbox in M0 this is the main line of defence, so whatever the
//! policy cannot fully understand resolves to Ask or Deny, never Allow.

mod denied;
mod evaluate;
mod paths;
mod readonly;
mod rule;
mod shell;

pub use denied::denied_class;
pub use evaluate::{PermissionMode, Policy, ToolCall, UNATTENDED_PREFIX, evaluate};
pub use paths::is_secret_path;
pub use readonly::is_read_only;
pub use rule::{Rule, RuleError, RuleKind, parse_rule};
pub use shell::{Redirect, SimpleCommand, Unparseable, split_commands};
