//! The environment a command runs with: the parent's, minus provider keys and secrets, plus
//! git configuration a repository cannot override.

use std::collections::BTreeMap;

/// Provider credentials, removed whatever their names.
const PROVIDER_KEYS: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// Name segments that mark a variable secret.
const SECRET_SEGMENTS: [&str; 8] = [
    "KEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "CREDENTIALS",
    "PRIVATE",
];

/// Git configuration added at command-line scope, which repository config cannot override.
/// `safe.bareRepository=explicit` stops git from using a bare repository planted in the
/// working tree, whose config could run commands.
const GIT_GUARD: [(&str, &str); 1] = [("safe.bareRepository", "explicit")];

/// Whether `name` is secret-named: any `_`-separated segment of its uppercased form is
/// `KEY`, `SECRET`, `TOKEN`, `PASSWORD`, `PASSWD`, `CREDENTIAL`, `CREDENTIALS` or
/// `PRIVATE`, or it ends in `APIKEY`.
pub fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with("APIKEY") || upper.split('_').any(|s| SECRET_SEGMENTS.contains(&s))
}

/// The environment for a child process, from the parent's.
///
/// Provider keys and secret-named variables are removed. The user's own
/// `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>` entries are kept in order
/// (`GIT_CONFIG_KEY_<n>` is secret-named by the segment rule, so they are carried over
/// explicitly), renumbered without gaps, and followed by [`GIT_GUARD`].
pub fn child_env(parent: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = parent
        .iter()
        .filter(|(k, _)| {
            !PROVIDER_KEYS.contains(&k.as_str()) && !is_secret_name(k) && !is_git_config(k)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let count: usize = parent
        .get("GIT_CONFIG_COUNT")
        .and_then(|c| c.trim().parse().ok())
        .unwrap_or(0);
    let user = (0..count).filter_map(|i| {
        let key = parent.get(&format!("GIT_CONFIG_KEY_{i}"))?;
        let value = parent.get(&format!("GIT_CONFIG_VALUE_{i}"))?;
        Some((key.as_str(), value.as_str()))
    });
    let mut n = 0;
    for (key, value) in user.chain(GIT_GUARD) {
        env.insert(format!("GIT_CONFIG_KEY_{n}"), key.into());
        env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.into());
        n += 1;
    }
    env.insert("GIT_CONFIG_COUNT".into(), n.to_string());
    env
}

/// Whether `name` is one of git's command-line config variables, rebuilt by [`child_env`].
fn is_git_config(name: &str) -> bool {
    name == "GIT_CONFIG_COUNT"
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

/// The process environment, without entries that are not UTF-8.
pub(crate) fn process_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}
