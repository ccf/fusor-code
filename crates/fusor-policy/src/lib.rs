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
//! may only send output to `/dev/null`, read input from a literal path, or duplicate
//! descriptors (`2>&1`); heredocs and herestrings do not qualify. Parameter expansions
//! other than a plain `$NAME` or `${NAME}` (offsets, lengths, defaults, `${!x}`, `@`
//! transforms, subscripts) and `[[ -v` with a non-literal operand cannot be parsed safely.
//! Secret-path and deny-rule checks still run on every word that can be resolved, since
//! they only make a verdict stricter. A backslash-newline not preceded by a blank, and two
//! word parts tree-sitter splits but Bash joins (`'.'\env`), make a command unparseable;
//! ANSI-C strings (`$'\x2eenv'`) are decoded to literal words. Prefix and
//! bare assignments other than locale and display settings (`LC_*`, `LANG`, `TZ`,
//! `NO_COLOR`, `TERM`, `COLUMNS`) remove automatic approval, and so does a `cd` in a loop
//! or function body that is not to a fixed directory in the project.
//!
//! Secret paths are checked as written and with every symlink resolved, `..` targets
//! included; a link loop or unreadable link may hide a secret, so it is a Sticky Ask. A
//! recursive reader (`rg`, `grep -r`, `git diff --no-index`, `find -exec`, `fd -x` and the
//! like) given a directory that holds a secret under home, or a brace or glob operand whose
//! literal directories do, is a Sticky Ask too. `trap` actions are split like `eval`, and a
//! simple `coproc` is stripped as a wrapper.
//!
//! An Ask has one of four strengths, which decide what the mode can do with it:
//!
//! - Plain (nothing approved the command): `bypassPermissions` allows it.
//! - Non-literal (a word known only at run time): no allow rule approves it, but
//!   `bypassPermissions`, the user's explicit choice, allows it.
//! - Protected (a write to a protected path): `bypassPermissions` allows it when someone
//!   is there to see it.
//! - Sticky: no mode allows it. This covers the Denied class, a run-time word in a
//!   Denied-class tool or a run-time command name, shells reading their script from
//!   stdin, network-socket redirects, `GLOBIGNORE`, `BASHOPTS`, `SHELLOPTS`,
//!   glob-changing `shopt` and `set` options, shells started with `-o` or `-O`, namerefs,
//!   traps on DEBUG, RETURN or ERR, recursive reads above a secret, unresolvable links, explicit ask
//!   rules and commands that cannot be parsed.
//!
//! `dontAsk` and unattended runs turn every Ask into Deny.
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
