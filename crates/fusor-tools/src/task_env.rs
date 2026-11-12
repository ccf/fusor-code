//! The environment sidekick and gate processes run with (Rulings 16, 66, 73 and 83).

use std::collections::BTreeMap;
use std::path::Path;

use crate::env::child_env;
use crate::reap::MARK_VAR;

/// Remote credentials and the helpers that reach them, removed from sidekick and gate
/// environments unless `sidekick.keepRemoteCredentials` is set in the user's own settings
/// (Ruling 16).
pub const REMOTE_CREDENTIALS: [&str; 13] = [
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "KUBECONFIG",
    "DOCKER_CONFIG",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "CLOUDSDK_CONFIG",
    "AZURE_CONFIG_DIR",
];

/// Package-manager cache variables, each pointed at `<run dir>/cache/<tool>`. npm reads its
/// `npm_config_*` variables case-insensitively, so every other spelling is removed.
const TOOL_CACHES: [(&str, &str); 3] = [
    ("npm_config_cache", "npm"),
    ("PIP_CACHE_DIR", "pip"),
    ("UV_CACHE_DIR", "uv"),
];

/// The environment for a sidekick's or a gate's processes: [`child_env`] of `parent`, without
/// [`REMOTE_CREDENTIALS`] unless `keep_remote`, with `TMPDIR` at `<run_dir>/tmp`,
/// `XDG_CACHE_HOME` at `<run_dir>/cache`, the npm, pip and uv caches at
/// `<run_dir>/cache/<tool>`, and `FUSOR_TASK=<mark>`.
///
/// `run_dir` is the task directory for a sidekick and the gate run's directory for a gate
/// (Ruling 66); `mark` is `<session>/<task>` or `<session>/g<n>` (Ruling 83). The caller
/// creates `tmp/` and `cache/`; this only names them. `keep_remote` lifts only the Ruling 16
/// list: names M0's secret-name rule strips stay stripped.
pub fn sidekick_env(
    parent: &BTreeMap<String, String>,
    run_dir: &Path,
    mark: &str,
    keep_remote: bool,
) -> BTreeMap<String, String> {
    let mut env = child_env(parent);
    if !keep_remote {
        for k in REMOTE_CREDENTIALS {
            env.remove(k);
        }
    }
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let cache = run_dir.join("cache");
    env.insert("TMPDIR".into(), path(&run_dir.join("tmp")));
    env.insert("XDG_CACHE_HOME".into(), path(&cache));
    for (var, tool) in TOOL_CACHES {
        env.retain(|k, _| !k.eq_ignore_ascii_case(var));
        env.insert(var.into(), path(&cache.join(tool)));
    }
    env.insert(MARK_VAR.into(), mark.into());
    env
}
