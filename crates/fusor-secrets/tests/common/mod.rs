//! Shared helpers: the fixtures, read from disk and made scannable.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;

/// The marker each stored fixture puts inside its tokens, so the file holds no secret.
pub const SPLIT: &str = "%%";

/// `text` with every [`SPLIT`] removed: the token the scanner must catch.
pub fn unsplit(text: &str) -> String {
    text.replace(SPLIT, "")
}

pub struct Fixture {
    pub rule: String,
    pub sources: Vec<String>,
    pub hits: usize,
    /// The file as stored, `%%` and all.
    pub stored: String,
    /// The body with `%%` removed: what the scanner must catch.
    pub text: String,
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// One fixture per rule, keyed by rule name.
pub fn fixtures() -> BTreeMap<String, Fixture> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if stem == "not_secrets" {
            continue;
        }
        let stored = std::fs::read_to_string(&path).unwrap();
        let mut rule = None;
        let mut sources = Vec::new();
        let mut hits = None;
        let mut body = String::new();
        for line in stored.lines() {
            if let Some(v) = line.strip_prefix("# rule: ") {
                rule = Some(v.to_owned());
            } else if let Some(v) = line.strip_prefix("# source: ") {
                sources.push(v.to_owned());
            } else if let Some(v) = line.strip_prefix("# hits: ") {
                hits = Some(v.parse().unwrap());
            } else if !line.starts_with('#') {
                body.push_str(line);
                body.push('\n');
            }
        }
        let rule = rule.unwrap_or_else(|| panic!("{stem}: no `# rule:` header"));
        assert_eq!(rule, stem, "a fixture is named for its rule");
        let fixture = Fixture {
            rule,
            sources,
            hits: hits.unwrap_or_else(|| panic!("{stem}: no `# hits:` header")),
            text: unsplit(&body),
            stored,
        };
        out.insert(stem, fixture);
    }
    out
}

/// The corpus of near misses that no rule may match.
pub fn not_secrets() -> String {
    std::fs::read_to_string(dir().join("not_secrets.txt")).unwrap()
}
