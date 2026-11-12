//! The sidekick and gate environment (Rulings 16, 66 and 83), and the Bash timeout cap
//! (Ruling 44).

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{first_pid, fixture, group_gone};
use fusor_tools::is_secret_name;
use fusor_tools::task_env::{REMOTE_CREDENTIALS, sidekick_env};
use serde_json::json;

/// The names Ruling 16 strips, spelled out here so a change to the list is a test change.
const RULING_16: [&str; 13] = [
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

fn parent() -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = RULING_16
        .iter()
        .map(|k| (k.to_string(), format!("/value/of/{k}")))
        .collect();
    for (k, v) in [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/u"),
        ("ANTHROPIC_API_KEY", "x"),
        ("MY_SERVICE_TOKEN", "x"),
        ("TMPDIR", "/tmp/elsewhere"),
        ("XDG_CACHE_HOME", "/home/u/.cache"),
        ("NPM_CONFIG_CACHE", "/home/u/.npm"),
        ("npm_config_cache", "/home/u/.npm"),
        ("PIP_CACHE_DIR", "/home/u/.pip"),
        ("UV_CACHE_DIR", "/home/u/.uv"),
        ("FUSOR_TASK", "someone/else"),
    ] {
        env.insert(k.into(), v.into());
    }
    env
}

#[test]
fn sidekick_env_strips_remote_credentials() {
    assert_eq!(REMOTE_CREDENTIALS, RULING_16);
    let run = Path::new("/tasks/s/t1");
    let env = sidekick_env(&parent(), run, "s/t1", false);
    for k in RULING_16 {
        assert!(!env.contains_key(k), "{k} kept");
    }
    // M0's secret-name rule still applies.
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));
    assert!(!env.contains_key("MY_SERVICE_TOKEN"));
    assert_eq!(env["PATH"], "/usr/bin:/bin");
    assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");

    // The opt-out lifts only Ruling 16's list: a name M0's secret-name rule strips
    // (`AWS_SHARED_CREDENTIALS_FILE`, `GOOGLE_APPLICATION_CREDENTIALS`) stays stripped.
    let kept = sidekick_env(&parent(), run, "s/t1", true);
    for k in RULING_16 {
        let want = (!is_secret_name(k)).then(|| format!("/value/of/{k}"));
        assert_eq!(kept.get(k), want.as_ref(), "{k}");
    }
    assert!(kept.contains_key("SSH_AUTH_SOCK"));
    assert!(!kept.contains_key("ANTHROPIC_API_KEY"));
    assert!(!kept.contains_key("MY_SERVICE_TOKEN"));
}

#[test]
fn sidekick_env_points_tmp_and_caches_into_run_dir() {
    let run = Path::new("/tasks/s/.gates/3");
    let env = sidekick_env(&parent(), run, "s/g3", false);
    assert_eq!(env["TMPDIR"], "/tasks/s/.gates/3/tmp");
    assert_eq!(env["XDG_CACHE_HOME"], "/tasks/s/.gates/3/cache");
    assert_eq!(env["npm_config_cache"], "/tasks/s/.gates/3/cache/npm");
    assert_eq!(env["PIP_CACHE_DIR"], "/tasks/s/.gates/3/cache/pip");
    assert_eq!(env["UV_CACHE_DIR"], "/tasks/s/.gates/3/cache/uv");
    // npm reads its config case-insensitively, so no other spelling may point elsewhere.
    assert!(!env.contains_key("NPM_CONFIG_CACHE"));
    assert_eq!(env["FUSOR_TASK"], "s/g3");
}

#[tokio::test]
async fn bash_timeout_is_capped_by_ctx() {
    let mut f = fixture();
    let cap: Arc<dyn Fn() -> Option<Duration> + Send + Sync> =
        Arc::new(|| Some(Duration::from_secs(1)));
    f.ctx = f.ctx.with_timeout_cap(cap);
    let start = Instant::now();
    let out = f
        .call(
            "Bash",
            json!({"command": "echo $$; sleep 5", "timeout": 600000}),
        )
        .await;
    let took = start.elapsed();
    assert!(out.is_error, "{out:?}");
    assert!(out.content.contains("timed out after 1000 ms"), "{out:?}");
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert!(group_gone(first_pid(&out.content), Duration::from_secs(3)));
}

#[tokio::test]
async fn bash_refuses_to_start_when_the_cap_is_spent() {
    let mut f = fixture();
    f.ctx = f.ctx.with_timeout_cap(Arc::new(|| Some(Duration::ZERO)));
    let out = f.call("Bash", json!({"command": "echo ran"})).await;
    assert!(out.is_error, "{out:?}");
    assert!(!out.content.contains("ran"), "{out:?}");
}

#[tokio::test]
async fn bash_keeps_a_shorter_timeout_under_the_cap() {
    let mut f = fixture();
    f.ctx = f
        .ctx
        .with_timeout_cap(Arc::new(|| Some(Duration::from_secs(60))));
    let out = f
        .call("Bash", json!({"command": "sleep 5", "timeout": 300}))
        .await;
    assert!(out.content.contains("timed out after 300 ms"), "{out:?}");
}
