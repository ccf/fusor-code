//! The permission policy that every tool call passes through.
//!
//! [`evaluate`] decides Allow, Ask or Deny from permission rules in Claude Code format,
//! the permission mode, the Denied class, secret and protected paths, and a parse of Bash
//! commands. With no OS sandbox in M0 this is the main line of defence, so whatever the
//! policy cannot fully understand resolves to Ask or Deny, never Allow.
//!
//! Automatic approval of a Bash command, by the read-only set or by any allow rule, needs
//! every word to be a literal: the command name, arguments, assignment values and redirect
//! targets hold no parameter, command or arithmetic expansion, no backtick, no process
//! substitution, no unquoted glob (`*`, `?`, `[`) and no brace expansion. Its redirects
//! may only go to or from `/dev/null` or between descriptors (`2>&1`). A non-literal word
//! makes the command an Ask that no allow rule or mode approves, so unattended runs deny
//! it. Parameter expansions other than a plain `$NAME` or `${NAME}` (offsets, lengths,
//! defaults, `${!x}`, `@` transforms, subscripts) and `[[ -v` with a non-literal operand
//! cannot be parsed safely and ask likewise. Secret-path and deny-rule checks still run on
//! every word that can be resolved, since they only make a verdict stricter.
//!
//! The Denied class (`git push`, force operations, deploy tools) is found by parsing, so it
//! is a syntactic, best-effort guard. It holds against shell constructs the parser models,
//! but not against inline interpreter code such as `python3 -c '...'`, which no parse of the
//! shell can close. Under `bypassPermissions`, which the user chooses explicitly, such
//! code is approved like any other command.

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
