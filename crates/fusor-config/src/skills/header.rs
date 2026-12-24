//! Read only through the closing delimiter or the fallback description.
//! Never include YAML values or parser excerpts in diagnostics.

use std::fmt::Write;
use std::io::{BufRead, Take};
use std::path::Path;

use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

use super::Kind;
use crate::rules::{MAX_FRONTMATTER_BYTES, check_events, paths_in};

pub(crate) struct Header {
    pub description: String,
    pub version: String,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub arguments: Vec<String>,
    pub argument_hint: Option<String>,
    pub user_invocable: bool,
    pub model_invocable: bool,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: Option<String>,
    pub paths: Option<Vec<String>>,
    pub notices: Vec<&'static str>,
}

pub(crate) fn text(doc: &Yaml, key: &str) -> Result<Option<String>, String> {
    match &doc[key] {
        Yaml::BadValue => Ok(None),
        Yaml::String(s) => Ok(Some(s.trim().to_owned())),
        _ => Err(format!("expected a string for {key}")),
    }
}

// Unquoted hints such as [issue-number] are YAML sequences. Hints are only
// for display, so a shape we cannot show must not invalidate the skill.
fn argument_hint(value: &Yaml, notices: &mut Vec<&'static str>) -> Option<String> {
    let hint = match value {
        Yaml::BadValue => return None,
        Yaml::String(s) => Some(s.trim().to_owned()),
        Yaml::Array(items) => items
            .iter()
            .map(|item| match item {
                Yaml::String(s) | Yaml::Real(s) => Some(s.trim().to_owned()),
                Yaml::Integer(i) => Some(i.to_string()),
                Yaml::Boolean(b) => Some(b.to_string()),
                Yaml::Null => Some("null".into()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.join(" ")),
        _ => None,
    };
    if hint.is_none() {
        notices.push("ignored argument-hint, expected a string or list of scalars");
    }
    hint
}

fn flag(doc: &Yaml, key: &str, default: bool) -> Result<bool, String> {
    match &doc[key] {
        Yaml::BadValue => Ok(default),
        Yaml::Boolean(value) => Ok(*value),
        _ => Err(format!("expected a boolean for {key}")),
    }
}

/// What [`rules`] gives for an entry that is not text. No entry of a file can hold a blank
/// outside parentheses, so none reads like it.
pub(crate) const NOT_TEXT: &str = "a value that is not text";

/// The entries of a list of tools, `Tool` or `Tool(pattern)`. Whoever reads them says which
/// mean nothing, so none is a reason to skip the file here.
pub(crate) fn rules(value: &Yaml) -> Vec<String> {
    let items = match value {
        Yaml::BadValue | Yaml::Null => return Vec::new(),
        Yaml::Array(items) => items.as_slice(),
        one => std::slice::from_ref(one),
    };
    let mut rules = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            rules.push(NOT_TEXT.into());
            continue;
        };
        // A blank or comma inside parentheses belongs to the pattern.
        let mut depth = 0_usize;
        let entries = text.split(|c: char| {
            match c {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && (c == ',' || c.is_whitespace())
        });
        rules.extend(entries.filter(|s| !s.is_empty()).map(str::to_owned));
    }
    rules
}

// A parameterised restriction cannot safely be treated as a bare tool name.
fn names(doc: &Yaml, key: &str) -> Result<Option<Vec<String>>, String> {
    let invalid = || format!("expected a list of plain names for {key}");
    let names: Vec<&str> = match &doc[key] {
        Yaml::BadValue => return Ok(None),
        Yaml::String(s) => s
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect(),
        Yaml::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::trim).ok_or_else(invalid))
            .collect::<Result<_, _>>()?,
        _ => return Err(invalid()),
    };
    if names.iter().any(|name| {
        name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }) {
        return Err(invalid());
    }
    Ok(Some(names.into_iter().map(str::to_owned).collect()))
}

pub(crate) fn mapping(raw: &str) -> Result<Yaml, String> {
    check_events(raw).map_err(|_| "invalid or unsupported YAML frontmatter")?;
    let docs = YamlLoader::load_from_str(raw).map_err(|_| "malformed YAML frontmatter")?;
    let mut docs = docs.into_iter();
    match (docs.next(), docs.next()) {
        (None, None) => Ok(Yaml::Hash(Default::default())),
        (Some(Yaml::Hash(map)), None)
            if map.keys().all(|k| k.as_str().is_some_and(|s| s != "<<")) =>
        {
            Ok(Yaml::Hash(map))
        }
        _ => Err("expected a single YAML mapping with string keys".into()),
    }
}

/// Reads a file line by line, as far as the header's limit.
pub(crate) struct Lines<R> {
    reader: Take<R>,
    line: String,
}

impl<R: BufRead> Lines<R> {
    pub fn new(reader: R) -> Self {
        // Bound blank lines and a fallback description as well as the YAML.
        Self {
            reader: reader.take((MAX_FRONTMATTER_BYTES + 1) as u64),
            line: String::new(),
        }
    }

    fn next(&mut self) -> Result<bool, String> {
        self.line.clear();
        let n = self
            .reader
            .read_line(&mut self.line)
            .map_err(|_| "cannot read the header as UTF-8")?;
        if self.reader.limit() == 0 {
            return Err("header or fallback description exceeds 64 KiB".into());
        }
        Ok(n != 0)
    }

    /// The YAML between the delimiters. `None` leaves the first line of a file without them.
    pub fn frontmatter(&mut self) -> Result<Option<String>, String> {
        self.next()?;
        if self.line.starts_with('\u{feff}') {
            self.line.remove(0);
        }
        if self.line.trim() != "---" {
            return Ok(None);
        }
        if self.line.trim_end() != "---" {
            return Err("indented opening delimiter in the header".into());
        }
        let mut raw = String::new();
        loop {
            if !self.next()? {
                return Err("missing closing delimiter in the header".into());
            }
            if self.line.trim_end() == "---" {
                self.line.clear();
                return Ok(Some(raw));
            }
            raw.push_str(&self.line);
        }
    }
}

/// The hash of `parts`, as lower-case hex.
pub(crate) fn hash(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part);
    }
    let mut hex = String::with_capacity(64);
    for b in digest.finalize() {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

impl Header {
    /// `directory` holds the file, or is the whole `commands` folder, and `resolved` is
    /// where it leads.
    pub(crate) fn read(
        reader: impl BufRead,
        kind: Kind,
        directory: &Path,
        resolved: &Path,
    ) -> Result<Self, String> {
        let mut lines = Lines::new(reader);
        let raw = lines.frontmatter()?;
        let with_header = raw.is_some();
        let raw = raw.unwrap_or_default();
        let doc = mapping(&raw)?;
        if kind == Kind::Skill
            && text(&doc, "name")?.is_some_and(|n| directory.file_name() != Some(n.as_ref()))
        {
            return Err("skill name differs from its directory".into());
        }
        let mut description = text(&doc, "description")?.unwrap_or_default();
        if description.is_empty() {
            while lines.line.trim().is_empty() && lines.next()? {}
            if !with_header && lines.line.trim_start().starts_with("---") {
                return Err("malformed opening delimiter in the header".into());
            }
            description = lines.line.trim().to_owned();
            if description.is_empty() {
                return Err("missing description and first nonblank line".into());
            }
        }
        if let Some(when) = text(&doc, "when_to_use")?.filter(|s| !s.is_empty()) {
            description.push(' ');
            description.push_str(&when);
        }
        let model_invocable = !flag(&doc, "disable-model-invocation", false)?;
        let user_invocable = flag(&doc, "user-invocable", true)?;
        if !model_invocable && !user_invocable {
            return Err("both invocation routes are disabled".into());
        }
        if doc["hooks"] != Yaml::BadValue {
            return Err("skill hooks are not supported yet".into());
        }
        if text(&doc, "shell")?.is_some_and(|shell| shell != "bash") {
            return Err("unsupported skill shell".into());
        }
        if text(&doc, "context")?.is_some_and(|context| context != "inline")
            || flag(&doc, "background", false)?
        {
            return Err("forked and background skills are not supported yet".into());
        }
        let mut notices = Vec::new();
        if kind == Kind::Command {
            if doc["name"] != Yaml::BadValue {
                notices.push("ignored name, a command is named after its file");
            }
            if doc["paths"] != Yaml::BadValue {
                notices.push("ignored paths, a command applies everywhere");
            }
        }
        if doc["agent"] != Yaml::BadValue {
            notices.push("unused agent choice for an inline skill");
        }
        if doc["model"] != Yaml::BadValue || doc["effort"] != Yaml::BadValue {
            notices.push("inline skill keeps the caller's model and effort");
        }
        let metadata = match &doc["metadata"] {
            Yaml::BadValue => None,
            map @ Yaml::Hash(_) => {
                let mut info = String::new();
                YamlEmitter::new(&mut info)
                    .dump(map)
                    .map_err(|_| "invalid metadata")?;
                Some(info)
            }
            _ => return Err("expected a mapping for metadata".into()),
        };
        let paths = match (kind, &doc["paths"]) {
            (Kind::Command, _) => None,
            (_, Yaml::Null) => return Err("paths must be a glob or a list".into()),
            _ => paths_in(&doc).map_err(|_| "invalid skill paths")?,
        };
        // The saved source already identifies an unlinked directory. Bind
        // aliases to their target too, without logging the resolved path.
        let mut parts: Vec<&[u8]> = Vec::new();
        if directory != resolved {
            parts.extend([resolved.as_os_str().as_encoded_bytes(), &[0]]);
        }
        parts.extend([raw.as_bytes(), &[0], description.as_bytes()]);
        let version = hash(&parts);
        Ok(Self {
            description,
            version,
            paths,
            argument_hint: argument_hint(&doc["argument-hint"], &mut notices),
            notices,
            user_invocable,
            model_invocable,
            allowed_tools: rules(&doc["allowed-tools"]),
            disallowed_tools: names(&doc, "disallowed-tools")?.unwrap_or_default(),
            arguments: names(&doc, "arguments")?.unwrap_or_default(),
            license: text(&doc, "license")?,
            compatibility: text(&doc, "compatibility")?,
            metadata,
        })
    }
}
