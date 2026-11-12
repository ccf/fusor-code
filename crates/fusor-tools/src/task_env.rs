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

/// Credentials and credential handles removed from sidekick and gate environments whatever
/// `keep_remote` says (Ruling 16), compared without regard to case.
const CREDENTIAL_HANDLES: [&str; 9] = [
    "PGPASSWORD",
    "MYSQL_PWD",
    "DOCKER_AUTH_CONFIG",
    "BW_SESSION",
    "GPG_AGENT_INFO",
    "KRB5CCNAME",
    "DOCKER_HOST",
    "DBUS_SESSION_BUS_ADDRESS",
    "NETRC",
];

/// Proxy variables, removed only when their URL carries userinfo (`user:pass@`).
const PROXIES: [&str; 3] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"];

/// Whether `name=value` hands a sidekick a credential under Ruling 16's fixed list:
/// [`CREDENTIAL_HANDLES`], `*_AUTHTOKEN`, `OP_SESSION_*`, `NPM_CONFIG__AUTH*` and a proxy
/// URL with userinfo, all in any case.
fn is_credential_handle(name: &str, value: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    CREDENTIAL_HANDLES.contains(&upper.as_str())
        || upper.ends_with("_AUTHTOKEN")
        || upper.starts_with("OP_SESSION_")
        || upper.starts_with("NPM_CONFIG__AUTH")
        || (PROXIES.contains(&upper.as_str()) && has_userinfo(value))
}

/// Whether a URL, with or without a scheme, carries userinfo before its host.
fn has_userinfo(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.contains('@')
}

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
/// creates `tmp/` and `cache/`; this only names them.
///
/// `keep_remote` restores only [`REMOTE_CREDENTIALS`], and of those only the names M0's
/// secret-name rule lets through: `AWS_SHARED_CREDENTIALS_FILE` and
/// `GOOGLE_APPLICATION_CREDENTIALS` stay stripped. It never restores the credential handles
/// (`PGPASSWORD`, `MYSQL_PWD`, `*_AUTHTOKEN`, `NPM_CONFIG__AUTH*`, `DOCKER_AUTH_CONFIG`,
/// `BW_SESSION`, `OP_SESSION_*`, `GPG_AGENT_INFO`, `KRB5CCNAME`, `DOCKER_HOST`,
/// `DBUS_SESSION_BUS_ADDRESS`, `NETRC`, and `HTTP(S)_PROXY`/`ALL_PROXY` whose URL carries
/// userinfo), in any case.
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
    env.retain(|k, v| !is_credential_handle(k, v));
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
