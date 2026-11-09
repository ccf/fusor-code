//! `.claude/rules/` files: discovery, the `paths` frontmatter and its globs.
//!
//! A rule without `paths` loads at launch; a rule with `paths` loads when a touched file
//! matches. Frontmatter fields other than `paths` are ignored, and frontmatter that does
//! not parse makes the rule unconditional.

use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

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
        Located::Outside => {
            report
                .file_errors
                .push((dir.to_path_buf(), outside_message()));
            return out;
        }
        Located::Failed(e) => {
            report.file_errors.push((dir.to_path_buf(), e.to_string()));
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
            Located::Outside => {
                report.file_errors.push((entry, outside_message()));
                continue;
            }
            Located::Failed(e) => {
                report.file_errors.push((entry, e.to_string()));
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

pub(crate) fn outside_message() -> String {
    "resolves outside the project; skipped, not read".to_string()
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

/// The `paths` globs from a rule's frontmatter: a YAML list (block or flow) or a
/// comma-separated string. `Ok(None)` means unconditional. This reads the subset of YAML
/// a `paths` key uses; anything it cannot read is an error, which makes the rule
/// unconditional.
pub(crate) fn parse_paths(frontmatter: &str) -> Result<Option<Vec<String>>, String> {
    let lines: Vec<&str> = frontmatter.lines().collect();
    let mut found = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let content = line.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            return Err(format!("line {i} is indented with a tab"));
        }
        if line.starts_with(' ') || line.starts_with('-') {
            // Part of another key's value.
            continue;
        }
        let Some((key, value)) = content.split_once(':') else {
            return Err(format!("line {i} is not a `key: value` pair"));
        };
        if key.trim() != "paths" {
            continue;
        }
        let value = value.trim();
        let items = if value.is_empty() {
            let mut items = Vec::new();
            while i < lines.len() {
                let line = lines[i];
                let content = line.trim();
                if content.is_empty() || content.starts_with('#') {
                    i += 1;
                } else if let Some(item) = content.strip_prefix('-') {
                    if !(line.starts_with(' ') || line.starts_with('-')) {
                        break;
                    }
                    items.push(scalar(item.trim())?);
                    i += 1;
                } else if line.starts_with(' ') || line.starts_with('\t') {
                    return Err(format!("line {} is not a list item", i + 1));
                } else {
                    break;
                }
            }
            items
        } else if let Some(inner) = value.strip_prefix('[') {
            let inner = inner
                .strip_suffix(']')
                .ok_or_else(|| "the `paths` list is not closed".to_string())?;
            inner
                .split(',')
                .map(|s| scalar(s.trim()))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            scalar(value)?.split(',').map(str::to_string).collect()
        };
        found = Some(
            items
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
        );
    }
    Ok(found.filter(|v| !v.is_empty()))
}

/// A YAML scalar: plain, or wrapped in matching single or double quotes.
fn scalar(s: &str) -> Result<String, String> {
    for quote in ['"', '\''] {
        if let Some(rest) = s.strip_prefix(quote) {
            return rest
                .strip_suffix(quote)
                .map(str::to_string)
                .ok_or_else(|| format!("unclosed quote in {s}"));
        }
    }
    if s.starts_with(['[', '{']) {
        return Err(format!("nested collection {s}"));
    }
    Ok(s.to_string())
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
