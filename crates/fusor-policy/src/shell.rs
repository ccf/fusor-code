//! Splits a Bash command into the simple commands it would run, using tree-sitter-bash.
//!
//! Written for Fusor rather than vendored: Codex's parser (`codex-rs/shell-command/src/bash.rs`)
//! accepts only plain word sequences and rejects everything else, while this policy has to
//! descend into subshells, substitutions and control-flow bodies and keep redirects and
//! assignments. Whatever this module cannot model is marked on a command of its own
//! ([`SimpleCommand::refused`]) and the walk goes on, so the policy asks a person for the
//! line and still judges every command it could read; [`split_commands`] turns the mark
//! into `Unparseable` for callers that need the whole line.

use std::fmt;

use tree_sitter::{Node, Parser};

/// One command as Bash would run it: its words after quote removal, its prefix
/// assignments and its redirects (including those inherited from an enclosing
/// redirected compound statement or function definition). A word holding an expansion
/// keeps its source text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleCommand {
    pub argv: Vec<String>,
    pub assignments: Vec<(String, String)>,
    pub redirects: Vec<Redirect>,
    /// Some word (name, argument, assignment value or herestring) is not a literal: it
    /// holds an expansion, a substitution, an unquoted glob or a brace expansion, or its
    /// arguments arrive at run time (`xargs`, `find -exec`). Nothing approves such a
    /// command automatically.
    pub non_literal: bool,
    /// It sits in a loop or a function body, so it may run more than once, or later than
    /// its place in the list.
    pub repeats: bool,
    /// A script it hands to a shell (`sh -c`, `eval`, ...) could not be parsed, and why.
    /// What that script runs is not known, so it needs a person; deny rules and the
    /// Denied class still judge the command as written.
    pub unparsed_script: Option<String>,
    /// Some script it may hand to a shell was not parsed: more of them than are judged,
    /// one past the cap that does not parse, or the shared work budget ran out. Deny and
    /// ask rules match it and it is in the Denied class (fail closed).
    pub unjudged: bool,
    /// It runs in a child of the shell whose directory the policy tracks: in a subshell,
    /// a pipeline of more than one command, a command substitution, a background job, a
    /// nested script, or as the command `find -exec` or `fd -x` runs. A `cd` there moves
    /// nothing for the commands after it.
    pub detached: bool,
    /// The child shells it runs in, outermost first: each subshell, pipeline member,
    /// command or process substitution, background job, nested script and `find -exec`
    /// command has its own id. Empty in the shell the command line starts in. A `cd` moves
    /// only its own shell, and a child shell starts where its parent is at that point.
    pub shell: Vec<u32>,
    /// It gives a builtin a variable name whose subscript holds an expansion, which Bash
    /// evaluates as code ([`names_subscript_code`]). It is also [`Self::unjudged`].
    pub subscript_code: bool,
    /// The and-or lists (`a && b || c`) it is part of, outermost first.
    pub lists: Vec<ListPos>,
    /// The names of functions defined in its script since the command before it.
    pub defines: Vec<String>,
    /// It runs in a script tmux hands a shell in one of its sessions (Ruling S33), whose
    /// directory is the session's, not known here: its relative paths cannot be resolved.
    pub elsewhere: bool,
    /// Scripts Bash runs in command substitutions tree-sitter leaves as text: the
    /// backtick commands of an unquoted heredoc body. Each is parsed as a nested script
    /// in a shell of its own, and the list is empty once the command is split.
    pub substitutions: Vec<String>,
    /// It stands for the backtick commands of an unquoted heredoc body: the heredoc as it
    /// is written on its command's line (`cat <<EOF`), so a message can name it.
    pub heredoc: Option<String>,
    /// It stands for a construct the parser refused, and why: what that construct runs is
    /// not known, so the line needs a person. The rest of the line is still read and
    /// judged, so a deny beside the construct still decides the line (Task 12b).
    pub refused: Option<String>,
}

/// Where a command sits in one and-or list (`a && b || c`): which list, which element
/// (counting from 0, left to right as Bash groups them), the operator before that element,
/// whether the command is the whole element (not part of a pipeline, a negation or a
/// compound command; a redirect on it is fine), and the last element at or before it
/// that follows a `||`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListPos {
    pub list: u32,
    pub elem: u32,
    pub op: ListOp,
    pub whole: bool,
    pub last_or: Option<u32>,
}

/// The operator before an element of an and-or list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListOp {
    /// The first element.
    Start,
    And,
    Or,
}

/// A redirect such as `> out` (`op` `>`, `target` `out`) or `2>&1` (`>&`, `1`). For a
/// heredoc, `target` is the delimiter and the body is not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub op: String,
    pub target: String,
}

impl Redirect {
    /// The file this redirect writes to, if it writes to one.
    pub fn output_file(&self) -> Option<&str> {
        let is_fd = |t: &str| t.is_empty() || t == "-" || t.bytes().all(|b| b.is_ascii_digit());
        match self.op.as_str() {
            ">" | ">>" | ">|" | "&>" | "&>>" | "<>" => Some(&self.target),
            ">&" if !is_fd(&self.target) => Some(&self.target),
            _ => None,
        }
    }

    /// The file this redirect reads from, if it reads from one.
    pub fn input_file(&self) -> Option<&str> {
        let is_fd = self.target.is_empty() || self.target.bytes().all(|b| b.is_ascii_digit());
        match self.op.as_str() {
            "<" | "<>" => Some(&self.target),
            "<&" if !is_fd && self.target != "-" => Some(&self.target),
            _ => None,
        }
    }
}

/// A command the parser cannot fully understand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unparseable {
    pub reason: String,
}

impl fmt::Display for Unparseable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Unparseable {}

fn unparseable(reason: impl Into<String>) -> Unparseable {
    Unparseable {
        reason: reason.into(),
    }
}

/// How deep `bash -c '...'` and `eval` nest before the command is refused.
const MAX_NESTING: usize = 4;

/// Splits `cmd` into simple commands, descending into subshells, command substitutions,
/// control-flow and function bodies, and the scripts given to `sh -c` and `eval`.
/// Process substitution, parse errors and dangling operators are `Unparseable`.
/// A command whose nested script cannot be parsed or judged is `Unparseable` too, as it
/// always was for every caller (PR #50 review, Greptile round 4): only the policy's own
/// walk reads such a line, through [`split_commands_marked`].
pub fn split_commands(cmd: &str) -> Result<Vec<SimpleCommand>, Unparseable> {
    let cmds = split_commands_marked(cmd)?;
    if let Some(why) = cmds.iter().find_map(|c| c.refused.clone()) {
        return Err(unparseable(why));
    }
    if let Some(c) = cmds
        .iter()
        .find(|c| c.unparsed_script.is_some() || c.unjudged)
    {
        return Err(unparseable(
            c.unparsed_script
                .clone()
                .unwrap_or_else(|| unjudged_reason(c).to_owned()),
        ));
    }
    Ok(cmds)
}

/// Why an unjudged command cannot be judged.
pub(crate) fn unjudged_reason(c: &SimpleCommand) -> &'static str {
    if c.subscript_code {
        SUBSCRIPT_CODE
    } else {
        "it may hand a shell scripts that cannot all be judged"
    }
}

/// The reason given for a [`SimpleCommand::subscript_code`] command.
pub(crate) const SUBSCRIPT_CODE: &str =
    "a variable name it is given has a subscript with an expansion, which Bash evaluates as code";

/// [`split_commands`], but a command whose nested script cannot be parsed is kept and
/// marked ([`SimpleCommand::unparsed_script`], [`SimpleCommand::unjudged`]), so deny
/// rules still judge it as written, and a construct the parser refuses is a command of
/// its own ([`SimpleCommand::refused`]) beside the commands it could read. `Err` only when
/// nothing can be read at all. For the policy's own walk only.
pub(crate) fn split_commands_marked(cmd: &str) -> Result<Vec<SimpleCommand>, Unparseable> {
    split_nested(
        cmd,
        0,
        &mut Budget {
            scripts: MAX_PARSED_SCRIPTS,
            shells: FIRST_SCRIPT_SHELL,
            walked: 0,
            lists: 0,
        },
    )
}

/// How many nested scripts one reading parses in all, across every level (PR #50 review,
/// Greptile round 4). Past it, a command's scripts are unjudged.
const MAX_PARSED_SCRIPTS: usize = 64;

/// The work left to one reading.
struct Budget {
    scripts: usize,
    /// The next id for a nested script's or `find -exec` command's shell.
    shells: u32,
    /// The last id the walker gave a subshell, substitution, background job or pipeline
    /// member, in any script of the reading: an `eval` or `trap` script's child shells sit
    /// directly under the caller's, so ids that restarted per script would meet (PR #53,
    /// Greptile round 3).
    walked: u32,
    /// The last id given to an and-or list, in any script of the reading.
    lists: u32,
}

/// The first id given to a nested script's shell; the walker's own ids count up from 1
/// across the whole reading, so the two never meet.
const FIRST_SCRIPT_SHELL: u32 = 1 << 30;

impl Budget {
    /// A new shell id, under the ones the walker gives.
    fn shell(&mut self) -> u32 {
        self.shells += 1;
        self.shells
    }

    /// Takes one nested script's parse from the budget, if any is left.
    fn take(&mut self) -> bool {
        let left = self.scripts > 0;
        self.scripts = self.scripts.saturating_sub(1);
        left
    }
}

fn split_nested(
    cmd: &str,
    depth: usize,
    budget: &mut Budget,
) -> Result<Vec<SimpleCommand>, Unparseable> {
    if depth > MAX_NESTING {
        return Err(unparseable("shell scripts are nested too deeply"));
    }
    // Refusals of the whole script: each is marked, and the script is still read as
    // tree-sitter reads it, so the commands it finds are judged too (Task 12b).
    let mut refusals: Vec<String> = Vec::new();
    if let Err(e) = check_continuations(cmd) {
        refusals.push(e.reason);
    }
    // tree-sitter and Bash disagree on where CR, vertical tab and the like end a word or
    // a line, so only newline and tab are accepted.
    if let Some(b) = cmd
        .bytes()
        .find(|&b| b.is_ascii_control() && b != b'\n' && b != b'\t')
    {
        refusals.push(format!("the command holds the control character 0x{b:02x}"));
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .map_err(|e| unparseable(format!("cannot load the Bash grammar: {e}")))?;
    let tree = parser
        .parse(cmd, None)
        .ok_or_else(|| unparseable("the parser gave up"))?;
    let root = tree.root_node();
    if root.has_error() {
        refusals.push("the command does not parse (a syntax error or dangling operator)".into());
    }
    let mut walker = Walker {
        src: cmd,
        out: Vec::new(),
        evaluates: false,
        code_text: false,
        repeating: 0,
        detaching: 0,
        shell: Vec::new(),
        next_shell: budget.walked,
        lists: Vec::new(),
        next_list: budget.lists,
        defines: Vec::new(),
        places: places(root),
    };
    // Marked first, so the reason given is the script's own.
    for why in refusals {
        walker.refuse(why);
    }
    walker.walk(root, &[])?;
    budget.walked = walker.next_shell;
    budget.lists = walker.next_list;
    if !walker.defines.is_empty() {
        // A function defined after the last command still counts for the script that
        // ran this one (`eval 'cd() { :; }'`).
        match walker.out.last_mut() {
            Some(c) => c.defines.append(&mut walker.defines),
            None => {
                walker.refuse("a function definition with no simple command in or after it");
            }
        }
    }
    if walker.evaluates && walker.code_text {
        // Arithmetic, `[[ ]]`, subscripts and `${x@P}` evaluate variable values as code,
        // so quoted text that looks like a substitution could run.
        walker.refuse(
            "quoted text containing `$(`, `${` or a backtick meets an expression Bash evaluates",
        );
    }
    let mut out = Vec::with_capacity(walker.out.len());
    for c in walker.out {
        push_with_children(c, depth, &mut out, budget);
    }
    Ok(out)
}

/// How many scripts one command may hand to a shell before it is refused.
const MAX_SCRIPTS: usize = 8;

/// Pushes `c`, then the commands it runs: a nested shell script, or the command after
/// `find -exec` and the like or `fd -x`. Past the nesting bound, `c` is pushed refused,
/// without the commands it runs, so the rest of the line is still judged.
fn push_with_children(
    c: SimpleCommand,
    depth: usize,
    out: &mut Vec<SimpleCommand>,
    budget: &mut Budget,
) {
    let mut c = c;
    if depth > MAX_NESTING {
        c.refused
            .get_or_insert_with(|| "commands are nested too deeply".to_owned());
        out.push(c);
        return;
    }
    let (mut nested, unread) = nested_scripts(&c.argv);
    nested.extend(
        std::mem::take(&mut c.substitutions)
            .into_iter()
            .map(|s| (s, Runs::Child)),
    );
    let (tail, overflow) = tail_scripts(&c.argv);
    c.unjudged |= overflow || unread;
    if names_subscript_code(&c.argv) {
        c.subscript_code = true;
        c.unjudged = true;
    }
    // Each script is split and its commands may hold scripts again, so their number is
    // bounded at every level (PR #50 review, Greptile round 2). Past the bound the first
    // ones are still judged and the rest leave the command unjudged: deny rules match it
    // and it is in the Denied class, rather than failing the whole reading, which would
    // skip the deny rules on the command as written.
    if nested.len() > MAX_SCRIPTS {
        nested.truncate(MAX_SCRIPTS);
        c.unjudged = true;
    }
    let execs = exec_commands(&c.argv);
    // A trap action may run any number of times, whenever its signal arrives, and a
    // `mapfile -C` callback once every `-c` lines.
    let repeats = c.repeats
        || strip_wrappers(&c.argv, Strip::All)
            .first()
            .is_some_and(|n| matches!(basename(n).as_str(), "trap" | "mapfile" | "readarray"));
    // Each script is parsed once, against the reading's shared budget. One that does not
    // parse marks the command rather than failing the whole reading, so deny rules still
    // judge the command as written; a script past the cap that does not parse, or one
    // the budget does not reach, leaves the command unjudged.
    let mut children: Vec<SimpleCommand> = Vec::new();
    // A script `eval` or `trap` runs is in the command's own shell, so a `cd` there moves
    // it; any other script runs in a shell of its own, under the command's.
    let mut parsed: Vec<(Vec<SimpleCommand>, Runs)> = Vec::new();
    // A script with a refused construct marks the command as one that does not parse
    // did, and its commands are judged as well.
    let refused = |cmds: &[SimpleCommand]| cmds.iter().find_map(|n| n.refused.clone());
    for (script, runs) in &nested {
        if !budget.take() {
            c.unjudged = true;
            break;
        }
        match split_nested(script, depth + 1, budget) {
            Ok(cmds) => {
                if let Some(why) = refused(&cmds) {
                    c.unparsed_script.get_or_insert(why);
                }
                parsed.push((cmds, *runs));
            }
            Err(e) => {
                c.unparsed_script.get_or_insert(e.reason);
            }
        }
    }
    for (script, runs) in tail {
        if !budget.take() {
            c.unjudged = true;
            break;
        }
        match split_nested(&script, depth + 1, budget) {
            Ok(cmds) => {
                c.unjudged |= refused(&cmds).is_some();
                parsed.push((cmds, runs));
            }
            Err(_) => c.unjudged = true,
        }
    }
    for (cmds, runs) in parsed {
        let same = runs == Runs::Here;
        let elsewhere = runs == Runs::Elsewhere || c.elsewhere;
        // A nested script runs where its command does, inside the same and-or lists, but
        // none of its commands is the element itself: the element's status is the
        // script's last command's (PR #55, Greptile).
        let lists = outer_lists(&c.lists);
        let shell = if same {
            c.shell.clone()
        } else {
            [c.shell.clone(), vec![budget.shell()]].concat()
        };
        children.extend(cmds.into_iter().map(|mut n| {
            let mut path = shell.clone();
            path.append(&mut n.shell);
            n.shell = path;
            n.lists = [lists.clone(), n.lists].concat();
            n.repeats |= repeats;
            n.detached |= !same || c.detached;
            n.elsewhere |= elsewhere;
            n
        }));
    }
    let exec_shell = c.shell.clone();
    let exec_lists = outer_lists(&c.lists);
    let exec_elsewhere = c.elsewhere;
    out.push(c);
    out.extend(children);
    for argv in execs {
        // `find -exec` and `fd -x` fill in file names at run time.
        push_with_children(
            SimpleCommand {
                argv,
                non_literal: true,
                repeats,
                detached: true,
                shell: [exec_shell.clone(), vec![budget.shell()]].concat(),
                lists: exec_lists.clone(),
                elsewhere: exec_elsewhere,
                ..Default::default()
            },
            depth + 1,
            out,
            budget,
        );
    }
}

/// The commands `find -exec|-execdir|-ok|-okdir CMD ... ;|+` and `fd -x|-X CMD ...` run.
fn exec_commands(argv: &[String]) -> Vec<Vec<String>> {
    let argv = strip_wrappers(argv, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match basename(name).as_str() {
        "find" => {
            let mut i = 0;
            while i < args.len() {
                if matches!(args[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    let end = args[i + 1..]
                        .iter()
                        .position(|a| a == ";" || a == "+")
                        .map_or(args.len(), |p| i + 1 + p);
                    if end > i + 1 {
                        out.push(args[i + 1..end].to_vec());
                    }
                    i = end;
                }
                i += 1;
            }
        }
        "fd" | "fdfind" => {
            let exec = args.iter().position(|a| {
                a.starts_with("--exec") || (is_short_cluster(a) && a.ends_with(['x', 'X']))
            });
            if let Some(i) = exec {
                // `--exec=CMD ARGS...` carries the command in its value.
                let attached = args[i]
                    .strip_prefix("--exec-batch=")
                    .or_else(|| args[i].strip_prefix("--exec="))
                    .map(str::to_owned);
                let rest: Vec<String> = attached
                    .into_iter()
                    .chain(args[i + 1..].iter().take_while(|a| *a != ";").cloned())
                    .collect();
                if !rest.is_empty() {
                    out.push(rest);
                }
            }
        }
        _ => {}
    }
    out
}

/// Whether `argv` is a shell reading its script from standard input: no `-c` and no
/// script operand, or `-s`.
pub(crate) fn reads_script_from_stdin(argv: &[String]) -> bool {
    let argv = strip_wrappers(argv, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    let is_stdin = |a: &str| matches!(a, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0");
    let name = basename(name);
    if name == "source" || name == "." {
        return args.first().is_some_and(|a| is_stdin(a));
    }
    if !SHELLS.contains(&name.as_str()) {
        return false;
    }
    let sh = shell_args(args);
    if sh.command {
        return false;
    }
    // The script operand: `-` or stdin under another name, or a file.
    sh.stdin || sh.operand.is_none_or(|i| is_stdin(&args[i]))
}

/// A shell's options before its first operand.
pub(crate) struct ShellArgs {
    /// `-c`: the first operand is the script.
    pub command: bool,
    /// `-s`: the script comes from standard input.
    pub stdin: bool,
    /// The names `-o`, `+o`, `-O` and `+O` take, with their letter; in a cluster such as
    /// `-euo pipefail` each `o` takes the next word. `None` when the words run out.
    pub names: Vec<(char, Option<String>)>,
    /// The index of the first operand.
    pub operand: Option<usize>,
    /// A long option the policy does not know, which may take a value or run code.
    pub unknown_long: Option<String>,
}

/// Long options of `bash` and the like that take no value.
const SHELL_LONG: &[&str] = &[
    "--norc",
    "--noprofile",
    "--login",
    "--posix",
    "--restricted",
    "--verbose",
    "--noediting",
    "--version",
    "--help",
];

/// Reads a shell's options up to its first operand.
pub(crate) fn shell_args(args: &[String]) -> ShellArgs {
    let mut sh = ShellArgs {
        command: false,
        stdin: false,
        names: Vec::new(),
        operand: None,
        unknown_long: None,
    };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            sh.operand = (i < args.len()).then_some(i);
            break;
        }
        if a.starts_with("--") {
            // The startup file is read only by interactive shells, but its name is the
            // next word, not the script.
            if matches!(a.as_str(), "--rcfile" | "--init-file") {
                i += 1;
            } else if !SHELL_LONG.contains(&a.as_str()) {
                sh.unknown_long.get_or_insert_with(|| a.clone());
            }
            continue;
        }
        if a.len() > 1 && (a.starts_with('-') || a.starts_with('+')) {
            for flag in a[1..].chars() {
                match flag {
                    'c' => sh.command = true,
                    's' => sh.stdin = true,
                    'o' | 'O' => {
                        sh.names.push((flag, args.get(i).cloned()));
                        i += 1;
                    }
                    _ => {}
                }
            }
            continue;
        }
        sh.operand = Some(i - 1);
        break;
    }
    sh
}

/// Whether `argv` runs under `xargs`, which appends arguments read from stdin.
pub(crate) fn args_from_stdin(argv: &[String]) -> bool {
    let stripped = strip_wrappers(argv, Strip::All);
    let wrappers = &argv[..argv.len() - stripped.len()];
    wrappers
        .iter()
        .chain(command_candidates(argv).iter().filter_map(|c| c.first()))
        .any(|w| basename(w) == "xargs")
}

pub(crate) const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "ash"];

/// Where a script a command hands to a shell runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Runs {
    /// In the command's own shell (`eval`, a `trap` action): a `cd` there moves it.
    Here,
    /// In a new shell under the command's, starting in its directory (`sh -c`, the string
    /// wrappers).
    Child,
    /// In a new shell in a tmux session, whose directory is not known here (Ruling S33).
    Elsewhere,
}

/// The scripts a command hands to a shell: `sh -c SCRIPT`, `eval ARGS`, `env -S STRING`,
/// `trap ACTION`, the command strings of `watch`, `npx -c`, `npm exec -c`, `su -c`,
/// `runuser -c`, `script -c` and `flock -c`, and the shell commands of tmux (Ruling S33).
/// Every candidate command is read ([`command_candidates`]), so a wrapper whose options
/// are not understood yields the script of each later word that may be the command
/// (follow-up L2). Each script comes with where it runs ([`Runs`]).
pub(crate) fn nested_scripts(argv: &[String]) -> (Vec<(String, Runs)>, bool) {
    let mut out: Vec<(String, Runs)> = Vec::new();
    let mut unjudged = false;
    // Each wrapper on the way too (`watch` and `flock` are stripped as wrappers, but their
    // command string is theirs to give): the wrappers' own positions only, never a word
    // an option took as its value (PR #53 review, G3).
    let (_, _, heads) = strip_detect_heads(argv);
    for argv in heads
        .into_iter()
        .map(|k| &argv[k..])
        .chain(command_candidates(argv))
    {
        let (scripts, unsure) = nested_of(argv);
        unjudged |= unsure;
        for (script, runs) in scripts {
            // The same script read twice runs in the command's shell if either reading
            // says so; one run in a tmux session is judged apart.
            let seen = out.iter_mut().find(|(s, r)| {
                *s == script && (*r == Runs::Elsewhere) == (runs == Runs::Elsewhere)
            });
            match seen {
                Some((_, r)) if runs == Runs::Here => *r = Runs::Here,
                Some(_) => {}
                None => out.push((script, runs)),
            }
        }
    }
    (out, unjudged)
}

/// Whether the script `argv` hands over runs in the caller's own shell: `eval`, a `trap`
/// action and a `mapfile -C` callback do (so a `cd` there moves the caller); `sh -c`,
/// `env -S`, `compgen -C` and the string wrappers start a new process (PR #53 review,
/// Greptile round 2; re-review).
fn runs_in_this_shell(argv: &[String]) -> bool {
    argv.first().is_some_and(|n| {
        matches!(
            basename(n).as_str(),
            "eval" | "trap" | "mapfile" | "readarray"
        )
    })
}

/// How a string wrapper's options are read: the letter and long options that hold its
/// command string, the options that take a value (as the next word or attached), those
/// whose value may only be attached, and the plain flags.
struct CmdOpts {
    short: char,
    long: &'static [&'static str],
    value: &'static [&'static str],
    optional: &'static [&'static str],
    flag: &'static [&'static str],
}

/// The command string among `args`, by `o` (PR #53 review, G2): each option's value is
/// read first, attached or as the next word, so a value never stands for the command
/// flag; options may follow operands, as GNU getopt allows. The second value is whether
/// an option was not known, which leaves the command unjudged.
fn command_string(args: &[String], o: &CmdOpts) -> (Option<String>, bool) {
    let mut unsure = false;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a == "-" {
            continue;
        }
        if a.starts_with("--") {
            let (name, held) = match a.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (a.as_str(), None),
            };
            if o.long.contains(&name) {
                let script = held.map(str::to_owned).or_else(|| args.get(i).cloned());
                return (script, unsure);
            }
            if o.value.contains(&name) {
                i += usize::from(held.is_none());
            } else if !o.optional.contains(&name) && !o.flag.contains(&name) {
                unsure = true;
            }
            continue;
        }
        let cluster = &a[1..];
        for (k, ch) in cluster.char_indices() {
            let rest = &cluster[k + ch.len_utf8()..];
            if ch == o.short {
                let script = if rest.is_empty() {
                    args.get(i).cloned()
                } else {
                    Some(rest.to_owned())
                };
                return (script, unsure);
            }
            let short = format!("-{ch}");
            if o.value.contains(&short.as_str()) {
                i += usize::from(rest.is_empty());
                break;
            }
            if o.optional.contains(&short.as_str()) {
                break;
            }
            unsure |= !o.flag.contains(&short.as_str());
        }
    }
    (None, unsure)
}

const SCRIPT_CMD: CmdOpts = CmdOpts {
    short: 'c',
    long: &["--command"],
    value: &[
        "-E",
        "-I",
        "-O",
        "-B",
        "-T",
        "-m",
        "-o",
        "--echo",
        "--log-in",
        "--log-out",
        "--log-io",
        "--log-timing",
        "--logging-format",
        "--output-limit",
    ],
    optional: &["-t", "--timing"],
    flag: &[
        "-a",
        "-e",
        "-f",
        "-q",
        "-h",
        "-V",
        "--append",
        "--return",
        "--flush",
        "--force",
        "--quiet",
        "--help",
        "--version",
    ],
};
const SU_CMD: CmdOpts = CmdOpts {
    short: 'c',
    long: &["--command", "--session-command"],
    value: &[
        "-g",
        "-G",
        "-s",
        "-w",
        "--group",
        "--supp-group",
        "--shell",
        "--whitelist-environment",
    ],
    optional: &[],
    flag: &[
        "-l",
        "-m",
        "-p",
        "-P",
        "-f",
        "--login",
        "--preserve-environment",
        "--pty",
        "--fast",
    ],
};
const RUNUSER_CMD: CmdOpts = CmdOpts {
    short: 'c',
    long: &["--command", "--session-command"],
    value: &[
        "-u",
        "-g",
        "-G",
        "-s",
        "-w",
        "--user",
        "--group",
        "--supp-group",
        "--shell",
        "--whitelist-environment",
    ],
    optional: &[],
    flag: &[
        "-l",
        "-m",
        "-p",
        "-P",
        "-f",
        "--login",
        "--preserve-environment",
        "--pty",
        "--fast",
    ],
};
const FLOCK_CMD: CmdOpts = CmdOpts {
    short: 'c',
    long: &["--command"],
    value: &["-w", "-E", "--timeout", "--wait", "--conflict-exit-code"],
    optional: &[],
    flag: &[
        "-s",
        "-x",
        "-e",
        "-n",
        "-u",
        "-o",
        "-F",
        "-v",
        "--shared",
        "--exclusive",
        "--nonblock",
        "--nb",
        "--unlock",
        "--close",
        "--no-fork",
        "--verbose",
    ],
};
const NPX_CMD: CmdOpts = CmdOpts {
    short: 'c',
    long: &["--call"],
    value: &["-p", "--package"],
    optional: &[],
    flag: &[
        "-y",
        "--yes",
        "-q",
        "--quiet",
        "--no-install",
        "--ignore-existing",
        "--no",
    ],
};

/// `watch`'s operands as one string for `sh -c`, unless `-x` (`--exec`) runs them as an
/// argv; read option by option, so a value holding an `x` (`-n1x`) is no `-x`. The second
/// value is whether an option was not known.
fn watch_string(argv: &[String]) -> (Option<String>, bool) {
    let mut unsure = false;
    let mut exec = false;
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        i += 1;
        if a.starts_with("--") {
            let (name, held) = match a.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (a.as_str(), None),
            };
            if name == "--exec" {
                exec = true;
            } else if WATCH.value.contains(&name) {
                i += usize::from(held.is_none());
            } else if !WATCH.flag.contains(&name) {
                unsure = true;
            }
            continue;
        }
        for (k, ch) in a[1..].char_indices() {
            let short = format!("-{ch}");
            if ch == 'x' {
                exec = true;
            } else if WATCH.value.contains(&short.as_str()) {
                i += usize::from(k + ch.len_utf8() == a.len() - 1);
                break;
            } else if !WATCH.flag.contains(&short.as_str()) {
                unsure = true;
            }
        }
    }
    let script = (!exec && i < argv.len()).then(|| argv[i..].join(" "));
    (script, unsure)
}

/// The scripts `argv` hands to a shell, with where each runs, and whether its options
/// could not all be read (the command is then unjudged).
fn nested_of(argv: &[String]) -> (Vec<(String, Runs)>, bool) {
    let Some(first) = argv.first() else {
        return (Vec::new(), false);
    };
    if basename(first) == "tmux" {
        let t = crate::tmux::tmux(&argv[1..]);
        let runs = |elsewhere| match elsewhere {
            true => Runs::Elsewhere,
            false => Runs::Child,
        };
        let scripts = t.scripts.into_iter().map(|(s, e)| (s, runs(e))).collect();
        return (scripts, t.unread);
    }
    let (script, unsure) = string_of(argv);
    let runs = if runs_in_this_shell(argv) {
        Runs::Here
    } else {
        Runs::Child
    };
    (script.into_iter().map(|s| (s, runs)).collect(), unsure)
}

/// How many words of `argv` make a package runner, which runs a package's command found
/// by name: `npx`, `bunx` and `pnpx` (1), or a package manager's `exec`, `x` or `dlx`
/// (`npm exec`, `pnpm dlx`: 2). `None` where `argv` does not start one.
pub(crate) fn package_runner(argv: &[String]) -> Option<usize> {
    let (first, args) = argv.split_first()?;
    match basename(first).as_str() {
        "npx" | "bunx" | "pnpx" => Some(1),
        name if args.first().is_some_and(|w| package_exec_verb(name, w)) => Some(2),
        _ => None,
    }
}

/// Whether `verb` makes package manager `name` a package runner (`npm exec`, `pnpm dlx`).
pub(crate) fn package_exec_verb(name: &str, verb: &str) -> bool {
    matches!(name, "npm" | "pnpm" | "yarn" | "bun")
        && matches!(basename(verb).as_str(), "exec" | "x" | "dlx")
}

/// The one script `argv` hands to a shell, other than tmux's, and whether its string
/// wrapper's options could not all be read.
fn string_of(argv: &[String]) -> (Option<String>, bool) {
    let Some(first) = argv.first() else {
        return (None, false);
    };
    let name = basename(first);
    let args = &argv[1..];
    match name.as_str() {
        "watch" => return watch_string(argv),
        _ if let Some(n) = package_runner(argv) => return command_string(&argv[n..], &NPX_CMD),
        "su" => return command_string(args, &SU_CMD),
        "runuser" => return command_string(args, &RUNUSER_CMD),
        "script" => return command_string(args, &SCRIPT_CMD),
        "flock" => return command_string(args, &FLOCK_CMD),
        "mapfile" | "readarray" => return option_script(args, &MAPFILE_OPTS),
        "compgen" => return option_script(args, &COMPGEN_OPTS),
        // `enable -f FILE` loads a builtin from a shared object: code this policy cannot
        // read, in this shell.
        "enable"
            if args
                .iter()
                .take_while(|w| *w != "--")
                .any(|w| is_dynamic(w) || (w.starts_with('-') && w.contains('f'))) =>
        {
            return (None, true);
        }
        _ => {}
    }
    (plain_script_of(argv), false)
}

/// `lists` as seen from a command nested inside the command they belong to: the same
/// lists, but never as their whole element.
fn outer_lists(lists: &[ListPos]) -> Vec<ListPos> {
    lists
        .iter()
        .map(|p| ListPos { whole: false, ..*p })
        .collect()
}

/// The elements of the and-or list `node` and the operator before each, left to right
/// (Bash groups `a && b || c` as `(a && b) || c`); comments go to `others`.
fn flatten_list<'t>(
    node: Node<'t>,
    elems: &mut Vec<(Node<'t>, ListOp)>,
    others: &mut Vec<Node<'t>>,
) {
    // `a && b || c` nests to the left, one `list` per operator, so the leftmost list is
    // found first and the rest are read back out from there: no recursion, however long
    // the list.
    let mut lists = vec![node];
    while let Some(first) = lists
        .last()
        .and_then(|l| l.child(0))
        .filter(|c| c.kind() == "list")
    {
        lists.push(first);
    }
    for (depth, list) in lists.iter().rev().enumerate() {
        let mut op = ListOp::Start;
        let mut cursor = list.walk();
        for (k, child) in list.children(&mut cursor).enumerate() {
            match child.kind() {
                "&&" => op = ListOp::And,
                "||" => op = ListOp::Or,
                "comment" => others.push(child),
                // The inner list, already read.
                "list" if k == 0 && depth > 0 => {}
                _ if child.is_named() => elems.push((child, op)),
                _ => {}
            }
        }
    }
}

/// Whether some reading of `argv` gives a builtin a variable name whose subscript holds an
/// expansion or a substitution: Bash evaluates the subscript as arithmetic, command
/// substitutions included (`declare 'a[$(cmd)]=1'`, `read 'a[$(cmd)]'`), in this shell,
/// and the code is not read here (PR #53 re-review sweep). The wrappers' positions and
/// every candidate command are read, as for [`nested_scripts`].
pub(crate) fn names_subscript_code(argv: &[String]) -> bool {
    let (_, _, heads) = strip_detect_heads(argv);
    heads
        .into_iter()
        .map(|k| &argv[k..])
        .chain(command_candidates(argv))
        .any(builtin_names_code)
}

/// [`names_subscript_code`] for the command `argv` itself.
fn builtin_names_code(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    let args = &argv[1..];
    match basename(first).as_str() {
        "declare" | "typeset" | "local" | "export" | "readonly" | "unset" | "read" | "mapfile"
        | "readarray" | "getopts" | "wait" | "let" | "compgen" => {
            args.iter().any(|w| subscript_code(w))
        }
        // `test` and `[` take a name only after `-v` or `-R`; elsewhere such a word is a
        // string (PR #53, Greptile round 5). A word known only at run time may be `-v`.
        "test" | "[" => test_names_code(args),
        "printf" => {
            args.iter().any(|w| w.starts_with("-v")) && args.iter().any(|w| subscript_code(w))
        }
        _ => false,
    }
}

/// Whether `test ARGS` may evaluate a subscript with code in it as a variable name: a
/// [`subscript_code`] word after `-v` or `-R`, or anywhere beside a word known only at
/// run time.
fn test_names_code(args: &[String]) -> bool {
    args.iter().enumerate().any(|(k, w)| {
        subscript_code(w)
            && (k
                .checked_sub(1)
                .is_some_and(|p| matches!(args[p].as_str(), "-v" | "-R"))
                || args
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != k && is_dynamic(o)))
    })
}

/// Whether `word` holds a subscript with an expansion or a substitution in it.
fn subscript_code(word: &str) -> bool {
    word.contains('[') && word.contains(']') && word.contains(['$', '`'])
}

/// A builtin's options as `getopt` reads them: the letters that take a value (attached or
/// as the next word), the one whose value is a script, and the plain flags.
struct OptScript {
    valued: &'static str,
    script: char,
    flags: &'static str,
}

/// `mapfile`/`readarray -C CALLBACK`: Bash evaluates CALLBACK in the caller's shell every
/// `-c` lines (PR #53 re-review).
const MAPFILE_OPTS: OptScript = OptScript {
    valued: "dnOsuCc",
    script: 'C',
    flags: "t",
};

/// `compgen -C COMMAND` runs COMMAND in a subshell.
const COMPGEN_OPTS: OptScript = OptScript {
    valued: "ACFGPSWXoV",
    script: 'C',
    flags: "abcdefgjksuvDEI",
};

/// The script an [`OptScript`] builtin's options hold, and whether they could not all be
/// read: an option not known, a missing value, or a word known only at run time before
/// the operands (it may be an option).
fn option_script(args: &[String], o: &OptScript) -> (Option<String>, bool) {
    let mut script = None;
    let mut k = 0;
    while let Some(w) = args.get(k) {
        k += 1;
        if is_dynamic(w) {
            return (script, true);
        }
        if w == "--" || w == "-" || !w.starts_with('-') {
            break;
        }
        for (p, ch) in w[1..].char_indices() {
            if o.flags.contains(ch) {
                continue;
            }
            if !o.valued.contains(ch) {
                return (script, true);
            }
            let rest = &w[1 + p + ch.len_utf8()..];
            let value = if rest.is_empty() {
                k += 1;
                args.get(k - 1).cloned()
            } else {
                Some(rest.to_owned())
            };
            let Some(value) = value else {
                return (script, true);
            };
            if ch == o.script {
                script = Some(value);
            }
            break;
        }
    }
    (script, false)
}

/// The script of a shell `-c`, `eval`, `trap` or `env -S`.
fn plain_script_of(argv: &[String]) -> Option<String> {
    let name = basename(argv.first()?);
    let args = &argv[1..];
    match name.as_str() {
        n if SHELLS.contains(&n) => {
            // The first operand: the script with `-c`, otherwise a script file.
            let sh = shell_args(args);
            sh.operand.filter(|_| sh.command).map(|i| args[i].clone())
        }
        "eval" => Some(args.join(" ")),
        // `trap ACTION SIGNAL...` runs ACTION later, as `eval` would.
        "trap" => {
            let args = match args.first() {
                Some(a) if a == "--" => &args[1..],
                _ => args,
            };
            let action = args.first()?;
            let listing = action.starts_with('-') && action.len() > 1;
            (!listing && action != "-" && args.len() > 1).then(|| action.clone())
        }
        "env" => {
            let (i, held) = args
                .iter()
                .enumerate()
                .find_map(|(i, a)| env_split_string(a).map(|v| (i, v)))?;
            let mut parts = Vec::new();
            if !held.is_empty() {
                parts.push(held.to_owned());
            }
            parts.extend(args[i + 1..].iter().cloned());
            Some(parts.join(" "))
        }
        _ => None,
    }
}

struct Walker<'s> {
    src: &'s str,
    out: Vec<SimpleCommand>,
    /// The script holds a construct that evaluates variable values as code.
    evaluates: bool,
    /// The script holds quoted or escaped text that looks like a substitution.
    code_text: bool,
    /// How many loops and function bodies enclose the node being walked.
    repeating: usize,
    /// How many subshells, multi-command pipelines, command substitutions and background
    /// jobs enclose the node being walked.
    detaching: usize,
    /// The child shells enclosing the node being walked ([`SimpleCommand::shell`]).
    shell: Vec<u32>,
    /// The last shell id given.
    next_shell: u32,
    /// The and-or lists enclosing the node being walked ([`SimpleCommand::lists`]).
    lists: Vec<ListPos>,
    /// The last and-or list id given.
    next_list: u32,
    /// Functions defined since the last command pushed.
    defines: Vec<String>,
    /// Each node's [`Place`], read once from the tree ([`places`]).
    places: std::collections::HashMap<usize, Place>,
}

/// What `walk` needs to know of a node's surroundings: whether an `&` follows it and
/// whether its parent is a pipeline. Read for every node in one pass, since asking the
/// tree for a node's parent or next sibling walks down from the root each time, which is
/// quadratic in a long list (PR #55, Greptile).
#[derive(Clone, Copy, Default)]
struct Place {
    backgrounded: bool,
    in_pipeline: bool,
}

/// Every node's [`Place`] under `root`, without recursion.
fn places(root: Node) -> std::collections::HashMap<usize, Place> {
    let mut out = std::collections::HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.children(&mut cursor).collect();
        for (k, child) in children.iter().enumerate() {
            out.insert(
                child.id(),
                Place {
                    backgrounded: children.get(k + 1).is_some_and(|s| s.kind() == "&"),
                    in_pipeline: node.kind() == "pipeline",
                },
            );
            stack.push(*child);
        }
    }
    out
}

impl<'s> Walker<'s> {
    fn text(&self, n: Node) -> &'s str {
        &self.src[n.byte_range()]
    }

    fn walk(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let repeats = matches!(
            node.kind(),
            "for_statement" | "c_style_for_statement" | "while_statement" | "function_definition"
        );
        // A pipeline node has two commands or more; `cmd &` is followed by an `&` token.
        let place = self.places.get(&node.id()).copied().unwrap_or_default();
        let detaches = matches!(
            node.kind(),
            "subshell" | "pipeline" | "command_substitution" | "process_substitution"
        ) || place.backgrounded;
        // Each subshell, substitution, background job and pipeline member is a shell of
        // its own.
        let new_shell = matches!(
            node.kind(),
            "subshell" | "command_substitution" | "process_substitution"
        ) || place.backgrounded
            || place.in_pipeline;
        if new_shell {
            self.next_shell += 1;
            self.shell.push(self.next_shell);
        }
        self.repeating += usize::from(repeats);
        self.detaching += usize::from(detaches);
        // A construct that cannot be read is marked where it stands and the walk goes on,
        // so a doubt never hides the rest of the line (Task 12b).
        let walked = self
            .walk_node(node, redirects)
            .or_else(|e| self.refused_node(node, e));
        self.repeating -= usize::from(repeats);
        self.detaching -= usize::from(detaches);
        if new_shell {
            self.shell.pop();
        }
        walked
    }

    /// Marks a construct `walk_node` refused, in the shell and lists it stands in. A `#`
    /// that tree-sitter reads as a comment but Bash as part of a word leaves the rest of
    /// its line to Bash as more of the command line, so that text is read as a script of
    /// its own.
    fn refused_node(&mut self, node: Node, e: Unparseable) -> Result<(), Unparseable> {
        let substitutions = if node.kind() == "comment" {
            let rest = self.text(node).strip_prefix('#').unwrap_or_default();
            vec![rest.to_owned()]
        } else {
            Vec::new()
        };
        self.push(SimpleCommand {
            non_literal: true,
            refused: Some(e.reason),
            substitutions,
            ..Default::default()
        });
        Ok(())
    }

    /// Marks a refusal of the whole script.
    fn refuse(&mut self, why: impl Into<String>) {
        self.push(SimpleCommand {
            non_literal: true,
            refused: Some(why.into()),
            ..Default::default()
        });
    }

    fn walk_node(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let kind = node.kind();
        if !node.is_named() {
            return Ok(());
        }
        match kind {
            "comment" => {
                // `\ #` is an escaped blank inside a word, so Bash reads the `#` as part
                // of that word, not as the start of a comment.
                let before = &self.src[..node.start_byte()];
                if let Some(blank) = before.strip_suffix([' ', '\t']) {
                    let run = blank.len() - blank.trim_end_matches('\\').len();
                    if run % 2 == 1 {
                        return Err(unparseable(
                            "a `#` after an escaped blank is part of a word, not a comment",
                        ));
                    }
                }
                return Ok(());
            }
            "process_substitution" => {
                return Err(unparseable("process substitution is not supported"));
            }
            // `$(< file)` reads the file: tree-sitter gives the substitution the redirect and
            // no command, so an empty command carries it to the checks.
            "command_substitution" => {
                let mut cursor = node.walk();
                let redirect_nodes: Vec<Node> = node
                    .children_by_field_name("redirect", &mut cursor)
                    .collect();
                // A doubt about its words marks the command rather than failing the
                // reading, so the rest of the line is still checked.
                if !redirect_nodes.is_empty() {
                    let mut collected = Vec::new();
                    let mut extras = Vec::new();
                    let mut unparsed = None;
                    for r in &redirect_nodes {
                        if let Err(e) = self.collect_redirect(*r, &mut collected, &mut extras) {
                            unparsed.get_or_insert(e.reason);
                        }
                    }
                    if !extras.is_empty() {
                        unparsed.get_or_insert(
                            "words after the redirect of a `$(< file)` substitution".to_owned(),
                        );
                    }
                    let non_literal = unparsed.is_some()
                        || redirect_nodes.iter().any(|r| !self.redirect_literal(*r));
                    self.push(SimpleCommand {
                        redirects: collected,
                        non_literal,
                        unparsed_script: unparsed,
                        ..Default::default()
                    });
                }
            }
            // Bash runs a backtick command in an unquoted heredoc body; tree-sitter leaves
            // it as text, so an empty command carries each as a nested script. A body that
            // cannot be split with certainty marks that command instead, as a nested
            // script that does not parse does, and the walk goes on, so the rest of the
            // line is still checked.
            "heredoc_body" => {
                let (substitutions, unparsed_script) = match self.heredoc_backticks(node) {
                    Ok(s) => (s, None),
                    Err(e) => (Vec::new(), Some(e.reason)),
                };
                if !substitutions.is_empty() || unparsed_script.is_some() {
                    self.push(SimpleCommand {
                        non_literal: true,
                        substitutions,
                        unparsed_script,
                        heredoc: Some(self.heredoc_label(node)),
                        ..Default::default()
                    });
                }
                if node.named_child_count() == 0 {
                    let t = self.text(node);
                    self.code_text |= t.contains("$(") || t.contains("${") || t.contains('`');
                }
            }
            "command" => return self.command(node, redirects),
            "list" => return self.list(node, redirects),
            "declaration_command" | "unset_command" => return self.declaration(node, redirects),
            "variable_assignment" => {
                let assignments = self.assignments(node);
                let non_literal = !self.assignment_literal(node);
                self.push(SimpleCommand {
                    assignments,
                    redirects: redirects.to_vec(),
                    non_literal,
                    ..Default::default()
                });
                return self.walk_children(node, redirects);
            }
            "variable_assignments" => {
                let assignments = named_children(node)
                    .filter(|c| c.kind() == "variable_assignment")
                    .flat_map(|c| self.assignments(c))
                    .collect();
                let non_literal = named_children(node)
                    .filter(|c| c.kind() == "variable_assignment")
                    .any(|c| !self.assignment_literal(c));
                self.push(SimpleCommand {
                    assignments,
                    non_literal,
                    redirects: redirects.to_vec(),
                    ..Default::default()
                });
                return self.walk_children(node, redirects);
            }
            "redirected_statement" => {
                let mut inherited = redirects.to_vec();
                let mut extras = Vec::new();
                let mut cursor = node.walk();
                let redirect_nodes: Vec<Node> = node
                    .children_by_field_name("redirect", &mut cursor)
                    .collect();
                for r in &redirect_nodes {
                    self.collect_redirect(*r, &mut inherited, &mut extras)?;
                    self.walk_children(*r, redirects)?;
                }
                let Some(body) = node.child_by_field_name("body") else {
                    // `` `< file` `` and `$(< a > b)`: a substitution of redirects alone opens
                    // each, and the first reads its file.
                    if extras.is_empty()
                        && node
                            .parent()
                            .is_some_and(|p| p.kind() == "command_substitution")
                    {
                        let non_literal = redirect_nodes.iter().any(|r| !self.redirect_literal(*r));
                        self.push(SimpleCommand {
                            redirects: inherited,
                            non_literal,
                            ..Default::default()
                        });
                        return Ok(());
                    }
                    return Err(unparseable("a redirect without a command"));
                };
                if extras.is_empty() {
                    return self.walk_redirected(body, &inherited);
                }
                if body.kind() != "command" {
                    return Err(unparseable(
                        "words after the redirect of a compound command",
                    ));
                }
                // The command is pushed first, before anything nested in it.
                let at = self.out.len();
                self.walk_redirected(body, &inherited)?;
                for e in extras {
                    let (word, literal) = (self.word(e), self.literal(e));
                    let c = &mut self.out[at];
                    c.argv.push(word);
                    c.non_literal |= !literal;
                }
                return Ok(());
            }
            "function_definition" => {
                // A function named `cd` makes no `cd` after it certain to move the shell.
                if let Some(name) = node.child_by_field_name("name") {
                    self.defines.push(self.text(name).to_owned());
                } else {
                    self.defines.push(String::new());
                }
                // The definition's redirects apply to its body whenever it is called.
                let mut inherited = redirects.to_vec();
                let mut cursor = node.walk();
                let redirect_nodes: Vec<Node> = node
                    .children_by_field_name("redirect", &mut cursor)
                    .collect();
                let mut extras = Vec::new();
                for r in &redirect_nodes {
                    self.collect_redirect(*r, &mut inherited, &mut extras)?;
                    self.walk_children(*r, redirects)?;
                }
                if !extras.is_empty() {
                    return Err(unparseable(
                        "words after the redirect of a function definition",
                    ));
                }
                let Some(body) = node.child_by_field_name("body") else {
                    return Err(unparseable("a function without a body"));
                };
                return self.walk_redirected(body, &inherited);
            }
            "for_statement" => {
                // `for PATH in ...` assigns the loop variable.
                if let Some(var) = node.child_by_field_name("variable") {
                    let mut cursor = node.walk();
                    let value_nodes: Vec<Node> =
                        node.children_by_field_name("value", &mut cursor).collect();
                    touching_words(&value_nodes)?;
                    let name = self.text(var).to_owned();
                    // One assignment per value, so each is checked as a path.
                    let mut assignments: Vec<(String, String)> = value_nodes
                        .iter()
                        .map(|v| (name.clone(), self.word(*v)))
                        .collect();
                    if assignments.is_empty() {
                        assignments.push((name, String::new()));
                    }
                    let non_literal = value_nodes.iter().any(|v| !self.literal(*v));
                    self.push(SimpleCommand {
                        assignments,
                        non_literal,
                        ..Default::default()
                    });
                }
                return self.walk_children(node, redirects);
            }
            "ansi_c_string" => {
                let Some(value) = decode_ansi_c(self.text(node)) else {
                    return Err(unparseable(format!(
                        "the ANSI-C string `{}` has an escape this policy does not decode",
                        self.text(node)
                    )));
                };
                self.code_text |=
                    value.contains("$(") || value.contains("${") || value.contains('`');
            }
            "raw_string" | "word" | "string_content" | "heredoc_content" => {
                if node.named_child_count() == 0 {
                    let t = self.text(node);
                    self.code_text |= t.contains("$(") || t.contains("${") || t.contains('`');
                }
            }
            // Arithmetic evaluates variable values as expressions, recursively, and an
            // array subscript in such a value runs command substitutions. So arithmetic
            // may hold only literals.
            "arithmetic_expansion" => {
                self.evaluates = true;
                self.literal_arithmetic(node)?;
            }
            "c_style_for_statement" => {
                self.evaluates = true;
                for field in ["initializer", "condition", "update"] {
                    let mut cursor = node.walk();
                    let parts: Vec<Node> =
                        node.children_by_field_name(field, &mut cursor).collect();
                    for part in parts {
                        self.literal_operand(part)?;
                    }
                }
            }
            "compound_statement" if self.text(node).starts_with("((") => {
                self.evaluates = true;
                self.literal_arithmetic(node)?;
            }
            "test_command" => {
                self.evaluates = true;
                self.test_arithmetic(node)?;
            }
            "subscript" => {
                self.evaluates = true;
                if let Some(index) = node.child_by_field_name("index") {
                    let t = self.text(index);
                    if t != "@" && t != "*" {
                        self.literal_operand(index)?;
                    }
                }
            }
            "binary_expression"
            | "unary_expression"
            | "postfix_expression"
            | "ternary_expression"
            | "parenthesized_expression" => self.evaluates = true,
            "expansion" => {
                // Only `${NAME}` and `${@}`-style plain parameters. Offsets, lengths,
                // defaults, indirection, transforms and subscripts are refused.
                let t = self.text(node);
                let body = t
                    .strip_prefix("${")
                    .and_then(|b| b.strip_suffix('}'))
                    .unwrap_or("");
                let plain_name = body
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                let special = body.len() == 1 && "@*#?$!-0123456789".contains(body)
                    || (!body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()));
                if !(plain_name || special) {
                    return Err(unparseable(format!(
                        "the parameter expansion `{t}` is not a plain `${{NAME}}`"
                    )));
                }
            }
            _ => {}
        }
        if !KNOWN_KINDS.contains(&kind) {
            return Err(unparseable(format!("unsupported shell construct `{kind}`")));
        }
        self.walk_children(node, redirects)
    }

    /// Refuses arithmetic whose operand `node` is anything but numbers and operators.
    fn literal_operand(&self, node: Node) -> Result<(), Unparseable> {
        self.literal_nodes(vec![node])
    }

    /// Refuses arithmetic below `node` that holds anything but numbers and operators.
    fn literal_arithmetic(&self, node: Node) -> Result<(), Unparseable> {
        self.literal_nodes(named_children(node).collect())
    }

    fn literal_nodes(&self, mut stack: Vec<Node>) -> Result<(), Unparseable> {
        let literal = |n: Node| match n.kind() {
            "number"
            | "binary_expression"
            | "unary_expression"
            | "parenthesized_expression"
            | "ternary_expression"
            | "comment" => true,
            "word" => self.text(n).bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        };
        while let Some(n) = stack.pop() {
            if !literal(n) {
                return Err(unparseable(format!(
                    "arithmetic reads `{}`, which Bash evaluates as code",
                    self.text(n)
                )));
            }
            stack.extend(named_children(n));
        }
        Ok(())
    }

    /// `[[ ]]` compares `-eq`, `-lt` and the like arithmetically, and `-v` evaluates a
    /// subscript.
    fn test_arithmetic(&self, node: Node) -> Result<(), Unparseable> {
        let mut stack: Vec<Node> = named_children(node).collect();
        while let Some(n) = stack.pop() {
            if n.kind() == "command_substitution" {
                continue;
            }
            let op = n
                .child_by_field_name("operator")
                .map(|o| self.text(o))
                .unwrap_or_default();
            match n.kind() {
                "binary_expression"
                    if matches!(op, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") =>
                {
                    for side in ["left", "right"] {
                        if let Some(operand) = n.child_by_field_name(side)
                            && !(operand.kind() == "number"
                                || self.text(operand).bytes().all(|b| b.is_ascii_digit()))
                        {
                            return Err(unparseable(
                                "an arithmetic comparison in `[[ ]]` reads a variable, which Bash evaluates as code",
                            ));
                        }
                    }
                }
                "unary_expression"
                    if op == "-v"
                        && (self.text(n).contains('[')
                            || named_children(n)
                                .filter(|c| c.kind() != "test_operator")
                                .any(|c| !self.literal(c))) =>
                {
                    return Err(unparseable(
                        "`[[ -v` with a subscript or a non-literal operand evaluates code",
                    ));
                }
                _ => {}
            }
            stack.extend(named_children(n));
        }
        Ok(())
    }

    fn walk_children(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let children: Vec<Node> = named_children(node).collect();
        for c in children {
            self.walk(c, redirects)?;
        }
        Ok(())
    }

    fn push(&mut self, mut c: SimpleCommand) {
        c.repeats |= self.repeating > 0;
        c.detached |= self.detaching > 0;
        c.shell = self.shell.clone();
        c.lists = self.lists.clone();
        c.defines = std::mem::take(&mut self.defines);
        self.out.push(c);
    }

    /// An and-or list: each element walked with its place in the list.
    fn list(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let mut elems: Vec<(Node, ListOp)> = Vec::new();
        let mut others: Vec<Node> = Vec::new();
        flatten_list(node, &mut elems, &mut others);
        self.next_list += 1;
        let list = self.next_list;
        let mut last_or = None;
        for (k, (elem, op)) in elems.into_iter().enumerate() {
            let k = k as u32;
            if op == ListOp::Or {
                last_or = Some(k);
            }
            let whole = elem.kind() == "command"
                || (elem.kind() == "redirected_statement"
                    && elem
                        .child_by_field_name("body")
                        .is_some_and(|b| b.kind() == "command"));
            self.lists.push(ListPos {
                list,
                elem: k,
                op,
                whole,
                last_or,
            });
            let walked = self.walk(elem, redirects);
            self.lists.pop();
            walked?;
        }
        for n in others {
            self.walk(n, redirects)?;
        }
        Ok(())
    }

    fn command(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let mut c = SimpleCommand {
            redirects: redirects.to_vec(),
            ..Default::default()
        };
        let children: Vec<Node> = named_children(node).collect();
        for &child in &children {
            match child.kind() {
                "variable_assignment" => {
                    c.non_literal |= !self.assignment_literal(child);
                    c.assignments.extend(self.assignments(child));
                }
                "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                    c.non_literal |= !self.redirect_literal(child);
                    let mut extras = Vec::new();
                    self.collect_redirect(child, &mut c.redirects, &mut extras)?;
                    for e in extras {
                        c.non_literal |= !self.literal(e);
                        c.argv.push(self.word(e));
                    }
                }
                "comment" => {}
                "command_name" => match child.named_child(0) {
                    Some(w) => {
                        c.non_literal |= !self.literal(w);
                        c.argv.push(self.word(w));
                    }
                    None => return Err(unparseable("a command without a name")),
                },
                _ => {
                    c.non_literal |= !self.literal(child);
                    c.argv.push(self.word(child));
                }
            }
        }
        touching_words(&children)?;
        // tree-sitter reads `coproc` as an ordinary command and splits a compound body
        // (`coproc NAME { ...; }`) into words, so such a body cannot be checked.
        if c.argv.first().is_some_and(|n| basename(n) == "coproc")
            && c.argv.iter().skip(1).take(2).any(|w| {
                matches!(
                    w.as_str(),
                    "{" | "("
                        | "(("
                        | "[["
                        | "if"
                        | "while"
                        | "until"
                        | "for"
                        | "case"
                        | "select"
                        | "function"
                )
            })
        {
            return Err(unparseable(
                "`coproc` with a compound command is not supported",
            ));
        }
        self.push(c);
        self.walk_parts(&children, redirects)
    }

    /// Walks a command's parts for nested commands. Its own assignments are already
    /// recorded on it, so only their values are walked.
    fn walk_parts(&mut self, parts: &[Node], redirects: &[Redirect]) -> Result<(), Unparseable> {
        for &part in parts {
            if part.kind() == "variable_assignment" {
                self.walk_children(part, redirects)?;
            } else {
                self.walk(part, redirects)?;
            }
        }
        Ok(())
    }

    fn declaration(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let keyword = node.child(0).map(|k| self.text(k)).unwrap_or_default();
        let mut c = SimpleCommand {
            argv: vec![keyword.to_owned()],
            redirects: redirects.to_vec(),
            ..Default::default()
        };
        for child in named_children(node) {
            match child.kind() {
                "variable_assignment" => {
                    c.non_literal |= !self.assignment_literal(child);
                    let (name, value) = self.assignment(child);
                    c.argv.push(format!("{name}={value}"));
                    c.assignments.extend(self.assignments(child));
                }
                "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                    c.non_literal |= !self.redirect_literal(child);
                    let mut extras = Vec::new();
                    self.collect_redirect(child, &mut c.redirects, &mut extras)?;
                    for e in extras {
                        c.non_literal |= !self.literal(e);
                        c.argv.push(self.word(e));
                    }
                }
                "comment" => {}
                _ => {
                    c.non_literal |= !self.literal(child);
                    c.argv.push(self.word(child));
                }
            }
        }
        let children: Vec<Node> = named_children(node).collect();
        touching_words(&children)?;
        self.push(c);
        self.walk_parts(&children, redirects)
    }

    /// The backtick commands of a heredoc body, as the scripts Bash runs: none for a
    /// quoted delimiter, whose body is data. Within the body a backslash escapes `\\`, `$`,
    /// a backtick and a newline, and inside a backtick command it is removed before
    /// `\\`, `$` and a backtick. A backtick left unclosed, or one in a body where
    /// tree-sitter also found a `$(...)`, which may hold or cross it, is an error, which
    /// the caller records on the command rather than failing the reading.
    /// The heredoc whose body is `body` as written on its command's line: the command, if
    /// the heredoc redirects one, then the operator and delimiter (`cat <<EOF`).
    fn heredoc_label(&self, body: Node) -> String {
        let Some(redirect) = body.parent() else {
            return "a heredoc".to_owned();
        };
        let start = named_children(redirect).find(|c| c.kind() == "heredoc_start");
        let end = start.map_or(redirect.start_byte(), |s| s.end_byte());
        let op = self.src[redirect.start_byte()..end].trim();
        let command = redirect
            .parent()
            .filter(|p| p.kind() == "redirected_statement")
            .and_then(|p| p.child_by_field_name("body"))
            .map(|c| self.text(c).lines().next().unwrap_or("").trim());
        match command {
            Some(c) if !c.is_empty() => format!("{c} {op}"),
            _ => op.to_owned(),
        }
    }

    fn heredoc_backticks(&self, body: Node) -> Result<Vec<String>, Unparseable> {
        let quoted = body
            .parent()
            .and_then(|r| named_children(r).find(|c| c.kind() == "heredoc_start"))
            .is_some_and(|start| self.text(start).contains(['\'', '"', '\\']));
        let text = self.text(body);
        if quoted || !text.contains('`') {
            return Ok(Vec::new());
        }
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if n.kind() == "command_substitution" {
                return Err(unparseable(
                    "a heredoc body holds both a backtick and a `$(...)` substitution",
                ));
            }
            stack.extend(named_children(n));
        }
        let mut scripts = Vec::new();
        let mut open: Option<String> = None;
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            match (ch, open.as_mut()) {
                ('\\', None) => {
                    chars.next();
                }
                ('\\', Some(script)) => match chars.next() {
                    Some(c @ ('\\' | '$' | '`')) => script.push(c),
                    Some(c) => {
                        script.push('\\');
                        script.push(c);
                    }
                    None => script.push('\\'),
                },
                ('`', None) => open = Some(String::new()),
                ('`', Some(_)) => scripts.extend(open.take()),
                (c, Some(script)) => script.push(c),
                (_, None) => {}
            }
        }
        if open.is_some() {
            return Err(unparseable("a heredoc body holds an unclosed backtick"));
        }
        Ok(scripts)
    }

    /// Walks a redirected body. If it yields no simple command (`[[ ]]`, `(( ))`), an
    /// empty command carries the redirects so they are still checked.
    fn walk_redirected(&mut self, body: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let before = self.out.len();
        self.walk(body, redirects)?;
        if self.out.len() == before {
            self.push(SimpleCommand {
                redirects: redirects.to_vec(),
                ..Default::default()
            });
        }
        Ok(())
    }

    /// Whether a word node is a literal: no expansion or substitution, no unquoted glob
    /// character, no brace expansion, and not `~+` or `~-`.
    fn literal(&self, node: Node) -> bool {
        let braces_fixed = |value: &str| {
            crate::paths::expand_braces(value, 2).is_some_and(|v| v.len() == 1 && v[0] == value)
        };
        match node.kind() {
            "number" | "raw_string" => true,
            "ansi_c_string" => decode_ansi_c(self.text(node)).is_some(),
            "word" => unquoted_literal(self.text(node)) && braces_fixed(&self.word(node)),
            "string" => named_children(node).all(|c| c.kind() == "string_content"),
            "concatenation" => {
                named_children(node).all(|c| self.literal(c)) && braces_fixed(&self.word(node))
            }
            "command_name" => node.named_child(0).is_some_and(|w| self.literal(w)),
            _ => false,
        }
    }

    fn assignment_literal(&self, node: Node) -> bool {
        node.child_by_field_name("value")
            .is_none_or(|v| self.literal(v))
            && node
                .child_by_field_name("name")
                .is_none_or(|n| n.kind() == "variable_name")
    }

    /// A herestring's word must be a literal; a file redirect's target is checked by
    /// [`Redirect::is_risky`]; a heredoc body is data.
    fn redirect_literal(&self, node: Node) -> bool {
        match node.kind() {
            "herestring_redirect" => named_children(node).last().is_none_or(|w| self.literal(w)),
            "file_redirect" => node
                .child_by_field_name("destination")
                .is_none_or(|d| self.literal(d)),
            _ => true,
        }
    }

    /// An assignment as written, then one per element of an array value (`a=(x y)`), so
    /// each element, which Bash expands as a word, is checked as a path, as `for` values are.
    fn assignments(&self, node: Node) -> Vec<(String, String)> {
        let whole = self.assignment(node);
        let elements: Vec<(String, String)> = node
            .child_by_field_name("value")
            .filter(|v| v.kind() == "array")
            .map(|v| {
                named_children(v)
                    .filter(|e| e.kind() != "comment")
                    .map(|e| (whole.0.clone(), self.word(e)))
                    .collect()
            })
            .unwrap_or_default();
        [vec![whole], elements].concat()
    }

    fn assignment(&self, node: Node) -> (String, String) {
        let name = node
            .child_by_field_name("name")
            .map(|n| self.text(n).to_owned())
            .unwrap_or_default();
        let value = node
            .child_by_field_name("value")
            .map(|v| self.word(v))
            .unwrap_or_default();
        (name, value)
    }

    /// Records a redirect node: its redirect, any redirect on the same heredoc line, and
    /// the words tree-sitter attached to it that Bash reads as the command's arguments
    /// (`git >/dev/null push` runs `git push`; `cat <<EOF x` reads `x`).
    fn collect_redirect<'t>(
        &self,
        node: Node<'t>,
        redirects: &mut Vec<Redirect>,
        extras: &mut Vec<Node<'t>>,
    ) -> Result<(), Unparseable> {
        redirects.push(self.redirect(node));
        let mut cursor = node.walk();
        match node.kind() {
            "file_redirect" => {
                let dests: Vec<Node> = node
                    .children_by_field_name("destination", &mut cursor)
                    .collect();
                touching_words(&dests)?;
                extras.extend(dests.into_iter().skip(1));
            }
            "heredoc_redirect" => {
                let args: Vec<Node> = node
                    .children_by_field_name("argument", &mut cursor)
                    .collect();
                touching_words(&args)?;
                extras.extend(args);
                let nested: Vec<Node> = node
                    .children_by_field_name("redirect", &mut cursor)
                    .collect();
                for r in nested {
                    self.collect_redirect(r, redirects, extras)?;
                }
            }
            "herestring_redirect" => {
                let words: Vec<Node> = named_children(node)
                    .filter(|c| c.kind() != "file_descriptor")
                    .collect();
                touching_words(&words)?;
                extras.extend(words.into_iter().skip(1));
            }
            _ => {}
        }
        Ok(())
    }

    fn redirect(&self, node: Node) -> Redirect {
        match node.kind() {
            "heredoc_redirect" => {
                let op = if self.text(node).starts_with("<<-") {
                    "<<-"
                } else {
                    "<<"
                };
                let target = named_children(node)
                    .find(|c| c.kind() == "heredoc_start")
                    .map(|c| self.text(c).to_owned())
                    .unwrap_or_default();
                Redirect {
                    op: op.to_owned(),
                    target,
                }
            }
            "herestring_redirect" => {
                let target = named_children(node)
                    .last()
                    .map(|c| self.word(c))
                    .unwrap_or_default();
                Redirect {
                    op: "<<<".to_owned(),
                    target,
                }
            }
            _ => {
                let mut op = String::new();
                let mut cursor = node.walk();
                for c in node.children(&mut cursor) {
                    if !c.is_named() {
                        op.push_str(self.text(c));
                    }
                }
                let target = node
                    .child_by_field_name("destination")
                    .map(|d| self.word(d))
                    .unwrap_or_default();
                Redirect { op, target }
            }
        }
    }

    /// A word's value after quote removal. Expansions and substitutions keep their source text.
    fn word(&self, node: Node) -> String {
        let text = self.text(node);
        match node.kind() {
            "word" | "number" => unescape_unquoted(text),
            "raw_string" => text
                .get(1..text.len().saturating_sub(1))
                .unwrap_or_default()
                .to_owned(),
            // Checked in `walk`: an undecodable string makes the command unparseable.
            "ansi_c_string" => decode_ansi_c(text).unwrap_or_default(),
            "string" => {
                let inner_start = node.start_byte() + 1;
                let inner_end = node.end_byte().saturating_sub(1).max(inner_start);
                self.joined(node, inner_start, inner_end, true)
            }
            "concatenation" => self.joined(node, node.start_byte(), node.end_byte(), false),
            "command_name" => node
                .named_child(0)
                .map(|w| self.word(w))
                .unwrap_or_default(),
            _ => text.to_owned(),
        }
    }

    /// Joins the values of `node`'s named children with the text between them.
    fn joined(&self, node: Node, start: usize, end: usize, in_double_quotes: bool) -> String {
        let mut out = String::new();
        let mut pos = start;
        let gap = |s: &str| {
            if in_double_quotes {
                unescape_double_quoted(s)
            } else {
                s.to_owned()
            }
        };
        for child in named_children(node) {
            if child.start_byte() > pos {
                out.push_str(&gap(&self.src[pos..child.start_byte()]));
            }
            if child.kind() == "string_content" {
                out.push_str(&unescape_double_quoted(self.text(child)));
            } else {
                out.push_str(&self.word(child));
            }
            pos = child.end_byte();
        }
        if end > pos {
            out.push_str(&gap(&self.src[pos..end]));
        }
        out
    }
}

/// Every named node kind of tree-sitter-bash 0.25 except `process_substitution`. A kind
/// outside this list (from a newer grammar) is refused rather than guessed at.
const KNOWN_KINDS: &[&str] = &[
    "program",
    "list",
    "pipeline",
    "subshell",
    "compound_statement",
    "if_statement",
    "elif_clause",
    "else_clause",
    "case_statement",
    "case_item",
    "while_statement",
    "for_statement",
    "c_style_for_statement",
    "do_group",
    "function_definition",
    "negated_command",
    "test_command",
    "test_operator",
    "redirected_statement",
    "file_redirect",
    "file_descriptor",
    "heredoc_redirect",
    "heredoc_start",
    "heredoc_body",
    "heredoc_content",
    "heredoc_end",
    "herestring_redirect",
    "command",
    "command_name",
    "declaration_command",
    "unset_command",
    "variable_assignment",
    "variable_assignments",
    "variable_name",
    "special_variable_name",
    "word",
    "number",
    "string",
    "string_content",
    "raw_string",
    "ansi_c_string",
    "translated_string",
    "concatenation",
    "simple_expansion",
    "expansion",
    "command_substitution",
    "arithmetic_expansion",
    "subscript",
    "array",
    "brace_expression",
    "binary_expression",
    "unary_expression",
    "postfix_expression",
    "ternary_expression",
    "parenthesized_expression",
    "regex",
    "extglob_pattern",
    "comment",
];

/// Refuses two word nodes of one command that touch in the source. tree-sitter splits
/// `'.'\env` after the quoted part, but Bash reads one word, `.env`.
fn touching_words(children: &[Node]) -> Result<(), Unparseable> {
    let word = |n: &Node| {
        !matches!(
            n.kind(),
            "variable_assignment"
                | "file_redirect"
                | "heredoc_redirect"
                | "herestring_redirect"
                | "comment"
        )
    };
    for pair in children.windows(2) {
        if word(&pair[0]) && word(&pair[1]) && pair[0].end_byte() == pair[1].start_byte() {
            return Err(unparseable(
                "two parts of one word were parsed as separate words",
            ));
        }
    }
    Ok(())
}

fn named_children(node: Node) -> impl Iterator<Item = Node> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i as u32))
}

/// Whether unquoted word text has no glob character outside a backslash escape and does
/// not start with `~+` or `~-`.
fn unquoted_literal(text: &str) -> bool {
    if text.starts_with("~+") || text.starts_with("~-") {
        return false;
    }
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '*' | '?' | '[' => return false,
            _ => {}
        }
    }
    true
}

/// Backslash removal outside quotes: `\x` is `x`, and a backslash-newline disappears.
fn unescape_unquoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\n') | None => {}
                Some(n) => out.push(n),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Backslash removal inside double quotes, where only `$`, `` ` ``, `"`, `\` and newline
/// are escapable.
fn unescape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('$' | '`' | '"' | '\\') => out.push(chars.next().unwrap_or_default()),
                Some('\n') => {
                    chars.next();
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Refuses a backslash-newline that is not immediately preceded by a blank (space or
/// tab). Bash removes every backslash-newline outside single quotes before it splits
/// words, so `tr\<newline>ap` is `trap`, while tree-sitter splits the word there. Where
/// quoting or comments would decide whether the pair is removed, this does not try to
/// follow them: a blank before the backslash means the removal cannot join two parts of
/// a word, and tree-sitter treats such a pair as whitespace, as Bash does. A backslash
/// that is itself escaped (an even run before the newline) is a literal backslash.
fn check_continuations(cmd: &str) -> Result<(), Unparseable> {
    for (i, _) in cmd.match_indices("\\\n") {
        let before = &cmd[..i];
        let run = before.len() - before.trim_end_matches('\\').len();
        if run % 2 == 1 {
            continue;
        }
        if !before.ends_with([' ', '\t']) {
            return Err(unparseable(
                "a backslash-newline not preceded by a blank may join two parts of a word",
            ));
        }
    }
    Ok(())
}

/// The value of an ANSI-C string `$'...'` (given with its quotes), or `None` for an
/// escape outside the standard set or a byte outside ASCII. A NUL ends the value, as in
/// Bash.
fn decode_ansi_c(text: &str) -> Option<String> {
    let inner = text.strip_prefix("$'")?.strip_suffix('\'')?;
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    let digits = |chars: &mut std::iter::Peekable<std::str::Chars>, radix: u32, max: usize| {
        let mut v: u32 = 0;
        let mut n = 0;
        while n < max
            && let Some(d) = chars.peek().and_then(|c| c.to_digit(radix))
        {
            v = v * radix + d;
            chars.next();
            n += 1;
        }
        (n > 0).then_some(v)
    };
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let e = chars.next()?;
        let decoded = match e {
            'a' => '\u{7}',
            'b' => '\u{8}',
            'e' | 'E' => '\u{1b}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            '\\' | '\'' | '"' | '?' => e,
            '0'..='7' => {
                let mut v = e.to_digit(8)?;
                for _ in 0..2 {
                    match chars.peek().and_then(|c| c.to_digit(8)) {
                        Some(d) => {
                            v = v * 8 + d;
                            chars.next();
                        }
                        None => break,
                    }
                }
                ascii(v)?
            }
            'x' => ascii(digits(&mut chars, 16, 2)?)?,
            'u' => char::from_u32(digits(&mut chars, 16, 4)?)?,
            'U' => char::from_u32(digits(&mut chars, 16, 8)?)?,
            'c' => match chars.next()? {
                '?' => '\u{7f}',
                x if x.is_ascii() => char::from(x.to_ascii_uppercase() as u8 & 0x1f),
                _ => return None,
            },
            _ => return None,
        };
        if decoded == '\0' {
            break;
        }
        out.push(decoded);
    }
    Some(out)
}

fn ascii(v: u32) -> Option<char> {
    (v < 0x80).then(|| char::from(v as u8))
}

/// `-abc`, a bundle of short options.
pub(crate) fn is_short_cluster(a: &str) -> bool {
    a.len() > 1 && a.starts_with('-') && !a.starts_with("--")
}

/// The last path segment of a command name, folded ([`crate::paths::fold`]) because the
/// macOS file system opens names case-insensitively and folded: `/usr/bin/GIT` runs git,
/// and `ſudo` runs sudo. For checks that deny or ask: it names every ASCII command
/// [`basename_narrow`] names (a test pins this), and more.
pub(crate) fn basename(word: &str) -> String {
    crate::paths::fold(word.rsplit('/').next().unwrap_or(word))
}

/// The last path segment of a command name, only lowercased. For decisions that make a
/// command look safer (a known reader, a `cd`, the words that are program text rather
/// than paths), which must not widen to look-alikes.
pub(crate) fn basename_narrow(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_lowercase()
}

/// A word whose value Bash only knows at run time: an expansion, a substitution, a glob,
/// a brace expansion, or `~+` and `~-` (the current and previous directories).
pub(crate) fn is_dynamic(word: &str) -> bool {
    word.contains(['$', '`', '*', '?', '{'])
        || (word.contains('[') && word != "[")
        || word.starts_with("~+")
        || word.starts_with("~-")
}

/// A word holding an expansion or substitution, whose value only exists at run time.
pub(crate) fn has_expansion(word: &str) -> bool {
    word.contains(['$', '`']) || word.starts_with("~+") || word.starts_with("~-")
}

impl Redirect {
    /// A heredoc or herestring, whose target is data rather than a path.
    pub(crate) fn is_data(&self) -> bool {
        self.op.starts_with("<<")
    }

    /// A redirect to a network socket (`/dev/tcp/...`, `/dev/udp/...`). No mode approves
    /// one without a person.
    pub(crate) fn is_network(&self) -> bool {
        !self.is_data() && (self.target.contains("dev/tcp/") || self.target.contains("dev/udp/"))
    }

    /// A redirect to a network socket or to a target only known at run time (an
    /// expansion, a glob or braces). No allow rule approves one.
    pub(crate) fn is_risky(&self) -> bool {
        !self.is_data()
            && (self.is_network()
                || has_expansion(&self.target)
                || self.target.contains(['*', '?', '[', '{']))
    }

    /// The only redirects automatic approval accepts: output to `/dev/null`, input from a
    /// literal path, and file descriptor duplications such as `2>&1` and `>&-`. Heredocs
    /// and herestrings are not accepted.
    pub(crate) fn allows_approval(&self) -> bool {
        let fd = |t: &str| t.is_empty() || t == "-" || t.bytes().all(|b| b.is_ascii_digit());
        match self.op.as_str() {
            ">&" | "<&" => fd(&self.target) || self.target == "/dev/null",
            ">" | ">>" | ">|" | "&>" | "&>>" => self.target == "/dev/null",
            // Reading a literal file; the secret and Read-deny checks still apply.
            "<" => !self.is_risky(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strip {
    /// The wrappers an allow rule sees past: `timeout`, `time`, `nice`, `nohup`, `stdbuf`,
    /// `command`, `builtin`, `noglob` and a flagless `xargs`, each named by its exact bare
    /// word.
    Safe,
    /// Those plus `env`, `sudo`, `exec`, `xargs` with flags and package runners, each named
    /// by its exact bare word and with the options read as before folding. For decisions
    /// that make a command look safer (a known reader, a `cd`, words that are not paths):
    /// an agent's own `./nohup` or `/tmp/x/env` never strips down to one.
    Exact,
    /// The [`Strip::Exact`] wrappers known by their folded [`basename`], as the file system
    /// opens them (`/usr/bin/env`, `NOHUP`, `xargſ`), with short option clusters and the
    /// value options read in full. For detection only: deny and ask rules, the Denied class,
    /// nested shells, `xargs` and write targets. See [`command_candidates`] for options it
    /// cannot read.
    All,
}

/// `argv` without its leading wrappers.
pub(crate) fn strip_wrappers(argv: &[String], how: Strip) -> &[String] {
    match how {
        Strip::All => strip_detect(argv).0,
        Strip::Exact => strip_exact(argv, true),
        Strip::Safe => strip_exact(argv, false),
    }
}

/// Every argv a deny or ask rule or the Denied class must judge as a possible command:
/// `argv` without its wrappers ([`Strip::All`]), and, when a wrapper's options were not
/// all understood (or the reading before folding differs), every later word onward as a
/// command name too, as written and past wrappers (failing closed).
pub(crate) fn command_candidates(argv: &[String]) -> Vec<&[String]> {
    let (stripped, doubt, heads) = strip_detect_heads(argv);
    let mut out = vec![stripped];
    // Each wrapper on the way, as the command the reading before it took.
    out.extend(heads.into_iter().skip(1).map(|k| &argv[k..]));
    if let Some(from) = doubt {
        for k in from..argv.len().min(from + MAX_CANDIDATES) {
            out.extend([&argv[k..], strip_detect(&argv[k..]).0]);
        }
    }
    out
}

/// The words after those [`command_candidates`] reads in full, with the index of the
/// first: each may still be the command, and is matched cheaply, word by word, against
/// deny and ask rules and the Denied class.
pub(crate) fn overflow_tail(argv: &[String]) -> (usize, &[String]) {
    match strip_detect(argv).1 {
        Some(from) if argv.len() - from > MAX_CANDIDATES => {
            let at = from + MAX_CANDIDATES;
            (at, &argv[at..])
        }
        _ => (argv.len(), &[]),
    }
}

/// How many scripts past the candidates read in full are parsed and judged.
const MAX_TAIL_SCRIPTS: usize = 8;

/// The scripts that later words past [`command_candidates`]' cap may hand to a shell
/// (`sh -c`, `eval`, `trap`, `env -S`, the string wrappers and tmux, by folded name), up to
/// [`MAX_TAIL_SCRIPTS`]
/// distinct ones, to be parsed and judged as nested commands; and whether there were
/// more, or a string wrapper's options could not be read (re-review of PR #50). Nothing
/// is parsed here.
pub(crate) fn tail_scripts(argv: &[String]) -> (Vec<(String, Runs)>, bool) {
    let (at, tail) = overflow_tail(argv);
    let mut scripts: Vec<(String, Runs)> = Vec::new();
    let mut overflow = false;
    'words: for k in 0..tail.len() {
        let name = basename(&tail[k]);
        let string_wrapper = matches!(
            name.as_str(),
            "eval"
                | "trap"
                | "env"
                | "watch"
                | "npx"
                | "bunx"
                | "pnpx"
                | "npm"
                | "pnpm"
                | "yarn"
                | "bun"
                | "su"
                | "runuser"
                | "script"
                | "flock"
                | "tmux"
        );
        if !(SHELLS.contains(&name.as_str()) || string_wrapper) {
            continue;
        }
        let (found, unsure) = nested_of(&argv[at + k..]);
        overflow |= unsure;
        for (script, runs) in found {
            // Each is taken to start a process of its own, as before, and one run in a
            // tmux session to start in that session's directory.
            let runs = if runs == Runs::Elsewhere {
                Runs::Elsewhere
            } else {
                Runs::Child
            };
            if scripts.iter().any(|(s, r)| *s == script && *r == runs) {
                continue;
            }
            if scripts.len() >= MAX_TAIL_SCRIPTS {
                overflow = true;
                break 'words;
            }
            scripts.push((script, runs));
        }
    }
    (scripts, overflow)
}

/// How many later words [`command_candidates`] reads as possible commands. Past it,
/// [`too_many_candidates`] fails closed (PR #50 review, Greptile round 2).
const MAX_CANDIDATES: usize = 64;

/// Whether more words follow a wrapper whose options are not understood than
/// [`command_candidates`] reads: no rule or check can be sure what runs.
pub(crate) fn too_many_candidates(argv: &[String]) -> bool {
    strip_detect(argv)
        .1
        .is_some_and(|from| argv.len() - from > MAX_CANDIDATES)
}

const XARGS_VALUE: &[&str] = &[
    "-I",
    "-n",
    "-P",
    "-L",
    "-s",
    "-d",
    "-E",
    "-a",
    "--arg-file",
    "--delimiter",
    "--max-args",
    "--max-procs",
    "--max-lines",
    "--max-chars",
];
const SUDO_VALUE: &[&str] = &[
    "-u",
    "-g",
    "-h",
    "-p",
    "-C",
    "-D",
    "-r",
    "-t",
    "-U",
    "-T",
    "--user",
    "--group",
    "--host",
    "--prompt",
    "--chdir",
    "--role",
    "--type",
    "--other-user",
    "--command-timeout",
];

/// [`Strip::Exact`] and [`Strip::Safe`] (`all` false): wrappers by their exact bare word,
/// options read as before folding.
fn strip_exact(argv: &[String], all: bool) -> &[String] {
    let mut rest = argv;
    for _ in 0..16 {
        let Some(first) = rest.first() else { break };
        match exact_step(first, rest, all) {
            Some(n) if n < rest.len() => rest = &rest[n..],
            _ => break,
        }
    }
    rest
}

/// How many words the wrapper `key` at the head of `rest` takes, read as before folding.
fn exact_step(key: &str, rest: &[String], all: bool) -> Option<usize> {
    match key {
        "timeout" => skip_options(rest, &["-s", "-k", "--signal", "--kill-after"]).map(|i| i + 1),
        "time" => skip_options(rest, &[]),
        "nice" => skip_options(rest, &["-n", "--adjustment"]),
        "nohup" | "builtin" | "noglob" => Some(1),
        "stdbuf" => skip_options(rest, &["-i", "-o", "-e", "--input", "--output", "--error"]),
        "command" if matches!(rest.get(1).map(String::as_str), Some("-v" | "-V")) => None,
        "command" => skip_options(rest, &[]),
        "xargs" if rest.get(1).is_some_and(|a| !a.starts_with('-')) => Some(1),
        "xargs" if all => skip_options(rest, XARGS_VALUE),
        _ if !all => None,
        "env" => skip_env_exact(rest),
        "sudo" | "doas" => skip_options(rest, SUDO_VALUE),
        "exec" => skip_options(rest, &["-a"]),
        "setsid" | "chronic" | "coproc" => skip_options(rest, &[]),
        "ionice" => skip_options(
            rest,
            &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
        ),
        "watch" => skip_options(rest, &["-n", "--interval", "-q", "--equexit"]),
        "caffeinate" => skip_options(rest, &["-t", "-w"]),
        "npx" | "bunx" | "pnpx" => skip_options(rest, &["-p", "--package"]),
        "npm" | "pnpm" | "yarn" | "bun"
            if matches!(rest.get(1).map(String::as_str), Some("exec" | "dlx" | "x")) =>
        {
            skip_options(&rest[1..], &["-p", "--package"]).map(|i| i + 1)
        }
        _ => None,
    }
}

/// The index after a command's options, where `value_flags` take the next word.
fn skip_options(argv: &[String], value_flags: &[&str]) -> Option<usize> {
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            return Some(i + 1);
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        i += if value_flags.contains(&a.as_str()) {
            2
        } else {
            1
        };
    }
    Some(i)
}

fn skip_env_exact(argv: &[String]) -> Option<usize> {
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            return Some(i + 1);
        }
        if a == "-S" || a.starts_with("-S") || a.starts_with("--split-string") {
            // The command is inside a string; `nested_script` splits it.
            return None;
        }
        if matches!(a.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
            i += 2;
        } else if a.starts_with('-') || (a.contains('=') && !a.starts_with('=')) {
            i += 1;
        } else {
            break;
        }
    }
    Some(i)
}

/// A wrapper's options: those that take a value, and the known flags.
struct Opts {
    value: &'static [&'static str],
    flag: &'static [&'static str],
    /// `-5` is an option (nice's adjustment).
    numeric: bool,
}

const fn opts(value: &'static [&'static str], flag: &'static [&'static str]) -> Opts {
    Opts {
        value,
        flag,
        numeric: false,
    }
}

const NO_OPTS: Opts = opts(&[], &[]);
const TIMEOUT: Opts = opts(
    &["-s", "-k", "--signal", "--kill-after"],
    &[
        "--foreground",
        "--preserve-status",
        "-v",
        "--verbose",
        "-f",
        "-p",
    ],
);
const TIME: Opts = opts(
    &["-f", "-o", "--format", "--output"],
    &[
        "-p",
        "-a",
        "-v",
        "-q",
        "--append",
        "--verbose",
        "--portability",
        "--quiet",
    ],
);
const NICE: Opts = Opts {
    value: &["-n", "--adjustment"],
    flag: &[],
    numeric: true,
};
const STDBUF: Opts = opts(&["-i", "-o", "-e", "--input", "--output", "--error"], &[]);
const COMMAND: Opts = opts(&[], &["-p"]);
const XARGS: Opts = opts(
    XARGS_VALUE,
    &[
        "-0",
        "-t",
        "-p",
        "-r",
        "-x",
        "-o",
        "--null",
        "--verbose",
        "--interactive",
        "--no-run-if-empty",
        "--exit",
        "--open-tty",
        "--show-limits",
    ],
);
const SUDO: Opts = opts(
    SUDO_VALUE,
    &[
        "-A",
        "-B",
        "-b",
        "-E",
        "-H",
        "-i",
        "-K",
        "-k",
        "-n",
        "-P",
        "-S",
        "-s",
        "--askpass",
        "--bell",
        "--background",
        "--preserve-env",
        "--set-home",
        "--login",
        "--remove-timestamp",
        "--reset-timestamp",
        "--non-interactive",
        "--preserve-groups",
        "--stdin",
        "--shell",
    ],
);
const DOAS: Opts = opts(&["-u", "-C"], &["-n", "-s", "-L"]);
const EXEC: Opts = opts(&["-a"], &["-c", "-l"]);
const SETSID: Opts = opts(&[], &["-c", "-f", "-w", "--ctty", "--fork", "--wait"]);
const CHRONIC: Opts = opts(&[], &["-e", "-v", "-E"]);
const IONICE: Opts = opts(
    &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
    &["-t", "--ignore"],
);
const WATCH: Opts = opts(
    &["-n", "--interval", "-q", "--equexit"],
    &[
        "-b",
        "-c",
        "-C",
        "-d",
        "-e",
        "-g",
        "-t",
        "-w",
        "-x",
        "-p",
        "-r",
        "--beep",
        "--color",
        "--no-color",
        "--differences",
        "--errexit",
        "--chgexit",
        "--no-title",
        "--no-wrap",
        "--exec",
        "--precise",
        "--no-rerun",
    ],
);
const CHROOT: Opts = opts(&["--userspec", "--groups"], &["--skip-chdir"]);
const UNSHARE: Opts = opts(
    &[
        "-S",
        "-G",
        "-R",
        "-w",
        "--setuid",
        "--setgid",
        "--root",
        "--wd",
        "--propagation",
        "--setgroups",
        "--map-user",
        "--map-group",
        "--map-users",
        "--map-groups",
    ],
    &[
        "-m",
        "-u",
        "-i",
        "-n",
        "-p",
        "-U",
        "-C",
        "-T",
        "-f",
        "-r",
        "-c",
        "--mount",
        "--uts",
        "--ipc",
        "--net",
        "--pid",
        "--user",
        "--cgroup",
        "--time",
        "--fork",
        "--map-root-user",
        "--map-current-user",
        "--map-auto",
        "--mount-proc",
        "--kill-child",
        "--keep-caps",
    ],
);
const NSENTER: Opts = opts(
    &["-t", "-S", "-G", "--target", "--setuid", "--setgid"],
    &[
        "-a",
        "-m",
        "-u",
        "-i",
        "-n",
        "-p",
        "-U",
        "-C",
        "-T",
        "-r",
        "-w",
        "-F",
        "-Z",
        "--all",
        "--mount",
        "--uts",
        "--ipc",
        "--net",
        "--pid",
        "--user",
        "--cgroup",
        "--time",
        "--root",
        "--wd",
        "--no-fork",
        "--preserve-credentials",
        "--follow-context",
    ],
);
const TASKSET: Opts = opts(
    &[],
    &["-a", "-c", "-p", "--all-tasks", "--cpu-list", "--pid"],
);
const CHRT: Opts = opts(
    &[
        "-T",
        "-P",
        "-D",
        "--sched-runtime",
        "--sched-period",
        "--sched-deadline",
    ],
    &[
        "-a",
        "-b",
        "-d",
        "-e",
        "-f",
        "-i",
        "-o",
        "-r",
        "-R",
        "-v",
        "--all-tasks",
        "--batch",
        "--deadline",
        "--ext",
        "--fifo",
        "--idle",
        "--other",
        "--rr",
        "--reset-on-fork",
        "--verbose",
    ],
);
const SYSTEMD_RUN: Opts = opts(
    &[
        "-u",
        "-p",
        "-E",
        "-M",
        "-H",
        "--unit",
        "--property",
        "--description",
        "--slice",
        "--setenv",
        "--uid",
        "--gid",
        "--nice",
        "--working-directory",
        "--machine",
        "--host",
        "--on-active",
        "--on-boot",
        "--on-calendar",
        "--timer-property",
        "--path-property",
        "--socket-property",
    ],
    &[
        "-t",
        "-P",
        "-q",
        "-G",
        "-r",
        "-d",
        "--user",
        "--system",
        "--scope",
        "--pty",
        "--pipe",
        "--quiet",
        "--wait",
        "--collect",
        "--no-block",
        "--same-dir",
        "--remain-after-exit",
        "--send-sighup",
        "--no-ask-password",
    ],
);
const SCREEN: Opts = opts(
    &["-S", "-c", "-e", "-h", "-p", "-T", "-t", "-X", "-Logfile"],
    &[
        "-a", "-A", "-d", "-D", "-f", "-i", "-l", "-L", "-m", "-O", "-q", "-r", "-R", "-U", "-x",
        "-wipe",
    ],
);
const PKEXEC: Opts = opts(
    &["--user", "-u"],
    &["--disable-internal-agent", "--keep-cwd"],
);
const RUNUSER: Opts = opts(
    &[
        "-u",
        "-g",
        "-G",
        "-c",
        "-s",
        "-w",
        "--user",
        "--group",
        "--supp-group",
        "--command",
        "--session-command",
        "--shell",
        "--whitelist-environment",
    ],
    &[
        "-l",
        "-m",
        "-p",
        "-P",
        "-f",
        "--login",
        "--preserve-environment",
        "--pty",
        "--fast",
    ],
);
const FLOCK: Opts = opts(
    &[
        "-w",
        "-E",
        "-c",
        "--timeout",
        "--wait",
        "--conflict-exit-code",
        "--command",
    ],
    &[
        "-s",
        "-x",
        "-e",
        "-n",
        "-u",
        "-o",
        "-F",
        "--shared",
        "--exclusive",
        "--nonblock",
        "--nb",
        "--unlock",
        "--close",
        "--no-fork",
        "--verbose",
    ],
);
const CAFFEINATE: Opts = opts(&["-t", "-w"], &["-d", "-i", "-m", "-s", "-u"]);
const UV_RUN: Opts = opts(
    &[
        "-p",
        "-w",
        "--with",
        "--with-editable",
        "--with-requirements",
        "--python",
        "--project",
        "--directory",
        "--env-file",
        "--extra",
        "--group",
        "--package",
        "--index",
        "--index-url",
        "--from",
        "--spec",
    ],
    &[
        "-q",
        "-v",
        "--quiet",
        "--verbose",
        "--no-project",
        "--isolated",
        "--frozen",
        "--locked",
        "--no-sync",
        "--all-extras",
        "--no-dev",
    ],
);
const RUNNER: Opts = opts(
    &["-p", "--package"],
    &[
        "-y",
        "--yes",
        "-q",
        "--quiet",
        "--no-install",
        "--ignore-existing",
        "--no",
    ],
);
const ENV: Opts = opts(
    &["-u", "-C", "-P", "-a", "--unset", "--chdir", "--argv0"],
    &[
        "-i",
        "-0",
        "-v",
        "--ignore-environment",
        "--null",
        "--debug",
        "--list-signal-handling",
        "--default-signal",
        "--ignore-signal",
        "--block-signal",
    ],
);

/// [`Strip::All`]: `argv` without its leading wrappers, known by their folded basename,
/// and the index of the first word after a wrapper whose options were not all understood.
fn strip_detect(argv: &[String]) -> (&[String], Option<usize>) {
    let (rest, doubt, _) = strip_detect_heads(argv);
    (rest, doubt)
}

/// Where each wrapper [`Strip::All`] sees past starts in `argv`: the wrappers' own words,
/// never their options or values.
pub(crate) fn wrapper_heads(argv: &[String]) -> Vec<usize> {
    strip_detect_heads(argv).2
}

/// [`strip_detect`], with where each wrapper starts.
fn strip_detect_heads(argv: &[String]) -> (&[String], Option<usize>, Vec<usize>) {
    let mut heads = Vec::new();
    let mut rest = argv;
    let mut doubt: Option<usize> = None;
    let mut exhausted = true;
    for _ in 0..16 {
        let Some(first) = rest.first() else { break };
        let mut unsure = false;
        let key = basename(first);
        let next = match key.as_str() {
            "timeout" => read_options(rest, &TIMEOUT, &mut unsure).map(|i| i + 1),
            "time" => read_options(rest, &TIME, &mut unsure),
            "nice" => read_options(rest, &NICE, &mut unsure),
            "nohup" | "builtin" | "noglob" | "coproc" => read_options(rest, &NO_OPTS, &mut unsure),
            "stdbuf" => read_options(rest, &STDBUF, &mut unsure),
            "command"
                if rest
                    .get(1)
                    .is_some_and(|a| a.starts_with('-') && a.contains(['v', 'V'])) =>
            {
                None
            }
            "command" => read_options(rest, &COMMAND, &mut unsure),
            "xargs" => read_options(rest, &XARGS, &mut unsure),
            "env" => read_env(rest, &mut unsure),
            "sudo" => read_options(rest, &SUDO, &mut unsure),
            "doas" => read_options(rest, &DOAS, &mut unsure),
            "exec" => read_options(rest, &EXEC, &mut unsure),
            "setsid" => read_options(rest, &SETSID, &mut unsure),
            "chronic" => read_options(rest, &CHRONIC, &mut unsure),
            "ionice" => read_options(rest, &IONICE, &mut unsure),
            "watch" => read_options(rest, &WATCH, &mut unsure),
            "caffeinate" => read_options(rest, &CAFFEINATE, &mut unsure),
            // Package runners: `uv run`, `uv tool run`, `uvx`, `poetry`/`pipx`/`hatch
            // run` (PR #50 review, Greptile round 3).
            "uv" if rest.get(1).is_some_and(|w| w == "run") => {
                read_options(&rest[1..], &UV_RUN, &mut unsure).map(|i| i + 1)
            }
            "uv" if rest.get(1).is_some_and(|w| w == "tool")
                && rest.get(2).is_some_and(|w| w == "run") =>
            {
                read_options(&rest[2..], &UV_RUN, &mut unsure).map(|i| i + 2)
            }
            "uvx" => read_options(rest, &UV_RUN, &mut unsure),
            "poetry" | "pipx" | "hatch" if rest.get(1).is_some_and(|w| w == "run") => {
                read_options(&rest[1..], &UV_RUN, &mut unsure).map(|i| i + 1)
            }
            "pkexec" => read_options(rest, &PKEXEC, &mut unsure),
            // Wrappers that run an argv, for detection only (never `Strip::Safe` or
            // `Strip::Exact`). `busybox APPLET`, `chroot NEWROOT CMD`, `taskset MASK CMD`
            // and `chrt PRIO CMD` take one operand before the command.
            "busybox" => read_options(rest, &NO_OPTS, &mut unsure),
            "chroot" => read_options(rest, &CHROOT, &mut unsure).map(|i| i + 1),
            "unshare" => read_options(rest, &UNSHARE, &mut unsure),
            "nsenter" => read_options(rest, &NSENTER, &mut unsure),
            "taskset" => read_options(rest, &TASKSET, &mut unsure).map(|i| i + 1),
            "chrt" => read_options(rest, &CHRT, &mut unsure).map(|i| i + 1),
            "systemd-run" => read_options(rest, &SYSTEMD_RUN, &mut unsure),
            "screen" => read_options(rest, &SCREEN, &mut unsure),
            // `runuser -u USER CMD` runs CMD; without `-u` the next word is a user and
            // the rest goes to a shell, so the reading is in doubt.
            "runuser" => {
                let n = read_options(rest, &RUNUSER, &mut unsure);
                let by_user = rest[1..n.unwrap_or(1).min(rest.len())]
                    .iter()
                    .any(|o| o == "-u" || o.starts_with("--user"));
                unsure |= !by_user;
                n
            }
            // `flock [OPTIONS] FILE CMD...`; `-c CMD` is a string `nested_script` reads.
            "flock" => read_options(rest, &FLOCK, &mut unsure).map(|i| i + 1),
            _ if let Some(n) = package_runner(rest) => {
                read_options(&rest[n - 1..], &RUNNER, &mut unsure).map(|i| i + n - 1)
            }
            _ => None,
        };
        // Where the old reading of the options would take another word as the command,
        // the reading is in doubt too: detection holds under either. A wrapper the old
        // reading did not know (`exact_step` gives nothing) took itself as the command,
        // which [`command_candidates`] keeps as a candidate.
        let old = exact_step(&key, rest, true);
        if next.is_some() {
            heads.push(argv.len() - rest.len());
        }
        if unsure || (old.is_some() && old != next) {
            doubt.get_or_insert(argv.len() - rest.len() + 1);
        }
        match next {
            Some(n) if n < rest.len() => rest = &rest[n..],
            _ => {
                exhausted = false;
                break;
            }
        }
    }
    // More wrappers than are followed: every later word may be the command.
    if exhausted {
        doubt.get_or_insert(argv.len() - rest.len());
    }
    (rest, doubt, heads)
}

/// The index after a wrapper's options. A short cluster may bundle flags and end in an
/// option that takes the next word (`-tn 1`) or holds its value (`-n1`); a long option
/// may hold its value after `=`. `unsure` is set for an option not in `o`.
fn read_options(argv: &[String], o: &Opts, unsure: &mut bool) -> Option<usize> {
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            return Some(i + 1);
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        i += 1;
        i += read_option(a, o, unsure);
    }
    Some(i)
}

/// How many more words option `a` takes.
fn read_option(a: &str, o: &Opts, unsure: &mut bool) -> usize {
    if a.starts_with("--") {
        let (name, attached) = match a.split_once('=') {
            Some((n, _)) => (n, true),
            None => (a, false),
        };
        if o.value.contains(&name) {
            return usize::from(!attached);
        }
        if o.flag.contains(&name) {
            return 0;
        }
        // GNU accepts any unambiguous prefix of a long option (`--un` for `--unset`). The
        // tables may not list every option, so the reading stays in doubt.
        *unsure = true;
        let mut long = o.value.iter().chain(o.flag).filter(|l| l.starts_with(name));
        if name.len() > 2
            && let (Some(only), None) = (long.next(), long.next())
            && o.value.contains(only)
        {
            return usize::from(!attached);
        }
        return 0;
    }
    if o.numeric && a[1..].bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    for (k, ch) in a[1..].char_indices() {
        let short = format!("-{ch}");
        if o.value.contains(&short.as_str()) {
            return usize::from(k + ch.len_utf8() == a.len() - 1);
        }
        *unsure |= !o.flag.contains(&short.as_str());
    }
    0
}

/// `env`'s options and `NAME=value` words. `-S` (`--split-string`), alone or ending a
/// cluster, puts the command inside a string, which [`nested_script`] splits.
fn read_env(argv: &[String], unsure: &mut bool) -> Option<usize> {
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            return Some(i + 1);
        }
        if env_split_string(a).is_some() {
            return None;
        }
        if a == "-" {
            i += 1;
        } else if a.starts_with('-') {
            i += 1 + read_option(a, &ENV, unsure);
        } else if a.contains('=') && !a.starts_with('=') {
            i += 1;
        } else {
            break;
        }
    }
    Some(i)
}

/// The part of `env`'s `-S` (`--split-string`) option held in the word itself, if `a` is
/// one: `Some("")` when the string is the next word. A short cluster reads its flags
/// until `-S`, or until an option taking a value, which holds the rest.
pub(crate) fn env_split_string(a: &str) -> Option<&str> {
    if let Some(v) = a.strip_prefix("--split-string") {
        return Some(v.strip_prefix('=').unwrap_or(""));
    }
    if a.starts_with("--") || !a.starts_with('-') {
        return None;
    }
    for (k, ch) in a[1..].char_indices() {
        if ch == 'S' {
            return Some(&a[1 + k + 1..]);
        }
        if ENV.value.contains(&format!("-{ch}").as_str()) {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{basename, basename_narrow};

    /// The command names the policy compares a basename against: every lowercase ASCII
    /// string literal in the modules that compare one.
    fn names() -> Vec<String> {
        let sources = [
            include_str!("denied.rs"),
            include_str!("evaluate.rs"),
            include_str!("shell.rs"),
            include_str!("program.rs"),
            include_str!("readonly.rs"),
            include_str!("overlay.rs"),
            include_str!("rule.rs"),
        ];
        let mut out: Vec<String> = sources
            .iter()
            .flat_map(|s| s.split('"').skip(1).step_by(2))
            .filter(|w| {
                (1..=20).contains(&w.len())
                    && w.starts_with(|c: char| c.is_ascii_lowercase())
                    && w.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.+-".contains(&b)
                    })
            })
            .map(str::to_owned)
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Every name the lowercased basename gave one of those names, the folded basename
    /// gives too: the only scalar values whose lowercase is ASCII are ASCII and the Kelvin
    /// sign, and both fold as they lowercase. No scalar value after `git-` changes that
    /// prefix, so the `git-` prefix check is kept as well.
    #[test]
    fn folded_basename_names_every_command_the_lowercased_one_named() {
        let ascii_lowercase: Vec<char> = (0..=0x10FFFFu32)
            .filter_map(char::from_u32)
            .filter(|c| c.to_lowercase().all(|l| l.is_ascii()))
            .collect();
        for &c in &ascii_lowercase {
            assert!(c.is_ascii() || c == '\u{212A}', "{c:?}");
            assert_eq!(basename(&c.to_string()), basename_narrow(&c.to_string()));
        }
        for name in names() {
            let upper = name.to_ascii_uppercase();
            let kelvin = name.replace('k', "\u{212A}");
            for n in [&name, &upper, &kelvin, &format!("/usr/bin/{upper}")] {
                assert_eq!(basename_narrow(n), name, "{n:?}");
                assert_eq!(basename(n), name, "{n:?}");
            }
        }
        // A `/` starts a new segment for both.
        for c in (0..=0x10FFFFu32)
            .filter_map(char::from_u32)
            .filter(|&c| c != '/')
        {
            for prefix in ["git-", "GIT-"] {
                assert!(
                    basename(&format!("{prefix}{c}")).starts_with("git-"),
                    "{c:?}"
                );
            }
        }
    }

    /// The brute-force form of the test above: every scalar value up to U+2FFFF inserted
    /// into, replacing a character of, or around each name. Slow; run with `--ignored`.
    #[test]
    #[ignore]
    fn folded_basename_names_every_command_the_lowercased_one_named_brute_force() {
        let names = names();
        let mut checked = 0u64;
        for c in (0..=0x2FFFFu32).filter_map(char::from_u32) {
            let c = c.to_string();
            for name in &names {
                let chars: Vec<char> = name.chars().collect();
                let mut candidates = Vec::new();
                for i in 0..=chars.len() {
                    let (a, b) = (&chars[..i], &chars[i..]);
                    let (a, b): (String, String) = (a.iter().collect(), b.iter().collect());
                    candidates.push(format!("{a}{c}{b}"));
                    if !b.is_empty() {
                        candidates.push(format!(
                            "{a}{c}{}",
                            &b[b.chars().next().unwrap().len_utf8()..]
                        ));
                    }
                }
                for x in candidates {
                    checked += 1;
                    let old = basename_narrow(&x);
                    if old == *name {
                        assert_eq!(basename(&x), *name, "{x:?}");
                    }
                    if old.starts_with("git-") {
                        assert!(basename(&x).starts_with("git-"), "{x:?}");
                    }
                }
            }
        }
        eprintln!("checked {checked} names around {} commands", names.len());
    }

    /// Every wrapper head is the whole command (the first) or a candidate already, so a
    /// reader that walks the command as written and its candidates sees each wrapper.
    #[test]
    fn every_wrapper_head_is_the_command_or_a_candidate() {
        for line in [
            "screen -X stuff ls",
            "nohup screen -X stuff ls",
            "timeout 5 nice screen -X stuff ls",
            "env -i FOO=1 sudo -u u nohup tmux send-keys ls",
            "env --weird nohup screen -X stuff ls",
            "make test",
        ] {
            let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
            let heads = super::wrapper_heads(&argv);
            assert!(heads.first().is_none_or(|&k| k == 0), "{line}: {heads:?}");
            let candidates = super::command_candidates(&argv);
            for &k in heads.iter().skip(1) {
                assert!(candidates.contains(&&argv[k..]), "{line}: head {k}");
            }
        }
    }

    /// A refused construct in a script handed to a shell marks that command as one whose
    /// script does not parse, and the script's commands are still read beside the mark
    /// (Task 12b).
    #[test]
    fn a_refused_construct_in_a_nested_script_marks_its_command() {
        let cmds = super::split_commands_marked("bash -c 'cat a; diff <(true) b'").unwrap();
        assert!(
            cmds[0]
                .unparsed_script
                .as_deref()
                .is_some_and(|w| w.contains("process substitution")),
            "{cmds:?}"
        );
        assert!(cmds.iter().any(|c| c.argv == ["cat", "a"]), "{cmds:?}");
        assert!(cmds.iter().any(|c| c.refused.is_some()), "{cmds:?}");
    }
}
