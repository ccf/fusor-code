//! Permission rules in Claude Code format: `Tool` or `Tool(specifier)`.

use std::fmt;
use std::path::{Path, PathBuf};

use fusor_config::RuleOrigin;
use globset::GlobBuilder;
use serde_json::Value;

use crate::paths::{FOLDS, Fold, fold_path, forms};
use crate::readonly::{harmless_prefix, is_hazardous};
use crate::shell::{
    Redirect, SimpleCommand, Strip, args_from_stdin, basename, basename_narrow, command_candidates,
    overflow_tail, strip_wrappers, tail_scripts,
};

/// How many later words named like a deny or ask rule's command are matched in full
/// before the rule is taken to match.
const MAX_TAIL_HITS: usize = 64;

/// A parsed permission rule. `spec` is `None` for a bare tool name, and `Bash(*)` parses
/// as bare `Bash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub tool: String,
    pub spec: Option<String>,
    pub origin: RuleOrigin,
}

/// Which list a rule came from. Matching differs: allow rules match narrowly, deny and
/// ask rules broadly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError {
    pub rule: String,
    pub reason: &'static str,
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "permission rule {:?}: {}", self.rule, self.reason)
    }
}

impl std::error::Error for RuleError {}

/// Input fields a parameter rule may not name; their own specifier forms cover them.
const PRIMARY_FIELDS: &[&str] = &["command", "file_path", "path", "notebook_path", "url"];

pub fn parse_rule(s: &str, origin: RuleOrigin) -> Result<Rule, RuleError> {
    let err = |reason| RuleError {
        rule: s.to_owned(),
        reason,
    };
    let (tool, spec) = match s.split_once('(') {
        None => (s, None),
        Some((tool, rest)) => {
            let spec = rest
                .strip_suffix(')')
                .ok_or_else(|| err("a specifier must end with `)`"))?;
            if spec.is_empty() {
                return Err(err("the specifier is empty"));
            }
            (tool, Some(spec))
        }
    };
    if tool.is_empty() {
        return Err(err("the tool name is empty"));
    }
    if !tool
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'))
    {
        return Err(err("the tool name has characters a tool name cannot have"));
    }
    if tool != "Bash"
        && let Some((param, _)) = spec.and_then(|s| s.split_once(':'))
        && PRIMARY_FIELDS.contains(&param)
    {
        return Err(err(
            "parameter rules on a primary field (command, file_path, path, notebook_path, url) are refused",
        ));
    }
    let spec = spec
        .filter(|s| !(tool == "Bash" && *s == "*"))
        .map(str::to_owned);
    Ok(Rule {
        tool: tool.to_owned(),
        spec,
        origin,
    })
}

/// The tools a rule name covers besides itself.
fn family(rule_tool: &str) -> &'static [&'static str] {
    match rule_tool {
        "Read" => &["Read", "Glob", "Grep", "LSP"],
        "Edit" => &["Edit", "Write", "NotebookEdit"],
        _ => &[],
    }
}

impl Rule {
    /// Whether the rule's name covers `tool`. Deny and ask rules accept globs such as
    /// `mcp__*`; allow rules accept only the `mcp__<server>__*` form.
    pub(crate) fn names_tool(&self, tool: &str, kind: RuleKind) -> bool {
        let name = self.tool.as_str();
        if name == tool || family(name).contains(&tool) {
            return true;
        }
        if let Some(server) = name.strip_prefix("mcp__")
            && !server.contains("__")
            && !server.contains('*')
            && tool.starts_with(&format!("{name}__"))
        {
            return true;
        }
        if !name.contains('*') {
            return false;
        }
        match kind {
            RuleKind::Allow => name.strip_suffix('*').is_some_and(|p| {
                p.starts_with("mcp__")
                    && p.ends_with("__")
                    && p.len() > 7
                    && !p.contains('*')
                    && tool.starts_with(p)
            }),
            _ => wildcard_match(name, tool),
        }
    }

    /// Whether this `Bash` rule matches one simple command. Allow rules see past the safe
    /// wrappers only, need every word to be a literal and every redirect to go to
    /// `/dev/null` or another descriptor, never approve a dangerous assignment, and as prefix rules never
    /// approve `find -exec` and the like. Deny and ask rules also see past `env`, `sudo`
    /// and full paths, and ignore assignments.
    pub fn matches_command(&self, c: &SimpleCommand, kind: RuleKind) -> bool {
        if !self.names_tool("Bash", kind) {
            return false;
        }
        match kind {
            RuleKind::Allow => {
                if c.assignments.iter().any(|(n, _)| !harmless_prefix(n))
                    || c.non_literal
                    || args_from_stdin(&c.argv)
                    || !c.redirects.iter().all(Redirect::allows_approval)
                {
                    return false;
                }
                let argv = strip_wrappers(&c.argv, Strip::Safe);
                // git: only allowlisted subcommands and options.
                if let Some((name, args)) = argv.split_first() {
                    let name = basename(name);
                    if name.starts_with("git-") || (name == "git" && !crate::git::approvable(args))
                    {
                        return false;
                    }
                }
                let is_prefix = self.spec.as_ref().is_none_or(|s| s.contains('*'));
                if is_prefix && is_hazardous(argv) {
                    return false;
                }
                self.spec
                    .as_ref()
                    .is_none_or(|s| bash_pattern_matches(s, &argv.join(" ")))
            }
            RuleKind::Ask | RuleKind::Deny => {
                let Some(spec) = &self.spec else { return true };
                // The command name folds as the file system opens it (`Bash(Sudo *)`
                // matches `sudo ls`), in either form; the arguments stay exact. The raw
                // spec against the lowercased basename is the match from before folding.
                let with_name = |name: String, rest: &[String]| {
                    let mut words = vec![name];
                    words.extend(rest.iter().cloned());
                    words.join(" ")
                };
                let fold_spec = |f: Fold| match spec.split_once(' ') {
                    Some((name, args)) => format!("{} {args}", f(name)),
                    None => f(spec),
                };
                // Past wrappers, and every later word too where a wrapper's options are not
                // understood ([`command_candidates`]).
                let full = |argv: &[String]| {
                    if bash_pattern_matches(spec, &argv.join(" ")) {
                        return true;
                    }
                    let Some((first, rest)) = argv.split_first() else {
                        return false;
                    };
                    if bash_pattern_matches(spec, &with_name(basename_narrow(first), rest)) {
                        return true;
                    }
                    let last = first.rsplit('/').next().unwrap_or(first);
                    FOLDS.iter().any(|&f| {
                        let spec = fold_spec(f);
                        [f(first), f(last)]
                            .into_iter()
                            .any(|name| bash_pattern_matches(&spec, &with_name(name, rest)))
                    })
                };
                if std::iter::once(&c.argv[..])
                    .chain(command_candidates(&c.argv))
                    .any(full)
                {
                    return true;
                }
                // Past the candidates read in full, each later word may still be the
                // command (PR #50 review, Greptile round 3): only a word whose name is the
                // spec's is matched in full, so the work stays linear, and a spec whose
                // name is a pattern, or too many such words, match outright.
                let (at, tail) = overflow_tail(&c.argv);
                if tail.is_empty() {
                    return false;
                }
                // A script past the cap that was not parsed and judged may run anything.
                if tail_scripts(&c.argv).1 {
                    return true;
                }
                let name = spec.split_once(' ').map_or(spec.as_str(), |(n, _)| n);
                let name = name.strip_suffix(":*").unwrap_or(name);
                if name.contains('*') {
                    return true;
                }
                let names: Vec<String> = FOLDS
                    .iter()
                    .map(|f| f(name))
                    .chain([name.to_owned()])
                    .collect();
                let mut hits = 0;
                for (k, w) in tail.iter().enumerate() {
                    let last = w.rsplit('/').next().unwrap_or(w);
                    let forms = [w.clone(), basename_narrow(w), basename(w)]
                        .into_iter()
                        .chain(FOLDS.iter().flat_map(|f| [f(w), f(last)]));
                    if !forms.into_iter().any(|form| names.contains(&form)) {
                        continue;
                    }
                    hits += 1;
                    if hits > MAX_TAIL_HITS || full(&c.argv[at + k..]) {
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Whether this `Read` or `Edit` rule matches `path` (absolute and normalized). The
    /// specifier is gitignore-style: `//abs`, `~/home`, `/` from the rule's `base_dir`,
    /// otherwise from `cwd`. A pattern without an inner slash matches at any depth, and so
    /// does a single-segment `dir/**` in deny and ask rules.
    pub(crate) fn matches_path(
        &self,
        path: &Path,
        cwd: &Path,
        home: &Path,
        kind: RuleKind,
    ) -> bool {
        let Some(spec) = &self.spec else { return true };
        if !matches!(self.tool.as_str(), "Read" | "Edit") {
            // Write(path), Glob(path) and Grep(path) are accepted but never match.
            return false;
        }
        if spec.starts_with('!') {
            // Negation only narrows a deny or ask list; on its own it matches nothing.
            return false;
        }
        let Some((anchor, pattern, relative)) = anchored(spec, &self.origin.base_dir, cwd, home)
        else {
            // A pattern that cannot be anchored blocks in deny and ask lists and approves
            // nothing.
            return kind != RuleKind::Allow;
        };
        let single_dir = pattern
            .strip_suffix("/**")
            .is_some_and(|d| !d.contains('/') && !d.is_empty());
        let any_depth =
            relative && (!pattern.contains('/') || (kind != RuleKind::Allow && single_dir));
        if glob_below(&anchor, pattern, any_depth, path, kind) {
            return true;
        }
        // Deny and ask rules also match folded, in either form, as APFS compares names,
        // so `ſecrets/x` cannot pass `Read(secrets/**)`. Allow rules keep exact matching.
        if kind != RuleKind::Allow
            && FOLDS.iter().any(|&f| {
                glob_below(
                    &fold_path(&anchor, f),
                    &f(pattern),
                    any_depth,
                    &fold_path(path, f),
                    kind,
                )
            })
        {
            return true;
        }
        // Deny and ask rules also hold at the anchor's link-resolved form, with the
        // pattern's literal directories taken into the anchor (`//tmp/x/**` also covers
        // `/private/tmp/x` on macOS). Allow rules keep the anchor as written.
        if kind == RuleKind::Allow {
            return false;
        }
        let (literal, rest) = if any_depth {
            (anchor, pattern)
        } else {
            literal_prefix(&anchor, pattern)
        };
        forms(&literal).iter().any(|form| {
            *form != literal
                && (glob_below(form, rest, any_depth, path, kind)
                    || FOLDS.iter().any(|&f| {
                        glob_below(
                            &fold_path(form, f),
                            &f(rest),
                            any_depth,
                            &fold_path(path, f),
                            kind,
                        )
                    }))
        })
    }

    /// Whether `path` (absolute and normalized) is a directory above, or the root of, what
    /// this `Read` or `Edit` rule covers, so a recursive reader given `path` could reach a
    /// covered file. A rule that matches at any depth covers everything below its anchor.
    /// The covered prefix is also read with its links resolved.
    pub(crate) fn covers_below(&self, path: &Path, cwd: &Path, home: &Path) -> bool {
        let Some(spec) = &self.spec else { return false };
        if !matches!(self.tool.as_str(), "Read" | "Edit") || spec.starts_with('!') {
            return false;
        }
        let Some((anchor, pattern, relative)) = anchored(spec, &self.origin.base_dir, cwd, home)
        else {
            return true;
        };
        let any_depth = relative && !pattern.contains('/');
        let prefix = if any_depth {
            anchor
        } else {
            literal_prefix(&anchor, pattern).0
        };
        let mut prefixes = forms(&prefix);
        if !prefixes.contains(&prefix) {
            prefixes.push(prefix);
        }
        prefixes.iter().any(|prefix| {
            FOLDS.iter().any(|&f| {
                let (folded, folded_prefix) = (fold_path(path, f), fold_path(prefix, f));
                prefix.starts_with(path)
                    || folded_prefix.starts_with(&folded)
                    || (any_depth
                        && (path.starts_with(prefix) || folded.starts_with(&folded_prefix))
                        && path.is_dir())
            })
        })
    }

    /// Whether this rule matches a call to a tool without path or command specifiers.
    /// `Tool(param:value)` compares a top-level scalar; an omitted parameter never matches.
    /// Allow rules take no specifier there; any other specifier blocks in deny and ask.
    pub(crate) fn matches_other(&self, input: &Value, kind: RuleKind) -> bool {
        let Some(spec) = &self.spec else { return true };
        if kind == RuleKind::Allow {
            return false;
        }
        let Some((param, pattern)) = spec.split_once(':') else {
            return true;
        };
        let is_ident = param
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && param.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !is_ident {
            return true;
        }
        let value = match input.get(param) {
            Some(Value::String(s)) => s.clone(),
            Some(v @ (Value::Number(_) | Value::Bool(_))) => v.to_string(),
            _ => return false,
        };
        wildcard_match(pattern, &value)
    }
}

/// Whether `path` is below `anchor` where `pattern` (gitignore-style) matches it or one of
/// its ancestors.
fn glob_below(anchor: &Path, pattern: &str, any_depth: bool, path: &Path, kind: RuleKind) -> bool {
    let Ok(rel) = path.strip_prefix(anchor) else {
        return false;
    };
    if pattern.is_empty() {
        return true;
    }
    let full = if any_depth {
        format!("**/{pattern}")
    } else {
        pattern.to_owned()
    };
    let glob = GlobBuilder::new(&full)
        .literal_separator(true)
        .case_insensitive(kind != RuleKind::Allow)
        .backslash_escape(true)
        .build();
    let Ok(glob) = glob else {
        // An unreadable pattern blocks in deny and ask lists and approves nothing.
        return kind != RuleKind::Allow;
    };
    let matcher = glob.compile_matcher();
    // As in gitignore, a pattern that matches a directory covers everything below it.
    rel.ancestors()
        .filter(|a| !a.as_os_str().is_empty())
        .any(|a| matcher.is_match(a))
}

/// `anchor` with the leading segments of `pattern` that hold no glob character, and the
/// rest of the pattern.
fn literal_prefix<'p>(anchor: &Path, pattern: &'p str) -> (PathBuf, &'p str) {
    let mut prefix = anchor.to_path_buf();
    let mut rest = pattern;
    while !rest.is_empty() {
        let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
        if seg.contains(['*', '?', '[', '{']) {
            break;
        }
        prefix.push(seg);
        rest = tail;
    }
    (prefix, rest)
}

/// Bash rule matching: `*` matches any text, spaces included; a trailing ` *` that is the
/// only wildcard also matches the bare command; a trailing `:*` is a trailing ` *`.
fn bash_pattern_matches(spec: &str, text: &str) -> bool {
    let spec = match spec.strip_suffix(":*") {
        Some(head) => format!("{head} *"),
        None => spec.to_owned(),
    };
    if spec.matches('*').count() == 1
        && let Some(head) = spec.strip_suffix(" *")
        && text == head
    {
        return true;
    }
    wildcard_match(&spec, text)
}

/// `*` matches any run of characters; everything else is literal.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// The directory a path specifier is anchored at, the pattern below it, and whether the
/// pattern was written relative to cwd (so it may match at any depth). `//abs`, `~/home`,
/// `/` from `base_dir`, otherwise from `cwd`; leading `..` segments move the anchor up.
/// `None` when a `..` or `.` remains inside the pattern.
fn anchored<'s>(
    spec: &'s str,
    base_dir: &Path,
    cwd: &Path,
    home: &Path,
) -> Option<(PathBuf, &'s str, bool)> {
    let (anchor, pattern, mut relative) = if let Some(rest) = spec.strip_prefix("//") {
        (Path::new("/"), rest, false)
    } else if spec == "~" {
        (home, "", false)
    } else if let Some(rest) = spec.strip_prefix("~/") {
        (home, rest, false)
    } else if let Some(rest) = spec.strip_prefix('/') {
        (base_dir, rest, false)
    } else if let Some(rest) = spec.strip_prefix("./") {
        (cwd, rest, false)
    } else {
        (cwd, spec, true)
    };
    let mut pattern = pattern.trim_end_matches('/');
    let mut anchor = anchor.to_path_buf();
    loop {
        if let Some(rest) = pattern.strip_prefix("../") {
            anchor.push("..");
            pattern = rest;
        } else if pattern == ".." {
            anchor.push("..");
            pattern = "";
        } else if let Some(rest) = pattern.strip_prefix("./") {
            pattern = rest;
        } else {
            break;
        }
        relative = false;
    }
    if pattern.split('/').any(|seg| seg == ".." || seg == ".") {
        return None;
    }
    Some((crate::paths::normalize(&anchor), pattern, relative))
}
