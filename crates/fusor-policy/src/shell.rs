//! Splits a Bash command into the simple commands it would run, using tree-sitter-bash.
//!
//! Written for Fusor rather than vendored: Codex's parser (`codex-rs/shell-command/src/bash.rs`)
//! accepts only plain word sequences and rejects everything else, while this policy has to
//! descend into subshells, substitutions and control-flow bodies and keep redirects and
//! assignments. Whatever this module cannot model is `Unparseable`, which the policy turns
//! into Ask.

use std::fmt;

use tree_sitter::{Node, Parser};

/// One command as Bash would run it: its words after quote removal, its prefix
/// assignments and its redirects (including those inherited from an enclosing
/// redirected compound statement). A word holding an expansion keeps its source text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleCommand {
    pub argv: Vec<String>,
    pub assignments: Vec<(String, String)>,
    pub redirects: Vec<Redirect>,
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
pub fn split_commands(cmd: &str) -> Result<Vec<SimpleCommand>, Unparseable> {
    split_nested(cmd, 0)
}

fn split_nested(cmd: &str, depth: usize) -> Result<Vec<SimpleCommand>, Unparseable> {
    if depth > MAX_NESTING {
        return Err(unparseable("shell scripts are nested too deeply"));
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
        return Err(unparseable(
            "the command does not parse (a syntax error or dangling operator)",
        ));
    }
    let mut walker = Walker {
        src: cmd,
        out: Vec::new(),
        evaluates: false,
        code_text: false,
    };
    walker.walk(root, &[])?;
    if walker.evaluates && walker.code_text {
        // Arithmetic, `[[ ]]`, subscripts and `${x@P}` evaluate variable values as code,
        // so quoted text that looks like a substitution could run.
        return Err(unparseable(
            "quoted text containing `$(`, `${` or a backtick meets an expression Bash evaluates",
        ));
    }
    let mut out = Vec::with_capacity(walker.out.len());
    for c in walker.out {
        push_with_children(c, depth, &mut out)?;
    }
    Ok(out)
}

/// Pushes `c`, then the commands it runs: a nested shell script, or the command after
/// `find -exec` and the like or `fd -x`.
fn push_with_children(
    c: SimpleCommand,
    depth: usize,
    out: &mut Vec<SimpleCommand>,
) -> Result<(), Unparseable> {
    if depth > MAX_NESTING {
        return Err(unparseable("commands are nested too deeply"));
    }
    let nested = nested_script(&c.argv);
    let execs = exec_commands(&c.argv);
    out.push(c);
    if let Some(script) = nested {
        out.extend(split_nested(&script, depth + 1)?);
    }
    for argv in execs {
        push_with_children(
            SimpleCommand {
                argv,
                ..Default::default()
            },
            depth + 1,
            out,
        )?;
    }
    Ok(())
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
                let rest: Vec<String> = args[i + 1..]
                    .iter()
                    .take_while(|a| *a != ";")
                    .cloned()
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
    if !SHELLS.contains(&basename(name).as_str()) {
        return false;
    }
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            return args.get(i).is_none();
        }
        if matches!(a.as_str(), "-o" | "+o" | "-O" | "+O") {
            i += 1;
        } else if is_short_cluster(a) || a.starts_with('+') {
            if a.contains('c') {
                return false;
            }
            if a.contains('s') {
                return true;
            }
        } else if !a.starts_with("--") {
            return false;
        }
    }
    true
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "ash"];

/// The script a command hands to a shell: `sh -c SCRIPT`, `eval ARGS` or `env -S STRING`.
fn nested_script(argv: &[String]) -> Option<String> {
    let argv = strip_wrappers(argv, Strip::All);
    let name = basename(argv.first()?);
    let args = &argv[1..];
    match name.as_str() {
        n if SHELLS.contains(&n) => {
            let mut has_c = false;
            let mut i = 0;
            while let Some(a) = args.get(i) {
                i += 1;
                if a == "--" {
                    return has_c.then(|| args.get(i).cloned()).flatten();
                }
                if a == "-o" || a == "+o" || a == "-O" || a == "+O" {
                    i += 1;
                } else if is_short_cluster(a) || a.starts_with('+') {
                    has_c |= a.contains('c');
                } else if !a.starts_with("--") {
                    // The first operand: the script with `-c`, otherwise a script file.
                    return has_c.then(|| a.clone());
                }
            }
            None
        }
        "eval" => Some(args.join(" ")),
        "env" => {
            let i = args.iter().position(|a| {
                a == "-S" || a.starts_with("-S") || a.starts_with("--split-string")
            })?;
            let a = &args[i];
            let mut parts = Vec::new();
            if let Some(v) = a.strip_prefix("--split-string=") {
                parts.push(v.to_owned());
            } else if a.len() > 2 && a.starts_with("-S") {
                parts.push(a[2..].to_owned());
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
}

impl<'s> Walker<'s> {
    fn text(&self, n: Node) -> &'s str {
        &self.src[n.byte_range()]
    }

    fn walk(&mut self, node: Node, redirects: &[Redirect]) -> Result<(), Unparseable> {
        let kind = node.kind();
        if !node.is_named() {
            return Ok(());
        }
        match kind {
            "comment" => return Ok(()),
            "process_substitution" => {
                return Err(unparseable("process substitution is not supported"));
            }
            "command" => return self.command(node, redirects),
            "declaration_command" | "unset_command" => return self.declaration(node, redirects),
            "variable_assignment" => {
                let a = self.assignment(node);
                self.push(SimpleCommand {
                    assignments: vec![a],
                    redirects: redirects.to_vec(),
                    ..Default::default()
                });
                return self.walk_children(node, redirects);
            }
            "variable_assignments" => {
                let assignments = named_children(node)
                    .filter(|c| c.kind() == "variable_assignment")
                    .map(|c| self.assignment(c))
                    .collect();
                self.push(SimpleCommand {
                    assignments,
                    redirects: redirects.to_vec(),
                    ..Default::default()
                });
                return self.walk_children(node, redirects);
            }
            "redirected_statement" => {
                let mut inherited = redirects.to_vec();
                let mut cursor = node.walk();
                let redirect_nodes: Vec<Node> = node
                    .children_by_field_name("redirect", &mut cursor)
                    .collect();
                for r in &redirect_nodes {
                    inherited.push(self.redirect(*r));
                    self.walk_children(*r, redirects)?;
                }
                return match node.child_by_field_name("body") {
                    Some(body) => self.walk(body, &inherited),
                    None => Err(unparseable("a redirect without a command")),
                };
            }
            "for_statement" => {
                // `for PATH in ...` assigns the loop variable.
                if let Some(var) = node.child_by_field_name("variable") {
                    let mut cursor = node.walk();
                    let values: Vec<String> = node
                        .children_by_field_name("value", &mut cursor)
                        .map(|v| self.word(v))
                        .collect();
                    self.push(SimpleCommand {
                        assignments: vec![(self.text(var).to_owned(), values.join(" "))],
                        ..Default::default()
                    });
                }
                return self.walk_children(node, redirects);
            }
            "raw_string" | "ansi_c_string" | "word" | "string_content" | "heredoc_body"
            | "heredoc_content" => {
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
                let t = self.text(node);
                if t.contains('@') || t.starts_with("${!") {
                    self.evaluates = true;
                }
                // `${x:offset:length}` evaluates offset and length as arithmetic.
                let body = t.trim_start_matches("${").trim_end_matches('}');
                let name_len = body
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(body.len());
                if let Some(rest) = body[name_len..].strip_prefix(':')
                    && !rest.starts_with(['-', '=', '?', '+'])
                    && !rest
                        .chars()
                        .all(|c| c.is_ascii_digit() || " :-+".contains(c))
                {
                    return Err(unparseable(
                        "a substring offset reads a variable, which Bash evaluates as code",
                    ));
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
                "unary_expression" if op == "-v" && self.text(n).contains('[') => {
                    return Err(unparseable("`[[ -v` evaluates an array subscript"));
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

    fn push(&mut self, c: SimpleCommand) {
        self.out.push(c);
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
                    let a = self.assignment(child);
                    c.assignments.push(a);
                }
                "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                    c.redirects.push(self.redirect(child))
                }
                "comment" => {}
                "command_name" => match child.named_child(0) {
                    Some(w) => c.argv.push(self.word(w)),
                    None => return Err(unparseable("a command without a name")),
                },
                _ => c.argv.push(self.word(child)),
            }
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
                    let (name, value) = self.assignment(child);
                    c.argv.push(format!("{name}={value}"));
                    c.assignments.push((name, value));
                }
                "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                    c.redirects.push(self.redirect(child))
                }
                "comment" => {}
                _ => c.argv.push(self.word(child)),
            }
        }
        self.push(c);
        let children: Vec<Node> = named_children(node).collect();
        self.walk_parts(&children, redirects)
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

fn named_children(node: Node) -> impl Iterator<Item = Node> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i as u32))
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

/// `-abc`, a bundle of short options.
pub(crate) fn is_short_cluster(a: &str) -> bool {
    a.len() > 1 && a.starts_with('-') && !a.starts_with("--")
}

/// The last path segment of a command name, lowercased because macOS file systems
/// usually ignore case (`/usr/bin/GIT` runs git).
pub(crate) fn basename(word: &str) -> String {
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

    /// A redirect to a network socket (`/dev/tcp/...`, `/dev/udp/...`) or to a target only
    /// known at run time. No mode or rule approves one without a person.
    pub(crate) fn is_risky(&self) -> bool {
        !self.is_data()
            && (self.target.contains("dev/tcp/")
                || self.target.contains("dev/udp/")
                || has_expansion(&self.target))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strip {
    /// The wrappers an allow rule sees past: `timeout`, `time`, `nice`, `nohup`, `stdbuf`,
    /// `command`, `builtin`, `noglob` and a flagless `xargs`.
    Safe,
    /// Those plus `env`, `sudo`, `exec`, `xargs` with flags and package runners, for deny
    /// and ask rules and the Denied class.
    All,
}

/// `argv` without its leading wrappers.
pub(crate) fn strip_wrappers(argv: &[String], how: Strip) -> &[String] {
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
    let all = how == Strip::All;
    let mut rest = argv;
    for _ in 0..16 {
        let Some(first) = rest.first() else { break };
        let next = match first.as_str() {
            "timeout" => {
                skip_options(rest, &["-s", "-k", "--signal", "--kill-after"]).map(|i| i + 1)
            }
            "time" => skip_options(rest, &[]),
            "nice" => skip_options(rest, &["-n", "--adjustment"]),
            "nohup" | "builtin" | "noglob" => Some(1),
            "stdbuf" => skip_options(rest, &["-i", "-o", "-e", "--input", "--output", "--error"]),
            "command" if matches!(rest.get(1).map(String::as_str), Some("-v" | "-V")) => None,
            "command" => skip_options(rest, &[]),
            "xargs" if rest.get(1).is_some_and(|a| !a.starts_with('-')) => Some(1),
            "xargs" if all => skip_options(rest, XARGS_VALUE),
            _ if !all => None,
            "env" => skip_env(rest),
            "sudo" | "doas" => skip_options(rest, SUDO_VALUE),
            "exec" => skip_options(rest, &["-a"]),
            "setsid" | "chronic" => skip_options(rest, &[]),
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
        };
        match next {
            Some(n) if n < rest.len() => rest = &rest[n..],
            _ => break,
        }
    }
    rest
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

fn skip_env(argv: &[String]) -> Option<usize> {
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
