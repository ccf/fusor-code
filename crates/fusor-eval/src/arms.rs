//! The arms file of a comparison: which agent configurations run, and the one metric the
//! comparison is about, named before anything runs.

use std::fs;
use std::path::Path;

use fusor_protocol::ProviderId;
use serde::{Deserialize, Serialize};

/// Resolves a model name to the id passed to the agent and the provider that serves it.
pub type Resolve<'a> = &'a dyn Fn(&str) -> Result<(String, ProviderId), String>;

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const LEVELS: [&str; 2] = ["standard", "max"];

/// What a comparison is judged by. Each is a field of a result row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    CostUsd,
    Resolved,
    WallClockS,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArmsFile {
    pub primary_metric: Metric,
    pub arms: Vec<Arm>,
}

/// One configuration: a `fusor` build and the flags it is launched with. An arm that
/// delegates names a sidekick and a level, and the level sets both efforts. An arm that
/// does not names the lead's effort.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arm {
    pub name: String,
    /// As written: a name looked up on `PATH`, or a path relative to the arms file.
    pub fusor_bin: String,
    /// The Linux x86_64 build SWE-bench tasks run, relative to the arms file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_fusor_bin: Option<String>,
    pub delegate: bool,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidekick_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// The environment variables holding the keys of the providers this arm's models use.
    #[serde(skip)]
    pub keys: Vec<&'static str>,
}

/// Reads and checks the arms file at `path`, with every model resolved to its full id.
pub fn load_arms(path: &Path, resolve: Resolve) -> Result<ArmsFile, String> {
    let at = |e: String| format!("{}: {e}", path.display());
    let text = fs::read_to_string(path).map_err(|e| at(format!("cannot read: {e}")))?;
    let mut file: ArmsFile = serde_json::from_str(&text).map_err(|e| at(e.to_string()))?;
    if file.arms.len() < 2 {
        return Err(at("a comparison needs at least two arms".into()));
    }
    for i in 0..file.arms.len() {
        let (before, rest) = file.arms.split_at_mut(i);
        let arm = &mut rest[0];
        // Each arm's results go in a directory named after it, and some file systems
        // ignore case.
        if before
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case(&arm.name))
        {
            return Err(at(format!("duplicate arm name {:?}", arm.name)));
        }
        check(arm, resolve).map_err(|e| at(format!("arm {:?}: {e}", arm.name)))?;
    }
    Ok(file)
}

fn check(arm: &mut Arm, resolve: Resolve) -> Result<(), String> {
    let name_ok = arm.name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && arm
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !name_ok {
        return Err(
            "the name must be letters, digits, '_' or '-', starting with a letter or digit".into(),
        );
    }
    let delegate = arm.delegate;
    for (field, set, wanted) in [
        ("sidekick_model", arm.sidekick_model.is_some(), delegate),
        ("level", arm.level.is_some(), delegate),
        ("effort", arm.effort.is_some(), !delegate),
    ] {
        if set != wanted {
            let verb = if wanted { "needs" } else { "does not take" };
            return Err(format!("`delegate: {delegate}` {verb} `{field}`"));
        }
    }
    one_of("effort", arm.effort.as_deref(), &EFFORTS)?;
    one_of("level", arm.level.as_deref(), &LEVELS)?;
    for model in std::iter::once(&mut arm.model).chain(&mut arm.sidekick_model) {
        let (id, provider) = resolve(model)?;
        *model = id;
        if let Some(key) = key_var(provider)
            && !arm.keys.contains(&key)
        {
            arm.keys.push(key);
        }
    }
    Ok(())
}

fn one_of(field: &str, value: Option<&str>, allowed: &[&str]) -> Result<(), String> {
    match value {
        Some(v) if !allowed.contains(&v) => Err(format!(
            "`{field}` {v:?} must be one of {}",
            allowed.join(", ")
        )),
        _ => Ok(()),
    }
}

/// The environment variable that holds a provider's key; `None` when it takes none.
fn key_var(provider: ProviderId) -> Option<&'static str> {
    match provider {
        ProviderId::Anthropic => Some("ANTHROPIC_API_KEY"),
        ProviderId::OpenAi => Some("OPENAI_API_KEY"),
        ProviderId::OpenRouter => Some("OPENROUTER_API_KEY"),
        ProviderId::Local => None,
    }
}
