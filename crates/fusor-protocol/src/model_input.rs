//! The strict parser for model-written input.
//!
//! The contract types accept unknown fields, so journals stay readable across versions.
//! Strictness lives here instead. Before serde runs, the input is walked against the type's
//! own JSON Schema, the one the model is shown, and every key that schema does not name is
//! refused. The schema must be closed (`additionalProperties: false`) on every object with
//! named properties. Walking the JSON first covers the shapes serde buffers internally
//! (internally tagged and untagged enums, `#[serde(flatten)]`), where serde reports no
//! ignored keys. Types and values are left to serde.

use std::fmt;

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// Model-written input that was refused.
#[derive(Debug)]
pub enum ModelInputError {
    /// The value does not fit the type.
    Invalid(String),
    /// Fields the type does not have, as sorted dotted paths such as `acceptance.0.cwd`.
    UnknownFields(Vec<String>),
    /// The type's schema is open, or uses a form this check does not follow, at the given
    /// JSON pointer, so unknown fields could not be refused there. A bug in the type: add
    /// `#[schemars(deny_unknown_fields)]`.
    OpenSchema(String),
}

impl fmt::Display for ModelInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(e) => write!(f, "{e}"),
            Self::UnknownFields(paths) => write!(f, "unknown fields: {}", paths.join(", ")),
            Self::OpenSchema(at) => write!(f, "the input schema is open at {at:?}"),
        }
    }
}

impl std::error::Error for ModelInputError {}

/// Parses model-written input, such as a brief or a report.
///
/// Any key that `T`'s generated JSON Schema does not name is refused as `UnknownFields`, with
/// its path, including inside tagged and untagged enums and flattened structs. Only then is
/// the input deserialized; a type error is `Invalid`. A type whose schema is open anywhere is
/// refused as `OpenSchema`, so a missing attribute fails closed.
pub fn parse_model_input<T: DeserializeOwned + JsonSchema>(
    input: Value,
) -> Result<T, ModelInputError> {
    let schema = SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    check_closed(&schema, &mut String::new())?;

    let mut unknown = Vec::new();
    Walk { root: &schema }.unknown_keys(&schema, &input, "", &mut unknown)?;
    if !unknown.is_empty() {
        unknown.sort();
        unknown.dedup();
        return Err(ModelInputError::UnknownFields(unknown));
    }

    // The schema and the serde impl should agree; any key serde still ignores is refused.
    let mut ignored = Vec::new();
    let parsed = serde_ignored::deserialize(input, |path| ignored.push(path.to_string()))
        .map_err(|e| ModelInputError::Invalid(e.to_string()))?;
    if ignored.is_empty() {
        Ok(parsed)
    } else {
        Err(ModelInputError::UnknownFields(ignored))
    }
}

/// Keywords whose values are literals, not subschemas.
const LITERALS: [&str; 4] = ["const", "default", "enum", "examples"];

/// Refuses a schema with an object that names properties but leaves others allowed, or that
/// uses `allOf`, which the walk does not follow. `at` is the JSON pointer of `schema`.
fn check_closed(schema: &Value, at: &mut String) -> Result<(), ModelInputError> {
    match schema {
        Value::Object(map) => {
            let open = map.contains_key("properties")
                && map.get("additionalProperties") != Some(&Value::Bool(false));
            if open || map.contains_key("allOf") {
                return Err(ModelInputError::OpenSchema(at.clone()));
            }
            for (key, child) in map {
                if LITERALS.contains(&key.as_str()) {
                    continue;
                }
                let len = at.len();
                at.push('/');
                at.push_str(&key.replace('~', "~0").replace('/', "~1"));
                check_closed(child, at)?;
                at.truncate(len);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                let len = at.len();
                at.push_str(&format!("/{i}"));
                check_closed(child, at)?;
                at.truncate(len);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Walks input against a schema. Choosing a `oneOf`/`anyOf` branch walks each fitting branch,
/// so a recursive type with optional or enum-valued recursion can cost time exponential in
/// depth; no contract type is recursive.
struct Walk<'a> {
    root: &'a Value,
}

impl<'a> Walk<'a> {
    /// Follows a local `$ref` such as `#/$defs/Inner`.
    fn resolve(&self, mut schema: &'a Value) -> Result<&'a Value, ModelInputError> {
        // A bound on chains of references to references.
        for _ in 0..64 {
            let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
                return Ok(schema);
            };
            schema = reference
                .strip_prefix('#')
                .and_then(|pointer| self.root.pointer(pointer))
                .ok_or_else(|| ModelInputError::OpenSchema(reference.to_owned()))?;
        }
        Err(ModelInputError::OpenSchema("$ref chain".into()))
    }

    /// Collects into `out` every key in `value` that `schema` does not name. A value that
    /// fits no branch of a `oneOf` or `anyOf` is left for serde to refuse.
    fn unknown_keys(
        &self,
        schema: &'a Value,
        value: &Value,
        path: &str,
        out: &mut Vec<String>,
    ) -> Result<(), ModelInputError> {
        let schema = self.resolve(schema)?;
        if let Some(branch) = self.branch(schema, value)? {
            return self.unknown_keys(branch, value, path, out);
        }
        match value {
            Value::Object(fields) => {
                let properties = schema.get("properties").and_then(Value::as_object);
                let extra = schema.get("additionalProperties").filter(|v| v.is_object());
                for (key, child) in fields {
                    let child_path = join(path, key);
                    match (properties.and_then(|p| p.get(key)), extra) {
                        (Some(sub), _) | (None, Some(sub)) => {
                            self.unknown_keys(sub, child, &child_path, out)?
                        }
                        (None, None) if properties.is_some() => out.push(child_path),
                        // No properties named and no map schema: `true` or an open value.
                        (None, None) => {}
                    }
                }
            }
            Value::Array(items) => {
                let prefix = schema.get("prefixItems").and_then(Value::as_array);
                for (i, item) in items.iter().enumerate() {
                    let sub = prefix
                        .and_then(|p| p.get(i))
                        .or_else(|| schema.get("items"));
                    if let Some(sub) = sub.filter(|s| s.is_object()) {
                        self.unknown_keys(sub, item, &join(path, &i.to_string()), out)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// For a `oneOf` or `anyOf` schema, the branch `value` fits. Among branches whose
    /// types, constants and required keys fit, the one naming the most of its keys is chosen
    /// (the first on a tie), so an unknown key is reported against the branch the input was
    /// meant for.
    fn branch(
        &self,
        schema: &'a Value,
        value: &Value,
    ) -> Result<Option<&'a Value>, ModelInputError> {
        let Some(branches) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
        else {
            return Ok(None);
        };
        let mut best: Option<(usize, &'a Value)> = None;
        for branch in branches {
            if !self.fits(branch, value)? {
                continue;
            }
            let mut unknown = Vec::new();
            self.unknown_keys(branch, value, "", &mut unknown)?;
            if unknown.is_empty() {
                return Ok(Some(branch));
            }
            if best.is_none_or(|(fewest, _)| unknown.len() < fewest) {
                best = Some((unknown.len(), branch));
            }
        }
        let first_fit = best.map(|(_, branch)| branch);
        // No branch fits: an empty object schema names no keys and leaves the error to serde.
        static NONE: Value = Value::Null;
        Ok(Some(first_fit.unwrap_or(&NONE)))
    }

    /// Whether `value` has the branch's type, constants and required keys.
    fn fits(&self, schema: &'a Value, value: &Value) -> Result<bool, ModelInputError> {
        let schema = self.resolve(schema)?;
        if let Some(branches) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
        {
            for branch in branches {
                if self.fits(branch, value)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Some(expected) = schema.get("const")
            && expected != value
        {
            return Ok(false);
        }
        if let Some(types) = schema.get("type")
            && !has_type(types, value)
        {
            return Ok(false);
        }
        if let Value::Object(fields) = value {
            let required = schema.get("required").and_then(Value::as_array);
            if required
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|key| !fields.contains_key(key))
            {
                return Ok(false);
            }
            let empty = Map::new();
            let properties = schema
                .get("properties")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            for (key, sub) in properties {
                let sub = self.resolve(sub)?;
                if let (Some(expected), Some(got)) = (sub.get("const"), fields.get(key))
                    && expected != got
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Whether `value` is one of the JSON Schema `types` (a name or a list of names).
fn has_type(types: &Value, value: &Value) -> bool {
    let is = |name: &str| match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => false,
    };
    match types {
        Value::String(name) => is(name),
        Value::Array(names) => names.iter().filter_map(Value::as_str).any(is),
        _ => true,
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}
