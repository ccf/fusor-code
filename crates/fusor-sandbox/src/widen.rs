//! Widening a scope by a person's approval (Ruling S21): which paths a command names
//! outside its scope, by access, at the paths the platform will check.
//!
//! [`widen_operands`] is the whole rule over a command's operands and working directories.
//! `widen_for(command, cwd, home, scope)` reads those with `fusor_policy::path_operands`,
//! which Task 14 adds; until it lands, callers have no command-string entry point here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::{ScopePolicy, canonical};

/// What an approved command would widen its scope by, and what it names that is not
/// widened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Widen {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub not_widened: Vec<NotWidened>,
}

/// An operand or working directory left out of a widening, for the command's trusted note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotWidened {
    /// The operand as the command names it, or the working directory.
    pub operand: String,
    pub reason: NotWidenedReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotWidenedReason {
    /// Known only at run time (`$X`).
    RunTime,
    /// A working directory outside the scope (`cd /x && make`).
    OutsideCwd,
    /// A NUL or another control character in the path.
    ControlCharacter,
    /// An entry on the way exists but cannot be resolved (a dangling link, a loop).
    Unresolvable,
    /// A mask, a fixed deny or a read-only entry covers it; widening never lifts those.
    Protected,
}

/// How a command reaches a path operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    /// Run as a program; widened as a read.
    Exec,
}

/// One path operand of a command, as `fusor_policy::path_operands` (Task 14) reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    pub path: PathBuf,
    pub access: Access,
    /// False for a word known only at run time.
    pub literal: bool,
}

/// The widening a command's operands call for: each literal operand outside `scope`,
/// made absolute against `cwd` and canonicalised (the longest existing ancestor resolved, the
/// rest appended), as a read (`Read`, `Exec`) or a write. `cwds` are the working directories
/// the command may run in; one outside the scope is named, never widened.
pub fn widen_operands(
    operands: &[Operand],
    cwds: &[PathBuf],
    cwd: &Path,
    scope: &ScopePolicy,
) -> Widen {
    let mut not_widened = Vec::new();
    let mut skip = |operand: &Path, reason| {
        not_widened.push(NotWidened {
            operand: operand.to_string_lossy().into_owned(),
            reason,
        })
    };
    let mut read = Vec::new();
    let mut write = Vec::new();
    for op in operands {
        if !op.literal {
            skip(&op.path, NotWidenedReason::RunTime);
            continue;
        }
        if has_control(&op.path) {
            skip(&op.path, NotWidenedReason::ControlCharacter);
            continue;
        }
        let Some(c) = canonical(&cwd.join(&op.path)) else {
            skip(&op.path, NotWidenedReason::Unresolvable);
            continue;
        };
        let (inside, protected, list) = match op.access {
            Access::Read | Access::Exec => {
                (scope.readable(&c), scope.read_protected(&c), &mut read)
            }
            Access::Write => (scope.writable(&c), scope.write_protected(&c), &mut write),
        };
        if inside {
            continue;
        }
        if protected {
            skip(&op.path, NotWidenedReason::Protected);
        } else {
            list.push(c);
        }
    }
    for dir in cwds {
        let inside =
            !has_control(dir) && canonical(&cwd.join(dir)).is_some_and(|c| scope.readable(&c));
        if !inside {
            skip(dir, NotWidenedReason::OutsideCwd);
        }
    }
    for list in [&mut read, &mut write] {
        let mut seen = BTreeSet::new();
        list.retain(|p| seen.insert(p.clone()));
    }
    Widen {
        read,
        write,
        not_widened,
    }
}

/// Whether `p`'s text holds a NUL or any other control character.
fn has_control(p: &Path) -> bool {
    p.as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(u8::is_ascii_control)
        || p.to_string_lossy().chars().any(char::is_control)
}
