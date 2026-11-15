//! The environment inside the sandbox (Ruling S19): an allowlist applied on top of the
//! environment `fusor-tools` already built (`child_env`, and `sidekick_env` for a run
//! directory), so nothing the parent exported reaches a sandboxed command unless it is named.

use std::collections::BTreeMap;
use std::path::Path;

use fusor_config::{SandboxSettings, is_secret_name};

use crate::{ProxyEndpoint, ScopeKind, ScopePolicy};

/// The user's real toolchain homes, which the sandbox pins so the read-only toolchains are
/// found whatever a command's `HOME` is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RealHomes {
    pub cargo_home: Option<String>,
    pub rustup_home: Option<String>,
    pub gopath: Option<String>,
}

impl RealHomes {
    /// From the parent's environment, with the toolchains' own defaults under `home`.
    pub fn from_env(env: &BTreeMap<String, String>, home: &Path) -> Self {
        let var = |name: &str, default: &str| {
            Some(
                env.get(name)
                    .filter(|v| !v.is_empty())
                    .cloned()
                    .unwrap_or_else(|| home.join(default).to_string_lossy().into_owned()),
            )
        };
        RealHomes {
            cargo_home: var("CARGO_HOME", ".cargo"),
            rustup_home: var("RUSTUP_HOME", ".rustup"),
            gopath: var("GOPATH", "go"),
        }
    }
}

/// Names kept as they are.
const KEEP: &[&str] = &[
    "PATH",
    "LANG",
    "TERM",
    "TZ",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "XDG_CACHE_HOME",
    // The cache variables of Ruling 16.
    "npm_config_cache",
    "PIP_CACHE_DIR",
    "UV_CACHE_DIR",
    "FUSOR_TASK",
    // `child_env`'s git guard (`safe.bareRepository=explicit` at command-line scope) and
    // its terminal-prompt switch; dropping them would loosen git inside the sandbox.
    "GIT_TERMINAL_PROMPT",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// Name prefixes kept as they are.
const KEEP_PREFIXES: &[&str] = &["LC_", "GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"];

/// The proxy variables, in both the spellings clients read. Inherited values are always
/// dropped; the scope's own address replaces them.
const PROXY_VARS: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
];

/// Names this module sets itself, which `sandbox.env` cannot carry in.
const MANAGED: &[&str] = &[
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOMODCACHE",
    "GOCACHE",
    "NO_PROXY",
];

/// Where the Linux relay forwards to the scope's proxy socket.
const RELAY_PROXY: &str = "http://127.0.0.1:3128";

/// The environment for a command in `scope`, from `env` (already `child_env` or
/// `sidekick_env`): the allowlist of Ruling S19, the proxy variables at the scope's
/// address, the toolchain homes pinned to `real`, each `sandbox.env` name that is not
/// secret-named, and, for a sidekick or a gate, `HOME` at `<run_dir>/home` and Go's caches in
/// `<run_dir>/cache`. A sidekick or gate given no run directory gets no `HOME` rather than
/// the user's. `NO_PROXY` is never set: nothing reaches the network but through the proxy.
pub fn sandbox_env(
    env: &BTreeMap<String, String>,
    scope: &ScopePolicy,
    run_dir: Option<&Path>,
    settings: &SandboxSettings,
    real: &RealHomes,
) -> BTreeMap<String, String> {
    let kept = |k: &str| KEEP.contains(&k) || KEEP_PREFIXES.iter().any(|p| k.starts_with(p));
    let user = |k: &str| {
        settings.env.iter().any(|n| n == k)
            && !is_secret_name(k)
            && !MANAGED.iter().any(|m| m.eq_ignore_ascii_case(k))
            && !PROXY_VARS.iter().any(|p| p.eq_ignore_ascii_case(k))
    };
    let mut out: BTreeMap<String, String> = env
        .iter()
        .filter(|(k, _)| kept(k) || user(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let path = |p: &Path| p.to_string_lossy().into_owned();
    match (&scope.kind, run_dir) {
        (ScopeKind::Lead, _) => {
            if let Some(home) = env.get("HOME") {
                out.insert("HOME".into(), home.clone());
            }
        }
        (_, Some(dir)) => {
            out.insert("HOME".into(), path(&dir.join("home")));
        }
        (_, None) => {}
    }
    if let Some(dir) = run_dir {
        let cache = dir.join("cache");
        out.insert("GOMODCACHE".into(), path(&cache.join("go-mod")));
        out.insert("GOCACHE".into(), path(&cache.join("go-build")));
    }
    for (name, value) in [
        ("CARGO_HOME", &real.cargo_home),
        ("RUSTUP_HOME", &real.rustup_home),
        ("GOPATH", &real.gopath),
    ] {
        if let Some(v) = value {
            out.insert(name.into(), v.clone());
        }
    }
    if let Some(endpoint) = &scope.network {
        let url = match endpoint {
            ProxyEndpoint::Tcp { addr, token } => format!("http://{token}@{addr}"),
            ProxyEndpoint::Unix(_) => RELAY_PROXY.to_owned(),
        };
        for name in PROXY_VARS {
            out.insert((*name).into(), url.clone());
        }
    }
    out
}
