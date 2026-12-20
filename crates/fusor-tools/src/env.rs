//! The environment a command runs with: the parent's, minus provider keys and secrets, plus
//! git configuration a repository cannot override.

use std::collections::BTreeMap;

pub use fusor_config::is_secret_name;

/// Provider credentials, removed whatever their names.
const PROVIDER_KEYS: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// Files bash or sh source on startup, which could re-export what was removed.
const STARTUP_FILES: [&str; 2] = ["BASH_ENV", "ENV"];

/// Variables that change how `cd` moves the shell.
const SHELL_STATE: [&str; 3] = ["CDPATH", "SHELLOPTS", "BASHOPTS"];

/// Whether `name` exports a shell function named `cd`, `pushd` or `popd`, or `builtin`,
/// `command` or `enable`, through which a command reaches those builtins, in either form
/// Bash has used (`BASH_FUNC_cd%%`, and the older `BASH_FUNC_cd()`).
fn overrides_dir_builtin(name: &str) -> bool {
    name.strip_prefix("BASH_FUNC_")
        .and_then(|f| f.strip_suffix("%%").or_else(|| f.strip_suffix("()")))
        .is_some_and(|f| {
            matches!(
                f,
                "cd" | "pushd" | "popd" | "builtin" | "command" | "enable"
            )
        })
}

/// Git configuration added at command-line scope, which repository config cannot override.
/// `safe.bareRepository=explicit` stops git from using a bare repository planted in the
/// working tree, whose config could run commands.
const GIT_GUARD: [(&str, &str); 1] = [("safe.bareRepository", "explicit")];

/// The scout uses Git in the live repository. Disable hooks and background
/// helpers even when enabled in the repository or the user's configuration.
const SCOUT_GIT_GUARD: &[(&str, &str)] = &[
    ("core.hooksPath", "/dev/null"),
    ("core.fsmonitor", "false"),
    ("log.showSignature", "false"),
    ("gpg.program", "false"),
    ("gpg.ssh.program", "false"),
    ("gpg.x509.program", "false"),
    ("core.splitIndex", "false"),
    ("notes.rewrite", "false"),
    ("notes.rewrite.amend", "false"),
    ("notes.rewrite.rebase", "false"),
];

/// Git reads inherited GIT_CONFIG_PARAMETERS last, after all of the
/// numbered entries. Quote literal apostrophes in driver names for Git's
/// single-quoted parameter format. Values are all fixed guard settings.
fn append_git_config(env: &mut BTreeMap<String, String>, mut n: usize, settings: &[(&str, &str)]) {
    for &(key, value) in settings {
        env.insert(format!("GIT_CONFIG_KEY_{n}"), key.into());
        env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.into());
        if let Some(params) = env.get_mut("GIT_CONFIG_PARAMETERS") {
            if params.trim().is_empty() {
                params.clear();
            } else {
                params.push(' ');
            }
            let key = key.replace('\'', r"'\''");
            params.push_str(&format!("'{key}'='{value}'"));
        }
        n += 1;
    }
    env.insert("GIT_CONFIG_COUNT".into(), n.to_string());
}

pub(crate) fn guard_scout_git(env: &mut BTreeMap<String, String>) {
    append_scout_config(env, SCOUT_GIT_GUARD);
    env.insert("GIT_NO_LAZY_FETCH".into(), "1".into());
    // Also close every transport, including on Git without lazy fetch control.
    env.insert("GIT_ALLOW_PROTOCOL".into(), String::new());
}

fn append_scout_config(env: &mut BTreeMap<String, String>, settings: &[(&str, &str)]) {
    let n = env["GIT_CONFIG_COUNT"]
        .parse()
        .expect("count set by child_env");
    append_git_config(env, n, settings);
}

/// A driver's text conversion can be read-only while Git's own cache
/// writes blobs, notes and reflogs. Preserve each case-sensitive subsection.
pub(crate) fn disable_textconv_cache(
    env: &mut BTreeMap<String, String>,
    names: &[u8],
) -> std::io::Result<()> {
    let invalid = || std::io::Error::other("cannot read Git textconv cache settings safely");
    let keys = std::str::from_utf8(names)
        .map_err(|_| invalid())?
        .strip_suffix('\0')
        .ok_or_else(invalid)?;
    let mut settings = Vec::new();
    for key in keys.split('\0') {
        if !key.starts_with("diff.") || !key.ends_with(".cachetextconv") {
            return Err(invalid());
        }
        settings.push((key, "false"));
    }
    append_scout_config(env, &settings);
    Ok(())
}

/// The environment for a child process, from the parent's.
///
/// Provider keys, secret-named variables, `BASH_ENV`/`ENV`, `CDPATH`, `SHELLOPTS`,
/// `BASHOPTS` and exported `cd`, `pushd` and `popd` functions are removed, and
/// `GIT_TERMINAL_PROMPT=0` is set. The user's own
/// `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>` entries are kept in index
/// order (`GIT_CONFIG_KEY_<n>` is secret-named by the segment rule, so they are carried over
/// explicitly), renumbered without gaps, and followed by [`GIT_GUARD`]. An inherited
/// `GIT_CONFIG_PARAMETERS` gets the guard appended, since git reads it last.
pub fn child_env(parent: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = parent
        .iter()
        .filter(|(k, _)| {
            !PROVIDER_KEYS.contains(&k.as_str())
                && !STARTUP_FILES.contains(&k.as_str())
                // The permission policy follows `cd` with CDPATH unset, the shell options
                // as Bash starts them (no `physical` or `cdable_vars`), and the builtin
                // `cd`, `pushd` and `popd`, not exported functions of those names.
                && !SHELL_STATE.contains(&k.as_str())
                && !overrides_dir_builtin(k)
                && !is_secret_name(k)
                && !is_git_config(k)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    if let Some(p) = parent.get("GIT_CONFIG_PARAMETERS") {
        env.insert("GIT_CONFIG_PARAMETERS".into(), p.clone());
    }

    // The indices actually present below the count, so a huge count costs nothing.
    let count: u64 = parent
        .get("GIT_CONFIG_COUNT")
        .and_then(|c| c.trim().parse().ok())
        .unwrap_or(0);
    let mut user: Vec<(u64, &str, &str)> = parent
        .iter()
        .filter_map(|(k, key)| {
            let i = k.strip_prefix("GIT_CONFIG_KEY_")?;
            // Only the decimal form git itself looks up: `GIT_CONFIG_KEY_007` is not entry 7.
            let n: u64 = i
                .parse()
                .ok()
                .filter(|n: &u64| *n < count && n.to_string() == i)?;
            let value = parent.get(&format!("GIT_CONFIG_VALUE_{i}"))?;
            Some((n, key.as_str(), value.as_str()))
        })
        .collect();
    user.sort_unstable_by_key(|(n, ..)| *n);
    let count = user.len();
    for (n, (_, key, value)) in user.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{n}"), key.into());
        env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.into());
    }
    append_git_config(&mut env, count, &GIT_GUARD);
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
