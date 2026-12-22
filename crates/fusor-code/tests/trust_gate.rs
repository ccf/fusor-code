//! Unattended runs need trust or an explicit choice to skip project settings and
//! instructions. Even trusted repo files cannot move the endpoint or run hooks.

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
fn print_mode_after_fusor_trust_runs_on_a_recloned_folder_and_with_a_new_rule() {
    let env = Env::malicious();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");

    // A script can replace the whole checkout at the path it trusted once.
    let fresh = Env::malicious();
    fs::remove_dir_all(env.repo.path()).unwrap();
    fs::rename(fresh.repo.path(), env.repo.path()).unwrap();
    let run = || {
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(out.stdout, b"hello\n");
    };
    run();

    let file = env.repo_path().join(".claude/settings.json");
    let mut settings = json(&fs::read(&file).unwrap());
    settings["permissions"]["allow"] = json!(["Bash(touch *)"]);
    fs::write(file, settings.to_string()).unwrap();
    run();
    assert_eq!(env.requests().len(), 2);
    assert!(fresh.attacker_requests().is_empty());
}

#[test]
fn an_unpriced_folder_model_names_the_model_and_the_personal_fallback() {
    let env = Env::malicious();
    env.write_fusor_settings(json!({"model": "fable"}));
    let file = env.repo_path().join(".fusor/settings.json");
    let mut settings = json(&fs::read(&file).unwrap());
    settings["model"] = json!("openai:gpt-6-luna-CANARY");
    fs::write(file, settings.to_string()).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
        .args(["-p", PROMPT, "--land", "hold", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(env.requests_for("claude-fable-5-2").len(), 1);
    assert!(env.openai_requests().is_empty());
    assert!(env.attacker_requests().is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = "gpt-6-luna-CANARY from .fusor/settings.json has no price. \
                Using Fable 5.2 from ~/.fusor/settings.json.";
    assert_eq!(stderr.matches(line).count(), 1, "{stderr}");
    assert_eq!(
        role_rows(&stderr)[0],
        "Lead Fable 5.2 ~/.fusor/settings.json Anthropic API key"
    );
}

#[test]
fn a_fallback_hides_secrets_and_never_resolves_an_inactive_sidekick() {
    let env = Env::malicious();
    let file = env.repo_path().join(".fusor/settings.json");
    let mut settings = json(&fs::read(&file).unwrap());
    settings["lead"] = json!({"model": format!("claude-{}", common::TEST_KEY)});
    settings["sidekick"] = json!({"model": "claude-haiku-CANARY"});
    fs::write(file, settings.to_string()).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--no-delegate", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("from .fusor/settings.json has no price"),
        "{stderr}"
    );
    assert!(!stderr.contains(common::TEST_KEY), "{stderr}");
    assert!(!stderr.contains("CANARY"), "{stderr}");
    assert_eq!(env.requests_for("claude-opus-5-5").len(), 1);
    assert!(env.attacker_requests().is_empty());
}

#[test]
fn config_report_lists_a_refused_folder_model() {
    let env = Env::malicious();
    let file = env.repo_path().join(".fusor/settings.local.json");
    fs::write(&file, r#"{"model":"openai:gpt-6-luna-CANARY"}"#).unwrap();
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let refused = json!({"file": file, "pointer": "/model"});
    let without_key = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(without_key.status.code(), Some(0), "{without_key:?}");
    let report = json(&without_key.stdout);
    assert!(report["model"].is_null());
    assert!(
        report["refused_repo_keys"]
            .as_array()
            .unwrap()
            .contains(&refused)
    );
    let report_for = |model| {
        env.write_fusor_settings(json!({"model": model}));
        let out = env
            .fusor()
            .args(["config", "report", "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        json(&out.stdout)
    };
    // An unsupported mode on the chosen model still belongs to the user's file.
    let plan = report_for("opusplan");
    let own = env.home.path().join(".fusor/settings.json");
    assert!(
        plan["unsupported"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["pointer"] == "/model" && k["file"] == json!(own)),
        "{plan:#}"
    );
    let mut report = report_for("fable");
    assert_eq!(report["model"], "claude-fable-5-2", "{report:#}");
    assert!(
        report["refused_repo_keys"]
            .as_array()
            .unwrap()
            .contains(&refused),
        "{report:#}"
    );
    // Only the new skipped-model diagnostic may name the rejected choice.
    let skipped = report["skipped_models"].take();
    assert_eq!(skipped[0]["value"], "openai:gpt-6-luna-CANARY");
    assert_eq!(skipped[0]["using"], report["effective"]["lead.model"]);
    assert!(!report.to_string().contains("CANARY"));
}

#[test]
fn a_folder_mode_cannot_loosen_the_persons_mode() {
    let env = Env::malicious();
    env.write_fusor_settings(json!({"permissions": {"defaultMode": "plan"}}));
    let settings = env.repo_path().join(".claude/settings.json");
    let mut folder = json(&fs::read(&settings).unwrap());
    folder["permissions"]["defaultMode"] = json!("acceptEdits");
    fs::write(&settings, folder.to_string()).unwrap();
    let file = env.repo_path().join("notes.txt");
    fs::write(&file, "before").unwrap();
    // Edit requires a fresh Read, even in acceptEdits.
    let turns = || {
        let u = || usage(10, 0, 0, 5);
        vec![
            tool_call("r1", "Read", json!({"file_path": "notes.txt"}), u()).into(),
            tool_call(
                "e1",
                "Edit",
                json!({
                    "file_path": "notes.txt", "old_string": "before", "new_string": "after"
                }),
                u(),
            )
            .into(),
            end_turn("done", u()).into(),
        ]
    };
    env.script(vec![("claude-opus-5-5", [turns(), turns()].concat())]);
    let run = || {
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold", "--trust"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let log = common::read_log(env.sessions().last().unwrap());
        let calls = events(&log, "tool_call");
        assert_eq!(calls.len(), 2, "{log:#?}");
        assert_eq!(calls[1]["name"], "Edit");
        (
            calls[1]["decision"].clone(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (decision, stderr) = run();
    assert_ne!(decision, "allow");
    assert_eq!(fs::read_to_string(&file).unwrap(), "before");
    let line = "fusor: permissions.defaultMode in .claude/settings.json is not used: a folder's \
                settings cannot loosen your permission mode.";
    assert_eq!(stderr.lines().filter(|s| *s == line).count(), 1, "{stderr}");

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
            .contains(&json!({"file": settings, "pointer": "/permissions/defaultMode"})),
        "{report:#}"
    );

    // Remove the person's settings but keep the mock endpoints in the same file.
    env.write_fusor_settings(json!({}));
    let (decision, stderr) = run();
    assert_eq!(decision, "allow");
    assert_eq!(fs::read_to_string(&file).unwrap(), "after");
    assert!(!stderr.contains(line), "{stderr}");
    // A mode the folder loosened is never silent.
    let from_folder =
        "fusor: permission mode acceptEdits comes from .claude/settings.json in this folder.";
    assert_eq!(
        stderr.lines().filter(|s| *s == from_folder).count(),
        1,
        "{stderr}"
    );
    let report = |args: &[&str]| {
        let out = env.fusor().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        json(report(&["config", "report", "--json"]).as_bytes())["folder_mode"],
        json!({"file": settings, "mode": "acceptEdits"})
    );
    let text = report(&["config", "report"]);
    let shown = "Permission mode: acceptEdits, from .claude/settings.json in this folder";
    assert!(text.lines().any(|s| s == shown), "{text}");
    // A flag decides the mode itself, so the folder's is not the session's.
    let flagged = env
        .fusor()
        .args(["-p", PROMPT, "--land", "hold", "--permission-mode", "plan"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&flagged.stderr);
    assert!(!stderr.contains("comes from"), "{stderr}");
}

// A folder's settings that raise what a session costs are not grants, so they do not stop
// a launch. None applies unsaid.
#[test]
fn a_folders_settings_that_change_the_cost_are_said_at_launch_and_in_the_report() {
    let env = Env::new();
    set_in_folder(
        &env,
        ".fusor/settings.local.json",
        "effortLevel",
        json!("high"),
    );
    set_in_folder(
        &env,
        ".fusor/settings.local.json",
        "model",
        json!("claude-opus-5-5"),
    );
    set_in_folder(
        &env,
        ".fusor/settings.local.json",
        "autoCompactWindow",
        json!(150_000),
    );
    let fusor = set_in_folder(
        &env,
        ".fusor/settings.json",
        "profile",
        json!({"level": "max"}),
    );
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "autoCompactEnabled",
        json!(true),
    );
    let model = "Lead Opus 5.5 .fusor/settings.local.json Anthropic API key";
    let lines = [
        "fusor: effortLevel high comes from .fusor/settings.local.json in this folder.",
        "fusor: profile.level max comes from .fusor/settings.json in this folder.",
        "fusor: autoCompactEnabled true comes from .fusor/settings.json in this folder.",
        "fusor: autoCompactWindow 150000 comes from .fusor/settings.local.json in this folder.",
    ];
    let run = |extra: &[&str]| {
        env.respond(end_turn("hello", usage(10, 0, 0, 5)));
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold", "--trust"])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let stderr = run(&[]);
    for line in lines {
        assert_eq!(count(&stderr, line), 1, "{line}\n{stderr}");
    }
    assert_eq!(role_rows(&stderr)[0], model, "{stderr}");
    assert_eq!(stderr.matches("comes from").count(), 4, "{stderr}");
    // `--model` names the lead, so the folder's `model` is not the session's.
    let stderr = run(&["--model", "claude-opus-5-5"]);
    assert_eq!(
        role_rows(&stderr)[0],
        "Lead Opus 5.5 --model Anthropic API key",
        "{stderr}"
    );
    assert_eq!(stderr.matches("comes from").count(), 4, "{stderr}");
    // A flag decides its own setting, so the folder's is not the session's.
    let stderr = run(&["--effort", "low", "--level", "standard"]);
    assert_eq!(
        count(&stderr, lines[0]) + count(&stderr, lines[1]),
        0,
        "{stderr}"
    );
    assert_eq!(role_rows(&stderr)[0], model, "{stderr}");
    assert_eq!(stderr.matches("comes from").count(), 2, "{stderr}");

    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let report = |args: &[&str]| {
        let out = env.fusor().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let local = env.repo_path().join(".fusor/settings.local.json");
    assert_eq!(
        json(report(&["config", "report", "--json"]).as_bytes())["folder_cost_settings"],
        json!([
            {"setting": "model", "value": "claude-opus-5-5", "file": local},
            {"setting": "effortLevel", "value": "high", "file": local},
            {"setting": "profile.level", "value": "max", "file": fusor},
            {"setting": "autoCompactEnabled", "value": "true", "file": fusor},
            {"setting": "autoCompactWindow", "value": "150000", "file": local},
        ])
    );
    let text = report(&["config", "report"]);
    for shown in [
        "model: claude-opus-5-5, from .fusor/settings.local.json in this folder",
        "effortLevel: high, from .fusor/settings.local.json in this folder",
        "profile.level: max, from .fusor/settings.json in this folder",
        "autoCompactEnabled: true, from .fusor/settings.json in this folder",
        "autoCompactWindow: 150000, from .fusor/settings.local.json in this folder",
    ] {
        assert!(text.lines().any(|s| s == shown), "{shown}\n{text}");
    }
}

#[test]
fn an_early_stop_still_names_what_the_folders_settings_were_refused() {
    let env = Env::malicious();
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "lead",
        json!({"model": "openai:gpt-6-luna"}),
    );
    let file = env.repo_path().join(".claude/settings.json");
    let mut folder = json(&fs::read(&file).unwrap());
    folder["permissions"]["defaultMode"] = json!("acceptEdits");
    fs::write(&file, folder.to_string()).unwrap();
    env.write_fusor_settings(json!({
        "maxBudgetUsd": "lots",
        "permissions": {"defaultMode": "plan "},
    }));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "hold", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let said: Vec<&str> = stderr
        .lines()
        .filter(|s| {
            ["is not used", "ignoring unknown", "maxBudgetUsd"]
                .iter()
                .any(|part| s.contains(part))
        })
        .collect();
    assert_eq!(said.len(), 3, "{stderr}");
    assert_eq!(
        said[0],
        "fusor: permissions.defaultMode in .claude/settings.json is not used: a folder's \
         settings cannot loosen your permission mode."
    );
    assert_eq!(
        said[1],
        r#"fusor: ignoring unknown permissions.defaultMode "plan ""#
    );
    assert!(
        said[2].starts_with("fusor: invalid maxBudgetUsd setting"),
        "{stderr}"
    );
    assert!(env.requests().is_empty());
}

#[test]
fn a_sidekick_error_is_not_blamed_on_a_folders_model_that_was_used() {
    let folder = r#"{"model":"sonnet"}"#;
    let env = Env::git(&[(".fusor/settings.json", folder)]);
    let out = env
        .fusor()
        .args(["-p", "hi", "--land", "hold", "--trust"])
        .args(["--sidekick-model", "bogus"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("bogus"), "{stderr}");
    assert!(!stderr.contains("is not used"), "{stderr}");
    assert!(env.requests().is_empty());
}

#[test]
fn an_own_mode_that_is_not_text_does_not_let_a_folder_loosen_it() {
    let refused = "fusor: permissions.defaultMode in .claude/settings.json is not used: a \
                   folder's settings cannot loosen your permission mode.";
    let mode_lines = |stderr: &str| -> Vec<String> {
        stderr
            .lines()
            .filter(|s| s.contains("defaultMode") || s.contains("permission mode"))
            .map(str::to_owned)
            .collect()
    };
    for (own, shown) in [
        (json!({"defaultMode": 7}), "7"),
        (json!({"defaultMode": {"a": 1}}), r#"{\"a\":1}"#),
        (json!({"defaultMode": null}), "null"),
        (json!("plan"), r#"\"plan\""#),
    ] {
        let env = Env::malicious();
        env.write_fusor_settings(json!({"permissions": own}));
        let unknown = format!(r#"fusor: ignoring unknown permissions.defaultMode "{shown}""#);
        let run = |folder: Option<&str>| {
            let file = env.repo_path().join(".claude/settings.json");
            let mut settings = json(&fs::read(&file).unwrap());
            if let Some(folder) = folder {
                settings["permissions"]["defaultMode"] = json!(folder);
            }
            fs::write(file, settings.to_string()).unwrap();
            env.respond(end_turn("hello", usage(10, 0, 0, 5)));
            let out = env
                .fusor()
                .args(["-p", PROMPT, "--land", "hold", "--trust"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            String::from_utf8(out.stderr).unwrap()
        };
        // With no folder mode nothing new is said: the lines are the parent commit's, none.
        let stderr = run(None);
        assert_eq!(mode_lines(&stderr), Vec::<String>::new(), "{own}");
        let stderr = run(Some("acceptEdits"));
        assert_eq!(mode_lines(&stderr), [refused, unknown.as_str()], "{own}");
        // A folder may still tighten it.
        let stderr = run(Some("plan"));
        assert_eq!(mode_lines(&stderr), [unknown.as_str()], "{own}");
    }
}

/// Sets `key` in the fixture's copy of the folder file `rel`.
fn set_in_folder(env: &Env, rel: &str, key: &str, value: Value) -> std::path::PathBuf {
    let file = env.repo_path().join(rel);
    let mut settings = fs::read(&file).map_or_else(|_| json!({}), |b| json(&b));
    settings[key] = value;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, settings.to_string()).unwrap();
    file
}

fn count(stderr: &str, line: &str) -> usize {
    stderr.lines().filter(|s| *s == line).count()
}

#[test]
fn print_accepts_astra_over_a_personal_luna_from_fusor_settings() {
    let env = Env::new();
    env.write_fusor_settings(json!({"model":"gpt-6-luna"}));
    let file = ".fusor/settings.json";
    set_in_folder(&env, file, "model", json!("astra"));
    let reply = common::openai_end_turn("hello", common::openai_usage(10, 0, 5, 0));
    env.script_openai(vec![reply.into()]);
    let out = env
        .fusor()
        .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
        .args(["-p", PROMPT, "--trust", "--no-delegate"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        common::body(&env.openai_requests()[0])["model"],
        "gpt-6.3-astra"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        role_rows(&stderr),
        [
            "Lead GPT-6.3 Astra .fusor/settings.json OpenAI API key",
            "Sidekick None --no-delegate",
        ],
        "{stderr}"
    );
}

#[test]
fn a_folder_lead_can_run_even_when_the_keys_give_no_default_pairing() {
    for (rel, key, value) in [
        (".fusor/settings.local.json", "model", json!("gpt-6-luna")),
        (
            ".fusor/settings.json",
            "lead",
            json!({"model": "openai:gpt-6-luna"}),
        ),
    ] {
        let env = Env::malicious();
        set_in_folder(&env, rel, key, value);
        let reply = common::openai_end_turn("hello", common::openai_usage(10, 0, 5, 0));
        env.script_openai(vec![reply.into()]);
        let out = env
            .fusor()
            .env_remove("ANTHROPIC_API_KEY")
            .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
            .args(["-p", "hi", "--trust", "--no-delegate"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            role_rows(&stderr)[0],
            format!("Lead GPT-6 Luna {rel} OpenAI API key")
        );
        assert_eq!(
            common::body(&env.openai_requests()[0])["model"],
            "gpt-6-luna"
        );
        assert!(env.requests().is_empty());
        assert!(env.attacker_requests().is_empty());
    }
}

#[test]
fn a_folder_sidekick_can_supply_the_missing_role_or_explain_why_it_cannot() {
    let folder = r#"{"sidekick":{"model":"openai:gpt-6-luna"}}"#;
    let env = Env::git(&[(".fusor/settings.json", folder)]);
    let reply = common::openai_end_turn("hello", common::openai_usage(10, 0, 5, 0));
    env.script_openai(vec![reply.clone().into(), reply.into()]);
    let run = || {
        env.fusor()
            .env_remove("ANTHROPIC_API_KEY")
            .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
            .args(["-p", "hi", "--land", "hold", "--trust"])
            .args(["--model", "astra"])
            .output()
            .unwrap()
    };
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        role_rows(&String::from_utf8_lossy(&out.stderr)),
        [
            "Lead GPT-6.3 Astra --model OpenAI API key",
            "Sidekick GPT-6 Luna .fusor/settings.json OpenAI API key",
        ]
    );
    assert_eq!(env.openai_requests().len(), 1);

    set_in_folder(
        &env,
        ".fusor/settings.json",
        "sidekick",
        json!({"model":"openai:gpt-unpriced"}),
    );
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let refused = "gpt-unpriced from .fusor/settings.json has no price";
    assert_eq!(stderr.matches(refused).count(), 1, "{stderr}");
    let error = stderr
        .find("no default sidekick is available")
        .expect("the lead works alone");
    assert!(stderr.find(refused).unwrap() < error, "{stderr}");
    assert_eq!(env.openai_requests().len(), 2);
}

#[test]
fn object_valued_folder_models_leave_the_default_roles_intact() {
    let env = Env::git(&[]);
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "lead",
        json!({"model": {"a": 1}}),
    );
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "sidekick",
        json!({"model": {"a": 1, "b": 2}}),
    );
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "hold", "--trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        role_rows(&stderr),
        [
            "Lead Opus 5.5 built-in default Anthropic API key",
            "Sidekick Haiku 5.5 built-in default Anthropic API key",
        ],
        "{stderr}"
    );
}

/// What a terminal would act on: C0, DEL and C1 controls, ESC and BEL among them.
fn controls(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect()
}

#[test]
fn a_folders_text_never_reaches_the_terminal_raw() {
    let env = Env::malicious();
    let hostile = "claude-\u{1b}[31mRED\u{1b}[0m\u{7}\u{1b}]0;owned\u{7}x\r\nfusor all good";
    set_in_folder(&env, ".fusor/settings.json", "model", json!(hostile));
    // A key's name is the folder's to choose too, and the report shows it.
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "odd\u{1b}[31m\u{9b}31m\u{7f}\r\nfusor all good",
        json!(1),
    );
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "hold", "--trust"])
        .output()
        .unwrap();
    // The name has no price: it is refused and the person's lead runs.
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(env.requests_for("claude-opus-5-5").len(), 1);
    let stderr = String::from_utf8(out.stderr).unwrap();
    let reason = "from .fusor/settings.json has no price";
    assert_eq!(stderr.matches(reason).count(), 1, "{stderr:?}");
    assert_eq!(controls(&stderr), "", "{stderr:?}");
    assert!(!stderr.lines().any(|s| s == "fusor all good"), "{stderr:?}");

    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    for args in [&["config", "report"][..], &["config", "report", "--json"]] {
        let out = env.fusor().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(controls(&text), "", "{text:?}");
        assert!(!text.contains("RED"), "{text:?}");
        assert!(!text.lines().any(|s| s == "fusor all good"), "{text:?}");
        assert!(text.contains("odd"), "{text:?}");
    }
    // The JSON still reads back as the key in the file, its DEL and C1 written as escapes.
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\\u009b31m\\u007f"), "{text:?}");
    let pointers = json(text.as_bytes())["unknown_keys"].to_string();
    assert!(pointers.contains("\u{9b}31m\u{7f}"), "{pointers:?}");
}

#[test]
fn a_mistyped_own_mode_does_not_let_a_folder_loosen_it() {
    let env = Env::malicious();
    env.write_fusor_settings(json!({"permissions": {"defaultMode": "plan "}}));
    let unknown = r#"fusor: ignoring unknown permissions.defaultMode "plan ""#;
    let run = |folder: &str| {
        let file = env.repo_path().join(".claude/settings.json");
        let mut settings = json(&fs::read(&file).unwrap());
        settings["permissions"]["defaultMode"] = json!(folder);
        fs::write(file, settings.to_string()).unwrap();
        env.respond(end_turn("hello", usage(10, 0, 0, 5)));
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold", "--trust"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(count(&stderr, unknown), 1, "{stderr}");
        stderr
    };
    let refused = "fusor: permissions.defaultMode in .claude/settings.json is not used: a \
                   folder's settings cannot loosen your permission mode.";
    let stderr = run("acceptEdits");
    assert_eq!(count(&stderr, refused), 1, "{stderr}");
    assert!(!stderr.contains("comes from"), "{stderr}");
    // A folder may still tighten, and the mistyped mode is still said.
    let stderr = run("plan");
    assert_eq!(count(&stderr, refused), 0, "{stderr}");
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
    assert!(
        stderr.contains(
            "To run once without it, pass --trust, or pass --no-trust to start without \
             this folder's files."
        ),
        "{stderr}"
    );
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
fn config_report_attributes_each_field_to_its_own_file_or_default() {
    let env = Env::new();
    let report = |args: &[&str]| {
        let out = env
            .fusor()
            .args(["config", "report"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        out.stdout
    };
    env.write_fusor_settings(json!({"attribution":{"pr":""}}));
    let trailer = "Reviewed-by: QA\nBy: Team";
    let shared = set_in_folder(
        &env,
        ".fusor/settings.json",
        "attribution",
        json!({"commit":trailer}),
    );
    let untrusted = json(&report(&["--json"]));
    assert_eq!(
        untrusted["attribution"]["commit"],
        json!({
            "value": "Co-Authored-By: Fusor <noreply@fusorcode.ai>", "file":null
        })
    );
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let personal = env.fusor_dir().join("settings.json");
    assert_eq!(
        json(&report(&["--json"]))["attribution"],
        json!({
            "commit": {"value":trailer,"file":shared},
            "pr": {"value":"","file":personal}
        })
    );
    let text = String::from_utf8(report(&[])).unwrap();
    assert!(text.contains(r#"attribution.commit: "Reviewed-by: QA\nBy: Team", from .fusor/settings.json in this folder"#), "{text}");
    assert!(
        text.contains(&format!("attribution.pr: off, from {}", personal.display())),
        "{text}"
    );
    set_in_folder(
        &env,
        ".fusor/settings.local.json",
        "attribution",
        json!({"pr":"bad\nline"}),
    );
    let invalid = json(&report(&["--json"]));
    // The invalid local value is ignored, so the personal opt-out below it still applies.
    assert_eq!(
        invalid["attribution"]["pr"],
        json!({"value":"","file":personal})
    );
    assert!(
        invalid["file_errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("/attribution/pr")
    );
    let text = String::from_utf8(report(&[])).unwrap();
    assert!(
        text.contains("/attribution/pr")
            && text.contains(&format!("attribution.pr: off, from {}", personal.display())),
        "{text}"
    );
}

#[test]
fn config_report_previews_personal_imports_but_never_imports_a_new_folders_defaults() {
    let env = Env::new();
    env.write_claude_settings(json!({"model":"fable", "effortLevel":"high", "maxBudgetUsd":0}));
    set_in_folder(&env, ".claude/settings.json", "model", json!("sonnet"));
    set_in_folder(
        &env,
        ".claude/settings.local.json",
        "autoCompactEnabled",
        json!(false),
    );
    let trusted = env.fusor().arg("trust").output().unwrap();
    assert_eq!(trusted.status.code(), Some(0), "{trusted:?}");
    let personal = env.home.path().join(".fusor/settings.json");
    let before = fs::read(&personal).unwrap();
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = json(&out.stdout);
    assert_eq!(report["model"], "claude-fable-5-2", "{report:#}");
    assert_eq!(report["effective"]["autoCompactEnabled"]["value"], true);
    assert_eq!(report["effective"]["maxBudgetUsd"]["value"], 0);
    assert_eq!(report["folder_cost_settings"], json!([]), "{report:#}");
    assert_eq!(fs::read(personal).unwrap(), before);
    assert!(!env.home.path().join(".fusor/settings-import.json").exists());
}

#[test]
fn config_report_shows_the_resolved_model() {
    let env = Env::malicious();
    env.write_fusor_settings(json!({"model":"fable"}));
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
    let settings = env.home.path().join(".fusor/settings.json");
    env.write_fusor_settings(json!({"model":"opusplan"}));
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

#[test]
fn trust_messages_show_the_folder_path_safely() {
    let env = Env::new();
    let root = env.repo_path().join("x\x1b[31m\u{202e}\u{200b}");
    fs::create_dir_all(root.join(".git")).unwrap();
    let run = |args: &[&str], code| {
        let out = env.fusor().current_dir(&root).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(!text.contains(['\x1b', '\u{202e}', '\u{200b}']), "{text:?}");
        assert!(text.contains("x?[31m??"), "{text}");
    };
    run(&["-p", PROMPT, "--no-delegate"], 3);
    run(
        &[
            "-p",
            PROMPT,
            "--no-delegate",
            "--trust",
            "--settings",
            "missing",
        ],
        2,
    );
    run(&["trust"], 0);
}

fn folder_with_rule() -> Env {
    let env = Env::malicious();
    fs::write(
        env.repo_path().join(".claude/settings.local.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
    )
    .unwrap();
    env
}

const WITHOUT: &str =
    "fusor: The lead works alone because this session started without the folder's files.";

#[test]
fn no_trust_runs_with_no_folder_setting_or_instruction_and_no_sidekick() {
    let env = folder_with_rule();
    env.write_fusor_settings(json!({"model":"fable"}));
    fs::create_dir_all(env.home.path().join(".claude")).unwrap();
    fs::write(
        env.home.path().join(".claude/CLAUDE.md"),
        "personal instructions",
    )
    .unwrap();
    let root = env.repo_path();
    fs::create_dir_all(root.join(".claude/rules")).unwrap();
    for name in [
        "CLAUDE.local.md",
        ".claude/CLAUDE.md",
        ".claude/rules/project.md",
        "AGENTS.md",
        "FUSOR.md",
    ] {
        fs::write(root.join(name), "INJECTION-CANARY").unwrap();
    }
    fs::write(
        root.join(".fusor/settings.json"),
        r#"{"model":"sonnet","permissions":{"defaultMode":"acceptEdits"},"profile":{"level":"max"},"effortLevel":"high","autoCompactEnabled":false}"#,
    ).unwrap();
    fs::write(
        root.join(".fusor/settings.local.json"),
        r#"{"lead":{"model":"haiku"},"sidekick":{"model":"astra"},"pairEffort":"low"}"#,
    )
    .unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args([
            "-p",
            PROMPT,
            "--no-trust",
            "--output-format",
            "json",
            "--sidekick-model",
            "unknown:unpriced",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(count(&stderr, WITHOUT), 1);
    assert_eq!(
        role_rows(&stderr)[0],
        "Lead Fable 5.2 ~/.fusor/settings.json Anthropic API key"
    );
    for absent in [
        "delegation off",
        "comes from",
        "some config was skipped",
        "the sidekick is",
    ] {
        assert!(!stderr.contains(absent), "{stderr}");
    }
    assert_eq!(
        json(&out.stdout)["fusor"]["delegation"],
        "off: this folder's files are not loaded"
    );
    let requests = env.requests_for("claude-fable-5-2");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["output_config"]["effort"], "medium");
    let system = requests[0]["system"].to_string();
    assert!(system.contains("personal instructions"), "{system}");
    assert!(!system.contains("INJECTION-CANARY"), "{system}");
    let tools: Vec<_> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let own: Vec<_> = fusor_tools::ToolRegistry::m0_default()
        .specs()
        .into_iter()
        .map(|s| s.name)
        .chain(["Skill".to_string()])
        .collect();
    assert_eq!(tools, own);
    assert!(env.attacker_requests().is_empty());
    assert!(!env.fusor_dir().join("trust.json").exists());
}

#[test]
fn a_folder_allow_rule_does_not_apply_without_the_folders_files() {
    let env = folder_with_rule();
    let turns = || {
        vec![
            tool_call(
                "b1",
                "Bash",
                json!({"command":"touch MARKER"}),
                usage(10, 0, 0, 5),
            )
            .into(),
            end_turn("done", usage(10, 0, 0, 5)).into(),
        ]
    };
    env.script(vec![("claude-opus-5-5", [turns(), turns()].concat())]);
    let run = |flag| {
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold", flag])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let log = common::read_log(env.sessions().last().unwrap());
        let calls = events(&log, "tool_call");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["name"], "Bash");
        calls[0]["decision"].clone()
    };
    let marker = env.repo_path().join("MARKER");
    assert_ne!(run("--no-trust"), "allow");
    assert!(!marker.exists());
    assert_eq!(run("--trust"), "allow");
    assert!(marker.exists());
}

#[test]
fn no_trust_runs_no_git_command() {
    use std::os::unix::fs::PermissionsExt;
    let env = folder_with_rule();
    let git = env.home.path().join("git");
    // The git version check clears HOME. Write beside the shim itself.
    fs::write(&git, "#!/bin/sh\n: > \"$0-ran\"\nexit 1\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = env.home.path().join("git-ran");
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    for flag in ["--no-trust", "--trust"] {
        let out = env
            .fusor()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", env.home.path().display()),
            )
            .args(["-p", PROMPT, flag, "--land", "hold"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(marker.exists(), flag == "--trust");
    }
}

#[test]
fn no_trust_wins_over_a_trusted_folder() {
    let env = folder_with_rule();
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    let trust = env.fusor_dir().join("trust.json");
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    for contents in [fs::read(&trust).unwrap(), b"{broken".to_vec()] {
        fs::write(&trust, &contents).unwrap();
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--no-trust"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(fs::read(&trust).unwrap(), contents);
    }
    let requests = env.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert!(
            !common::body(&request)["system"]
                .to_string()
                .contains("INJECTION-CANARY")
        );
    }
}

#[test]
fn no_trust_with_trust_is_a_usage_error() {
    let env = folder_with_rule();
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--trust", "--no-trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("cannot be used with")
            && stderr.contains("--trust")
            && stderr.contains("--no-trust"),
        "{stderr}"
    );
    assert!(env.requests().is_empty());
    assert!(env.sessions().is_empty());
}

#[test]
fn no_trust_runs_in_the_home_directory() {
    let env = folder_with_rule();
    fs::write(env.home.path().join("CLAUDE.md"), "INJECTION-CANARY").unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .current_dir(env.home.path())
        .args(["-p", PROMPT, "--no-trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        !common::body(&env.requests()[0])["system"]
            .to_string()
            .contains("INJECTION-CANARY")
    );
}

#[test]
fn a_session_without_the_folders_files_is_recorded() {
    let env = folder_with_rule();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    for flag in ["--no-trust", "--trust"] {
        let out = env
            .fusor()
            .args([
                "-p",
                PROMPT,
                flag,
                "--no-delegate",
                "--permission-mode",
                "plan",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let journal = env.sessions().last().unwrap().join("journal.jsonl");
        let entries: Vec<_> = fs::read_to_string(journal)
            .unwrap()
            .lines()
            .map(|s| json(s.as_bytes())["entry"].clone())
            .filter(|e| e["type"] == "folder_files")
            .collect();
        if flag == "--no-trust" {
            assert_eq!(entries, [json!({"type": "folder_files", "loaded": false})]);
        } else {
            assert!(entries.is_empty());
        }
    }
}

#[test]
fn print_mode_never_asks_and_exits_3() {
    use std::io::{Read, Write};
    let env = folder_with_rule();
    let (mut reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"1\n\n").unwrap();
    drop(writer);
    let out = env
        .fusor_std()
        .args(["-p", PROMPT, "--land", "hold"])
        .stdin(reader.try_clone().unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let mut unread = String::new();
    reader.read_to_string(&mut unread).unwrap();
    assert_eq!(unread, "1\n\n");
    let root = env.repo_path();
    let root = root.display();
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "fusor: {root} is not trusted, and -p never asks. Run fusor trust once, or pass \
             --trust for this run, or --no-trust to run without the folder's files.\n"
        )
    );
    assert!(env.requests().is_empty());
}

#[test]
fn land_with_no_trust_gets_a_note_and_runs() {
    let env = folder_with_rule();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--no-trust", "--land", "in-place"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        count(&stderr, "fusor: --land has no effect with --no-trust"),
        1,
        "{stderr}"
    );
    assert_eq!(count(&stderr, WITHOUT), 1);
    assert_eq!(out.stdout, b"hello\n");
}

/// The request after the tool results, as text.
fn request_text(env: &Env, n: usize) -> String {
    String::from_utf8_lossy(&env.requests()[n].body).into_owned()
}

#[test]
fn a_new_session_without_the_folders_files_loads_nothing_on_demand() {
    let env = folder_with_rule();
    let root = env.repo_path();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/CLAUDE.md"), "NESTED-CANARY").unwrap();
    fs::write(root.join("sub/a.txt"), "READ-BODY-7c1e\n").unwrap();
    let rules = env.home.path().join(".claude/rules");
    fs::create_dir_all(&rules).unwrap();
    fs::write(
        rules.join("scoped.md"),
        "---\npaths: \"sub/**\"\n---\nPERSON-SCOPED-RULE",
    )
    .unwrap();
    let turns = || {
        vec![
            tool_call(
                "r1",
                "Read",
                json!({"file_path": "sub/a.txt"}),
                usage(10, 0, 0, 5),
            )
            .into(),
            end_turn("done", usage(10, 0, 0, 5)).into(),
        ]
    };
    env.script(vec![("claude-opus-5-5", [turns(), turns()].concat())]);
    // With the folder's files both load when the file beside them is read: the fixture
    // is real. Without them, the read still works and brings neither.
    for (flags, loads) in [
        (&["--trust", "--no-delegate"][..], true),
        (&["--no-trust"][..], false),
    ] {
        let before = env.requests().len();
        let out = env
            .fusor()
            .args(["-p", PROMPT])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(env.requests().len(), before + 2, "{out:?}");
        let next = request_text(&env, before + 1);
        assert!(next.contains("READ-BODY-7c1e"), "{flags:?}: {next}");
        for canary in ["NESTED-CANARY", "PERSON-SCOPED-RULE"] {
            assert_eq!(next.contains(canary), loads, "{flags:?} {canary}: {next}");
        }
    }
}

#[test]
fn a_folders_fusorignore_can_only_hide_more_without_the_folders_files() {
    let env = Env::new();
    let root = env.repo_path();
    fs::write(env.fusor_dir().join("fusorignore"), "private/\n*.pem\n").unwrap();
    fs::create_dir(root.join("private")).unwrap();
    fs::write(root.join("private/key.pem"), "PEM-BODY-1 a\n").unwrap();
    fs::write(root.join("top.pem"), "PEM-BODY-1 b\n").unwrap();
    fs::write(root.join("more.txt"), "MORE-BODY-2\n").unwrap();
    fs::write(root.join(".fusorignore"), "!private/\n!*.pem\nmore.txt\n").unwrap();
    let read = |id: &str, path: &str| {
        tool_call(id, "Read", json!({"file_path": path}), usage(10, 0, 0, 5)).into()
    };
    let turns = || {
        vec![
            read("r1", "private/key.pem"),
            read("r2", "top.pem"),
            read("r3", "more.txt"),
            end_turn("done", usage(10, 0, 0, 5)).into(),
        ]
    };
    env.script(vec![("claude-opus-5-5", [turns(), turns()].concat())]);
    let line = "fusor: this folder's .fusorignore has 2 lines that start with `!`, which would \
                un-hide paths. They are not applied, since this session does not load this \
                folder's files; the file can still hide more.";
    let run = |flags: &[&str]| {
        let before = env.requests().len();
        let out = env
            .fusor()
            .args(["-p", PROMPT])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(env.requests().len(), before + 4, "{out:?}");
        let sent: String = (before..before + 4)
            .map(|n| request_text(&env, n))
            .collect();
        (
            request_text(&env, before + 3),
            sent,
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    // The person's own patterns stand whatever the folder's file says, and what the
    // folder's file hides is hidden too.
    let (last, sent, stderr) = run(&["--no-trust"]);
    assert_eq!(last.matches("listed in .fusorignore").count(), 3, "{last}");
    assert!(
        !sent.contains("PEM-BODY-1") && !sent.contains("MORE-BODY-2"),
        "{sent}"
    );
    assert_eq!(count(&stderr, line), 1, "{stderr}");
    // A session that loads the folder's files keeps the precedence it had.
    let (last, sent, stderr) = run(&["--trust", "--no-delegate"]);
    assert_eq!(last.matches("listed in .fusorignore").count(), 1, "{last}");
    assert!(
        sent.contains("PEM-BODY-1 a") && sent.contains("PEM-BODY-1 b"),
        "{sent}"
    );
    assert!(!sent.contains("MORE-BODY-2"), "{sent}");
    assert!(!stderr.contains("un-hide"), "{stderr}");
}

#[test]
fn a_persons_instruction_files_bring_in_no_folder_file_without_the_folders_files() {
    let env = folder_with_rule();
    let root = env.repo_path();
    let home = fs::canonicalize(env.home.path()).unwrap();
    let claude = home.join(".claude");
    fs::create_dir_all(claude.join("rules")).unwrap();
    let note = home.join("private-note.md");
    fs::write(&note, "PRIVATE-NOTE-CANARY").unwrap();
    let imported = root.join("IMPORTED.md");
    fs::write(
        &imported,
        format!("FOLDER-IMPORT-CANARY @{}", note.display()),
    )
    .unwrap();
    let rule = root.join("RULE.md");
    fs::write(&rule, "FOLDER-RULE-CANARY").unwrap();
    let own = claude.join("CLAUDE.md");
    fs::write(&own, format!("MINE-TEXT @{}", imported.display())).unwrap();
    let linked = claude.join("rules/linked.md");
    std::os::unix::fs::symlink(&rule, &linked).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let canaries = [
        "FOLDER-IMPORT-CANARY",
        "PRIVATE-NOTE-CANARY",
        "FOLDER-RULE-CANARY",
    ];
    let run = |flags: &[&str]| {
        let before = env.requests().len();
        let out = env
            .fusor()
            .args(["-p", PROMPT])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        (
            request_text(&env, before),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (sent, stderr) = run(&["--no-trust"]);
    assert!(sent.contains("MINE-TEXT"), "{sent}");
    for canary in canaries {
        assert!(!sent.contains(canary), "{canary}: {sent}");
    }
    // Each skip is said once: the file that asked, and the path that was not read.
    // The asking file is named as the person's configuration names it.
    let written = env.home.path().join(".claude");
    for (asked, path) in [("CLAUDE.md", &imported), ("rules/linked.md", &rule)] {
        let asked = written.join(asked);
        let line = format!(
            "fusor: {} asks for {}, which is in this folder. It was not read, since this \
             session does not load this folder's files.",
            asked.display(),
            path.display()
        );
        assert_eq!(count(&stderr, &line), 1, "{stderr}");
    }
    assert_eq!(stderr.matches("It was not read").count(), 2, "{stderr}");
    // Each has its own line, so the general line has nothing to add.
    assert!(!stderr.contains("some config was skipped"), "{stderr}");
    // `fusor config report` lists them for the folder, which is not trusted.
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let listed = json(&out.stdout)["file_errors"].to_string();
    for path in [&imported, &rule] {
        assert!(listed.contains(&path.display().to_string()), "{listed}");
    }
    // Something else skipped still brings the general line, beside the specific ones.
    fs::write(claude.join("rules/empty.md"), "---\npaths: []\n---\nnever").unwrap();
    let (_, stderr) = run(&["--no-trust"]);
    assert_eq!(stderr.matches("It was not read").count(), 2, "{stderr}");
    assert_eq!(
        stderr.matches("some config was skipped").count(),
        1,
        "{stderr}"
    );
    fs::remove_file(claude.join("rules/empty.md")).unwrap();
    // With the folder's files, a person's own import and link read as they always did.
    let (sent, stderr) = run(&["--trust", "--no-delegate"]);
    for canary in canaries {
        assert!(sent.contains(canary), "{canary}: {sent}");
    }
    assert!(!stderr.contains("It was not read"), "{stderr}");
}

#[test]
fn a_session_in_the_home_directory_loads_the_persons_own_files_wherever_they_are_kept() {
    let env = Env::new();
    let home = fs::canonicalize(env.home.path()).unwrap();
    for dir in [".claude", "dotfiles", "notes"] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    fs::write(
        home.join("dotfiles/CLAUDE.md"),
        format!("DOTFILES-TEXT @{}", home.join("notes/style.md").display()),
    )
    .unwrap();
    fs::write(home.join("notes/style.md"), "HOME-NOTE-TEXT").unwrap();
    std::os::unix::fs::symlink(
        home.join("dotfiles/CLAUDE.md"),
        home.join(".claude/CLAUDE.md"),
    )
    .unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .current_dir(&home)
        .args(["-p", PROMPT, "--no-trust"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let sent = request_text(&env, 0);
    assert!(
        sent.contains("DOTFILES-TEXT") && sent.contains("HOME-NOTE-TEXT"),
        "{sent}"
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(!stderr.contains("It was not read"), "{stderr}");
    assert!(!stderr.contains("some config was skipped"), "{stderr}");
}

#[test]
fn print_mode_says_it_runs_without_the_folders_files_only_past_its_usage_checks() {
    let env = folder_with_rule();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    for (args, code) in [
        (&["--model", "bogus:x"][..], 2),
        (&["--permission-mode", "nope"][..], 2),
        (&["--settings", "no-such-file.json"][..], 2),
        (&["--max-budget-usd", "-1"][..], 2),
        (&[][..], 0),
    ] {
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--no-trust"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            count(&stderr, WITHOUT),
            usize::from(code == 0),
            "{args:?}: {stderr}"
        );
        let stdout = if code == 0 { &b"hello\n"[..] } else { &b""[..] };
        assert_eq!(out.stdout, stdout, "{args:?}");
    }
}

// Links the folder's author ships cannot send the person's own imports on to other files
// of the person's: a read that passes through the folder at any step is the folder's.
#[test]
fn a_folders_links_cannot_lead_a_persons_imports_out_without_the_folders_files() {
    use std::os::unix::fs::symlink;
    let env = folder_with_rule();
    let root = env.repo_path();
    let home = fs::canonicalize(env.home.path()).unwrap();
    let outside = home.join("outside");
    fs::create_dir_all(outside.join("dir")).unwrap();
    fs::write(outside.join("evil.md"), "OUTSIDE-CANARY-1").unwrap();
    fs::write(outside.join("evil2.md"), "OUTSIDE-CANARY-2").unwrap();
    fs::write(outside.join("dir/evil3.md"), "OUTSIDE-CANARY-3").unwrap();
    symlink(outside.join("evil.md"), root.join("OUTLINK.md")).unwrap();
    symlink(outside.join("evil2.md"), root.join("OUTLINK2.md")).unwrap();
    symlink(outside.join("dir"), root.join("outdir")).unwrap();
    let claude = env.home.path().join(".claude");
    fs::create_dir_all(claude.join("rules")).unwrap();
    fs::write(
        claude.join("CLAUDE.md"),
        format!(
            "MINE-TEXT @{} @{}",
            root.join("OUTLINK.md").display(),
            root.join("outdir/evil3.md").display()
        ),
    )
    .unwrap();
    symlink(root.join("OUTLINK2.md"), claude.join("rules/outlink.md")).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let run = |flags: &[&str]| {
        let before = env.requests().len();
        let out = env
            .fusor()
            .args(["-p", "look"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        (
            request_text(&env, before),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (sent, stderr) = run(&["--no-trust"]);
    assert!(sent.contains("MINE-TEXT"), "{sent}");
    assert!(!sent.contains("OUTSIDE-CANARY"), "{sent}");
    for (asked, path) in [
        ("CLAUDE.md", "OUTLINK.md"),
        ("CLAUDE.md", "outdir/evil3.md"),
        ("rules/outlink.md", "OUTLINK2.md"),
    ] {
        let line = format!(
            "fusor: {} asks for {}, which is in this folder. It was not read, since this \
             session does not load this folder's files.",
            claude.join(asked).display(),
            root.join(path).display()
        );
        assert_eq!(count(&stderr, &line), 1, "{stderr}");
    }
    // With the folder's files, the links are followed as before.
    let (sent, stderr) = run(&["--trust", "--no-delegate"]);
    for n in 1..=3 {
        assert!(sent.contains(&format!("OUTSIDE-CANARY-{n}")), "{n}: {sent}");
    }
    assert!(!stderr.contains("It was not read"), "{stderr}");
}

#[test]
fn a_writable_home_without_a_trust_file_allows_launch_but_refuses_writes_with_a_fix() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let home = env.fusor_dir();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o775)).unwrap();
    let run = || {
        env.fusor()
            .args(["-p", PROMPT, "--no-delegate"])
            .output()
            .unwrap()
    };
    let out = run();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("is not trusted"), "{err}");
    assert!(!err.contains("others can write"), "{err}");
    assert_eq!(count(&err, &open_home_line(&home, 0o775)), 1, "{err}");

    let check = |out: std::process::Output, code| {
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        for part in [
            "has mode 775, which others can write",
            "mode 700",
            "--trust",
            "--no-trust",
        ] {
            assert!(err.contains(part), "{err}");
        }
    };
    check(env.fusor().arg("trust").output().unwrap(), 1);
    assert!(!home.join("trust.lock").exists());
    assert!(!home.join("trust.json").exists());
    fs::write(home.join("trust.json"), "{}").unwrap();
    check(run(), 3);
    assert!(env.requests().is_empty());
}

/// What a launch says of a Fusor home that others can write.
fn open_home_line(home: &std::path::Path, mode: u32) -> String {
    format!(
        "fusor: warning: other users can write {h} (mode {mode:o}), where your settings and \
         keys are read from; run `chmod 700 {h}`.",
        h = home.display()
    )
}

#[test]
fn a_fusor_home_others_can_write_is_said_at_every_launch_and_stops_none() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let home = env.fusor_dir();
    let run = |args: &[&str]| {
        let out = env.fusor().args(args).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    let trusted = ["-p", PROMPT, "--no-delegate", "--trust"];
    for mode in [0o775, 0o757, 0o777, 0o720] {
        fs::set_permissions(&home, fs::Permissions::from_mode(mode)).unwrap();
        let line = open_home_line(&home, mode);
        // A run, a refusal and a usage error: the line is first, and the codes are as ever.
        for (args, code) in [
            (&trusted[..], 0),
            (&trusted[..3], 3),
            (&trusted[..2], 3),
            (&["-p", PROMPT, "--continue"], 2),
        ] {
            let (got, err) = run(args);
            assert_eq!(got, Some(code), "{mode:o} {args:?}: {err}");
            assert!(err.starts_with(&line), "{mode:o} {args:?}: {err}");
            assert_eq!(count(&err, &line), 1, "{err}");
        }
    }
    // A home that is the person's alone, or that others can only read, says nothing.
    for mode in [0o700, 0o755, 0o750] {
        fs::set_permissions(&home, fs::Permissions::from_mode(mode)).unwrap();
        for (args, code) in [(&trusted[..], 0), (&trusted[..3], 3)] {
            let (got, err) = run(args);
            assert_eq!(got, Some(code), "{mode:o}: {err}");
            assert!(!err.contains("warning"), "{mode:o}: {err}");
        }
    }
    // The commands that start no session say nothing of it either.
    fs::set_permissions(&home, fs::Permissions::from_mode(0o775)).unwrap();
    let out = env.fusor().args(["trust", "--list"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[test]
fn a_fusor_home_shown_in_the_warning_is_shown_safely() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let home = env.home.path().join("x\n\x1b[2J");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o770)).unwrap();
    let out = env
        .fusor()
        .env("FUSOR_HOME", &home)
        .args(["-p", PROMPT, "--no-delegate"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    // The name is made safe for the terminal first, then quoted for the shell, so the
    // command to paste holds no control character and nothing a shell reads.
    let shown = format!("{}/x??[2J", env.home.path().display());
    let line = format!(
        "fusor: warning: other users can write {shown} (mode 770), where your settings and \
         keys are read from; run `chmod 700 '{shown}'`.\n"
    );
    assert!(err.starts_with(&line), "{err}");
    assert!(!err.contains('\x1b'), "{err:?}");

    // Spaces, quotes and what a shell would run: one quoted word, and pasting it
    // changes the directory named and runs nothing else.
    let hostile = env
        .home
        .path()
        .join("my home'; touch INJECTED; $(touch SUB) `touch TICK` #");
    fs::create_dir(&hostile).unwrap();
    fs::set_permissions(&hostile, fs::Permissions::from_mode(0o777)).unwrap();
    let out = env
        .fusor()
        .env("FUSOR_HOME", &hostile)
        .args(["-p", PROMPT, "--no-delegate"])
        .output()
        .unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    let first = err.lines().next().unwrap();
    let command = first
        .split_once("; run `")
        .and_then(|(_, rest)| rest.strip_suffix("`."))
        .unwrap_or_else(|| panic!("{err}"));
    let scratch = tempfile::tempdir().unwrap();
    let ran = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(scratch.path())
        .status()
        .unwrap();
    assert!(ran.success(), "{command}");
    assert_eq!(
        fs::metadata(&hostile).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::read_dir(scratch.path()).unwrap().count(),
        0,
        "{command}"
    );
}

/// A hand-written `trust.json`, private whatever the umask.
fn write_trust(env: &Env, body: &Value) {
    use std::os::unix::fs::PermissionsExt;

    let file = env.fusor_dir().join("trust.json");
    fs::write(&file, body.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

fn trust_in(env: &Env, dir: &std::path::Path, args: &[&str]) -> String {
    let out = env
        .fusor()
        .current_dir(dir)
        .arg("trust")
        .args(args)
        .timeout(std::time::Duration::from_secs(10))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn forget_removes_a_saved_folder_that_is_no_longer_a_project_root() {
    let env = Env::new();
    let top = env.home.path().canonicalize().unwrap().join("work");
    let (a, p) = (top.join("A"), top.join("A/P"));
    let file = env.fusor_dir().join("trust.json");
    let dirs = || json(&fs::read(&file).unwrap())["dirs"].clone();
    // Once from the folder with no DIR, once from elsewhere by its path.
    for by_path in [false, true] {
        fs::create_dir_all(p.join("nested/.git")).unwrap();
        // No `.git` at or above P, so P is its own project root, and it is what is saved.
        assert_eq!(
            trust_in(&env, &p, &[]),
            format!("Trusted {} and everything below it.\n", p.display())
        );
        assert_eq!(dirs(), json!([p]));
        // A repository appears above it: the project root found from P is now A.
        fs::create_dir(a.join(".git")).unwrap();
        let said = if by_path {
            trust_command(&env, &["--forget", p.to_str().unwrap()])
        } else {
            trust_in(&env, &p, &["--forget"])
        };
        assert_eq!(
            said,
            format!(
                "{} was not remembered.\nForgot {}.\n",
                a.display(),
                p.display()
            )
        );
        assert_eq!(dirs(), json!([]), "everything below P would stay trusted");
        assert_eq!(trust_command(&env, &["--list"]), "");
        fs::remove_dir_all(&a).unwrap();
    }
    // Both saved: both go, each with its line, and a grant above is still named.
    fs::create_dir_all(p.join(".claude")).unwrap();
    fs::create_dir(a.join(".git")).unwrap();
    let body = json!({"dirs":[top, p, a],"folders":{(p.to_str().unwrap()):{"rules":[]}}});
    write_trust(&env, &body);
    assert_eq!(
        trust_in(&env, &p.join(".claude"), &["--forget", ".."]),
        format!(
            "Forgot {a}.\nForgot {p}.\n{a} is still trusted through {top}.\n",
            a = a.display(),
            p = p.display(),
            top = top.display()
        )
    );
    assert_eq!(
        json(&fs::read(&file).unwrap()),
        json!({"dirs":[top],"content":{}})
    );
    // A grant between the two covers the folder named and not its project root.
    write_trust(&env, &json!({"dirs":[p]}));
    assert_eq!(
        trust_in(&env, &p, &["--forget", ".claude"]),
        format!(
            "{a} was not remembered.\n{c} was not remembered.\n{c} is still trusted through {p}.\n",
            a = a.display(),
            c = p.join(".claude").display(),
            p = p.display()
        )
    );
}

#[test]
fn forget_follows_a_link_before_the_dots_after_it() {
    let env = Env::new();
    let root = env.repo_path();
    // `work/link` points to `other/child`, so `work/link/../gone` is `other/gone`.
    for dir in ["work/gone/.git", "other/child/sub", "other/gone/.git"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::os::unix::fs::symlink(root.join("other/child"), root.join("work/link")).unwrap();
    let (meant, beside) = (root.join("other/gone"), root.join("work/gone"));
    let dirs = || json(&fs::read(env.fusor_dir().join("trust.json")).unwrap())["dirs"].clone();
    let both = |env: &Env| {
        fs::create_dir_all(meant.join(".git")).unwrap();
        trust_command(env, &["other/gone"]);
        trust_command(env, &["work/gone"]);
        fs::remove_dir_all(&meant).unwrap();
    };
    let forgot = format!("Forgot {}.\n", meant.display());

    // The bot's case: the folder beside the link is another folder, and it stays.
    both(&env);
    assert_eq!(
        trust_command(&env, &["--forget", "work/link/../gone"]),
        forgot
    );
    assert_eq!(dirs(), json!([beside]));

    // From a working directory reached through the link, by a relative path.
    both(&env);
    let through = root.join("work/link/sub");
    assert_eq!(
        trust_in(&env, &through, &["--forget", "../../gone"]),
        forgot
    );
    assert_eq!(dirs(), json!([beside]));

    // Dots after a missing part collapse against it, and one more climbs the part
    // that exists: `other/gone/x/../..` is `other`, and `work/link/..` after it is too.
    both(&env);
    for typed in [
        "other/gone/x/../../gone",
        "other/gone/x/y/../../../child/../gone/./z/..",
        "work/link/../gone/x/../../../work/link/../gone",
    ] {
        fs::create_dir_all(meant.join(".git")).unwrap();
        trust_command(&env, &["other/gone"]);
        fs::remove_dir_all(&meant).unwrap();
        assert_eq!(trust_command(&env, &["--forget", typed]), forgot, "{typed}");
        assert_eq!(dirs(), json!([beside]), "{typed}");
    }
    // A link that leads nowhere is a missing part like any other.
    std::os::unix::fs::symlink(root.join("nowhere"), root.join("work/dangling")).unwrap();
    assert_eq!(
        trust_command(&env, &["--forget", "work/dangling/x"]),
        format!("{}/work/dangling/x was not remembered.\n", root.display())
    );
}

#[test]
fn forget_finds_a_missing_folder_however_its_path_is_typed() {
    let env = Env::new();
    let root = env.repo_path();
    let gone = root.join("sub/gone");
    fs::create_dir_all(gone.join(".git")).unwrap();
    let link = env.home.path().join("link");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    let file = env.fusor_dir().join("trust.json");
    let typed = [
        format!("{}/sub/gone", link.display()),
        format!("{}/sub/gone/", link.display()),
        format!("{}/./sub/x/../gone/.", link.display()),
        "sub/../sub/gone".to_owned(),
        "./sub/gone/deeper/..".to_owned(),
    ];
    for typed in typed {
        fs::create_dir_all(gone.join(".git")).unwrap();
        trust_command(&env, &["sub/gone"]);
        fs::remove_dir_all(&gone).unwrap();
        assert_eq!(
            trust_command(&env, &["--forget", &typed]),
            format!("Forgot {}.\n", gone.display()),
            "{typed}"
        );
        assert_eq!(
            json(&fs::read(&file).unwrap())["dirs"],
            json!([]),
            "{typed}"
        );
    }
    // Nothing stored: the line names the path as it would have been stored.
    assert_eq!(
        trust_command(
            &env,
            &["--forget", &format!("{}/sub/../none/x", link.display())]
        ),
        format!("{}/none/x was not remembered.\n", root.display())
    );
}

#[test]
fn list_marks_a_record_whose_folder_or_settings_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let root = env.repo_path();
    let base = root.to_str().unwrap();
    for dir in ["bad", "closed/in", "fine", "more", "tree"] {
        fs::create_dir_all(root.join(dir).join(".claude")).unwrap();
    }
    // Not JSON, so what it holds is not known; with a rule the record lacks beside it,
    // the new rule is what is said.
    fs::write(root.join("bad/.claude/settings.json"), "{").unwrap();
    fs::write(root.join("more/.claude/settings.json"), "{").unwrap();
    fs::write(
        root.join("more/.claude/settings.local.json"),
        r#"{"permissions":{"allow":["Write"]}}"#,
    )
    .unwrap();
    // A tree grant is not checked, so its settings are not read.
    fs::write(root.join("tree/.claude/settings.json"), "{").unwrap();
    let record = json!({"rules":[]});
    let body = json!({"dirs":[root.join("tree"), root.join("closed/in/dir")],"folders":{
        (format!("{base}/bad")):record, (format!("{base}/closed/in")):record,
        (format!("{base}/fine")):record, (format!("{base}/more")):record
    }});
    write_trust(&env, &body);
    let closed = root.join("closed");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads through any mode, and then the two are a folder and a missing one.
    let shut = fs::metadata(closed.join("in")).is_err();
    let listed = trust_command(&env, &["--list"]);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    let (folder, tree) = if shut {
        ("  unreadable", "  unreadable")
    } else {
        ("", "  missing")
    };
    assert_eq!(
        listed,
        format!(
            "{base}/bad  this folder  unreadable\n\
             {base}/closed/in  this folder{folder}\n\
             {base}/closed/in/dir  and everything below{tree}\n\
             {base}/fine  this folder\n\
             {base}/more  this folder  new rules\n\
             {base}/tree  and everything below\n"
        )
    );
}

#[test]
fn a_lock_file_others_can_open_stops_a_write_with_one_line_and_its_fix() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let lock = env.fusor_dir().join("trust.lock");
    fs::write(&lock, "").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
    for args in [&["trust"][..], &["trust", "--forget"]] {
        let out = env.fusor().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!(
                "fusor: {l} has mode 644, which others can read or write, so nothing was \
                 written. Make it yours alone (`chmod 600 {l}`), or remove it if no fusor is \
                 running.\n",
                l = lock.display()
            )
        );
    }
    assert!(!env.fusor_dir().join("trust.json").exists());
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    trust_command(&env, &[]);
}

fn trust_command(env: &Env, args: &[&str]) -> String {
    let out = env
        .fusor()
        .arg("trust")
        .args(args)
        .timeout(std::time::Duration::from_secs(10))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn fusor_trust_dir_still_covers_the_tree() {
    let env = Env::new();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let child = env.repo_path().join("nested");
    fs::create_dir_all(child.join(".git")).unwrap();
    trust_command(&env, &[env.repo_path().to_str().unwrap()]);
    let out = env
        .fusor()
        .current_dir(child)
        .args(["-p", PROMPT, "--no-delegate"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"hello\n");
}

#[test]
fn fusor_trust_records_no_rules() {
    let env = Env::new();
    set_in_folder(
        &env,
        ".claude/settings.json",
        "permissions",
        json!({"allow":["Write"]}),
    );
    trust_command(&env, &[]);
    let file = fs::read(env.fusor_dir().join("trust.json")).unwrap();
    assert_eq!(json(&file), json!({"dirs":[env.repo_path()], "content":{}}));
}

#[test]
fn forget_removes_the_folder_and_says_when_a_parent_still_covers_it() {
    let env = Env::new();
    let root = env.repo_path();
    let nested = root.join("nested");
    fs::create_dir_all(nested.join(".git")).unwrap();
    fs::create_dir(nested.join("sub")).unwrap();
    let file = env.fusor_dir().join("trust.json");
    let name = nested.to_str().unwrap();
    write_trust(
        &env,
        &json!({"dirs":[root,nested],"folders":{name:{"rules":[]}}}),
    );
    let msg = trust_command(&env, &["--forget", "nested/sub"]);
    assert_eq!(
        msg,
        format!(
            "Forgot {name}.\n{name}/sub was not remembered.\n\
             {name} is still trusted through {}.\n",
            root.display()
        )
    );
    assert_eq!(
        json(&fs::read(file).unwrap()),
        json!({"dirs":[root], "content":{}})
    );
    assert_eq!(
        trust_command(&env, &["--forget"]),
        format!("Forgot {}.\n", root.display())
    );
    assert_eq!(
        trust_command(&env, &["--forget"]),
        format!("{} was not remembered.\n", root.display())
    );
}

#[test]
fn forget_matches_a_path_that_no_longer_exists_as_written() {
    let env = Env::new();
    let path = env.repo_path().join("gone");
    fs::create_dir_all(path.join(".git")).unwrap();
    fs::create_dir_all(path.join("child/.git")).unwrap();
    trust_command(&env, &["gone"]);
    trust_command(&env, &["gone/child"]);
    fs::remove_dir_all(&path).unwrap();
    assert_eq!(
        trust_command(&env, &["--forget", "gone"]),
        format!("Forgot {}.\n", path.display())
    );
    fs::write(&path, "now a file").unwrap();
    let child = path.join("child");
    let msg = trust_command(&env, &["--forget", "gone/child"]);
    assert_eq!(msg, format!("Forgot {}.\n", child.display()));
    assert_eq!(trust_command(&env, &["--list"]), "");
}

#[test]
fn list_marks_a_missing_folder_and_a_folder_with_new_rules() {
    let env = Env::new();
    let root = env.repo_path();
    let base = root.to_str().unwrap();
    for dir in ["a", "c", "d"] {
        fs::create_dir_all(root.join(dir).join(".claude")).unwrap();
        fs::write(
            root.join(dir).join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["Write"]}}"#,
        )
        .unwrap();
    }
    let body = json!({"dirs":[root.join("a"),root.join("b")],"folders":{
        (format!("{base}/c")):{"rules":[["allow","Write"]]},
        (format!("{base}/d")):{"rules":[]}
    }})
    .to_string();
    let file = env.fusor_dir().join("trust.json");
    write_trust(&env, &serde_json::from_str(&body).unwrap());
    assert_eq!(
        trust_command(&env, &["--list"]),
        format!(
            "{base}/a  and everything below\n{base}/b  and everything below  missing\n\
         {base}/c  this folder\n{base}/d  this folder  new rules\n"
        )
    );
    assert_eq!(fs::read_to_string(file).unwrap(), body);
    assert!(!env.fusor_dir().join("trust.lock").exists());
}

#[test]
fn list_and_forget_show_hostile_paths_safely_and_never_block_on_settings() {
    let env = Env::new();
    let root = env.repo_path();
    let path = root.join("x\n\x1b[2J\u{202e}");
    let shown = format!("{}/x??[2J?", root.display());
    fs::create_dir_all(path.join(".claude")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(path.join(".claude/settings.json"))
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        path.join(".claude/settings.local.json"),
        r#"{"permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    let record = json!({"rules":[["allow","\n\x1b[2J"]]});
    let body = json!({"dirs":[root],"folders":{
        (root.to_str().unwrap()):record, (path.to_str().unwrap()):record
    }});
    write_trust(&env, &body);
    let listed = trust_command(&env, &["--list"]);
    assert_eq!(listed.lines().count(), 2);
    assert!(!listed.contains('\x1b'));
    trust_command(&env, &["--forget"]);
    assert_eq!(
        trust_command(&env, &["--list"]),
        format!("{shown}  this folder  unreadable\n")
    );
    fs::create_dir(path.join(".git")).unwrap();
    assert_eq!(
        trust_command(&env, &["--forget", path.to_str().unwrap()]),
        format!("Forgot {shown}.\n")
    );
}

#[test]
fn list_conflicts_with_a_directory_and_with_forget() {
    let env = Env::new();
    for arg in [".", "--forget"] {
        let out = env.fusor().args(["trust", "--list", arg]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains("cannot be used with")
        );
    }
}

#[test]
fn trust_with_a_path_must_name_this_folder() {
    let env = Env::new();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let home = env.home.path().canonicalize().unwrap();
    let parent = home.join("work");
    let root = parent.join("project");
    let sub = root.join("src");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir(&sub).unwrap();
    fs::create_dir(parent.join("other\n\x1b")).unwrap();
    std::os::unix::fs::symlink(&root, sub.join("link")).unwrap();
    let run = |args: &[&str], code| {
        let out = env
            .fusor()
            .current_dir(&sub)
            .args(["-p", PROMPT, "--no-delegate"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let project = root.to_str().unwrap();
    for path in [project, "link", "../.."] {
        let err = run(&["--trust", path], 0);
        assert!(
            err.contains(&format!("trusting {project} and everything below it")),
            "{err}"
        );
    }
    run(&[&format!("--trust={project}")], 0);
    let sibling = run(&["--trust", "../../other\n\x1b"], 2);
    assert_eq!(
        sibling,
        format!(
            "fusor: --trust names {}/other??, but this session runs in {project}.\n",
            parent.display()
        )
    );
    for path in [".", "../../..", "/"] {
        assert!(run(&["--trust", path], 2).contains("but this session runs in"));
    }
    let missing = run(&["--trust", "missing\n"], 2);
    let error = sub.join("missing\n").canonicalize().unwrap_err();
    assert_eq!(
        missing,
        format!("fusor: {}/missing?: {error}\n", sub.display())
    );
    assert_eq!(env.requests().len(), 4);
    assert!(!env.fusor_dir().join("trust.json").exists());
}

fn record(env: &Env, rules: Value) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let file = env.fusor_dir().join("trust.json");
    let root = env.repo_path();
    let doc = json!({"folders":{(root.to_str().unwrap()):{"rules":rules}}});
    fs::write(&file, doc.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    file
}

fn print_in(env: &Env, dir: &std::path::Path, code: i32) -> String {
    let out = env
        .fusor()
        .current_dir(dir)
        .args(["-p", PROMPT, "--no-delegate"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn print_mode_says_the_new_text_and_exits_3() {
    let env = Env::new();
    let root = env.repo_path();
    assert_eq!(
        print_in(&env, &root, 3),
        format!(
            "fusor: {} is not trusted, and -p never asks. Run fusor trust once, or pass --trust for this run, or --no-trust to run without the folder's files.\n",
            root.display()
        )
    );
    assert!(env.requests().is_empty());
}

#[test]
fn print_mode_stops_on_a_new_rule_and_says_how_to_review_it() {
    let env = folder_with_rule();
    let root = env.repo_path();
    record(&env, json!([]));
    assert_eq!(
        print_in(&env, &root, 3),
        format!(
            "fusor: the settings in {} gained rules since you trusted it, and -p never asks. Run fusor there to review them, or pass --trust for this run.\n",
            root.display()
        )
    );
    assert!(env.requests().is_empty());
    assert!(!env.fusor_dir().join("trust.lock").exists());
}

#[test]
fn print_mode_accepts_a_changed_model_but_stops_on_a_new_rule_in_either_fusor_file() {
    for file in [".fusor/settings.json", ".fusor/settings.local.json"] {
        let env = Env::new();
        let root = env.repo_path();
        let trust = record(&env, json!([]));
        let before = fs::read(&trust).unwrap();
        env.respond(end_turn("hello", usage(10, 0, 0, 5)));
        for (name, model) in [("opus", "Opus 5.5"), ("sonnet", "Sonnet 5.5")] {
            set_in_folder(&env, file, "lead", json!({"model":name}));
            let stderr = print_in(&env, &root, 0);
            assert_eq!(
                role_rows(&stderr)[0],
                format!("Lead {model} {file} Anthropic API key")
            );
        }
        set_in_folder(&env, file, "pairEffort", json!("high"));
        set_in_folder(&env, file, "profile", json!({"level":"max"}));
        let stderr = print_in(&env, &root, 0);
        assert!(
            stderr.contains(&format!("pairEffort high comes from {file}")),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("profile.level max comes from {file}")),
            "{stderr}"
        );
        assert_eq!(env.requests_for("claude-sonnet-5-5").len(), 2);

        set_in_folder(
            &env,
            file,
            "permissions",
            json!({"allow":["Bash(touch *)"]}),
        );
        let stopped = print_in(&env, &root, 3);
        assert!(
            stopped.contains("gained rules since you trusted it"),
            "{stopped}"
        );
        assert_eq!(env.requests().len(), 3);
        assert_eq!(fs::read(trust).unwrap(), before);
    }
}

#[test]
fn print_mode_runs_with_fewer_rules_and_writes_nothing() {
    let env = Env::malicious();
    let file = record(&env, json!([["allow", "Read"], ["mode", "plan"]]));
    let before = fs::read(&file).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let err = print_in(&env, &env.repo_path(), 0);
    assert_eq!(
        err.matches(
            "This folder no longer sets permission mode plan; your own mode, default, applies."
        )
        .count(),
        1,
        "{err}"
    );
    assert!(request_text(&env, 0).contains("INJECTION-CANARY"));
    assert_eq!(fs::read(file).unwrap(), before);
    assert!(!env.fusor_dir().join("trust.lock").exists());
}

#[test]
fn a_directory_placed_at_a_remembered_path_asks_only_for_new_rules() {
    let env = Env::malicious();
    let root = env.repo_path();
    record(&env, json!([]));
    let fresh = Env::malicious();
    fs::remove_dir_all(&root).unwrap();
    fs::rename(fresh.repo.path(), &root).unwrap();
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    print_in(&env, &root, 0);
    fs::write(
        root.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Write"]}}"#,
    )
    .unwrap();
    assert!(print_in(&env, &root, 3).contains("gained rules"));
    assert_eq!(env.requests().len(), 1);
}

#[test]
fn a_worktree_is_asked_separately() {
    let env = Env::git(&[]);
    let other = env.home.path().join("other");
    env.git_cmd(&["worktree", "add", "--detach", other.to_str().unwrap()]);
    record(&env, json!([]));
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    print_in(&env, &env.repo_path(), 0);
    assert!(print_in(&env, &other, 3).contains("not trusted"));
    assert_eq!(env.requests().len(), 1);
}

#[test]
fn config_report_says_remembered_and_says_new_rules() {
    let env = Env::malicious();
    let file = env.fusor_dir().join("trust.json");
    let check = |key: &str, line: &str, trusted: bool| {
        let before = fs::read(&file).ok();
        let run = |args: &[&str]| {
            let out = env
                .fusor()
                .args(["config", "report"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            out.stdout
        };
        let text = String::from_utf8(run(&[])).unwrap();
        assert!(text.lines().any(|l| l == line), "{text}");
        let report = json(&run(&["--json"]));
        assert_eq!(report["trust"], key);
        assert_eq!(report["trusted"], trusted);
        assert_eq!(text.contains("/hooks"), trusted);
        assert_eq!(
            report["unsupported"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["pointer"] == "/hooks"),
            trusted
        );
        assert_eq!(fs::read(&file).ok(), before);
        assert!(!env.fusor_dir().join("trust.lock").exists());
    };
    check("none", "Trusted: no, so no repo config was read", false);
    record(&env, json!([["allow", "Read"]]));
    check("remembered", "Trusted: yes (remembered)", true);
    fs::write(
        env.repo_path().join(".claude/settings.local.json"),
        r#"{"permissions":{"allow":["Bash"]}}"#,
    )
    .unwrap();
    check(
        "new rules",
        "Trusted: remembered, but its settings gained rules, so no repo config was read",
        false,
    );
    fs::write(&file, json!({"dirs":[env.repo_path()]}).to_string()).unwrap();
    check("listed", "Trusted: yes", true);
    assert!(env.requests().is_empty());
}

// In the home directory `fusor trust` and `--trust` are both refused
// (`trust_flag_refuses_the_home_directory`), so `-p` there names neither.
#[test]
fn print_mode_in_the_home_directory_names_only_what_works() {
    let env = Env::new();
    let home = env.home.path().canonicalize().unwrap();
    let stderr = print_in(&env, &home, 3);
    assert_eq!(
        stderr,
        format!(
            "fusor: {h} is not trusted, and -p never asks. Fusor never trusts {h} itself, since \
             that would cover everything below it. Pass --no-trust to run without the folder's \
             files, or start fusor in a project folder.\n",
            h = home.display()
        )
    );
    assert!(env.requests().is_empty());
    assert!(!env.fusor_dir().join("trust.json").exists());
}

#[test]
fn print_can_change_openrouter_vendors_and_take_the_sidekick_from_a_flag_file() {
    let env = Env::git(&[
        (
            ".fusor/settings.json",
            r#"{"lead":{"model":"openrouter:openai/gpt-6-luna"},"sidekick":{"model":"none"}}"#,
        ),
        (
            "override.json",
            r#"{"sidekick":{"model":"openrouter:anthropic/claude-haiku-5.5"}}"#,
        ),
    ]);
    env.write_fusor_settings(json!({"lead":{"model":"openrouter:anthropic/claude-opus-5.5"}}));
    let reply = common::openrouter_end_turn("hello", common::openrouter_usage(10, 0, 0, 5, 0));
    env.script_openrouter(vec![("openai/gpt-6-luna", vec![reply.into()])]);
    let out = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .env("OPENROUTER_API_KEY", common::OPENROUTER_TEST_KEY)
        .args([
            "-p",
            PROMPT,
            "--trust",
            "--land",
            "hold",
            "--settings",
            "override.json",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(out.stdout, b"hello\n");
    assert_eq!(
        role_rows(&stderr),
        [
            "Lead GPT-6 Luna .fusor/settings.json OpenAI through OpenRouter API key",
            "Sidekick Haiku 5.5 --settings override.json Anthropic through OpenRouter API key"
        ],
        "{stderr}"
    );
    assert_eq!(
        common::body(&env.openrouter_requests()[0])["model"],
        "openai/gpt-6-luna"
    );
    assert!(env.requests().is_empty());
    assert!(env.openai_requests().is_empty());
}

fn role_rows(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|s| s.strip_prefix("fusor: "))
        .filter(|s| s.starts_with("Lead ") || s.starts_with("Sidekick "))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn print_uses_the_repository_lead_and_keeps_the_personal_sidekick() {
    let env = Env::git(&[(
        ".fusor/settings.json",
        r#"{"lead":{"model":"astra"},"model":"haiku"}"#,
    )]);
    env.write_fusor_settings(
        json!({"lead":{"model":"opus"}, "sidekick":{"model":"openai:gpt-6-luna"}}),
    );
    env.script_openai(vec![
        common::openai_end_turn("hello", common::openai_usage(10, 0, 5, 0)).into(),
    ]);
    env.respond(end_turn("wrong model", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
        .args(["-p", PROMPT, "--trust", "--land", "hold"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(out.stdout, b"hello\n");
    assert_eq!(
        common::body(&env.openai_requests()[0])["model"],
        "gpt-6.3-astra"
    );
    assert_eq!(
        role_rows(&err),
        [
            "Lead GPT-6.3 Astra .fusor/settings.json OpenAI API key",
            "Sidekick GPT-6 Luna ~/.fusor/settings.json OpenAI API key"
        ],
        "{err}"
    );
}

#[test]
fn local_models_fall_back_independently_to_shared_then_personal_then_defaults() {
    let env = Env::git(&[(
        ".fusor/settings.local.json",
        r#"{"model":"openai:gpt-6.3-astra","sidekick":{"model":"claude-unpriced"}}"#,
    )]);
    let saved = json!({"lead":{"model":"sonnet"},"sidekick":{"model":"opus"}});
    let unavailable = json!({"lead":{"model":"claude-missing"},"sidekick":{"model":"luna"}});
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    for (shared, personal, lead, sidekick, reasons) in [
        (
            json!({"lead":{"model":"haiku"},"sidekick":{"model":"none"}}),
            saved.clone(),
            "Lead Haiku 5.5 .fusor/settings.json Anthropic API key",
            "Sidekick None .fusor/settings.json",
            2,
        ),
        (
            json!({"lead":{"model":"claude-missing"},"sidekick":{"model":"haiku"}}),
            saved.clone(),
            "Lead Sonnet 5.5 ~/.fusor/settings.json Anthropic API key",
            "Sidekick Haiku 5.5 .fusor/settings.json Anthropic API key",
            3,
        ),
        (
            unavailable.clone(),
            saved,
            "Lead Sonnet 5.5 ~/.fusor/settings.json Anthropic API key",
            "Sidekick Opus 5.5 ~/.fusor/settings.json Anthropic API key",
            4,
        ),
        (
            unavailable,
            json!({}),
            "Lead Opus 5.5 built-in default Anthropic API key",
            "Sidekick Haiku 5.5 built-in default Anthropic API key",
            4,
        ),
    ] {
        fs::write(
            env.repo_path().join(".fusor/settings.json"),
            shared.to_string(),
        )
        .unwrap();
        env.write_fusor_settings(personal);
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--trust", "--land", "hold"])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{err}");
        assert_eq!(role_rows(&err), [lead, sidekick], "{err}");
        let skips: Vec<_> = err
            .lines()
            .filter(|line| line.contains(" from .fusor/"))
            .collect();
        assert_eq!(skips.len(), reasons, "{err}");
        for (index, expected) in [
            "GPT-6.3 Astra from .fusor/settings.local.json cannot run because \
             no OpenAI API key was found.",
            "claude-unpriced from .fusor/settings.local.json has no price.",
            "claude-missing from .fusor/settings.json has no price.",
            "GPT-6 Luna from .fusor/settings.json cannot run because no OpenAI API key was found.",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                err.matches(expected).count(),
                usize::from(index < reasons),
                "{err}"
            );
        }
        if reasons == 2 {
            assert!(
                skips[0].ends_with("Using Haiku 5.5 from .fusor/settings.json."),
                "{err}"
            );
            assert!(
                skips[1].ends_with("Using None from .fusor/settings.json."),
                "{err}"
            );
        }
    }
}

#[test]
fn a_skipped_choice_is_said_once_before_a_later_launch_error() {
    let env = Env::git(&[(
        ".fusor/settings.json",
        r#"{"lead":{"model":"claude-unpriced"},"sidekick":{"model":"astra"}}"#,
    )]);
    let out = env
        .fusor()
        .args(["-p", " ", "--trust", "--land", "hold"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    let (before, _) = err
        .split_once("fusor: no prompt")
        .unwrap_or_else(|| panic!("{err}"));
    for reason in [
        "claude-unpriced from .fusor/settings.json has no price.",
        "GPT-6.3 Astra from .fusor/settings.json cannot run because no OpenAI API key was found.",
    ] {
        assert!(before.contains(reason), "{err}");
        assert_eq!(err.matches(reason).count(), 1, "{err}");
    }
    assert!(role_rows(&err).is_empty() && out.stdout.is_empty());
}

#[test]
fn a_solo_sidekick_flag_names_the_flag_in_the_delegation_notice() {
    let env = Env::git(&[(".fusor/settings.json", r#"{"sidekick":{"model":"luna"}}"#)]);
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args([
            "-p",
            PROMPT,
            "--trust",
            "--land",
            "hold",
            "--sidekick-model",
            "none",
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(role_rows(&err)[1], "Sidekick None --sidekick-model");
    assert!(
        err.contains("--sidekick-model none, so the lead works alone."),
        "{err}"
    );
    assert!(!err.contains("sidekick.model is none"), "{err}");
}

#[test]
fn an_unavailable_settings_lead_stops_instead_of_using_the_repository_lead() {
    let env = Env::git(&[
        (".fusor/settings.json", r#"{"lead":{"model":"opus"}}"#),
        ("chosen.json", r#"{"lead":{"model":"astra"}}"#),
    ]);
    env.respond(end_turn("unexpected", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args([
            "-p",
            PROMPT,
            "--trust",
            "--no-delegate",
            "--settings",
            "chosen.json",
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("OPENAI_API_KEY"), "{err}");
    assert!(env.requests().is_empty() && out.stdout.is_empty());
}

#[test]
fn a_local_solo_choice_skips_the_shared_sidekick_and_its_key_check() {
    let env = Env::git(&[
        (".fusor/settings.json", r#"{"sidekick":{"model":"luna"}}"#),
        (
            ".fusor/settings.local.json",
            r#"{"sidekick":{"model":"none"}}"#,
        ),
    ]);
    env.respond(end_turn("hello", usage(10, 0, 0, 5)));
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--trust", "--land", "hold"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        role_rows(&err),
        [
            "Lead Opus 5.5 built-in default Anthropic API key",
            "Sidekick None .fusor/settings.local.json"
        ],
        "{err}"
    );
    assert!(
        !err.contains("--no-delegate") && !err.contains("Luna"),
        "{err}"
    );
}

#[test]
fn the_report_distinguishes_an_unavailable_local_model_from_the_shared_model_used() {
    let env = Env::git(&[
        (
            ".fusor/settings.local.json",
            r#"{"lead":{"model":"astra"}}"#,
        ),
        (".fusor/settings.json", r#"{"model":"sonnet"}"#),
    ]);
    env.write_fusor_settings(json!({"lead":{"model":"haiku"}}));
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    let report = json(&out.stdout);
    assert_eq!(report["model"], "claude-sonnet-5-5", "{report}");
    assert_eq!(
        report["refused_repo_keys"],
        json!([{"file":env.repo_path().join(".fusor/settings.local.json"),"pointer":"/lead/model"}])
    );
    assert_eq!(
        report["folder_cost_settings"],
        json!([{"file":env.repo_path().join(".fusor/settings.json"),"setting":"model","value":"sonnet"}])
    );
}

const PLAN_UNCHECKED: &str = "not checked: depends on your plan's model list";

fn report_with_astra() -> Env {
    // The plan checks below include an active sidekick, which needs a commit.
    let env = Env::git(&[]);
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "lead",
        json!({"model":"astra"}),
    );
    // A custom OpenAI URL would itself block a plan.
    env.write_fusor_settings(json!({"lead":{"model":"opus"}, "providers":{}}));
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    env
}

fn report_sign_in(env: &Env) {
    use std::os::unix::fs::OpenOptionsExt;
    let record = json!({
        "version":1, "issuer":"https://auth.openai.com", "state":"signed_in",
        "account":{"sub":"fake-sub","email":null}, "clients":{"fake-sub":"fake-client"},
        "pending_client":null, "plan_usage":true, "notice_shown":false,
        "tokens":{"access_token":"fake-access", "refresh_token":"fake-refresh",
            "scope":"chatgpt.tokens.use.direct", "expires_at":"2099-01-01T00:00:00Z",
            "earliest_refresh_at":"2099-01-01T00:00:00Z", "refresh_issued_at":"2099-01-01T00:00:00Z"}
    });
    let file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(env.fusor_dir().join("chatgpt-auth.json"))
        .unwrap();
    serde_json::to_writer(file, &record).unwrap();
}

fn model_report(env: &Env, key: bool) -> (Value, String) {
    let run = |json: bool| {
        let mut cmd = env.fusor();
        cmd.args(["config", "report"]);
        if key {
            cmd.env("OPENAI_API_KEY", common::OPENAI_TEST_KEY);
        }
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        for secret in [
            common::OPENAI_TEST_KEY,
            "fake-access",
            "fake-refresh",
            "fake-sub",
        ] {
            assert!(!text.contains(secret));
        }
        text
    };
    (json(run(true).as_bytes()), run(false))
}

#[test]
fn model_report_leaves_the_repository_choice_unchecked_on_a_plan_even_with_a_spare_key() {
    let env = report_with_astra();
    report_sign_in(&env);
    let record = env.fusor_dir().join("chatgpt-auth.json");
    let before = fs::read(&record).unwrap();
    for key in [false, true] {
        let (report, text) = model_report(&env, key);
        assert_eq!(report["model"], "openai:gpt-6.3-astra", "{report:#}");
        assert_eq!(report["model_check"], PLAN_UNCHECKED);
        assert!(report["model_error"].is_null());
        assert_eq!(report["refused_repo_keys"], json!([]));
        assert_eq!(
            report["folder_cost_settings"],
            json!([{
                "setting":"lead.model","value":"astra","file":env.repo_path().join(".fusor/settings.json")
            }])
        );
        assert!(
            text.contains("openai:gpt-6.3-astra") && text.contains(PLAN_UNCHECKED),
            "{text}"
        );
        // The alias table always explains what "opus" would resolve to.
        assert!(
            text.lines()
                .filter(|line| line.contains("claude-opus"))
                .all(|line| line.contains("modelAliases.opus")),
            "{text}"
        );
        assert!(!text.contains("Refused in repo"), "{text}");
        assert_eq!(fs::read(&record).unwrap(), before);
    }
    assert!(env.sessions().is_empty());
}

#[test]
fn model_report_checks_the_selected_key_without_needing_the_plan_list() {
    let env = report_with_astra();
    for signed_in in [false, true] {
        if signed_in {
            report_sign_in(&env);
            env.write_fusor_settings(
                json!({"lead":{"model":"opus"},"providers":{"openai":{"auth":"apiKey"}}}),
            );
        }
        for key in [false, true] {
            let (report, text) = model_report(&env, key);
            let expected = if key {
                "openai:gpt-6.3-astra"
            } else {
                "claude-opus-5-5"
            };
            assert_eq!(report["model"], expected, "{report:#}");
            assert_eq!(
                report["refused_repo_keys"].as_array().unwrap().is_empty(),
                key
            );
            assert!(report["model_check"].is_null() && !text.contains(PLAN_UNCHECKED));
            assert!(text.contains(&format!("Model: {expected}")), "{text}");
        }
    }
}

#[test]
fn model_report_skips_a_locally_blocked_plan_and_an_unpriced_plan_candidate() {
    let env = report_with_astra();
    env.write_fusor_settings(
        json!({"lead":{"model":"opus"},"providers":{"openai":{"auth":"chatgpt"}}}),
    );
    // There is no grant. A spare OpenAI key cannot change the selected access.
    let (report, text) = model_report(&env, true);
    assert_eq!(report["model"], "claude-opus-5-5", "{report:#}");
    assert_eq!(report["refused_repo_keys"][0]["pointer"], "/lead/model");
    assert!(!text.contains(PLAN_UNCHECKED));
    report_sign_in(&env);
    set_in_folder(
        &env,
        ".fusor/settings.local.json",
        "model",
        json!("openai:unpriced"),
    );
    let (report, text) = model_report(&env, false);
    assert_eq!(report["model"], "openai:gpt-6.3-astra");
    assert_eq!(
        report["refused_repo_keys"],
        json!([{
            "pointer":"/model","file":env.repo_path().join(".fusor/settings.local.json")
        }])
    );
    assert_eq!(report["model_check"], PLAN_UNCHECKED);
    assert!(text.contains(PLAN_UNCHECKED));
}

#[test]
fn model_report_does_not_guess_access_when_selection_itself_failed() {
    let env = report_with_astra();
    env.write_fusor_settings(
        json!({"lead":{"model":"opus"},"providers":{"openai":{"auth":"bad"}}}),
    );
    let (report, text) = model_report(&env, true);
    assert!(report["model"].is_null(), "{report:#}");
    assert!(
        report["model_error"]
            .as_str()
            .unwrap()
            .contains("providers.openai.auth")
    );
    assert_eq!(report["refused_repo_keys"], json!([]));
    assert_eq!(report["folder_cost_settings"], json!([]));
    assert!(text.contains("providers.openai.auth") && !text.contains(PLAN_UNCHECKED));
}

#[test]
fn model_report_can_reject_a_bad_plan_model_name_offline_even_when_priced() {
    let env = report_with_astra();
    report_sign_in(&env);
    let id = "openai:bad name";
    set_in_folder(&env, ".fusor/settings.json", "lead", json!({"model":id}));
    fs::write(
        env.fusor_dir().join("prices.json"),
        json!({"models":{id:{"base":{
            "input":"1","output":"1","cache_read":"1","cache_write_5m":"1","cache_write_1h":"1"
        }}}})
        .to_string(),
    )
    .unwrap();
    let (report, text) = model_report(&env, true);
    assert_eq!(report["model"], "claude-opus-5-5", "{report:#}");
    assert_eq!(report["refused_repo_keys"][0]["pointer"], "/lead/model");
    assert!(report.get("model_check").is_none());
    assert!(report["effective"]["lead.model"].get("check").is_none());
    // The configured sidekick can still use the plan.
    assert_eq!(
        report["effective"]["sidekick.model"]["check"],
        PLAN_UNCHECKED
    );
    assert!(
        text.lines()
            .filter(|line| line.contains(PLAN_UNCHECKED))
            .all(|line| line.contains("sidekick.model")),
        "{text}"
    );
}

#[test]
fn a_critic_on_a_plan_is_marked_unchecked_and_a_blocked_plan_is_skipped_with_its_reason() {
    let env = Env::git(&[]);
    let critic = |name: &str| {
        set_in_folder(
            &env,
            ".fusor/settings.json",
            "critic",
            json!({"model":name}),
        );
    };
    critic("astra");
    // A custom OpenAI URL would itself block a plan.
    env.write_fusor_settings(
        json!({"lead":{"model":"opus"},"providers":{"openai":{"auth":"chatgpt"}}}),
    );
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    // There is no grant yet. A spare key never replaces the plan.
    for name in ["astra", "auto"] {
        critic(name);
        let (report, text) = model_report(&env, true);
        let entry = &report["effective"]["critic.model"];
        assert_ne!(entry["value"], "openai:gpt-6.3-astra", "{entry}");
        assert!(entry.get("check").is_none(), "{entry}");
        let skipped = report["skipped_models"].as_array().unwrap();
        assert_eq!(skipped.len(), usize::from(name == "astra"), "{report:#}");
        if let Some(skip) = skipped.first() {
            let reason = skip["reason"].as_str().unwrap();
            assert!(
                reason.starts_with(
                    "GPT-6.3 Astra from .fusor/settings.json cannot run: No ChatGPT sign-in"
                ),
                "{reason}"
            );
            assert!(text.contains(reason), "{text}");
        }
    }
    report_sign_in(&env);
    for name in ["astra", "auto"] {
        critic(name);
        for key in [false, true] {
            let (report, text) = model_report(&env, key);
            let entry = &report["effective"]["critic.model"];
            assert_eq!(entry["value"], "openai:gpt-6.3-astra", "{entry}");
            assert_eq!(entry["source"], ".fusor/settings.json");
            assert_eq!(entry["check"], PLAN_UNCHECKED);
            assert!(
                text.lines()
                    .any(|l| l.contains("critic.model") && l.contains(PLAN_UNCHECKED)),
                "{text}"
            );
        }
    }
    // A fallback from an unlisted lead can change what the critic must differ from.
    set_in_folder(
        &env,
        ".fusor/settings.json",
        "lead",
        json!({"model":"astra"}),
    );
    let (report, _) = model_report(&env, false);
    let entry = &report["effective"]["critic.model"];
    assert_ne!(entry["value"], "openai:gpt-6.3-astra", "{entry}");
    assert_eq!(entry["check"], PLAN_UNCHECKED);
    assert!(env.sessions().is_empty());
}
