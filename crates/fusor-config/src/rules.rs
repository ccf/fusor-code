//! `.claude/rules/` files: discovery, the `paths` frontmatter and its globs.
//!
//! A rule without `paths` loads at launch; a rule with `paths` loads when a touched file
//! matches. Frontmatter fields other than `paths` are ignored, and frontmatter that does
//! not parse makes the rule unconditional.

use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use yaml_rust2::parser::{Event, EventReceiver, Parser};
use yaml_rust2::{Yaml, YamlLoader};

use crate::fs::ReadFs;
use crate::instructions::{Located, locate};
use crate::report::ParseReport;

/// Every `*.md` file below `dir`, recursively, in path order. With a boundary (a repo's
/// rules), an entry that resolves outside it is reported and skipped, and a directory
/// outside it is never listed. Symlinked directories are followed once each.
pub(crate) fn rule_files(
    fs: &dyn ReadFs,
    dir: &Path,
    boundary: Option<&Path>,
    report: &mut ParseReport,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let real = match locate(fs, dir, boundary) {
        Located::Found(real) => real,
        Located::Missing => return out,
        Located::Skipped(why) => {
            report.file_errors.push((dir.to_path_buf(), why));
            return out;
        }
    };
    match fs.read_dir(&real) {
        Ok(entries) => {
            let mut seen = vec![real];
            walk(fs, dir, entries, boundary, report, &mut seen, &mut out);
        }
        Err(e) => report.file_errors.push((dir.to_path_buf(), e.to_string())),
    }
    out.sort();
    out
}

fn walk(
    fs: &dyn ReadFs,
    dir: &Path,
    entries: Vec<PathBuf>,
    boundary: Option<&Path>,
    report: &mut ParseReport,
    seen: &mut Vec<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    // Name the entries under the logical directory, not wherever a symlink led.
    let mut entries: Vec<PathBuf> = entries
        .iter()
        .filter_map(|e| e.file_name())
        .map(|name| dir.join(name))
        .collect();
    entries.sort();
    for entry in entries {
        let real = match locate(fs, &entry, boundary) {
            Located::Found(real) => real,
            Located::Missing => continue,
            Located::Skipped(why) => {
                report.file_errors.push((entry, why));
                continue;
            }
        };
        if seen.contains(&real) {
            continue;
        }
        match fs.read_dir(&real) {
            Ok(children) => {
                seen.push(real);
                walk(fs, &entry, children, boundary, report, seen, out);
            }
            Err(_) if entry.extension().is_some_and(|e| e == "md") => out.push(entry),
            Err(_) => {}
        }
    }
}

/// Splits leading `---` frontmatter from the body. Without a closing `---` line there is
/// no frontmatter.
pub(crate) fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (None, text);
    };
    if first.trim_end() != "---" {
        return (None, text);
    }
    let start = first.len();
    let mut at = start;
    for line in lines {
        if line.trim_end() == "---" {
            return (Some(&text[start..at]), &text[at + line.len()..]);
        }
        at += line.len();
    }
    (None, text)
}

/// The `paths` globs from a rule's frontmatter: a YAML list of strings, or a string of
/// comma-separated globs. `Ok(None)` means unconditional. Frontmatter that is not valid
/// YAML, is not a mapping, or has a `paths` of another type is an error, which makes the
/// rule unconditional. A `paths` that is present but yields no globs (`[]`, `""`, only blank
/// entries) is `Ok(Some(vec![]))`: the rule matches nothing.
pub(crate) fn parse_paths(frontmatter: &str) -> Result<Option<Vec<String>>, String> {
    // yaml-rust2 recurses once per nesting level and overflows the stack, which aborts the
    // process, somewhere between 200 and 1,000 levels. Refuse deep or large input first.
    check_shape(frontmatter)?;
    // Aliases expand by copying, so nested ones grow exponentially ("billion laughs").
    // Refuse anchors and aliases in a first, event-only pass, which never expands them.
    let mut events = NoAliases::default();
    Parser::new_from_str(frontmatter)
        .load(&mut events, true)
        .map_err(|e| with_quote_hint(e.to_string(), frontmatter))?;
    if events.refused {
        return Err(with_quote_hint(
            "YAML anchors and aliases are not supported".to_string(),
            frontmatter,
        ));
    }
    let docs = YamlLoader::load_from_str(frontmatter).map_err(|e| e.to_string())?;
    let Some(doc) = docs.first() else {
        return Ok(None);
    };
    if !matches!(doc, Yaml::Hash(_)) {
        return Err("frontmatter is not a mapping".to_string());
    }
    let items = match &doc["paths"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::String(s) => split_top_level(s),
        Yaml::Array(items) => items
            .iter()
            .map(|item| match item {
                Yaml::String(s) => Ok(s.clone()),
                other => Err(format!("`paths` entry {other:?} is not a string")),
            })
            .collect::<Result<Vec<_>, _>>()?,
        other => return Err(format!("`paths` is {other:?}, not a list or string")),
    };
    let items: Vec<String> = items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(Some(items))
}

/// The most frontmatter bytes handed to the YAML parser.
const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;

/// The most nesting [`check_shape`] allows, well below where yaml-rust2 overflows a 2 MiB
/// stack.
const MAX_FRONTMATTER_DEPTH: usize = 64;

/// Refuses frontmatter over [`MAX_FRONTMATTER_BYTES`] or nested deeper than
/// [`MAX_FRONTMATTER_DEPTH`], without parsing it. The depth is a lexical over-estimate:
/// on each line, the indentation in columns, plus every leading block indicator (`- `,
/// `? `, `: `), plus the `[`/`{` flow nesting open at that point, counting brackets inside
/// quotes too. Valid but odd frontmatter may be refused; deep frontmatter never gets
/// through.
fn check_shape(frontmatter: &str) -> Result<(), String> {
    if frontmatter.len() > MAX_FRONTMATTER_BYTES {
        return Err(format!(
            "frontmatter is {} bytes, over the {MAX_FRONTMATTER_BYTES}-byte limit",
            frontmatter.len()
        ));
    }
    let mut flow = 0usize;
    for line in frontmatter.lines() {
        let rest = line.trim_start_matches([' ', '\t']);
        let mut block = line.len() - rest.len();
        let mut tokens = rest.split([' ', '\t']).filter(|t| !t.is_empty()).peekable();
        // Leading indicators, skipping the anchors and tags that may sit between them.
        while let Some(token) = tokens.peek() {
            match *token {
                "-" | "?" | ":" => block += 1,
                t if t.starts_with(['&', '!']) => {}
                _ => break,
            }
            tokens.next();
        }
        let mut deepest = flow;
        for c in line.chars() {
            match c {
                '[' | '{' => {
                    flow += 1;
                    deepest = deepest.max(flow);
                }
                ']' | '}' => flow = flow.saturating_sub(1),
                _ => {}
            }
        }
        if block + deepest > MAX_FRONTMATTER_DEPTH {
            return Err(format!(
                "frontmatter is nested more than {MAX_FRONTMATTER_DEPTH} levels deep"
            ));
        }
    }
    Ok(())
}

/// Records whether a YAML stream holds any anchor or alias.
#[derive(Default)]
struct NoAliases {
    refused: bool,
}

impl EventReceiver for NoAliases {
    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Alias(_) => self.refused = true,
            Event::Scalar(_, _, anchor, _)
            | Event::SequenceStart(anchor, _)
            | Event::MappingStart(anchor, _)
                if anchor != 0 =>
            {
                self.refused = true;
            }
            _ => {}
        }
    }
}

/// `message`, plus advice to quote globs when a value starts with an unquoted `*`, which
/// YAML reads as an alias.
fn with_quote_hint(message: String, frontmatter: &str) -> String {
    let unquoted_star = frontmatter.lines().any(|line| {
        let line = line.trim_start();
        let value = match line.strip_prefix('-') {
            Some(item) => item,
            None => line.split_once(':').map_or("", |(_, v)| v),
        };
        let value = value.trim_start();
        value.starts_with('*') || value.starts_with("[*")
    });
    if unquoted_star {
        format!("{message}; quote globs that start with `*`, as in \"**/*.ts\"")
    } else {
        message
    }
}

/// `s` split at commas outside `{}` and `[]`, so a brace glob such as `*.{ts,tsx}` stays
/// whole.
fn split_top_level(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(s[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(s[start..].to_string());
    parts
}

/// A rule's `paths`, compiled against its base directory.
#[derive(Debug)]
pub(crate) struct RuleGlobs {
    base: PathBuf,
    set: GlobSet,
}

impl RuleGlobs {
    /// Patterns without a `/` match at any depth; a leading `/` anchors one to the base
    /// directory. A pattern that does not compile matches nothing and is reported.
    pub(crate) fn new(
        patterns: &[String],
        base: &Path,
        rule: &Path,
        report: &mut ParseReport,
    ) -> Self {
        let mut builder = GlobSetBuilder::new();
        for pattern in patterns {
            let anchored = match pattern.strip_prefix('/') {
                Some(rest) => rest.to_string(),
                None if pattern.contains('/') => pattern.clone(),
                None => format!("**/{pattern}"),
            };
            match GlobBuilder::new(&anchored).literal_separator(true).build() {
                Ok(glob) => {
                    builder.add(glob);
                }
                Err(e) => report.file_errors.push((
                    rule.to_path_buf(),
                    format!("paths pattern {pattern:?} matches nothing: {e}"),
                )),
            }
        }
        Self {
            base: base.to_path_buf(),
            set: builder.build().unwrap_or_else(|_| GlobSet::empty()),
        }
    }

    /// Whether `touched`, an absolute normalized path, matches below the base.
    pub(crate) fn matches(&self, touched: &Path) -> bool {
        touched
            .strip_prefix(&self.base)
            .is_ok_and(|rel| self.set.is_match(rel))
    }
}
