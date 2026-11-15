//! Program text and programs handed to an interpreter on the command line: a sed script,
//! an awk program, and the program of perl, python, node, ruby, php, lua, expect, the
//! shells and the other interpreters in [`interpreter`].
//!
//! Program text is not a path, so the path checks skip it. It is judged instead by whether
//! it provably cannot write a file or run a command: sed by an allowlist of its commands,
//! awk by the absence of output redirection, pipes, `system`, `getline` and extensions.
//! An interpreter passes only when its program is a literal file operand, with only
//! allowlisted options before it; the caller checks the file lies in `work/`. Programs run
//! from files can do anything the user can; confining them is the sandbox's job.

use crate::shell::{SHELLS, basename, basename_narrow, has_expansion, is_dynamic};

/// What a command's program is, and where it sits in its arguments.
#[derive(Debug, Default)]
pub(crate) struct Program {
    /// Indexes into the arguments (after the command name) of the words that are program
    /// text, never paths.
    pub words: Vec<usize>,
    /// Why the program may write or run something, or `None` when it provably cannot, or
    /// when it is a file operand the caller must check.
    pub hazard: Option<String>,
    /// The program file operand, which must lie in `work/`.
    pub script: Option<String>,
    /// A sed operand that BSD's reading of a bare `-i` would run as a script but that sed
    /// would refuse to compile: harmless only if it is an existing file in the task
    /// directory, which the caller checks.
    pub bsd_file: Option<String>,
}

/// The program of `name args`, or `None` for a command that takes none. `name` must be
/// the exact bare word (no path, no folding), since the program's words skip the path
/// checks (review P1).
pub(crate) fn program(name: &str, args: &[String]) -> Option<Program> {
    program_as(name.to_owned(), args, 0)
}

/// The program of `name args` under each name it may be: the exact word, its lowercased
/// basename ([`basename_narrow`]) and its folded one ([`basename`]). The checks that ask
/// about a program's hazard or its file apply under any.
pub(crate) fn programs(name: &str, args: &[String]) -> Vec<Program> {
    programs_at(name, args, 0)
        .into_iter()
        .map(|(_, p)| p)
        .collect()
}

/// How many runners (`uv run`, `poetry run`, `uvx`, ...) may nest before what they run is
/// taken as a hazard. Each layer judges its command under up to three names, so the
/// bound also bounds the work (PR #50 review, Greptile round 2).
const MAX_RUNNER_DEPTH: usize = 4;

/// [`programs`] inside `depth` runners, with the name each was read under, each name read
/// once.
fn programs_at(name: &str, args: &[String], depth: usize) -> Vec<(String, Program)> {
    let mut names = vec![name.to_owned(), basename_narrow(name), basename(name)];
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|n| program_as(n.clone(), args, depth).map(|p| (n, p)))
        .collect()
}

/// Why the program of `name args` may write or run something, under either name.
pub(crate) fn hazard(name: &str, args: &[String]) -> Option<String> {
    programs(name, args).into_iter().find_map(|p| p.hazard)
}

/// Why `expect args` may run a program this policy cannot read: inline `-c` code, a
/// script on standard input or known only at run time, or any option (Ruling S33).
/// expect spawns programs and types into them, so for the lead too this is a Sticky Ask,
/// not only a form a prefix rule cannot approve. Under any name `name` may be.
pub(crate) fn expect_hazard(name: &str, args: &[String]) -> Option<String> {
    let names = [name.to_owned(), basename_narrow(name), basename(name)];
    names
        .iter()
        .find(|n| is_expect(n))
        .and_then(|n| interpreter(n, args))
        .and_then(|p| p.hazard)
}

fn program_as(name: String, args: &[String], depth: usize) -> Option<Program> {
    match name.as_str() {
        "sed" | "gsed" => Some(sed(args)),
        "awk" | "gawk" | "mawk" | "nawk" => Some(awk(args)),
        "uv" | "poetry" | "pipx" | "hatch" => runner_subcommand(&name, args, depth),
        "uvx" => runner(&name, args, 1, depth),
        n => interpreter(n, args),
    }
}

/// `uv`, `poetry`, `pipx` and `hatch`: an option before the subcommand may take a value
/// or change what runs, so it is a hazard. `run`, `exec` and `uv tool run` run a program,
/// judged as its own command; any other subcommand (`uv sync`, `poetry install`) is an
/// ordinary command.
fn runner_subcommand(name: &str, args: &[String], depth: usize) -> Option<Program> {
    let first = args.first()?;
    if first.starts_with('-') {
        return Some(Program {
            hazard: Some(format!(
                "{name} takes {first} before its subcommand, so what it runs cannot be told"
            )),
            ..Program::default()
        });
    }
    match (first.as_str(), args.get(1).map(String::as_str)) {
        ("tool", Some("run")) if name == "uv" => runner(name, &args[2..], 3, depth),
        ("run" | "exec", _) => runner(name, &args[1..], 2, depth),
        _ => None,
    }
}

/// A runner's command, `rest`, judged as its own command; `skip` is how many of the
/// runner's arguments come before it, plus the command itself. An option before the
/// command (`--with PKG`, `--spec PKG`) may take a value, so where the command starts
/// cannot be told: a hazard.
fn runner(name: &str, rest: &[String], skip: usize, depth: usize) -> Option<Program> {
    let (cmd, args) = rest.split_first()?;
    if depth >= MAX_RUNNER_DEPTH {
        return Some(Program {
            hazard: Some(format!(
                "{name} runs runners nested more than {MAX_RUNNER_DEPTH} deep, which are not followed"
            )),
            ..Program::default()
        });
    }
    if cmd.starts_with('-') {
        return Some(Program {
            hazard: Some(format!(
                "{name} run takes {cmd} before its command, so the command cannot be found"
            )),
            ..Program::default()
        });
    }
    // The command's words skip the path checks only for its exact bare name; its hazard,
    // program file and BSD sed file are detection, under any name it may be (PR #50
    // review, G1).
    // Each name is judged once, the exact one among them.
    let mut broad = programs_at(cmd, args, depth + 1);
    let exact = broad
        .iter()
        .position(|(n, _)| n == cmd)
        .map(|i| broad.remove(i).1);
    let broad: Vec<Program> = broad.into_iter().map(|(_, p)| p).collect();
    let mut prog = match exact {
        Some(p) => p,
        None if !broad.is_empty() => Program::default(),
        None => return None,
    };
    prog.hazard = prog
        .hazard
        .take()
        .or_else(|| broad.iter().find_map(|p| p.hazard.clone()));
    prog.script = prog
        .script
        .take()
        .or_else(|| broad.iter().find_map(|p| p.script.clone()));
    prog.bsd_file = prog
        .bsd_file
        .take()
        .or_else(|| broad.iter().find_map(|p| p.bsd_file.clone()));
    // Indexes are into the runner's arguments: the subcommand and the command come first.
    for w in &mut prog.words {
        *w += skip;
    }
    Some(prog)
}

/// Python modules that run code given on the command line or read it interactively.
const PYTHON_CODE_MODULES: &[&str] = &["timeit", "code", "pdb", "cProfile", "profile", "asyncio"];

/// The interpreter families, by how their options are judged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Python,
    Node,
    PerlRuby,
    /// `deno run FILE` and `bun run FILE`.
    RunFile,
    /// No options at all: php, lua, Rscript, tclsh, expect (Ruling S33), osascript, pypy,
    /// ipython and the shells.
    Bare,
}

/// Whether `name` is `program` or `program` with a version (`python3.12`, `expect5.45`).
fn is_versioned(name: &str, program: &str) -> bool {
    name.strip_prefix(program)
        .is_some_and(|r| r.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Whether `name` is expect or expectk, versioned or not.
fn is_expect(name: &str) -> bool {
    is_versioned(name, "expect") || is_versioned(name, "expectk")
}

fn family(name: &str) -> Option<Family> {
    let versioned = |p: &str| is_versioned(name, p);
    if versioned("python") {
        Some(Family::Python)
    } else if matches!(name, "node" | "nodejs") {
        Some(Family::Node)
    } else if versioned("perl") || versioned("ruby") {
        Some(Family::PerlRuby)
    } else if matches!(name, "deno" | "bun") {
        Some(Family::RunFile)
    } else if versioned("php")
        || name.starts_with("pypy")
        || name == "ipython"
        || name.starts_with("lua")
        || versioned("tclsh")
        || is_expect(name)
        || matches!(name, "Rscript" | "osascript" | "fish")
        || SHELLS.contains(&name)
    {
        Some(Family::Bare)
    } else {
        None
    }
}

/// An interpreter's program must be a literal file operand after allowlisted options
/// only (python `-u -B -O -OO -E -s -I -q`, `-W V`, `-X V` and `-m MODULE`; node
/// `--enable-source-maps`, `--no-warnings`, `--test`; perl and ruby `-w -W -c` and
/// `-I DIR`; `deno run` and `bun run`; nothing for the rest). No operand, `-`, or a word
/// known only at run time means the program comes from standard input, a here-string or
/// the command line: a hazard.
fn interpreter(name: &str, args: &[String]) -> Option<Program> {
    let family = family(name)?;
    let mut prog = Program::default();
    let hazard = |why: String| Program {
        hazard: Some(format!("{name} {why}")),
        ..Program::default()
    };
    let mut i = 0;
    if family == Family::RunFile {
        if args.first().map(String::as_str) != Some("run") {
            return Some(hazard("runs only `run FILE` without a prompt".into()));
        }
        i = 1;
    }
    while let Some(a) = args.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if a == "-" || !a.starts_with('-') {
            break;
        }
        let ok = match family {
            Family::Python => {
                if a == "-m" || (a.starts_with("-m") && !a.starts_with("--")) {
                    let module = if a == "-m" {
                        args.get(i + 1).map(String::as_str).unwrap_or("")
                    } else {
                        &a[2..]
                    };
                    if PYTHON_CODE_MODULES.contains(&module) {
                        return Some(hazard(format!(
                            "runs the module {module}, which runs code given on the command line"
                        )));
                    }
                    // A module: the rest of the words are its arguments.
                    return Some(prog);
                }
                if matches!(a.as_str(), "-W" | "-X") {
                    i += 1;
                    true
                } else {
                    a.starts_with("-W")
                        || a.starts_with("-X")
                        || (!a.starts_with("--") && a[1..].chars().all(|c| "uBOEsIq".contains(c)))
                }
            }
            Family::Node => matches!(
                a.as_str(),
                "--enable-source-maps" | "--no-warnings" | "--test"
            ),
            Family::PerlRuby => {
                // `-I DIR`: the caller's containment check keeps DIR in the task.
                if a == "-I" {
                    i += 1;
                    true
                } else if a.starts_with("-I") {
                    true
                } else {
                    !a.starts_with("--") && a[1..].chars().all(|c| "wWc".contains(c))
                }
            }
            Family::RunFile | Family::Bare => false,
        };
        if !ok {
            return Some(hazard(format!(
                "takes {a}, an option that may run code given on the command line"
            )));
        }
        i += 1;
    }
    match args.get(i) {
        None => Some(hazard(
            "reads its program from standard input, which cannot be checked".into(),
        )),
        Some(a) if a == "-" => Some(hazard(
            "reads its program from standard input, which cannot be checked".into(),
        )),
        Some(a) if is_dynamic(a) || has_expansion(a) => Some(hazard(format!(
            "runs {a}, a program known only at run time"
        ))),
        Some(a) => {
            prog.script = Some(a.clone());
            Some(prog)
        }
    }
}

/// A sed command line: scripts from `-e`/`--expression` (attached or next), `-f` script
/// files (a hazard: unreadable here), and otherwise the first operand. After a bare `-i`
/// or `-I`, BSD sed takes the next word as the backup suffix and the operand after it as
/// the script, while GNU sed takes the next operand as the script; both readings are
/// judged.
fn sed(args: &[String]) -> Program {
    let mut words = Vec::new();
    let mut scripts: Vec<&str> = Vec::new();
    let mut hazard = None;
    let mut from_flag = false;
    let mut operands: Vec<usize> = Vec::new();
    let mut bsd_suffix: Option<usize> = None;
    let mut i = 0;
    let mut after_dashes = false;
    let file_hazard = || Some("sed reads its script from a file, which cannot be checked".into());
    while let Some(a) = args.get(i) {
        if after_dashes || a == "-" || !a.starts_with('-') {
            operands.push(i);
        } else if a == "--" {
            after_dashes = true;
        } else if let Some(long) = a.strip_prefix("--") {
            let (flag, value) = match long.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (long, None),
            };
            // Any non-empty prefix: `--e=` is `--expression=`.
            let is = |full: &str| !flag.is_empty() && full.starts_with(flag);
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
                hazard = file_hazard();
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
                            hazard = file_hazard();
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
                    // `-i[SUFFIX]` and BSD `-I[SUFFIX]` take the rest of the cluster.
                    'i' | 'I' => {
                        if rest.is_empty() && args.get(i + 1).is_some() {
                            bsd_suffix = Some(i + 1);
                        }
                        break;
                    }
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
    // The BSD reading's script: the first operand once the suffix word is taken out. It
    // is a file operand in the GNU reading, so it stays a path too.
    let mut bsd_script = None;
    if let Some(suffix) = bsd_suffix {
        words.push(suffix);
        if !from_flag {
            bsd_script = operands
                .iter()
                .find(|&&o| o > suffix)
                .map(|&o| args[o].as_str());
        }
    }
    if !from_flag && let Some(&f) = operands.first() {
        words.push(f);
        scripts.push(&args[f]);
    }
    let mut bsd_file = None;
    if hazard.is_none() {
        hazard = scripts
            .iter()
            .find(|s| sed_verdict(s) != SedVerdict::Safe)
            .or(bsd_script
                .as_ref()
                .filter(|s| sed_verdict(s) == SedVerdict::Hazard))
            .map(|s| format!("the sed script {s:?} may write a file or run a command"));
        bsd_file = bsd_script
            .filter(|s| sed_verdict(s) == SedVerdict::Invalid)
            .map(str::to_owned);
    }
    Program {
        words,
        hazard,
        bsd_file,
        ..Program::default()
    }
}

/// What a sed script does when sed runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SedVerdict {
    /// Only allowlisted commands.
    Safe,
    /// A real command outside the allowlist, or the `w` or `e` flag of `s`.
    Hazard,
    /// Not a script sed compiles, so sed runs none of it.
    Invalid,
}

/// Every sed command letter (GNU and BSD).
const SED_COMMANDS: &str = "aAbcdDeFgGhHilLnNpPqQrRstTvwWxyz#:={}";

fn sed_verdict(script: &str) -> SedVerdict {
    let b: Vec<char> = script.chars().collect();
    let mut i = 0;
    let blank = |c: char| c == ' ' || c == '\t';
    // A bracket expression starting at `[` (index `i`): `[^...]`, a leading `]` taken
    // literally, and `[:class:]`, `[=x=]` and `[.x.]` inside. Returns the index after the
    // closing `]`. The delimiter and `\` are literal inside.
    let bracket = |i: usize| -> Option<usize> {
        let mut j = i + 1;
        if b.get(j) == Some(&'^') {
            j += 1;
        }
        if b.get(j) == Some(&']') {
            j += 1;
        }
        loop {
            match *b.get(j)? {
                '[' if matches!(b.get(j + 1), Some(':' | '=' | '.')) => {
                    let kind = b[j + 1];
                    j += 2;
                    while !(b.get(j)? == &kind && b.get(j + 1) == Some(&']')) {
                        j += 1;
                    }
                    j += 2;
                }
                ']' => return Some(j + 1),
                '\n' => return None,
                _ => j += 1,
            }
        }
    };
    // A regex (or, without `brackets`, a replacement or `y` list) delimited by `d`, with
    // `\` escaping; returns the index after the closing `d`.
    let regex = |mut i: usize, d: char, brackets: bool| -> Option<usize> {
        while i < b.len() {
            match b[i] {
                '\\' => i += 2,
                '\n' => return None,
                '[' if brackets => i = bracket(i)?,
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
            '/' => i = regex(i + 1, '/', true)?,
            '\\' => {
                let d = *b.get(i + 1)?;
                if d == '\n' || d == '\\' {
                    return None;
                }
                i = regex(i + 2, d, true)?;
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
        let Some(&c) = b.get(i) else {
            return SedVerdict::Safe;
        };
        if c == '}' {
            i += 1;
            continue;
        }
        // Addresses: `a`, `a,b`, `a,+N`, `a,~N`.
        let Some(next) = address(i) else {
            return SedVerdict::Invalid;
        };
        i = next;
        if b.get(i) == Some(&',') {
            i += 1;
            if matches!(b.get(i), Some('+' | '~')) {
                i += 1;
                while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
            } else {
                let Some(next) = address(i) else {
                    return SedVerdict::Invalid;
                };
                i = next;
            }
        }
        while b.get(i).is_some_and(|c| blank(*c) || *c == '!') {
            i += 1;
        }
        let Some(&cmd) = b.get(i) else {
            return SedVerdict::Invalid;
        };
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
                let Some(&d) = b.get(i) else {
                    return SedVerdict::Invalid;
                };
                if d == '\\' || d == '\n' {
                    return SedVerdict::Invalid;
                }
                let Some(mid) = regex(i + 1, d, cmd == 's') else {
                    return SedVerdict::Invalid;
                };
                let Some(end) = regex(mid, d, false) else {
                    return SedVerdict::Invalid;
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
            // A real sed command outside the allowlist; anything else sed refuses to
            // compile, and a script that does not compile runs nothing.
            c if SED_COMMANDS.contains(c) => return SedVerdict::Hazard,
            _ => return SedVerdict::Invalid,
        }
        while b.get(i).is_some_and(|c| blank(*c)) {
            i += 1;
        }
        match b.get(i) {
            None => return SedVerdict::Safe,
            Some(';' | '\n' | '}') => {}
            // The `w` and `e` flags of `s`.
            Some('w' | 'e') if cmd == 's' => return SedVerdict::Hazard,
            Some(_) => return SedVerdict::Invalid,
        }
    }
}

/// An awk command line: the program is the first operand, after `-F FS` and `-v VAR=VAL`
/// (attached or not). Any other option is a hazard: gawk's `-f`, `-E`, `-i`, `-l`, `-e`
/// and their long forms load or run other programs, and `-d`, `-o`, `-p` and their long
/// forms write files.
fn awk(args: &[String]) -> Program {
    let mut words = Vec::new();
    let mut hazard = None;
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
        match a.as_str() {
            "-F" | "-v" | "--field-separator" | "--assign" => i += 1,
            _ if a.starts_with("-F")
                || a.starts_with("-v")
                || a.starts_with("--field-separator=")
                || a.starts_with("--assign=") => {}
            _ => {
                hazard = Some(format!(
                    "awk takes {a}, an option that may load a program or write a file"
                ));
                break;
            }
        }
        i += 1;
    }
    if hazard.is_none() {
        match program {
            Some(p) => {
                words.push(p);
                if !awk_program_safe(&args[p]) {
                    hazard = Some(format!(
                        "the awk program {:?} may write a file or run a command",
                        args[p]
                    ));
                }
            }
            None => hazard = Some("awk has no program on its command line".into()),
        }
    }
    Program {
        words,
        hazard,
        ..Program::default()
    }
}

/// Whether an awk program has no `system`, no `getline`, no pipe (`|` or `|&`, but `||`
/// is a logical or), no `>` after a `print` or `printf`, and no `@` anywhere: every `@`
/// syntax is gawk's (`@include`, `@load`, `@namespace`, and the indirect call `@f()`,
/// which can call `system` by a name built at run time), and telling a string from a
/// regex literal reliably is not worth an `@` in a string.
pub(crate) fn awk_program_safe(program: &str) -> bool {
    let without_or = program.replace("||", "");
    if program.contains("system")
        || program.contains("getline")
        || without_or.contains('|')
        || program.contains('@')
    {
        return false;
    }
    match program.find("print") {
        Some(at) => !program[at..].contains('>'),
        None => true,
    }
}

/// Indexes into `args` of the inline program text `name args` runs, under every name
/// `name` may be and past the runners: the value of `-c` for python, pypy, ipython and
/// expect, of `-e`/`-E` for perl and ruby, of `-e`/`-p`/`--eval`/`--print` for node and
/// bun, of `-r`/`-R`/`-B`/`-E` for php, of `-e` for lua, osascript and Rscript, of
/// `-c`/`-C`/`--command`/`--init-command` for fish, `deno eval`'s code, and a shell's `-c`
/// script. Program text is never a path (Ruling 15). [`program`] keeps these out of its
/// words, since the policy reads them as a hazard; a reading of path operands skips them.
pub(crate) fn inline_code(name: &str, args: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    inline_code_at(name, args, 0, &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

fn inline_code_at(name: &str, args: &[String], depth: usize, out: &mut Vec<usize>) {
    let mut names = vec![name.to_owned(), basename_narrow(name), basename(name)];
    names.sort();
    names.dedup();
    for n in names {
        // A runner's command is read as its own, at its place in the runner's arguments.
        let (cmd_at, rest_at) = match (n.as_str(), args.first().map(String::as_str)) {
            ("uv", Some("tool")) if args.get(1).is_some_and(|a| a == "run") => (2, 3),
            ("uv" | "poetry" | "pipx" | "hatch", Some("run" | "exec")) => (1, 2),
            ("uvx", _) => (0, 1),
            _ => {
                out.extend(interpreter_code(&n, args));
                continue;
            }
        };
        if depth < MAX_RUNNER_DEPTH
            && let Some(cmd) = args.get(cmd_at)
        {
            let mut inner = Vec::new();
            inline_code_at(cmd, &args[rest_at..], depth + 1, &mut inner);
            out.extend(inner.into_iter().map(|i| i + rest_at));
        }
    }
}

/// [`inline_code`] for one interpreter name, with no runner in front.
fn interpreter_code(name: &str, args: &[String]) -> Vec<usize> {
    if SHELLS.contains(&name) {
        let sh = crate::shell::shell_args(args);
        return if sh.command {
            sh.operand.into_iter().collect()
        } else {
            Vec::new()
        };
    }
    if name == "deno" {
        return match args.first().map(String::as_str) {
            Some("eval") => args.get(1).map(|_| 1).into_iter().collect(),
            _ => Vec::new(),
        };
    }
    let versioned = |p: &str| is_versioned(name, p);
    // `letters` are the short options that take inline code; `values` those that take the
    // rest of their word, or the next, as some other value. A cluster's code letter counts
    // only before its first value letter: `-Iinclude` names a directory, not `-e`.
    let (letters, values, longs): (&str, &str, &[&str]) = if versioned("python")
        || name.starts_with("pypy")
        || name == "ipython"
        || is_expect(name)
    {
        ("c", "WXmfDQ", &[])
    } else if versioned("perl") {
        ("eE", "IMmixdDCFil0", &[])
    } else if versioned("ruby") {
        ("eE", "IrCFiKTWx0", &[])
    } else if matches!(name, "node" | "nodejs" | "bun") {
        ("ep", "rCi", &["--eval", "--print"])
    } else if versioned("php") {
        ("rRBE", "cdzfFt", &[])
    } else if name.starts_with("lua") || matches!(name, "osascript" | "Rscript") {
        ("e", "ls", &[])
    } else if name == "fish" {
        ("cC", "dDop", &["--command", "--init-command"])
    } else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" || a == "-" || !a.starts_with('-') {
            break;
        }
        if a.starts_with("--") {
            match a.split_once('=') {
                Some((flag, _)) if longs.contains(&flag) => out.push(i),
                None if longs.contains(&a.as_str()) => {
                    out.push(i + 1);
                    i += 1;
                }
                _ => {}
            }
        } else if let Some(k) = a[1..]
            .find(|c| letters.contains(c) || values.contains(c))
            .filter(|&k| letters.contains(&a[1 + k..2 + k]))
        {
            // The code is the rest of the cluster, or the next word.
            if a.len() > 1 + k + 1 {
                out.push(i);
            } else {
                out.push(i + 1);
                i += 1;
            }
        }
        i += 1;
    }
    out.retain(|&i| i < args.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sed_script_safe(script: &str) -> bool {
        sed_verdict(script) == SedVerdict::Safe
    }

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
    fn interpreters_need_a_file_program() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let run = |name: &str, v: &[&str]| program(name, &args(v)).unwrap();
        for (name, v) in [
            ("python3", &["-c", "x"][..]),
            ("python3", &["-"]),
            ("python3", &[]),
            ("python3", &["--version"]),
            ("perl", &["-ne", "x", "f"]),
            ("perl", &["-eprint"]),
            ("node", &["-e", "x"]),
            ("node", &["--require", "x", "a.js"]),
            ("bash", &["-c", "ls"]),
            ("sh", &[]),
            ("bun", &["eval", "x"]),
            ("deno", &["eval", "x"]),
            ("osascript", &["-e", "x"]),
            ("python3", &["$X"]),
        ] {
            assert!(run(name, v).hazard.is_some(), "{name} {v:?}");
        }
        assert_eq!(
            run("python3", &["-u", "-W", "ignore", "t.py"])
                .script
                .as_deref(),
            Some("t.py")
        );
        assert!(run("python3", &["-m", "pytest"]).hazard.is_none());
        assert!(run("python3", &["-m", "pytest"]).script.is_none());
        assert_eq!(
            run("perl", &["-w", "-I", "lib", "t.pl"]).script.as_deref(),
            Some("t.pl")
        );
        assert_eq!(
            run("deno", &["run", "a.ts"]).script.as_deref(),
            Some("a.ts")
        );
        assert_eq!(run("python3.12", &["t.py"]).script.as_deref(), Some("t.py"));
        assert!(program("pythonista", &args(&["-c", "x"])).is_none());
    }

    #[test]
    fn sed_verdicts() {
        assert_eq!(sed_verdict("f"), SedVerdict::Invalid);
        assert_eq!(sed_verdict("src/main.rs"), SedVerdict::Invalid);
        assert_eq!(sed_verdict("w /x"), SedVerdict::Hazard);
        assert_eq!(sed_verdict("s/a/b/w /x"), SedVerdict::Hazard);
        assert_eq!(sed_verdict("s/a/b/"), SedVerdict::Safe);
        assert_eq!(sed_verdict(""), SedVerdict::Safe);
    }

    /// A program's words skip the path checks, so a look-alike name gets none; its hazard
    /// still counts, under the folded name.
    #[test]
    fn look_alike_names_get_a_hazard_but_no_program_words() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let write = args(&["s/a/b/w x", "f"]);
        assert!(program("sed", &write).is_some_and(|p| p.hazard.is_some()));
        // Only the exact bare word has program words; any name has the hazard.
        assert!(program("SED", &write).is_none());
        assert!(program("./sed", &write).is_none());
        assert!(hazard("./SED", &write).is_some());
        assert!(program("\u{17F}ed", &write).is_none());
        assert!(hazard("\u{17F}ed", &write).is_some());
        assert!(hazard("\u{17F}ed", &args(&["s/a/b/", "f"])).is_none());
        // A runner's command keeps its hazard under any name (PR #50 review, G1).
        for python in ["python3", "/usr/bin/python3", "PYTHON3", "\u{FF50}ython3"] {
            let run = args(&["run", python, "-c", "print(1)"]);
            assert!(hazard("uv", &run).is_some(), "{python}");
        }
        // The shell exemption in the hazard check needs the exact bare word too.
        assert!(!crate::readonly::is_hazardous(&args(&["sh", "-c", "x"])));
        assert!(crate::readonly::is_hazardous(&args(&["./sh", "-c", "x"])));
        assert!(crate::readonly::is_hazardous(&args(&[
            "\u{17F}h", "-c", "x"
        ])));
    }

    /// PR #50 review (Greptile round 2): each runner layer checks its child once, and
    /// runners nested past a bound are a hazard. Thirty layers return at once.
    #[test]
    fn nested_runners_are_bounded() {
        let mut words: Vec<String> = Vec::new();
        for _ in 0..30 {
            words.extend(["uv".to_string(), "run".to_string()]);
        }
        words.extend(["echo".to_string(), "ok".to_string()]);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(hazard(&words[0], &words[1..]));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("thirty nested runners must be judged within five seconds");
        assert!(got.is_some_and(|h| h.contains("nested")), "fails closed");
        // A few layers are judged as before.
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(hazard("uv", &args(&["run", "uv", "run", "echo", "ok"])).is_none());
        assert!(hazard("uv", &args(&["run", "uv", "run", "python3", "-c", "x"])).is_some());
    }
}
