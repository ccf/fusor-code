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
const RULING_16: [&str; 18] = [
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
    "DOCKER_HOST",
    "KRB5CCNAME",
    "GPG_AGENT_INFO",
    "DBUS_SESSION_BUS_ADDRESS",
    "NETRC",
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

#[test]
fn sidekick_env_strips_secret_values_whatever_keep_remote() {
    let names = [
        "PGPASSWORD",
        "MYSQL_PWD",
        "NPM_AUTHTOKEN",
        "ngrok_authtoken",
        "NPM_CONFIG__AUTH",
        "npm_config__authToken",
        "Npm_Config__Auth_Ident",
        "DOCKER_AUTH_CONFIG",
        "BW_SESSION",
        "OP_SESSION_my",
        "HTTP_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "FTP_PROXY",
        "socks_proxy",
    ];
    let mut parent: BTreeMap<String, String> = names
        .iter()
        .map(|k| (k.to_string(), "http://user:pass@proxy:3128".to_string()))
        .collect();
    // A proxy is stripped when its value holds `@` anywhere, and kept otherwise.
    parent.insert("http_proxy".into(), "http://proxy:3128".into());
    parent.insert("HTTPS_PROXY".into(), "proxy.internal:3128/path@x".into());
    parent.insert("all_proxy".into(), "socks5://u@proxy:1080".into());
    parent.insert("Rsync_Proxy".into(), "proxy:873".into());
    parent.insert("NO_PROXY".into(), "user@localhost".into());
    for keep in [false, true] {
        let env = sidekick_env(&parent, Path::new("/run"), "s/t1", keep);
        for k in names {
            assert!(!env.contains_key(k), "{k} kept (keep_remote {keep})");
        }
        assert_eq!(env["http_proxy"], "http://proxy:3128");
        assert!(!env.contains_key("HTTPS_PROXY"), "an `@` after the host");
        assert!(
            !env.contains_key("all_proxy"),
            "userinfo without a password"
        );
        assert_eq!(env["Rsync_Proxy"], "proxy:873");
        // NO_PROXY lists hosts, not a proxy URL: never stripped by this rule.
        assert_eq!(env["NO_PROXY"], "user@localhost");
    }
}

#[test]
fn keep_remote_restores_the_remote_handles() {
    let handles = [
        "DOCKER_HOST",
        "KRB5CCNAME",
        "GPG_AGENT_INFO",
        "DBUS_SESSION_BUS_ADDRESS",
        "NETRC",
    ];
    for h in handles {
        assert!(REMOTE_CREDENTIALS.contains(&h), "{h}");
    }
    let parent: BTreeMap<String, String> = handles
        .iter()
        .map(|k| (k.to_string(), format!("/value/of/{k}")))
        .collect();
    let stripped = sidekick_env(&parent, Path::new("/run"), "s/t1", false);
    let kept = sidekick_env(&parent, Path::new("/run"), "s/t1", true);
    for h in handles {
        assert!(!stripped.contains_key(h), "{h}");
        assert_eq!(kept.get(h), Some(&format!("/value/of/{h}")), "{h}");
    }
}

#[test]
fn remote_credentials_are_stripped_in_any_case() {
    let parent: BTreeMap<String, String> = [("ssh_auth_sock", "/s"), ("Kubeconfig", "/k")]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into_iter()
        .collect();
    let env = sidekick_env(&parent, Path::new("/run"), "s/t1", false);
    assert!(!env.contains_key("ssh_auth_sock"));
    assert!(!env.contains_key("Kubeconfig"));
    let kept = sidekick_env(&parent, Path::new("/run"), "s/t1", true);
    assert_eq!(kept["ssh_auth_sock"], "/s");
}

#[tokio::test]
async fn bash_installs_the_task_marker() {
    let mut f = fixture();
    let root = fusor_git::TasksRoot::open(&f.base).unwrap();
    let run = fusor_git::task_fs::create_private_dir(&root, root.path(), "t1").unwrap();
    let mark = fusor_tools::reap::TaskMark::create(&root, &run, "s/t1").unwrap();
    let cmd = json!({"command": format!("cat /dev/fd/{}", fusor_tools::reap::MARK_FD)});

    let bare = f.call("Bash", cmd.clone()).await;
    assert!(bare.is_error, "{bare:?}");

    f.ctx = f.ctx.with_task_mark(Arc::new(mark));
    let out = f.call("Bash", cmd).await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content.trim(), "s/t1");
}

#[tokio::test]
async fn guard_setup_comes_out_of_the_capped_time() {
    use std::sync::Mutex;

    let mut f = fixture();
    // When the cap was read, when the slow guard setup began, and the deadline Bash waited
    // for. The checks below compare these instants, not elapsed wall-clock time, so a slow
    // runner cannot fail them.
    let capped: Arc<Mutex<Option<Instant>>> = Arc::default();
    let setup: Arc<Mutex<Option<Instant>>> = Arc::default();
    let waited: Arc<Mutex<Option<Instant>>> = Arc::default();
    let groups = fusor_tools::ProcessGroups::guarded().before_guard({
        let setup = setup.clone();
        Arc::new(move || {
            *setup.lock().unwrap() = Some(Instant::now());
            std::thread::sleep(Duration::from_millis(1500));
        })
    });
    let cap = {
        let capped = capped.clone();
        Arc::new(move || {
            *capped.lock().unwrap() = Some(Instant::now());
            Some(Duration::from_secs(1))
        })
    };
    let probe = {
        let waited = waited.clone();
        Arc::new(move |deadline: Instant| *waited.lock().unwrap() = Some(deadline))
    };
    f.ctx = f
        .ctx
        .with_groups(Arc::new(groups))
        .with_timeout_cap(cap)
        .with_deadline_probe(probe);
    let out = f.call("Bash", json!({"command": "sleep 5"})).await;
    assert!(out.content.contains("timed out after 1000 ms"), "{out:?}");

    let capped = capped.lock().unwrap().expect("the cap was not read");
    let setup = setup.lock().unwrap().expect("no guard was set up");
    let deadline = waited.lock().unwrap().expect("Bash reported no deadline");
    // The deadline is the cap read plus the cap. It is fixed before the guard setup starts,
    // so the setup's 1.5 s comes out of the cap rather than being added to it: measured
    // from the wait's start, the deadline would land after the setup ended.
    assert!(
        deadline >= capped + Duration::from_secs(1),
        "{deadline:?} {capped:?}"
    );
    assert!(capped <= setup, "the cap was read after the setup began");
    assert!(
        deadline <= setup + Duration::from_secs(1),
        "the deadline moved with the setup: {:?} after it began",
        deadline - setup
    );
}

// PR #55: a sidekick's and a gate's commands get Bash's own options and directory
// builtins too, through `child_env`.
#[test]
fn sidekick_env_drops_shell_options_and_directory_functions() {
    let parent: BTreeMap<String, String> = [
        ("SHELLOPTS", "physical"),
        ("BASHOPTS", "cdable_vars"),
        ("CDPATH", ".."),
        ("BASH_FUNC_cd%%", "() {  :\n}"),
        ("BASH_FUNC_popd()", "() {  :\n}"),
        ("BASH_FUNC_builtin%%", "() {  :\n}"),
        ("BASH_FUNC_command()", "() {  :\n}"),
        ("BASH_FUNC_mytool%%", "() {  :\n}"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let env = sidekick_env(&parent, Path::new("/run/t1"), "s1/t1", false);
    for gone in [
        "SHELLOPTS",
        "BASHOPTS",
        "CDPATH",
        "BASH_FUNC_cd%%",
        "BASH_FUNC_popd()",
        "BASH_FUNC_builtin%%",
        "BASH_FUNC_command()",
    ] {
        assert!(!env.contains_key(gone), "{gone} reached the sidekick");
    }
    assert!(env.contains_key("BASH_FUNC_mytool%%"));
}
