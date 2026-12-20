//! The settings a report explains should be the choices a fresh launch makes.
mod common;

use std::fs;

use common::{Env, TEST_KEY, end_turn, usage};
use serde_json::{Value, json};

fn report(env: &Env, args: &[&str]) -> Value {
    let out = env
        .fusor()
        .args(["config", "report", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn trust(env: &Env) {
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
}

#[test]
fn both_config_forms_accept_all_their_flags() {
    let env = Env::git(&[(
        "extra.json",
        r#"{"maxBudgetUsd":9,"autoCompactWindow":120000}"#,
    )]);
    trust(&env);
    for command in [&["config"][..], &["config", "report"]] {
        let output = env
            .fusor()
            .args(command)
            .args([
                "--json",
                "--settings",
                "extra.json",
                "--model",
                "sonnet",
                "--sidekick-model",
                "opus",
                "--effort",
                "high",
                "--level",
                "max",
                "--max-budget-usd",
                "7",
                "--permission-mode",
                "plan",
                "--openai-auth",
                "api-key",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        for (key, value, source) in [
            (
                "lead.model",
                json!("anthropic:claude-sonnet-5-5"),
                "--model",
            ),
            (
                "sidekick.model",
                json!("anthropic:claude-opus-5-5"),
                "--sidekick-model",
            ),
            ("lead.effort", json!("high"), "--effort"),
            ("profile.level", json!("max"), "--level"),
            ("maxBudgetUsd", json!(7), "--max-budget-usd"),
            (
                "permissions.defaultMode",
                json!("plan"),
                "--permission-mode",
            ),
            ("providers.openai.auth", json!("apiKey"), "--openai-auth"),
            ("autoCompactWindow", json!(120000), "--settings"),
        ] {
            assert_eq!(doc["effective"][key]["value"], value, "{key}");
            assert_eq!(doc["effective"][key]["source"], source, "{key}");
        }
        let output = env
            .fusor()
            .args(command)
            .args(["--no-delegate", "--permission-mode", "plan"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.lines()
                .any(|l| l.contains("sidekick.model") && l.contains("--no-delegate")),
            "{text}"
        );
    }
}

#[test]
fn config_distinguishes_live_scouts_from_private_queries_and_edits_without_creating_them() {
    for history in ["none", "unborn", "commit"] {
        let env = if history == "commit" {
            Env::git(&[])
        } else {
            let env = Env::new();
            fs::remove_dir(env.repo_path().join(".git")).unwrap();
            if history == "unborn" {
                env.git_cmd(&["init", "-q", "-b", "main"]);
            }
            env
        };
        let unavailable = |flags: &[&str], why: &str| {
            let doc = report(&env, flags);
            for key in [
                "delegation.scouting",
                "delegation.privateQuery",
                "delegation.edits",
            ] {
                let entry = &doc["effective"][key];
                assert_eq!(entry["value"], "unavailable", "{entry}");
                assert!(entry["note"].as_str().unwrap().contains(why), "{entry}");
            }
        };
        unavailable(&[], "not trusted");
        trust(&env);
        unavailable(&["--no-delegate"], "--no-delegate");
        unavailable(&["--sidekick-model", "none"], "none");
        let doc = report(&env, &[]);
        let choices = &doc["effective"];
        assert_eq!(
            choices["sidekick.model"]["value"],
            "anthropic:claude-haiku-5-5"
        );
        assert_eq!(choices["delegation.scouting"]["value"], "available");
        for key in ["delegation.privateQuery", "delegation.edits"] {
            let status = &choices[key];
            if history == "commit" {
                assert_eq!(status["value"], "available", "{status}");
                assert!(status["note"].as_str().unwrap().contains("pending"));
            } else {
                assert_eq!(status["value"], "unavailable", "{status}");
                assert!(
                    status["note"].as_str().unwrap().contains("Git history"),
                    "{status}"
                );
            }
        }
        if history == "commit" {
            let plan = report(&env, &["--permission-mode", "plan"]);
            let choices = &plan["effective"];
            assert_eq!(choices["delegation.scouting"]["value"], "available");
            assert_eq!(choices["delegation.privateQuery"]["value"], "available");
            assert_eq!(choices["delegation.edits"]["value"], "unavailable");
            assert!(
                choices["delegation.edits"]["note"]
                    .as_str()
                    .unwrap()
                    .contains("plan mode")
            );
        }
        let out = env.fusor().arg("config").output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        for key in [
            "delegation.scouting",
            "delegation.privateQuery",
            "delegation.edits",
            "delegation.landing",
        ] {
            assert!(text.contains(key), "{text}");
        }
        env.write_fusor_settings(json!({"sidekick":{"model":"openai:unpriced"}}));
        let doc = report(&env, &[]);
        assert!(doc["effective"]["sidekick.model"]["error"].is_string());
        assert_eq!(
            doc["effective"]["delegation.scouting"]["value"],
            "unavailable"
        );
        assert!(!env.fusor_dir().join("repos").exists());
        assert!(!env.home.path().join(".local/state/fusor/tasks").exists());
        if let Some(tasks) = &env.tasks {
            assert!(tasks.path().read_dir().unwrap().next().is_none());
        }
        assert!(env.sessions().is_empty());
    }
}

#[test]
fn config_explains_the_short_solo_print_tier_only_when_it_differs_from_chat() {
    let env = Env::new();
    let lead = &report(&env, &[])["effective"]["lead.cacheTtl"];
    assert_eq!(lead["value"], "1h");
    let note = lead["note"].as_str().unwrap();
    assert!(note.contains("solo -p") && note.contains("5m"), "{note}");
    let text = env.fusor().arg("config").output().unwrap();
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .lines()
            .any(|line| line.contains("lead.cacheTtl") && line.contains(note))
    );
    for (pin, tier) in [("short", "5m"), ("long", "1h")] {
        env.write_fusor_settings(json!({"providers":{"anthropic":{"cacheTtl":pin}}}));
        let lead = &report(&env, &[])["effective"]["lead.cacheTtl"];
        assert_eq!(lead["value"], tier);
        assert!(lead.get("note").is_none(), "{lead}");
    }
}

#[test]
fn a_skipped_sidekick_alone_is_reported_without_a_legacy_refusal() {
    let env = Env::git(&[(
        ".fusor/settings.json",
        r#"{"sidekick":{"model":"openai:unpriced"}}"#,
    )]);
    trust(&env);
    let doc = report(&env, &[]);
    assert_eq!(doc["refused_repo_keys"], json!([]));
    assert_eq!(doc["skipped_models"][0]["role"], "sidekick");
    let output = env.fusor().arg("config").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Skipped sidekick"), "{text}");
    assert!(!text.contains("Nothing was skipped"), "{text}");
}

#[test]
fn model_sources_and_requests_agree_with_launch_at_every_precedence_step() {
    let env = Env::git(&[]);
    trust(&env);
    env.respond(end_turn("done", usage(10, 0, 0, 5)));
    let root = env.repo_path();
    let personal = env.fusor_dir().join("settings.json");
    let shared = root.join(".fusor/settings.json");
    let local = root.join(".fusor/settings.local.json");
    let extra = root.join("custom.json");
    fs::create_dir(root.join(".fusor")).unwrap();
    for (file, name, args, id, source) in [
        (None, "", &[][..], "claude-opus-5-5", "built-in default"),
        (
            Some(&personal),
            "haiku",
            &[],
            "claude-haiku-5-5",
            "settings.json",
        ),
        (
            Some(&shared),
            "sonnet",
            &[],
            "claude-sonnet-5-5",
            ".fusor/settings.json",
        ),
        (
            Some(&local),
            "opus",
            &[],
            "claude-opus-5-5",
            ".fusor/settings.local.json",
        ),
        (
            Some(&extra),
            "haiku",
            &["--settings", "custom.json"],
            "claude-haiku-5-5",
            "--settings",
        ),
        (
            None,
            "",
            &["--settings", "custom.json", "--model", "sonnet"],
            "claude-sonnet-5-5",
            "--model",
        ),
    ] {
        if let Some(file) = file {
            let doc = json!({"lead":{"model":name}});
            if *file == personal {
                env.write_fusor_settings(doc);
            } else {
                fs::write(file, doc.to_string()).unwrap();
            }
        }
        let report = report(&env, args);
        assert_eq!(report["model"], id);
        let lead = &report["effective"]["lead.model"];
        assert_eq!(lead["value"], format!("anthropic:{id}"), "{report:#}");
        assert_eq!(lead["file"], json!(file));
        assert!(lead["source"].as_str().unwrap().contains(source), "{lead}");
        assert_eq!(
            report["effective"]["sidekick.model"]["value"],
            "anthropic:claude-haiku-5-5"
        );
        let before = env.requests_for(id).len();
        let out = env
            .fusor()
            .args(["-p", "hello", "--land", "hold"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(env.requests_for(id).len(), before + 1, "{out:?}");
    }
}

#[test]
fn flags_rules_refusals_and_fallback_keep_their_own_sources() {
    let env = Env::git(&[
        (
            ".fusor/settings.json",
            r#"{"lead":{"model":"astra"},"sidekick":{"model":"openai:unpriced"},"profile":{"level":"max"},"permissions":{"deny":["Write"],"defaultMode":"acceptEdits"},"maxBudgetUsd":99}"#,
        ),
        (
            ".fusor/settings.local.json",
            r#"{"pairEffort":"low","permissions":{"deny":["Edit"]}}"#,
        ),
        (
            ".claude/settings.json",
            r#"{"permissions":{"deny":["Write","Read"]}}"#,
        ),
    ]);
    trust(&env);
    env.write_fusor_settings(json!({
        "model":"sonnet", "permissions":{"defaultMode":"plan","deny":["Write"]},
        "maxBudgetUsd":8, "autoCompactWindow":1, "output":{"capChars":1234},
        "providers":{"openrouter":{"zdr":true},"maxWaitMinutes":7}
    }));
    let doc = report(&env, &["--effort", "medium", "--max-budget-usd", "0"]);
    let settings = &doc["effective"];
    let personal = env.fusor_dir().join("settings.json");
    let shared = env.repo_path().join(".fusor/settings.json");
    let local = env.repo_path().join(".fusor/settings.local.json");
    for (key, value, file) in [
        (
            "lead.model",
            json!("anthropic:claude-sonnet-5-5"),
            &personal,
        ),
        ("pairEffort", json!("low"), &local),
        ("profile.level", json!("max"), &shared),
        ("sidekick.effort", json!("low"), &local),
        ("autoCompactWindow", json!(100000), &personal),
        ("permissions.defaultMode", json!("plan"), &personal),
        ("providers.openrouter.zdr", json!(true), &personal),
        ("providers.maxWaitMinutes", json!(7), &personal),
        ("output.capChars", json!(1234), &personal),
    ] {
        assert_eq!(settings[key]["value"], value, "{key} {settings:#}");
        assert_eq!(settings[key]["file"], json!(file), "{key}");
    }
    assert_eq!(settings["lead.effort"]["source"], "--effort");
    assert_eq!(settings["lead.effort"]["value"], "medium");
    assert_eq!(settings["maxBudgetUsd"]["value"], 0);
    assert_eq!(settings["maxBudgetUsd"]["source"], "--max-budget-usd");
    let rules = settings["permissions.deny"].as_array().unwrap();
    assert_eq!(rules.len(), 4);
    for (rule, (value, file)) in rules.iter().zip([
        ("Edit", local),
        ("Write", shared.clone()),
        ("Read", env.repo_path().join(".claude/settings.json")),
        ("Write", personal),
    ]) {
        assert_eq!(rule["value"], value);
        assert_eq!(rule["file"], json!(file));
    }
    assert!(
        doc["refused_repo_keys"]
            .as_array()
            .unwrap()
            .contains(&json!({"file":shared,"pointer":"/maxBudgetUsd"}))
    );
    let skipped = doc["skipped_models"].as_array().unwrap();
    assert_eq!(skipped.len(), 2);
    assert_eq!(skipped[0]["value"], "astra");
    assert_eq!(skipped[0]["using"], settings["lead.model"]);
    assert_eq!(skipped[1]["value"], "openai:unpriced");
    assert_eq!(skipped[1]["using"], settings["sidekick.model"]);
    let refused = doc["refused_repo_keys"].as_array().unwrap();
    assert!(refused.contains(&json!({"file":shared,"pointer":"/lead/model"})));
    assert!(!refused.contains(&json!({"file":shared,"pointer":"/sidekick/model"})));
    let text = env.fusor().arg("config").output().unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    for phrase in [
        "astra",
        "anthropic:claude-sonnet-5-5",
        "openai:unpriced",
        "has no price",
        "permissions.deny",
        "built-in default",
    ] {
        assert!(text.contains(phrase), "{text}");
    }
}

#[test]
fn claude_names_and_diagnostics_never_reveal_unused_values_or_credentials() {
    let env = Env::new();
    env.write_claude_settings(json!({"env":{"NAME":"never-print-env"},"model":"never-print-model","hooks":{"custom":"never-print-hook"}}));
    // The personal lead keeps the Claude model unused. A failed import preview
    // cannot classify that file's keys and is tested separately.
    env.write_fusor_settings(json!({
        "lead":{"model":"sonnet"},
        "providers":{"anthropic":{"baseUrl":"https://user:never-print-password@example.org/v1?key=never-print-query#never-print-fragment","apiKey":"never-print-key"}},
        "permissions":{"deny":[format!("Bash(echo {TEST_KEY})")],"ask":[format!("BadTool({TEST_KEY})")]},
        "attribution":{"pr":TEST_KEY}, "env":{"PUBLIC":"never-print-other"}
    }));
    let folder = env.repo_path().join(".claude/settings.json");
    fs::create_dir_all(folder.parent().unwrap()).unwrap();
    fs::write(
        &folder,
        r#"{"folderOnly":"never-print-folder","permissions":{"allow":["Read"]}}"#,
    )
    .unwrap();
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    for trusted in [false, true] {
        if trusted {
            trust(&env);
        }
        let doc = report(&env, &[]);
        let unused = doc["unused_claude_keys"].as_array().unwrap();
        assert_eq!(unused.len(), if trusted { 2 } else { 1 });
        let keys = &unused
            .iter()
            .find(|r| r["file"] == json!(env.home.path().join(".claude/settings.json")))
            .unwrap()["keys"];
        for key in ["model", "hooks", "env"] {
            assert!(keys.as_array().unwrap().contains(&json!(key)));
        }
        let out = env.fusor().args(["config", "report"]).output().unwrap();
        for text in [String::from_utf8(out.stdout).unwrap(), doc.to_string()] {
            assert!(
                !text.contains(TEST_KEY) && !text.contains("never-print"),
                "{text}"
            );
            assert!(
                text.contains("example.org") && text.contains("redacted"),
                "{text}"
            );
            assert_eq!(text.contains("folderOnly"), trusted);
            assert_eq!(
                text.contains(".claude/settings.json") && text.contains("Read"),
                trusted
            );
        }
        assert_eq!(before, fs::read(&personal).unwrap());
        assert!(!env.fusor_dir().join("settings-import.json").exists());
    }
}

#[test]
fn the_default_aliases_and_active_cache_tiers_are_resolved() {
    let env = Env::new();
    let doc = report(&env, &[]);
    let effective = &doc["effective"];
    for (key, expected) in [
        ("modelAliases.opus", json!("claude-opus-5-5")),
        ("lead.cacheTtl", json!("1h")),
        ("profile.level", json!("standard")),
        ("autoCompactEnabled", json!(true)),
        ("output.capChars", json!(30000)),
        ("providers.maxWaitMinutes", json!(60)),
        ("launchBanner", json!("animated")),
    ] {
        assert_eq!(effective[key]["value"], expected, "{key}");
        assert_eq!(effective[key]["source"], "built-in default");
    }
}

#[test]
fn an_unavailable_personal_fallback_is_not_described_as_running() {
    let env = Env::git(&[(
        ".fusor/settings.json",
        r#"{"model":"astra","pairEffort":"high"}"#,
    )]);
    env.write_fusor_settings(json!({"model":"anthropic:unpriced"}));
    trust(&env);
    let doc = report(&env, &["--no-delegate", "--effort", "low"]);
    assert_eq!(doc["model"], "unpriced");
    assert_eq!(
        doc["effective"]["lead.model"]["value"],
        "anthropic:unpriced"
    );
    assert!(
        doc["effective"]["lead.model"]["error"]
            .as_str()
            .unwrap()
            .contains("price")
    );
    assert_eq!(
        doc["effective"]["sidekick.model"]["source"],
        "--no-delegate"
    );
    assert_eq!(doc["folder_cost_settings"], json!([]));
    assert!(doc["skipped_models"][0]["using"].is_null());
}

#[test]
fn either_report_redacts_credentials_before_escaping_a_rejected_rule() {
    let env = Env::new();
    let secret = "private-\\key\"with-escapes";
    env.write_fusor_settings(json!({"permissions":{"allow":[format!("Bad Tool({secret})")]}}));
    for args in [&["config"][..], &["config", "--json"]] {
        let out = env
            .fusor()
            .args(args)
            .env("MY_TOKEN", secret)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains("redacted") && !text.contains("with-escapes"),
            "{text}"
        );
    }
}

#[test]
fn a_settings_argument_cannot_import_files_from_an_untrusted_checkout() {
    let env = Env::new();
    let file = env.repo_path().join("custom.json");
    fs::write(&file, r#"{"profile":{"level":"max"}}"#).unwrap();
    let link = env.home.path().join("linked.json");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    for arg in ["custom.json", link.to_str().unwrap()] {
        let doc = report(&env, &["--settings", arg]);
        assert_eq!(doc["effective"]["profile.level"]["value"], "standard");
        assert!(
            doc["file_errors"][0]["error"]
                .as_str()
                .unwrap()
                .contains("trust")
        );
    }
}

#[test]
fn landing_note_explains_automatic_chat_landings_and_unattended_holds() {
    let env = Env::git(&[]);
    trust(&env);
    let doc = report(&env, &[]);
    let note = doc["effective"]["delegation.landing"]["note"]
        .as_str()
        .unwrap();
    assert!(
        note.contains("automatically") && note.contains("unflagged") && note.contains("held"),
        "{note}"
    );
    assert!(note.contains("-p holds unless --land in-place"), "{note}");
}
