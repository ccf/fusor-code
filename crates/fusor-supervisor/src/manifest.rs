//! Manifests and the runner and build config embedded in them (Ruling 21, Task 11 reviews).
//!
//! A changed manifest is flagged `Manifest` for the lead's review. A change to one of the
//! keys a manifest's tools read as runner or build config is a protected path that needs
//! approval before it merges, because it can run code or skip tests outside the gates:
//!
//! - `package.json`, `package.json5`, `package.yaml`: `scripts`, `jest`, `mocha`, `ava`,
//!   `vitest`, `c8`, `nyc`
//! - `deno.json`, `deno.jsonc`: `tasks`
//! - `pyproject.toml`: `tool.pytest*`, `tool.coverage*`, `tool.tox`
//! - `Cargo.toml`: `package.autotests`, `package.autobenches`, `[[test]]`, `[[bench]]`, and
//!   `package.build` (a build script)
//! - `setup.cfg`: `[tool:pytest]`
//!
//! Each side is parsed strictly. A side that cannot be read or parsed, that is not a table at
//! the top, or that names a watched key twice counts as changed, so the path is gated.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use fusor_protocol::task::ProtectedClass;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;

/// The manifests, by lowercased file name (`build.gradle*` too, by prefix).
const MANIFESTS: [&str; 11] = [
    "cargo.toml",
    "pyproject.toml",
    "setup.cfg",
    "go.mod",
    "gemfile",
    "pom.xml",
    "package.json",
    "package.json5",
    "package.yaml",
    "deno.json",
    "deno.jsonc",
];

const NODE_KEYS: [&str; 7] = ["scripts", "jest", "mocha", "ava", "vitest", "c8", "nyc"];

/// Whether `path` names a manifest, at any depth and in any case.
pub fn is_manifest(path: &Path) -> bool {
    lower_name(path)
        .is_some_and(|n| MANIFESTS.contains(&n.as_str()) || n.starts_with("build.gradle"))
}

fn lower_name(path: &Path) -> Option<String> {
    path.file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
}

#[derive(Clone, Copy)]
enum Kind {
    Node,
    NodeYaml,
    Deno,
    Pyproject,
    Cargo,
    SetupCfg,
}

fn kind(path: &Path) -> Option<Kind> {
    Some(match lower_name(path)?.as_str() {
        "package.json" | "package.json5" => Kind::Node,
        "package.yaml" => Kind::NodeYaml,
        "deno.json" | "deno.jsonc" => Kind::Deno,
        "pyproject.toml" => Kind::Pyproject,
        "cargo.toml" => Kind::Cargo,
        "setup.cfg" => Kind::SetupCfg,
        _ => return None,
    })
}

/// Each watched key present in a file, with its value in a canonical text form.
type Watched = BTreeMap<String, String>;

/// The classes a change to `path` from `before` to `after` (`None`: absent; `Some(None)`:
/// present but unreadable) touches through its watched keys. Empty when `path` is not a
/// manifest with watched keys, or none of them changed.
pub fn gated_classes(
    path: &Path,
    before: Option<Option<Vec<u8>>>,
    after: Option<Option<Vec<u8>>>,
) -> Vec<ProtectedClass> {
    let Some(k) = kind(path) else {
        return Vec::new();
    };
    let side = |s: Option<Option<Vec<u8>>>| -> Result<Watched, ()> {
        match s {
            None => Ok(Watched::new()),
            Some(None) => Err(()),
            Some(Some(bytes)) => watched(k, &bytes),
        }
    };
    let (Ok(b), Ok(a)) = (side(before), side(after)) else {
        return vec![ProtectedClass::ToolConfig];
    };
    let mut classes = Vec::new();
    for key in b.keys().chain(a.keys()) {
        if b.get(key) != a.get(key) {
            let class = if key == "package.build" {
                ProtectedClass::BuildScripts
            } else {
                ProtectedClass::ToolConfig
            };
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
    }
    classes
}

fn watched(k: Kind, bytes: &[u8]) -> Result<Watched, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    match k {
        Kind::Node => json_keys(text, &NODE_KEYS),
        Kind::Deno => json_keys(text, &["tasks"]),
        Kind::NodeYaml => yaml_keys(text, &NODE_KEYS),
        Kind::Pyproject => {
            let doc = toml(text)?;
            let mut out = Watched::new();
            if let Some(tool) = doc.get("tool") {
                let tool = tool.as_table_like().ok_or(())?;
                for (key, item) in tool.iter() {
                    if key.starts_with("pytest") || key.starts_with("coverage") || key == "tox" {
                        out.insert(format!("tool.{key}"), item_json(item).to_string());
                    }
                }
            }
            Ok(out)
        }
        Kind::Cargo => {
            let doc = toml(text)?;
            let mut out = Watched::new();
            if let Some(package) = doc.get("package") {
                let package = package.as_table_like().ok_or(())?;
                for key in ["autotests", "autobenches", "build"] {
                    if let Some(item) = package.get(key) {
                        out.insert(format!("package.{key}"), item_json(item).to_string());
                    }
                }
            }
            for key in ["test", "bench"] {
                if let Some(item) = doc.get(key) {
                    out.insert(key.to_owned(), item_json(item).to_string());
                }
            }
            Ok(out)
        }
        Kind::SetupCfg => ini_section(text, "tool:pytest"),
    }
}

/// The top-level `keys` of a JSON object, refusing one named twice.
fn json_keys(text: &str, keys: &[&str]) -> Result<Watched, ()> {
    let entries: Entries = serde_json::from_str(text).map_err(|_| ())?;
    let mut out = Watched::new();
    for (key, value) in entries.0 {
        if keys.contains(&key.as_str()) && out.insert(key, value.to_string()).is_some() {
            return Err(());
        }
    }
    Ok(out)
}

/// A JSON object's entries in order, duplicates kept.
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Entries;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Entries, A::Error> {
                let mut v = Vec::new();
                while let Some(entry) = m.next_entry::<String, Value>()? {
                    v.push(entry);
                }
                Ok(Entries(v))
            }
        }
        d.deserialize_map(V)
    }
}

/// The top-level `keys` of a YAML mapping.
fn yaml_keys(text: &str, keys: &[&str]) -> Result<Watched, ()> {
    use yaml_rust2::{Yaml, YamlLoader};
    let docs = YamlLoader::load_from_str(text).map_err(|_| ())?;
    let [doc] = docs.as_slice() else {
        return Err(());
    };
    let Yaml::Hash(map) = doc else {
        return Err(());
    };
    let mut out = Watched::new();
    for (key, value) in map {
        if let Yaml::String(key) = key
            && keys.contains(&key.as_str())
            && out.insert(key.clone(), format!("{value:?}")).is_some()
        {
            return Err(());
        }
    }
    Ok(out)
}

fn toml(text: &str) -> Result<toml_edit::DocumentMut, ()> {
    text.parse::<toml_edit::DocumentMut>().map_err(|_| ())
}

/// A TOML item as JSON, for comparison.
fn item_json(item: &toml_edit::Item) -> Value {
    use toml_edit::Item;
    match item {
        Item::None => Value::Null,
        Item::Value(v) => value_json(v),
        Item::Table(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), item_json(v)))
                .collect(),
        ),
        Item::ArrayOfTables(a) => Value::Array(
            a.iter()
                .map(|t| {
                    Value::Object(
                        t.iter()
                            .map(|(k, v)| (k.to_owned(), item_json(v)))
                            .collect(),
                    )
                })
                .collect(),
        ),
    }
}

fn value_json(v: &toml_edit::Value) -> Value {
    use toml_edit::Value as T;
    match v {
        T::String(s) => Value::String(s.value().clone()),
        T::Integer(i) => Value::from(*i.value()),
        T::Float(f) => Value::String(format!("{:?}", f.value())),
        T::Boolean(b) => Value::Bool(*b.value()),
        T::Datetime(d) => Value::String(d.value().to_string()),
        T::Array(a) => Value::Array(a.iter().map(value_json).collect()),
        T::InlineTable(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), value_json(v)))
                .collect(),
        ),
    }
}

/// The lines of the INI section `name`, trimmed, without blanks and comments. A section
/// header that appears twice is refused.
fn ini_section(text: &str, name: &str) -> Result<Watched, ()> {
    let mut out = Watched::new();
    let (mut current, mut body): (Option<String>, Vec<&str>) = (None, Vec::new());
    let mut seen = Vec::new();
    let flush = |current: &Option<String>, body: &mut Vec<&str>, out: &mut Watched| {
        if current.as_deref() == Some(name) {
            out.insert(name.to_owned(), body.join("\n"));
        }
        body.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if let Some(h) = t.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            flush(&current, &mut body, &mut out);
            let h = h.trim().to_owned();
            if seen.contains(&h) {
                return Err(());
            }
            seen.push(h.clone());
            current = Some(h);
        } else {
            body.push(t);
        }
    }
    flush(&current, &mut body, &mut out);
    Ok(out)
}
