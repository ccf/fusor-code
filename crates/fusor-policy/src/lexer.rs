//! Fusor's own lexer for the narrow command grammar that automatic approval accepts.
//!
//! tree-sitter-bash splits words, lines and comments differently from Bash in places, so
//! a split it derives is not trusted to approve anything. A command is approved
//! automatically only if this lexer reads it, and its argv is what the read-only set and
//! allow rules see. The grammar is small enough that Bash reads it the same way:
//!
//! - A word is a run of `[A-Za-z0-9_./@:+,=%-]`, or a whole single-quoted string `'...'`
//!   of printable ASCII with no backslash. Nothing else joins a word, so `--name='x y'`
//!   and `'a'b` are refused.
//! - Words are separated by spaces and tabs.
//! - `&&`, `||`, `;` and `|` separate commands, with or without blanks around them: none
//!   of their characters can be part of a word, so Bash splits there too. Every command
//!   needs a name; only a trailing `;` may end the input.
//! - Redirects are whole tokens: `>`, `2>` or `&>` followed (with or without blanks) by
//!   exactly `/dev/null`; `2>&1`; `>&2`; or `<` followed (with or without blanks) by a
//!   word. A redirect starts where a word could start and ends at a blank, a separator or
//!   the end, so `a2>/dev/null`, `>/dev/nullx` and `>>/dev/null` are refused.
//! - Leading `NAME=word` words are prefix assignments; `NAME+=` is refused.
//! - A reserved word (`if`, `for`, `time`, `coproc` and the rest) as a command name is
//!   refused.
//!
//! Every other byte outside single quotes fails: `\`, `$`, backtick, `"`, `#`, `~`, glob
//! and brace characters, parentheses, `<<`, `&` alone, newlines, control characters and
//! anything outside ASCII.

use crate::shell::{Redirect, SimpleCommand, Unparseable};

/// Bash's reserved words, which change what follows them when they name a command.
const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do",
    "done", "function", "time", "coproc", "in",
];

/// The descriptor duplications, with the redirect each one is.
const DUPS: &[(&str, &str, &str)] = &[("2>&1", ">&", "1"), (">&2", ">&", "2")];

/// The operators that may send output to `/dev/null`, with the redirect each one is.
const TO_NULL: &[(&str, &str)] = &[("2>", ">"), ("&>", "&>"), (">", ">")];

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_./@:+,=%-".contains(&b)
}

fn refuse(reason: impl Into<String>) -> Unparseable {
    Unparseable {
        reason: reason.into(),
    }
}

fn describe(b: u8) -> String {
    if b.is_ascii_graphic() {
        format!("`{}`", b as char)
    } else {
        format!("byte 0x{b:02x}")
    }
}

/// Splits `cmd` into simple commands if it fits the narrow grammar, or says why not.
pub(crate) fn lex(cmd: &str) -> Result<Vec<SimpleCommand>, Unparseable> {
    let b = cmd.as_bytes();
    let n = b.len();
    // After a word or redirect: a blank, a separator character or the end.
    let boundary = |j: usize| j >= n || matches!(b[j], b' ' | b'\t' | b';' | b'|' | b'&');
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut redirects: Vec<Redirect> = Vec::new();
    // The separator that ended the last command, if nothing has followed it yet.
    let mut pending_sep: Option<&str> = None;
    let mut i = 0;
    loop {
        while i < n && matches!(b[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let rest = &cmd[i..];
        if let Some((spelling, op, target)) = DUPS
            .iter()
            .find(|(s, _, _)| rest.starts_with(s) && boundary(i + s.len()))
        {
            redirects.push(Redirect {
                op: (*op).to_owned(),
                target: (*target).to_owned(),
            });
            i += spelling.len();
            pending_sep = None;
            continue;
        }
        if let Some((spelling, op)) = TO_NULL.iter().find(|(s, _)| rest.starts_with(s)) {
            let mut j = i + spelling.len();
            while j < n && matches!(b[j], b' ' | b'\t') {
                j += 1;
            }
            if cmd[j..].starts_with("/dev/null") && boundary(j + "/dev/null".len()) {
                redirects.push(Redirect {
                    op: (*op).to_owned(),
                    target: "/dev/null".to_owned(),
                });
                i = j + "/dev/null".len();
                pending_sep = None;
                continue;
            }
            return Err(refuse(format!(
                "`{spelling}` redirects somewhere other than /dev/null"
            )));
        }
        match b[i] {
            b';' | b'|' | b'&' => {
                let sep = if rest.starts_with("&&") {
                    "&&"
                } else if rest.starts_with("||") {
                    "||"
                } else if b[i] == b';' {
                    ";"
                } else if b[i] == b'|' {
                    "|"
                } else {
                    return Err(refuse("`&` outside `&&` runs a command in the background"));
                };
                i += sep.len();
                if i < n && matches!(b[i], b';' | b'|' | b'&') {
                    return Err(refuse(format!(
                        "`{sep}` followed by {} is not a plain separator",
                        describe(b[i])
                    )));
                }
                end_command(&mut words, &mut redirects, &mut out)?;
                pending_sep = Some(sep);
            }
            b'<' => {
                i += 1;
                if i < n && matches!(b[i], b'<' | b'&' | b'>' | b'(') {
                    return Err(refuse(format!(
                        "`<` followed by {} is outside the narrow grammar",
                        describe(b[i])
                    )));
                }
                while i < n && matches!(b[i], b' ' | b'\t') {
                    i += 1;
                }
                let (target, next) = word(cmd, i, &boundary)?;
                redirects.push(Redirect {
                    op: "<".to_owned(),
                    target,
                });
                i = next;
                pending_sep = None;
            }
            _ => {
                let (w, next) = word(cmd, i, &boundary)?;
                words.push(w);
                i = next;
                pending_sep = None;
            }
        }
    }
    match pending_sep {
        Some(";") | None => {}
        Some(sep) => return Err(refuse(format!("the command ends with `{sep}`"))),
    }
    if !words.is_empty() || !redirects.is_empty() {
        end_command(&mut words, &mut redirects, &mut out)?;
    }
    Ok(out)
}

/// The word starting at `i` and the index after it.
fn word(
    cmd: &str,
    i: usize,
    boundary: &dyn Fn(usize) -> bool,
) -> Result<(String, usize), Unparseable> {
    let b = cmd.as_bytes();
    let n = b.len();
    let (value, end) = if b.get(i) == Some(&b'\'') {
        let close = b[i + 1..]
            .iter()
            .position(|&c| c == b'\'')
            .map(|p| i + 1 + p)
            .ok_or_else(|| refuse("a single-quoted string is not closed"))?;
        if let Some(&c) = b[i + 1..close]
            .iter()
            .find(|&&c| c == b'\\' || !(0x20..=0x7e).contains(&c))
        {
            return Err(refuse(format!(
                "a single-quoted string holds {}",
                describe(c)
            )));
        }
        (cmd[i + 1..close].to_owned(), close + 1)
    } else {
        let end = (i..n).find(|&j| !word_byte(b[j])).unwrap_or(n);
        if end == i {
            return Err(match b.get(i) {
                Some(&c) => refuse(format!("{} is outside the narrow grammar", describe(c))),
                None => refuse("a redirect has no target"),
            });
        }
        (cmd[i..end].to_owned(), end)
    };
    if !boundary(end) {
        return Err(refuse(format!(
            "{} joins a word, which is outside the narrow grammar",
            describe(b[end])
        )));
    }
    Ok((value, end))
}

/// Ends the current command: leading `NAME=word` words become its assignments, and it
/// must have a name that is not a reserved word.
fn end_command(
    words: &mut Vec<String>,
    redirects: &mut Vec<Redirect>,
    out: &mut Vec<SimpleCommand>,
) -> Result<(), Unparseable> {
    let mut c = SimpleCommand {
        redirects: std::mem::take(redirects),
        ..Default::default()
    };
    let mut words = std::mem::take(words).into_iter().peekable();
    while let Some(w) = words.peek() {
        let Some((name, value)) = w.split_once('=') else {
            break;
        };
        let name_ok = |s: &str| {
            s.bytes()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        };
        if name.strip_suffix('+').is_some_and(name_ok) {
            return Err(refuse(format!("`{w}` appends to a variable")));
        }
        if !name_ok(name) {
            break;
        }
        c.assignments.push((name.to_owned(), value.to_owned()));
        words.next();
    }
    c.argv = words.collect();
    match c.argv.first() {
        None => return Err(refuse("a command without a name")),
        Some(name) if RESERVED.contains(&name.as_str()) => {
            return Err(refuse(format!("`{name}` is a reserved word")));
        }
        Some(_) => {}
    }
    out.push(c);
    Ok(())
}
