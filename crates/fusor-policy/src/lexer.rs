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

use crate::shell::{ListOp, ListPos, Redirect, SimpleCommand, Unparseable};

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
    // The commands a `|` joins: each runs in a child of the shell.
    let mut piped: Vec<usize> = Vec::new();
    // The separator after each command, `;` for the last.
    let mut seps: Vec<&str> = Vec::new();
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
                // The narrow grammar has no expansion and no unquoted glob character.
                literal: true,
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
                    literal: true,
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
                seps.resize(out.len(), ";");
                if let Some(last) = seps.last_mut() {
                    *last = sep;
                }
                if sep == "|" {
                    piped.extend([out.len() - 1, out.len()]);
                }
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
                    literal: true,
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
    seps.resize(out.len(), ";");
    mark_lists(&mut out, &seps);
    // Each command a `|` joins runs in a shell of its own.
    for k in piped {
        if let Some(c) = out.get_mut(k) {
            c.detached = true;
            c.shell = vec![k as u32 + 1];
        }
    }
    Ok(out)
}

/// Each command's place in its and-or list ([`SimpleCommand::lists`]): pipelines joined
/// by `&&` and `||`, up to a `;`. A command is the whole element only outside a pipeline.
fn mark_lists(out: &mut [SimpleCommand], seps: &[&str]) {
    let mut list = 0;
    let mut start = 0;
    while start < out.len() {
        // The commands of one list, and each one's element and the operator before it.
        let mut elems: Vec<(usize, u32, ListOp)> = Vec::new();
        let (mut elem, mut op) = (0, ListOp::Start);
        let mut k = start;
        loop {
            elems.push((k, elem, op));
            let sep = seps.get(k).copied().unwrap_or(";");
            k += 1;
            match sep {
                "|" => {}
                "&&" => (elem, op) = (elem + 1, ListOp::And),
                "||" => (elem, op) = (elem + 1, ListOp::Or),
                _ => break,
            }
            if k >= out.len() {
                break;
            }
        }
        if elem > 0 {
            list += 1;
            let mut last_or = None;
            // How many commands each element (pipeline) holds, counted once.
            let mut sizes = vec![0usize; elem as usize + 1];
            for &(_, e, _) in &elems {
                sizes[e as usize] += 1;
            }
            for &(j, e, o) in &elems {
                if o == ListOp::Or {
                    last_or = Some(e);
                }
                let alone = sizes[e as usize] == 1;
                out[j].lists = vec![ListPos {
                    list,
                    elem: e,
                    op: o,
                    whole: alone,
                    last_or,
                }];
            }
        }
        start = k;
    }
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

#[cfg(test)]
mod tests {
    use super::lex;

    fn argvs(cmd: &str) -> Vec<Vec<String>> {
        lex(cmd)
            .unwrap_or_else(|e| panic!("{cmd:?} should lex: {e}"))
            .into_iter()
            .map(|c| c.argv)
            .collect()
    }

    /// Follow-up L1: the commands a `|` joins run in child shells.
    #[test]
    fn piped_commands_are_detached() {
        let cmds = lex("cd a | true; ls && cat f|wc -l").unwrap();
        let detached: Vec<bool> = cmds.iter().map(|c| c.detached).collect();
        assert_eq!(detached, [true, true, false, true, true]);
    }

    #[test]
    fn accepts_the_narrow_grammar() {
        assert_eq!(argvs("cat src/a.rs"), [vec!["cat", "src/a.rs"]]);
        assert_eq!(
            argvs("ls;cat a&&wc -l||true|tail -n 5"),
            [
                vec!["ls"],
                vec!["cat", "a"],
                vec!["wc", "-l"],
                vec!["true"],
                vec!["tail", "-n", "5"]
            ]
        );
        assert_eq!(argvs("echo 'a b' ''"), [vec!["echo", "a b", ""]]);
        assert_eq!(argvs("ls;"), [vec!["ls"]]);
        assert_eq!(argvs(""), Vec::<Vec<String>>::new());
        let c = &lex("LC_ALL=C cat <src/a.rs 2>/dev/null >&2 2>&1 &> /dev/null").unwrap()[0];
        assert_eq!(c.argv, ["cat"]);
        assert_eq!(c.assignments, [("LC_ALL".to_owned(), "C".to_owned())]);
        let redirects: Vec<(&str, &str)> = c
            .redirects
            .iter()
            .map(|r| (r.op.as_str(), r.target.as_str()))
            .collect();
        assert_eq!(
            redirects,
            [
                ("<", "src/a.rs"),
                (">", "/dev/null"),
                (">&", "2"),
                (">&", "1"),
                ("&>", "/dev/null")
            ]
        );
    }

    #[test]
    fn refuses_everything_else() {
        for cmd in [
            "echo \"a\"",
            "echo $x",
            "echo `x`",
            "echo a\\ b",
            "echo #x",
            "echo ~/x",
            "echo *",
            "echo a?",
            "echo [a]",
            "echo {a,b}",
            "echo (a)",
            "echo !x",
            "echo a\nls",
            "echo a\rls",
            "echo é",
            "echo a &",
            "echo a |& cat",
            "echo a ;; ls",
            "; ls",
            "ls &&",
            "ls |",
            "ls && ; ls",
            "echo a'b'",
            "echo 'a'b",
            "echo --x='a b'",
            "echo 'a\\b'",
            "echo 'a",
            "cat <<EOF",
            "cat <&3",
            "cat <>x",
            "cat <(ls)",
            "cat <",
            "echo >x",
            "echo >>/dev/null",
            "echo 1>/dev/null",
            "echo a2>/dev/null",
            "echo >/dev/nullx",
            "echo >&1",
            "X+=1 ls",
            "X=1",
            ">/dev/null",
            "if true",
            "time ls",
            "coproc ls",
        ] {
            assert!(lex(cmd).is_err(), "{cmd:?} should be refused");
        }
    }

    /// Runs each accepted input through `/bin/bash -c` with every command name an
    /// argv-logging shim, and compares the logged argvs with the lexer's.
    #[test]
    fn bash_reads_accepted_inputs_the_same_way() {
        use std::os::unix::fs::PermissionsExt;
        let bash = std::path::Path::new("/bin/bash");
        if !bash.exists() {
            eprintln!("skipped: /bin/bash is missing");
            return;
        }
        let corpus = [
            "a",
            "a b c",
            "a 'b c' d",
            "a '' b",
            "a ' x  y '",
            "a '$x' '`y`' '\"q\"' '#h' '*' '~/x'",
            "a b;c d",
            "a;b;",
            "a&&b",
            "a && b ; c",
            "a | b",
            "a|b|c",
            "a b=c d",
            "X=1 a b",
            "X=1 Y=2 a",
            "a --opt=x,y:z@w+v%u",
            "a -n 5 ./p/q.r",
            "a 2>/dev/null b",
            "a >/dev/null b",
            "a 2>&1 b",
            "a >&2 b",
            "a &>/dev/null b",
            "a > /dev/null b",
            "a 2> /dev/null b",
            "a <in b",
            "a < in b",
            "a b <in",
            "a 2>/dev/null|b",
            "a 'b'|c",
            "a 2",
            "a 2 3",
            "'a' b",
            "a\tb",
            "a = b",
            "a -- -b",
            "a b=",
            "a =b",
            "a 1,2",
            "a ./x:y",
        ];
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(dir.path().join("in"), "x").unwrap();
        let shim = "#!/bin/bash\nprintf -v line '%s\\037' \"${0##*/}\" \"$@\"\nprintf '%s\\n' \"$line\" >> \"$LOG\"\n";
        for cmd in corpus {
            let cmds = lex(cmd).unwrap_or_else(|e| panic!("{cmd:?} should lex: {e}"));
            for c in &cmds {
                let path = dir.path().join(&c.argv[0]);
                std::fs::write(&path, shim).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::write(&log, "").unwrap();
            let status = std::process::Command::new(bash)
                .arg("-c")
                .arg(cmd)
                .current_dir(dir.path())
                .env_clear()
                .env("PATH", dir.path())
                .env("LOG", &log)
                .status()
                .unwrap();
            assert!(status.success(), "{cmd:?}: {status}");
            let mut got: Vec<String> = std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            let mut want: Vec<String> = cmds
                .iter()
                .map(|c| c.argv.iter().map(|w| format!("{w}\u{1f}")).collect())
                .collect();
            got.sort();
            want.sort();
            assert_eq!(got, want, "{cmd:?}");
        }
    }
}

#[cfg(test)]
mod list_tests {
    use super::lex;

    // PR #55, Greptile: marking list positions is linear in the commands.
    #[test]
    fn long_lists_are_marked_in_one_pass() {
        let cmd = vec!["true"; 20_000].join(" && ");
        let start = std::time::Instant::now();
        let cmds = lex(&cmd).unwrap();
        let took = start.elapsed();
        assert_eq!(cmds.len(), 20_000);
        assert!(cmds.iter().all(|c| c.lists.len() == 1 && c.lists[0].whole));
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }
}
