//! Widening a scope by a person's approval (Ruling S21): which paths a command names
//! outside its scope, by access, at the paths the platform will check.
//!
//! [`widen_operands`] is the whole rule over a command's operands and working directories.
//! [`widen_for`] reads those from a command's text with `fusor_policy::path_operands`
//! (Ruling S42) and applies the rule to them.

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

/// The widening a person's approval of `command`, run from `cwd`, calls for in `scope`
/// (Ruling S21): its path operands and working directories as `fusor_policy::path_operands`
/// reads them, through [`widen_operands`], which holds the whole rule.
///
/// Those operands are a superset of what the command touches: every word the policy checks,
/// an option word among them (`ls -la` lists `<cwd>/-la`), each resolved against every
/// directory the line may run in, `~/x` as both `<cwd>/~/x` and `<home>/x`, and in doubt
/// every operand of a command listed as run. So nothing here trusts the list to be narrow:
/// [`widen_operands`] widens a literal operand only, never a run-time one or a working
/// directory, never what a mask, a fixed deny or a read-only entry covers, a run file
/// only as a read, and never one of the standard device files. A copy's source
/// (`cp`, `install`, `ln`, `rsync`) is listed as a write, as `evaluate` reads it, and is
/// widened as one; no narrower reading of command text is made here.
///
/// The operands' `exec_unresolved` flag is not read: an unknown file the line may run is
/// one no operand names, and widening adds only named paths. A command `path_operands`
/// cannot read (a syntax error, a nested script it cannot judge, more working directories
/// than it follows) widens nothing, so the approved command runs unwidened with Ruling S21's
/// note.
pub fn widen_for(command: &str, cwd: &Path, home: &Path, scope: &ScopePolicy) -> Widen {
    let Ok(read) = fusor_policy::path_operands(command, cwd, home) else {
        return Widen::default();
    };
    let operands: Vec<Operand> = read
        .paths
        .into_iter()
        .map(|o| Operand {
            path: o.path,
            access: match o.access {
                fusor_policy::Access::Read => Access::Read,
                fusor_policy::Access::Write => Access::Write,
                fusor_policy::Access::Exec => Access::Exec,
            },
            literal: o.literal,
        })
        .collect();
    widen_operands(&operands, &read.cwds, cwd, scope)
}

/// The widening a command's operands call for: each literal operand outside `scope`,
/// made absolute against `cwd` and canonicalised (the longest existing ancestor resolved, the
/// rest appended), as a read (`Read`, `Exec`) or a write. `cwds` are the working directories
/// the command may run in; one outside the scope is named, never widened, and an operand that
/// is one of them is not widened either. A standard device
/// file ([`STANDARD_DEVICES`], `/dev/fd/<n>`), which every sandbox already lets a command
/// use, is neither widened nor named.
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
    // The working directories outside the scope, canonical: named below, never widened, not
    // even where the command also names one as an operand (`cd /x` lists `/x` as read), nor
    // by an operand they lie under (`cd /x/y && cd ..` lists `/x` and, read against `/x`,
    // its parent too), since widening that would widen them.
    let outside_cwds: Vec<Option<PathBuf>> = cwds
        .iter()
        .map(|dir| {
            let c = (!has_control(dir))
                .then(|| canonical(&cwd.join(dir)))
                .flatten();
            match c {
                Some(c) if scope.readable(&c) => None,
                c => Some(c.unwrap_or_else(|| dir.clone())),
            }
        })
        .collect();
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
        let joined = cwd.join(&op.path);
        if standard_device(&joined) {
            continue;
        }
        let Some(c) = canonical(&joined) else {
            skip(&op.path, NotWidenedReason::Unresolvable);
            continue;
        };
        if standard_device(&c) || outside_cwds.iter().flatten().any(|d| d.starts_with(&c)) {
            continue;
        }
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
    for (dir, outside) in cwds.iter().zip(&outside_cwds) {
        if outside.is_some() {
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

/// The device files every sandbox lets a command read and write without a widening.
pub const STANDARD_DEVICES: [&str; 8] = [
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/stdin",
    "/dev/stdout",
    "/dev/stderr",
];

/// Whether `p`, read as written (no link followed, `.` and `..` not resolved), is one of
/// [`STANDARD_DEVICES`] or `/dev/fd/<n>`.
fn standard_device(p: &Path) -> bool {
    if STANDARD_DEVICES.iter().any(|d| p == Path::new(d)) {
        return true;
    }
    p.strip_prefix("/dev/fd").is_ok_and(|rest| {
        let n = rest.as_os_str().as_encoded_bytes();
        !n.is_empty() && n.iter().all(u8::is_ascii_digit)
    })
}

/// Whether `p`'s text holds a NUL or any other control character.
fn has_control(p: &Path) -> bool {
    p.as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(u8::is_ascii_control)
        || p.to_string_lossy().chars().any(char::is_control)
}
