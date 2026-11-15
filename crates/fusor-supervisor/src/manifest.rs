//! Manifests and the runner and build config embedded in them (Ruling 21, Task 11 reviews).
//!
//! A changed manifest is flagged `Manifest` for the lead's review. A change to one of the
//! keys a manifest's tools read as runner or build config is a protected path that needs
//! approval before it merges, because it can run code or skip tests outside the gates:
//!
//! - `package.json`, `package.json5`: `scripts`, `jest`, `mocha`, `ava`, `vitest`, `c8`,
//!   `nyc`
//! - `package.yaml`: never parsed (a YAML parser can be made to overflow its stack or expand
//!   aliases without bound), so every change to it is gated
//! - `deno.json`, `deno.jsonc`: `tasks`, `test`
//! - `pyproject.toml`: `tool.pytest*`, `tool.coverage*`, `tool.tox`, `tool.poe`,
//!   `tool.taskipy`, `tool.pdm.scripts`, `tool.rye.scripts`, `tool.hatch.envs.*.scripts`
//!   and `.extra-args`, `tool.hatch.build.hooks` and `tool.hatch.build.targets.*.hooks`
//!   (build scripts),
//!   `project.entry-points.pytest11`, and `build-system.backend-path` (a build script)
//! - `Cargo.toml` (`[project]` read as `[package]`; both at once is refused):
//!   `package.autotests`, `package.autobenches`, `[[test]]`, `[[bench]]`, `test`, `harness`
//!   and `doctest` of `[lib]`, `[[bin]]` and `[[example]]`, `workspace.members`, `exclude`
//!   and `default-members`, and `package.build` (a build script)
//! - `setup.cfg`: `[tool:pytest]`
//!
//! Each side is parsed strictly. A side that cannot be read or parsed, that is not a table at
//! the top, that names a watched key twice, or that is over `Limits.manifest_parse_bytes`
//! counts as changed, so the path is gated.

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

/// Whether `path` names a manifest, at any depth, in any case and in any form
/// ([`crate::protected::fold_forms`]): the narrow form can keep the `build.gradle` prefix
/// where the wide one does not.
pub fn is_manifest(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        crate::protected::fold_forms(&n.to_string_lossy())
            .iter()
            .any(|n| MANIFESTS.contains(&n.as_str()) || n.starts_with("build.gradle"))
    })
}

/// The wide form of `path`'s name, the one key [`kind`] matches: every name it matches is
/// ASCII, and no name equals an ASCII name in the narrow form alone.
fn lower_name(path: &Path) -> Option<String> {
    path.file_name()
        .map(|n| crate::protected::fold_name(&n.to_string_lossy()))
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
///
/// A side over `max_bytes` is not parsed and counts as changed.
pub fn gated_classes(
    path: &Path,
    before: Option<Option<Vec<u8>>>,
    after: Option<Option<Vec<u8>>>,
    max_bytes: u64,
) -> Vec<ProtectedClass> {
    let Some(k) = kind(path) else {
        return Vec::new();
    };
    let side = |s: Option<Option<Vec<u8>>>| -> Result<Watched, ()> {
        match s {
            None => Ok(Watched::new()),
            Some(None) => Err(()),
            Some(Some(bytes)) if bytes.len() as u64 > max_bytes => Err(()),
            Some(Some(bytes)) => watched(k, &bytes),
        }
    };
    let (Ok(b), Ok(a)) = (side(before), side(after)) else {
        return vec![ProtectedClass::ToolConfig];
    };
    let mut classes = Vec::new();
    for key in b.keys().chain(a.keys()) {
        if b.get(key) != a.get(key) {
            let build = key == "package.build"
                || key == "build-system.backend-path"
                || (key.starts_with("tool.hatch.build.") && key.ends_with("hooks"));
            let class = if build {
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
        Kind::Deno => json_keys(text, &["tasks", "test"]),
        // Never parsed: YAML parsers recurse and expand aliases without bound, so a crafted
        // file could crash Fusor. Every change counts.
        Kind::NodeYaml => Err(()),
        Kind::Pyproject => pyproject_keys(&toml(text)?),
        Kind::Cargo => cargo_keys(&toml(text)?),
        Kind::SetupCfg => ini_section(text, "tool:pytest"),
    }
}

/// `pyproject.toml`'s runner and build config.
fn pyproject_keys(doc: &toml_edit::DocumentMut) -> Result<Watched, ()> {
    let mut out = Watched::new();
    let mut put = |key: String, item: &toml_edit::Item| {
        out.insert(key, item_json(item).to_string());
    };
    if let Some(tool) = table(doc.get("tool"))? {
        for (key, item) in tool.iter() {
            let runner = key.starts_with("pytest")
                || key.starts_with("coverage")
                || matches!(key, "tox" | "poe" | "taskipy");
            if runner {
                put(format!("tool.{key}"), item);
            }
        }
        for tool_name in ["pdm", "rye"] {
            if let Some(t) = table(tool.get(tool_name))?
                && let Some(scripts) = t.get("scripts")
            {
                put(format!("tool.{tool_name}.scripts"), scripts);
            }
        }
        let hatch = table(tool.get("hatch"))?;
        if let Some(envs) = hatch.map(|h| table(h.get("envs"))).transpose()?.flatten() {
            for (env, item) in envs.iter() {
                let Some(env_table) = table(Some(item))? else {
                    continue;
                };
                for key in ["scripts", "extra-args"] {
                    if let Some(v) = env_table.get(key) {
                        put(format!("tool.hatch.envs.{env}.{key}"), v);
                    }
                }
            }
        }
        // Build hooks run code at build time: `[tool.hatch.build.hooks.*]` and each
        // target's `[tool.hatch.build.targets.*.hooks.*]`.
        if let Some(build) = hatch.map(|h| table(h.get("build"))).transpose()?.flatten() {
            if let Some(hooks) = build.get("hooks") {
                put("tool.hatch.build.hooks".into(), hooks);
            }
            if let Some(targets) = table(build.get("targets"))? {
                for (target, item) in targets.iter() {
                    if let Some(hooks) = table(Some(item))?.and_then(|t| t.get("hooks")) {
                        put(format!("tool.hatch.build.targets.{target}.hooks"), hooks);
                    }
                }
            }
        }
    }
    let entry_points = table(doc.get("project"))?
        .map(|p| table(p.get("entry-points")))
        .transpose()?
        .flatten();
    if let Some(pytest11) = entry_points.and_then(|e| e.get("pytest11")) {
        put("project.entry-points.pytest11".into(), pytest11);
    }
    if let Some(backend) = table(doc.get("build-system"))?.and_then(|b| b.get("backend-path")) {
        put("build-system.backend-path".into(), backend);
    }
    Ok(out)
}

/// `Cargo.toml`'s test, bench and build config. `[project]` is Cargo's old name for
/// `[package]`; a file with both is refused.
fn cargo_keys(doc: &toml_edit::DocumentMut) -> Result<Watched, ()> {
    let mut out = Watched::new();
    let package = match (table(doc.get("package"))?, table(doc.get("project"))?) {
        (Some(_), Some(_)) => return Err(()),
        (p, q) => p.or(q),
    };
    if let Some(package) = package {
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
    // Whether the lib, bins and examples run as tests, and under which harness.
    let target = |item: &toml_edit::Item| -> Value {
        let mut picked = serde_json::Map::new();
        if let Some(t) = item.as_table_like() {
            for key in ["test", "harness", "doctest"] {
                if let Some(v) = t.get(key) {
                    picked.insert(key.into(), item_json(v));
                }
            }
        }
        Value::Object(picked)
    };
    if let Some(lib) = doc.get("lib") {
        table(Some(lib))?;
        out.insert("lib".into(), target(lib).to_string());
    }
    for key in ["bin", "example"] {
        if let Some(item) = doc.get(key) {
            let tables = item.as_array_of_tables().ok_or(())?;
            let picked: Vec<Value> = tables
                .iter()
                .map(|t| target(&toml_edit::Item::Table(t.clone())))
                .collect();
            out.insert(key.into(), Value::Array(picked).to_string());
        }
    }
    if let Some(ws) = table(doc.get("workspace"))? {
        for key in ["members", "exclude", "default-members"] {
            if let Some(item) = ws.get(key) {
                out.insert(format!("workspace.{key}"), item_json(item).to_string());
            }
        }
    }
    Ok(out)
}

/// `item` as a table, `None` when absent; anything else is refused.
fn table(item: Option<&toml_edit::Item>) -> Result<Option<&dyn toml_edit::TableLike>, ()> {
    match item {
        None => Ok(None),
        Some(i) => i.as_table_like().map(Some).ok_or(()),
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

/// The lines of the INI section `name`, read as pytest's iniconfig reads `setup.cfg` and
/// `tox.ini`: a line whose first character is `#` or `;` is a comment; one whose first
/// character is `[` is a section header, after any `#` or `;` comment on it is dropped; one
/// that starts with whitespace continues the value before it, whatever it holds, so an
/// indented `[foo]` is not a header. A `[` line that is not a clean header, or a section
/// header that appears twice, is refused, and so is a text holding a line break Python
/// splits on and `str::lines` does not (a lone `\r`, `\x0b`, `\x0c`, `\x1c` to `\x1e`,
/// U+0085, U+2028, U+2029). Lines are kept with their leading whitespace, which
/// tells a continuation from a new key.
fn ini_section(text: &str, name: &str) -> Result<Watched, ()> {
    // Python splits lines on these too (`str.splitlines`), so pytest would see lines here
    // that `lines()` does not: refuse them rather than read a different file.
    let bad_break = |(i, c): (usize, char)| match c {
        '\r' => !text[i + 1..].starts_with('\n'),
        '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}' => true,
        _ => false,
    };
    if text.char_indices().any(bad_break) {
        return Err(());
    }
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
        if line.trim().is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') {
            let header = line.split(['#', ';']).next().unwrap_or("").trim_end();
            let h = header
                .strip_prefix('[')
                .and_then(|h| h.strip_suffix(']'))
                .ok_or(())?;
            flush(&current, &mut body, &mut out);
            let h = h.trim().to_owned();
            if seen.contains(&h) {
                return Err(());
            }
            seen.push(h.clone());
            current = Some(h);
        } else {
            body.push(line.trim_end());
        }
    }
    flush(&current, &mut body, &mut out);
    Ok(out)
}
