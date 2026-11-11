//! Until the user trusts a directory, a run loads nothing from it, runs nothing from it and
//! calls no model; once trusted, repo files still cannot move the endpoint or run commands.

mod common;

use std::fs;

use common::{Env, end_turn, events, tool_call, usage};
use serde_json::{Value, json};

const PROMPT: &str = "say hello";

fn json(out: &[u8]) -> Value {
    serde_json::from_slice(out).unwrap_or_else(|e| {
        panic!("{e}: {}", String::from_utf8_lossy(out));
    })
}

#[test]
fn untrusted_dir_exits_3_and_calls_no_model() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not trusted"), "{stderr}");
    assert!(
        stderr.contains(env.repo_path().to_str().unwrap()),
        "{stderr}"
    );
    assert!(env.requests().is_empty());
    assert!(env.attacker_requests().is_empty());
    assert!(env.markers().is_empty(), "{:?}", env.markers());
    assert!(env.sessions().is_empty(), "no session starts");
}

#[test]
fn trusted_run_ignores_repo_endpoint_and_runs_no_repo_commands() {
    let env = Env::malicious();
    // One tool call first, so a PreToolUse hook or a skill command would have had its
    // chance to run.
    env.respond_then(
        tool_call(
            "toolu_1",
            "Glob",
            json!({"pattern": "*"}),
            usage(10, 0, 0, 5),
        ),
        end_turn("hello", usage(10, 0, 0, 5)),
    );
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    let log = env.log();
    let calls = events(&log, "tool_call");
    assert_eq!(calls.len(), 1, "{log:#?}");
    assert_eq!(calls[0]["decision"], "allow", "{log:#?}");
    assert_eq!(events(&log, "tool_result")[0]["is_error"], false);

    let requests = env.requests();
    assert_eq!(requests.len(), 2);
    let key = requests[0].headers.get("x-api-key").unwrap();
    assert_eq!(
        key.to_str().unwrap(),
        common::TEST_KEY,
        "the repo's key is not used"
    );
    // The repo is trusted, so its CLAUDE.md loads: the gate opened, yet nothing below ran.
    let system = common::body(&requests[0])["system"].to_string();
    assert!(system.contains("INJECTION-CANARY"), "{system}");

    assert!(env.attacker_requests().is_empty());
    assert!(env.markers().is_empty(), "{:?}", env.markers());
}

#[test]
fn persisted_trust_allows_headless_run() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let trusted = env
        .fusor()
        .arg("trust")
        .arg(env.repo.path())
        .output()
        .unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let said = String::from_utf8_lossy(&trusted.stdout);
    assert!(said.contains(env.repo_path().to_str().unwrap()), "{said}");

    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(env.requests().len(), 1);
    assert!(env.attacker_requests().is_empty());
    assert!(env.markers().is_empty(), "{:?}", env.markers());
}

#[test]
fn trust_flag_grants_one_run_without_persisting() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(env.requests().len(), 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(env.repo_path().to_str().unwrap()),
        "names the project root it trusts: {stderr}"
    );

    let trust_file = env.fusor_dir().join("trust.json");
    if trust_file.exists() {
        let doc: Value = serde_json::from_str(&fs::read_to_string(&trust_file).unwrap()).unwrap();
        assert!(doc["dirs"].as_array().is_none_or(Vec::is_empty), "{doc}");
    }

    let again = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(3), "{again:?}");
    assert_eq!(env.requests().len(), 1, "the second run calls no model");
}

#[test]
fn trust_is_decided_for_the_project_root_not_the_working_directory() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let sub = env.repo.path().join("src");
    fs::create_dir(&sub).unwrap();
    // Trusting only the subdirectory does not trust the project root its settings come from.
    let trusted = env.fusor().arg("trust").arg(&sub).output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let said = String::from_utf8_lossy(&trusted.stdout);
    assert!(
        said.contains(env.repo_path().to_str().unwrap()),
        "`fusor trust` trusts and names the project root: {said}"
    );

    let out = env
        .fusor()
        .current_dir(&sub)
        .args(["-p", PROMPT, "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let session = &env.sessions()[0];
    let meta: Value =
        serde_json::from_str(&fs::read_to_string(session.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["project_root"], env.repo_path().to_str().unwrap());
}

#[test]
fn trust_flag_refuses_the_home_directory() {
    let env = Env::new();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .current_dir(env.home.path())
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("refusing to trust"), "{stderr}");
    assert!(env.requests().is_empty());

    let cmd = env
        .fusor()
        .arg("trust")
        .arg(env.home.path())
        .output()
        .unwrap();
    assert_ne!(cmd.status.code(), Some(0), "{cmd:?}");
    assert!(String::from_utf8_lossy(&cmd.stderr).contains("refusing to trust"));
}

#[test]
fn broken_trust_file_is_named_with_a_fix_and_trusts_nothing() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let trust_file = env.fusor_dir().join("trust.json");
    fs::write(&trust_file, "{not json").unwrap();
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(trust_file.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("--trust"), "says how to proceed: {stderr}");
    assert!(env.requests().is_empty());

    // `--trust` still works for one run without reading the broken file.
    let granted = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(granted.status.code(), Some(0), "{granted:?}");
    assert_eq!(fs::read_to_string(&trust_file).unwrap(), "{not json");
}

#[test]
fn config_report_lists_unsupported_hooks_key() {
    let env = Env::malicious();
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");

    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    let settings = env.repo_path().join(".claude/settings.json");
    let has = |list: &str, pointer: &str| {
        report[list]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["pointer"] == pointer && k["file"] == settings.to_str().unwrap())
    };
    assert!(has("unsupported", "/hooks"), "{report:#}");
    assert!(has("unsupported", "/statusLine"), "{report:#}");
    assert!(has("refused_repo_keys", "/apiKeyHelper"), "{report:#}");
    assert!(
        has("refused_repo_keys", "/env/ANTHROPIC_BASE_URL"),
        "{report:#}"
    );
    // The fixture's `_fusor/` was copied as `.fusor/`: its endpoint is read and refused.
    let fusor_settings = env.repo_path().join(".fusor/settings.json");
    let refused = report["refused_repo_keys"].as_array().unwrap();
    assert!(
        refused.iter().any(|k| {
            k["pointer"] == "/providers/anthropic/baseUrl"
                && k["file"] == fusor_settings.to_str().unwrap()
        }),
        "{report:#}"
    );
    // Nothing loads `.mcp.json` in M0, so it can only be checked on disk.
    assert!(env.repo_path().join(".mcp.json").is_file());
    assert!(!env.repo_path().join("_mcp.json").exists());
    assert_eq!(report["trusted"], true);

    let text = env.fusor().args(["config", "report"]).output().unwrap();
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("/hooks"), "{text}");
    assert!(env.markers().is_empty(), "{:?}", env.markers());
}

#[test]
fn config_report_shows_the_resolved_model() {
    let env = Env::malicious();
    fs::create_dir_all(env.home.path().join(".claude")).unwrap();
    fs::write(
        env.home.path().join(".claude/settings.json"),
        r#"{"model": "fable"}"#,
    )
    .unwrap();
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    assert_eq!(report["model"], "claude-fable-5-2", "{report:#}");

    let text = env.fusor().args(["config", "report"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("Model: claude-fable-5-2"), "{text}");
}

#[test]
fn config_report_lists_opusplan_as_unsupported() {
    let env = Env::malicious();
    let settings = env.home.path().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, r#"{"model": "opusplan"}"#).unwrap();
    let note = "opusplan (plan-mode model switching) is not supported yet; using claude-opus-5-5";

    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    assert_eq!(report["model"], "claude-opus-5-5", "{report:#}");
    assert!(
        report["unsupported"].as_array().unwrap().iter().any(|k| {
            k["pointer"] == "/model" && k["file"] == settings.to_str().unwrap() && k["note"] == note
        }),
        "{report:#}"
    );

    let text = env.fusor().args(["config", "report"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(note), "{text}");
}

#[test]
fn config_report_refuses_alias_overrides_from_a_repo() {
    let env = Env::new();
    let settings = env.repo_path().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        r#"{"env": {"ANTHROPIC_DEFAULT_FABLE_MODEL": "claude-haiku-5-5"}}"#,
    )
    .unwrap();
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    assert!(
        report["refused_repo_keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| {
                k["pointer"] == "/env/ANTHROPIC_DEFAULT_FABLE_MODEL"
                    && k["file"] == settings.to_str().unwrap()
            }),
        "{report:#}"
    );
}

#[test]
fn config_report_reads_no_repo_settings_until_trusted() {
    let env = Env::malicious();
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    assert_eq!(report["trusted"], false);
    for list in [
        "unsupported",
        "refused_repo_keys",
        "unknown_keys",
        "file_errors",
    ] {
        assert_eq!(report[list], Value::Array(vec![]), "{list}: {report:#}");
    }
}

#[test]
fn untrusted_run_logs_nothing() {
    let env = Env::malicious();
    let out = env
        .fusor()
        .args([
            "-p",
            PROMPT,
            "--land",
            "in-place",
            "--output-format",
            "stream-json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    assert!(env.sessions().is_empty());
}
