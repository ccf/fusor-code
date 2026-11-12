//! Program text handed to an interpreter on the command line: a sed script, an awk program
//! and inline code for perl, python, node, ruby, php and lua.
//!
//! Program text is not a path, so the path checks skip it. It is judged instead by whether
//! it provably cannot write a file or run a command: sed by an allowlist of its commands,
//! awk by the absence of output redirection, pipes, `system` and `getline`. Inline code for
//! a general-purpose interpreter can do anything, so it never passes.

use crate::shell::basename;

/// What a command's program text is, and where it sits in its arguments.
pub(crate) struct Program {
    /// Indexes into the arguments (after the command name) of the words that are program
    /// text, never paths.
    pub words: Vec<usize>,
    /// Why the program may write or run something, or `None` when it provably cannot.
    pub hazard: Option<String>,
}

/// The program text of `name args`, or `None` for a command that takes none.
pub(crate) fn program(name: &str, args: &[String]) -> Option<Program> {
    let name = basename(name);
    match name.as_str() {
        "sed" | "gsed" => Some(sed(args)),
        "awk" | "gawk" | "mawk" | "nawk" => Some(awk(args)),
        n if inline_flags(n).is_some() => inline(n, args),
        _ => None,
    }
}

/// The flags that introduce inline code for a general-purpose interpreter.
fn inline_flags(name: &str) -> Option<&'static [char]> {
    let starts = |p: &str| {
        name == p
            || name
                .strip_prefix(p)
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit() || c == '.'))
    };
    if starts("python") {
        Some(&['c'])
    } else if starts("perl") {
        Some(&['e', 'E'])
    } else if starts("ruby") || starts("lua") {
        Some(&['e'])
    } else if name == "node" || name == "nodejs" {
        Some(&['e', 'p'])
    } else if starts("php") {
        Some(&['r'])
    } else {
        None
    }
}

/// Inline code: the value of a code flag, in a short cluster (`-ne CODE`, `-eCODE`) or as
/// `--eval`/`--print`. Always a hazard.
fn inline(name: &str, args: &[String]) -> Option<Program> {
    let flags = inline_flags(name)?;
    let mut words = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" || !a.starts_with('-') {
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            if ["eval", "print"].contains(&long) {
                words.push(i + 1);
                i += 1;
            } else if ["eval=", "print="].iter().any(|f| long.starts_with(f)) {
                words.push(i);
            }
        } else if let Some(pos) = a[1..].find(|c: char| flags.contains(&c)) {
            // The code is the rest of the cluster, or the next word.
            if 1 + pos + 1 < a.len() {
                words.push(i);
            } else {
                words.push(i + 1);
                i += 1;
            }
        }
        i += 1;
    }
    (!words.is_empty()).then(|| Program {
        words,
        hazard: Some(format!(
            "{name} runs inline code, which may write or run anything"
        )),
    })
}

/// A sed command line: scripts from `-e`/`--expression` (attached or next), `-f` script
/// files (a hazard: unreadable here), and otherwise the first operand.
fn sed(args: &[String]) -> Program {
    let mut words = Vec::new();
    let mut scripts: Vec<&str> = Vec::new();
    let mut hazard = None;
    let mut from_flag = false;
    let mut first_operand = None;
    let mut i = 0;
    let mut after_dashes = false;
    while let Some(a) = args.get(i) {
        if after_dashes || a == "-" || !a.starts_with('-') {
            if first_operand.is_none() {
                first_operand = Some(i);
            }
        } else if a == "--" {
            after_dashes = true;
        } else if let Some(long) = a.strip_prefix("--") {
            let (flag, value) = match long.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (long, None),
            };
            let is = |full: &str| flag.len() >= 2 && full.starts_with(flag);
            if is("expression") {
                from_flag = true;
                match value {
                    Some(v) => {
                        words.push(i);
                        scripts.push(v);
                    }
                    None => {
                        words.push(i + 1);
                        scripts.extend(args.get(i + 1).map(String::as_str));
                        i += 1;
                    }
                }
            } else if is("file") {
                from_flag = true;
                hazard = Some("sed reads its script from a file, which cannot be checked".into());
                if value.is_none() {
                    words.push(i + 1);
                    i += 1;
                } else {
                    words.push(i);
                }
            } else if is("line-length") && value.is_none() {
                i += 1;
            }
        } else {
            for (k, c) in a[1..].char_indices() {
                let rest = &a[1 + k + c.len_utf8()..];
                match c {
                    'e' | 'f' => {
                        from_flag = true;
                        if c == 'f' {
                            hazard = Some(
                                "sed reads its script from a file, which cannot be checked".into(),
                            );
                        }
                        if rest.is_empty() {
                            words.push(i + 1);
                            if c == 'e' {
                                scripts.extend(args.get(i + 1).map(String::as_str));
                            }
                            i += 1;
                        } else {
                            words.push(i);
                            if c == 'e' {
                                scripts.push(rest);
                            }
                        }
                        break;
                    }
                    // `-i[SUFFIX]` takes the rest of the cluster.
                    'i' => break,
                    'l' => {
                        if rest.is_empty() {
                            i += 1;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }
    if !from_flag && let Some(f) = first_operand {
        words.push(f);
        scripts.push(&args[f]);
    }
    if hazard.is_none() {
        hazard = scripts
            .iter()
            .find(|s| !sed_script_safe(s))
            .map(|s| format!("the sed script {s:?} may write a file or run a command"));
    }
    Program { words, hazard }
}

/// Whether a sed script uses only addresses and the commands `s` (flags g, i, I, p, m, M
/// and digits), `y`, `p`, `d`, `q`, `Q`, `=`, `n`, `N`, `{`, `}` and `!`, separated by `;`
/// or newlines.
pub(crate) fn sed_script_safe(script: &str) -> bool {
    let b: Vec<char> = script.chars().collect();
    let mut i = 0;
    let blank = |c: char| c == ' ' || c == '\t';
    // A regex delimited by `d`, with `\` escaping; returns the index after the closing `d`.
    let regex = |mut i: usize, d: char| -> Option<usize> {
        while i < b.len() {
            match b[i] {
                '\\' => i += 2,
                '\n' => return None,
                c if c == d => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    };
    let address = |mut i: usize| -> Option<usize> {
        match b.get(i)? {
            c if c.is_ascii_digit() => {
                while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
                if b.get(i) == Some(&'~') {
                    i += 1;
                    while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                        i += 1;
                    }
                }
            }
            '$' => i += 1,
            '/' => i = regex(i + 1, '/')?,
            '\\' => {
                let d = *b.get(i + 1)?;
                if d == '\n' || d == '\\' {
                    return None;
                }
                i = regex(i + 2, d)?;
            }
            _ => return Some(i),
        }
        while matches!(b.get(i), Some('I' | 'M')) {
            i += 1;
        }
        Some(i)
    };
    loop {
        while b
            .get(i)
            .is_some_and(|c| blank(*c) || *c == ';' || *c == '\n')
        {
            i += 1;
        }
        let Some(&c) = b.get(i) else { return true };
        if c == '}' {
            i += 1;
            continue;
        }
        // Addresses: `a`, `a,b`, `a,+N`, `a,~N`.
        let Some(next) = address(i) else { return false };
        i = next;
        if b.get(i) == Some(&',') {
            i += 1;
            if matches!(b.get(i), Some('+' | '~')) {
                i += 1;
                while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
            } else {
                let Some(next) = address(i) else { return false };
                i = next;
            }
        }
        while b.get(i).is_some_and(|c| blank(*c) || *c == '!') {
            i += 1;
        }
        let Some(&cmd) = b.get(i) else { return false };
        i += 1;
        match cmd {
            // A block's first command follows at once.
            '{' => continue,
            'p' | 'd' | '=' | 'n' | 'N' => {}
            'q' | 'Q' => {
                while b.get(i).is_some_and(|c| blank(*c) || c.is_ascii_digit()) {
                    i += 1;
                }
            }
            's' | 'y' => {
                let Some(&d) = b.get(i) else { return false };
                if d == '\\' || d == '\n' {
                    return false;
                }
                let Some(mid) = regex(i + 1, d) else {
                    return false;
                };
                let Some(end) = regex(mid, d) else {
                    return false;
                };
                i = end;
                if cmd == 's' {
                    while b.get(i).is_some_and(|c| {
                        matches!(c, 'g' | 'i' | 'I' | 'p' | 'm' | 'M') || c.is_ascii_digit()
                    }) {
                        i += 1;
                    }
                }
            }
            _ => return false,
        }
        while b.get(i).is_some_and(|c| blank(*c)) {
            i += 1;
        }
        match b.get(i) {
            None => return true,
            Some(';' | '\n' | '}') => {}
            Some(_) => return false,
        }
    }
}

/// An awk command line: the program is `-f` files (a hazard) or the first operand; `-F`
/// and `-v` take a value.
fn awk(args: &[String]) -> Program {
    let mut words = Vec::new();
    let mut hazard = None;
    let mut from_file = false;
    let mut i = 0;
    let mut program = None;
    while let Some(a) = args.get(i) {
        if a == "--" {
            program = args.get(i + 1).map(|_| i + 1);
            break;
        }
        if a == "-" || !a.starts_with('-') {
            program = Some(i);
            break;
        }
        let flag = a.chars().nth(1);
        let attached = a.len() > 2;
        match flag {
            Some('f') => {
                from_file = true;
                hazard = Some("awk reads its program from a file, which cannot be checked".into());
                if !attached {
                    i += 1;
                }
            }
            Some('F' | 'v') if !attached => i += 1,
            _ => {}
        }
        i += 1;
    }
    if !from_file && let Some(p) = program {
        words.push(p);
        if !awk_program_safe(&args[p]) {
            hazard = Some(format!(
                "the awk program {:?} may write a file or run a command",
                args[p]
            ));
        }
    }
    Program { words, hazard }
}

/// Whether an awk program has no `system`, no `getline`, no `|` and no `>` after a
/// `print` or `printf`.
pub(crate) fn awk_program_safe(program: &str) -> bool {
    if program.contains("system") || program.contains("getline") || program.contains('|') {
        return false;
    }
    match program.find("print") {
        Some(at) => !program[at..].contains('>'),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sed_allowlist() {
        for ok in [
            "5p",
            "s/a/b/g",
            "/x/,/y/p",
            "$!N;s/a/b/2p",
            "y/ab/cd/",
            "1~2{p;n}",
            "3q",
            "s|/a|/b|gI",
            "/x/I,+3d",
            "\\,x,p",
            "s/a\\/b/c/",
        ] {
            assert!(sed_script_safe(ok), "{ok}");
        }
        for bad in [
            "w x",
            "s/a/b/w x",
            "s/a/b/e",
            "e ls",
            "r f",
            "R f",
            "W f",
            ":a;ba",
            "a text",
            "i\\",
            "c x",
            "l",
            "s/a/b",
            "1d;w x",
            "s/a/b/;e",
        ] {
            assert!(!sed_script_safe(bad), "{bad}");
        }
    }

    #[test]
    fn inline_code_positions() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(program("python3", &args(&["-c", "x"])).unwrap().words, [1]);
        assert_eq!(
            program("perl", &args(&["-ne", "x", "f"])).unwrap().words,
            [1]
        );
        assert_eq!(program("perl", &args(&["-eprint"])).unwrap().words, [0]);
        assert!(program("python3", &args(&["script.py"])).is_none());
        assert!(program("pythonista", &args(&["-c", "x"])).is_none());
    }
}
