//! Config and init preview the settings a print launch would carry across.
//! Only a launch may write to the person's settings or retire a pending import.
mod common;

use std::fs;

use common::{Env, body, end_turn, usage};
use serde_json::{Value, json};

const STATE: &str = "settings-import.json";
const SONNET: &str = "anthropic:claude-sonnet-5-5";

fn run(env: &Env, args: &[&str]) -> String {
    let out = env.fusor().args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn config(env: &Env, flags: &[&str]) -> Value {
    let mut args = vec!["config", "report", "--json"];
    args.extend_from_slice(flags);
    serde_json::from_str(&run(env, &args)).unwrap()
}

fn launch(env: &Env) -> Value {
    run(env, &["-p", "hello", "--no-delegate"]);
    body(env.requests().last().unwrap())
}

fn upgrade() -> Env {
    let env = Env::git(&[]);
    run(&env, &["trust"]);
    env.respond(end_turn("done", usage(10, 0, 0, 5)));
    launch(&env);
    fs::remove_file(env.fusor_dir().join(STATE)).unwrap();
    env.write_claude_settings(json!({
        "model":"sonnet", "effortLevel":"high", "maxBudgetUsd":4,
        "autoCompactEnabled":false, "autoCompactWindow":180000
    }));
    env
}

fn init(env: &Env) -> Value {
    run(env, &["init", "--yes"]);
    serde_json::from_slice(&fs::read(env.repo_path().join(".fusor/settings.json")).unwrap())
        .unwrap()
}

#[test]
fn an_unused_rejected_alias_is_explained_by_both_reports_and_init() {
    let env = Env::git(&[]);
    run(&env, &["trust"]);
    let rejected = "never-print sonnet";
    env.write_claude_settings(json!({"env":{"ANTHROPIC_DEFAULT_SONNET_MODEL":rejected}}));
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    let text = run(&env, &["config"]);
    let doc = config(&env, &[]);
    let out = env.fusor().args(["init", "--yes"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let preview = String::from_utf8(out.stderr).unwrap();
    let warning = "skipped env.ANTHROPIC_DEFAULT_SONNET_MODEL in ~/.claude/settings.json because it contains whitespace or control characters.";
    for report in [&text, &doc.to_string(), &preview] {
        assert!(!report.contains(rejected));
        assert!(report.contains(warning), "{report}");
    }
    assert!(!text.contains("Nothing was skipped."));
    assert_eq!(doc["model"], "claude-opus-5-5");
    assert!(doc["import_error"].is_null());
    assert_eq!(doc["unused_claude_keys"], json!([]));
    assert_eq!(fs::read(personal).unwrap(), before);
    assert!(!env.fusor_dir().join(STATE).exists());
}

#[test]
fn a_rejected_fusor_override_does_not_hide_an_unused_claude_key() {
    let env = Env::new();
    env.write_fusor_settings(json!({"env":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"never-print value"}}));
    env.write_claude_settings(json!({"env":{"OTHER":"never-print-other"}}));
    let report = config(&env, &[]);
    let messages = report["import_warnings"].to_string();
    assert!(
        messages.contains("env.ANTHROPIC_DEFAULT_HAIKU_MODEL in ~/.fusor/settings.json"),
        "{report}"
    );
    assert!(!report.to_string().contains("never-print"));
    assert_eq!(report["unused_claude_keys"][0]["keys"], json!(["env"]));
}

#[test]
fn an_import_notice_explains_why_the_lead_stays_dynamic() {
    for model in ["default", "opusplan"] {
        let env = Env::git(&[]);
        run(&env, &["trust"]);
        env.write_claude_settings(json!({"model":model}));
        let doc = config(&env, &[]);
        let text = run(&env, &["config", "report"]);
        let out = env.fusor().args(["init", "--yes"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let preview = String::from_utf8(out.stderr).unwrap();
        for output in [doc["import_notices"].to_string(), text, preview] {
            assert!(
                output.contains("~/.claude/settings.json (model)")
                    && output.contains("default pairing"),
                "{output}"
            );
            assert!(!output.contains("Nothing was skipped."));
        }
        assert_eq!(doc["unused_claude_keys"], json!([]));
        assert_eq!(doc["model"], "claude-opus-5-5");
        assert!(!env.fusor_dir().join(STATE).exists());
    }
}

#[test]
fn unreadable_upgrade_records_reach_the_preview_without_their_contents() {
    for name in ["meta.json", "journal.jsonl"] {
        let env = upgrade();
        let session = env.sessions().pop().unwrap();
        let id = session.file_name().unwrap().to_str().unwrap();
        fs::write(
            session.join(name),
            b"{\"private\":\"never-print-record\"}\n",
        )
        .unwrap();
        let doc = config(&env, &[]);
        let text = run(&env, &["config"]);
        let out = env.fusor().args(["init", "--yes"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        for output in [
            doc["import_warnings"].to_string(),
            text,
            String::from_utf8(out.stderr).unwrap(),
        ] {
            assert!(
                output.contains(name)
                    && output.contains(id)
                    && output.contains("could not be read"),
                "{output}"
            );
            assert!(
                !output.contains("never-print-record") && !output.contains("Nothing was skipped.")
            );
        }
        assert!(!env.fusor_dir().join(STATE).exists());
    }
}

#[test]
fn later_import_failures_keep_earlier_warnings_and_hide_rejected_values() {
    for failure in ["budget", "alias", "saved alias"] {
        let env = Env::git(&[]);
        run(&env, &["trust"]);
        let mut claude = json!({"env":{
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": common::TEST_KEY,
            "ANTHROPIC_DEFAULT_SONNET_MODEL":"never-print bad alias"
        }});
        match failure {
            "budget" => {
                claude["model"] = json!("default");
                claude["maxBudgetUsd"] = json!("never-print-budget");
            }
            "alias" => claude["model"] = json!("sonnet"),
            _ => env.write_fusor_settings(json!({"lead":{"model":"sonnet"}})),
        }
        env.write_claude_settings(claude);
        let doc = config(&env, &[]);
        let text = run(&env, &["config"]);
        let out = env.fusor().args(["init", "--yes"]).output().unwrap();
        assert!(!out.status.success());
        assert!(doc["import_error"].is_string());
        assert!(
            doc["import_warnings"]
                .to_string()
                .contains("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
            "{doc}"
        );
        for output in [
            text,
            doc.to_string(),
            String::from_utf8(out.stderr).unwrap(),
        ] {
            for needle in [
                "env.ANTHROPIC_DEFAULT_HAIKU_MODEL",
                "looks like a secret",
                "env.ANTHROPIC_DEFAULT_SONNET_MODEL",
                "whitespace",
                "~/.claude/settings.json",
            ] {
                assert!(output.contains(needle), "{needle}: {output}");
            }
            if failure == "budget" {
                assert!(
                    output.contains("default pairing") && output.contains("invalid maxBudgetUsd"),
                    "{output}"
                );
            }
            assert!(
                !output.contains("never-print") && !output.contains(common::TEST_KEY),
                "{output}"
            );
        }
        assert!(!env.fusor_dir().join(STATE).exists());
        assert!(!env.repo_path().join(".fusor/settings.json").exists());
    }
}

#[test]
fn a_report_still_explains_an_override_already_warned_about_at_launch() {
    let env = Env::git(&[]);
    run(&env, &["trust"]);
    env.write_claude_settings(json!({"env":{"ANTHROPIC_DEFAULT_SONNET_MODEL":"never-print this"}}));
    env.respond(end_turn("done", usage(10, 0, 0, 5)));
    launch(&env);
    let state = env.fusor_dir().join(STATE);
    let before = fs::read(&state).unwrap();
    let report = config(&env, &[]);
    assert!(
        report["import_warnings"]
            .to_string()
            .contains("env.ANTHROPIC_DEFAULT_SONNET_MODEL")
    );
    assert!(!report.to_string().contains("never-print"));
    assert_eq!(fs::read(state).unwrap(), before);
}

#[test]
fn a_failed_import_preview_explains_the_problem_without_classifying_claude_keys() {
    for (failure, reason) in [
        ("store", "session store schema 999 is newer"),
        ("state", "settings-import.json is corrupt"),
        ("secret model", "model setting contains a secret"),
        ("budget", "invalid maxBudgetUsd"),
        ("model", "invalid model setting"),
        ("alias", "contains whitespace"),
    ] {
        let env = Env::new();
        let home = env.fusor_dir();
        let mut claude = json!({"model":"sonnet", "hooks":{"example":"never-print-hook"}});
        match failure {
            "store" => {
                fs::create_dir(home.join("sessions")).unwrap();
                fs::write(home.join("store.json"), r#"{"schema":999}"#).unwrap();
            }
            "state" => fs::write(home.join(STATE), "{never-print-state").unwrap(),
            "budget" => claude["maxBudgetUsd"] = json!("never-print-budget"),
            "secret model" => claude["model"] = json!(format!("claude-{}", common::TEST_KEY)),
            "model" => claude["model"] = json!("never-print-model"),
            "alias" => {
                claude["env"] = json!({"ANTHROPIC_DEFAULT_SONNET_MODEL":"never-print alias"})
            }
            _ => unreachable!(),
        }
        env.write_claude_settings(claude);
        let before = fs::read(home.join("settings.json")).unwrap();
        let state = fs::read(home.join(STATE)).ok();
        let doc = config(&env, &[]);
        let text = run(&env, &["config"]);
        assert!(
            doc["import_error"]
                .as_str()
                .is_some_and(|s| s.contains(reason)),
            "{failure} {doc:#}"
        );
        assert!(text.contains(reason), "{failure} {text}");
        if matches!(failure, "budget" | "secret model" | "alias" | "model") {
            for output in [&text, &doc["import_error"].to_string()] {
                assert!(
                    output.contains("~/.claude/settings.json"),
                    "{failure} {output}"
                );
                assert!(!output.contains(common::TEST_KEY));
            }
        }
        assert!(doc["model"].is_null());
        assert_eq!(doc["unused_claude_keys"], json!([]));
        assert!(!text.contains("Claude keys present but not used"));
        assert!(!text.contains("never-print") && !doc.to_string().contains("never-print"));
        assert_eq!(fs::read(home.join(STATE)).ok(), state);
        assert_eq!(fs::read(home.join("settings.json")).unwrap(), before);
    }
}

#[test]
fn an_unreadable_fusor_directory_still_produces_both_reports() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let home = env.fusor_dir();
    env.write_fusor_settings(json!({"lead":{"model":"sonnet"}}));
    // With search permission alone, a file at a known path is still readable.
    for mode in [0o000, 0o100] {
        fs::set_permissions(&home, fs::Permissions::from_mode(mode)).unwrap();
        let can_open = fs::File::open(&home).is_ok();
        let json = env
            .fusor()
            .args(["config", "report", "--json"])
            .output()
            .unwrap();
        let text = env.fusor().arg("config").output().unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        if can_open {
            // Root can open a mode-000 directory.
            continue;
        }
        assert!(
            json.status.success() && text.status.success(),
            "{json:?} {text:?}"
        );
        let doc: Value = serde_json::from_slice(&json.stdout).unwrap();
        assert!(
            doc["file_errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["file"] == json!(home)
                    && entry["error"]
                        .as_str()
                        .unwrap()
                        .contains("Permission denied")),
            "{doc:#}"
        );
        assert!(
            String::from_utf8(text.stdout)
                .unwrap()
                .contains("Permission denied")
        );
        if mode == 0o100 {
            assert_eq!(doc["effective"]["lead.model"]["value"], SONNET);
        }
    }
}

#[test]
fn config_predicts_the_upgrade_and_then_names_the_saved_file() {
    let env = upgrade();
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    let claude = env.home.path().join(".claude/settings.json");
    let original = fs::read(&claude).unwrap();
    let state = env.fusor_dir().join(STATE);
    let fields = [
        ("lead.model", json!(SONNET), "model"),
        ("lead.effort", json!("high"), "effortLevel"),
        ("effortLevel", json!("high"), "effortLevel"),
        ("maxBudgetUsd", json!(4), "maxBudgetUsd"),
        ("autoCompactEnabled", json!(false), "autoCompactEnabled"),
        ("autoCompactWindow", json!(180000), "autoCompactWindow"),
    ];
    let text = run(&env, &["config"]);
    let doc = config(&env, &[]);
    assert_eq!(doc["model"], "claude-sonnet-5-5", "{doc:#}");
    for (key, value, old) in &fields {
        let entry = &doc["effective"][key];
        let source = format!("pending import from ~/.claude/settings.json ({old})");
        assert_eq!(entry["value"], *value, "{key}");
        assert_eq!(entry["file"], json!(claude));
        assert_eq!(entry["source"], source);
        assert!(
            text.lines()
                .any(|l| l.trim_start().starts_with(key) && l.contains(&source)),
            "{text}"
        );
    }
    assert_eq!(doc["unused_claude_keys"], json!([]));
    assert!(!text.contains("Claude keys present but not used"));
    assert_eq!(fs::read(&personal).unwrap(), before);
    assert!(!state.exists());
    assert_eq!(env.requests().len(), 1);

    let request = launch(&env);
    assert_eq!(request["model"], "claude-sonnet-5-5");
    assert_eq!(request["output_config"]["effort"], "high");
    let saved = fs::read(&personal).unwrap();
    let retired = fs::read(&state).unwrap();
    let report = config(&env, &[]);
    for (key, value, _) in fields {
        assert_eq!(report["effective"][key]["value"], value, "{key}");
        assert_eq!(report["effective"][key]["file"], json!(personal));
    }
    assert!(!run(&env, &["config"]).contains("pending import"));
    assert_eq!(
        report["unused_claude_keys"][0]["keys"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(init(&env)["lead"]["model"], SONNET);
    assert_eq!(fs::read(&personal).unwrap(), saved);
    assert_eq!(fs::read(state).unwrap(), retired);
    assert_eq!(fs::read(claude).unwrap(), original);
}

#[test]
fn init_uses_the_pending_lead_and_keeps_lead_only_effort_private() {
    let env = upgrade();
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    let doc = init(&env);
    assert_eq!(doc["lead"]["model"], SONNET);
    assert_eq!(doc["sidekick"]["model"], "anthropic:claude-haiku-5-5");
    for private in [
        "pairEffort",
        "effortLevel",
        "maxBudgetUsd",
        "autoCompactEnabled",
        "autoCompactWindow",
    ] {
        assert!(doc.get(private).is_none(), "{doc}");
    }
    assert_eq!(fs::read(personal).unwrap(), before);
    assert!(!env.fusor_dir().join(STATE).exists());
    assert_eq!(launch(&env)["model"], "claude-sonnet-5-5");
}

#[test]
fn an_old_trusted_folder_wins_without_migrating_the_store() {
    let env = upgrade();
    let root = env.repo_path();
    fs::create_dir(root.join(".claude")).unwrap();
    let file = root.join(".claude/settings.local.json");
    fs::write(
        &file,
        r#"{"model":"haiku","effortLevel":"low","hooks":{"inert":"secret-value"}}"#,
    )
    .unwrap();
    let schema = env.fusor_dir().join("store.json");
    let old_schema = r#"{"schema":3}"#;
    fs::write(&schema, old_schema).unwrap();
    let report = config(&env, &[]);
    assert_eq!(report["model"], "claude-haiku-5-5");
    assert_eq!(report["effective"]["lead.model"]["file"], json!(file));
    assert_eq!(report["effective"]["lead.effort"]["value"], "low");
    assert_eq!(
        report["unused_claude_keys"],
        json!([{"file":file,"keys":["hooks"]}])
    );
    assert_eq!(init(&env)["lead"]["model"], "anthropic:claude-haiku-5-5");
    assert_eq!(fs::read_to_string(schema).unwrap(), old_schema);
    assert!(!env.fusor_dir().join(STATE).exists());
}

#[test]
fn a_flag_masks_only_its_own_pending_import() {
    let env = upgrade();
    let custom = env.repo_path().join("team.json");
    fs::write(custom, r#"{"maxBudgetUsd":11}"#).unwrap();
    let report = config(&env, &["--model", "opus", "--settings", "team.json"]);
    let effective = &report["effective"];
    assert_eq!(effective["lead.model"]["source"], "--model");
    assert_eq!(effective["maxBudgetUsd"]["value"], 11);
    assert_eq!(effective["lead.effort"]["value"], "high");
    assert!(!env.fusor_dir().join(STATE).exists());
    assert_eq!(config(&env, &[])["model"], "claude-sonnet-5-5");
}

#[test]
fn a_blocked_pending_alias_cannot_silently_share_the_builtin_model() {
    let env = Env::git(&[]);
    run(&env, &["trust"]);
    env.write_fusor_settings(json!({"lead":{"model":"opus"}}));
    env.write_claude_settings(json!({"env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":common::TEST_KEY}}));
    let report = config(&env, &[]);
    let out = env.fusor().args(["init", "--yes"]).output().unwrap();
    assert!(report["model"].is_null(), "{report}");
    assert!(report["model_error"].is_string());
    assert!(
        report["import_error"]
            .as_str()
            .unwrap()
            .contains("[redacted]")
    );
    assert_eq!(report["unused_claude_keys"], json!([]));
    assert!(!report.to_string().contains(common::TEST_KEY));
    assert!(!out.status.success());
    assert!(
        !String::from_utf8(out.stderr)
            .unwrap()
            .contains(common::TEST_KEY)
    );
    assert!(!env.repo_path().join(".fusor/settings.json").exists());
    assert!(!env.fusor_dir().join(STATE).exists());
}

#[test]
fn a_trial_merge_cannot_reintroduce_an_untrusted_flag_file() {
    let env = Env::git(&[(
        "from-checkout.json",
        r#"{"lead":{"model":"haiku"},"profile":{"level":"max"}}"#,
    )]);
    env.write_claude_settings(json!({"model":"sonnet"}));
    let report = config(&env, &["--settings", "from-checkout.json"]);
    assert_eq!(report["model"], "claude-sonnet-5-5");
    assert_eq!(report["effective"]["profile.level"]["value"], "standard");
    assert_eq!(report["trusted"], false);
    assert!(
        report["file_errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("untrusted")
    );
}

#[test]
fn mapped_names_include_aliases_and_attribution_but_no_other_environment_values() {
    let env = upgrade();
    env.write_claude_settings(json!({
        "model":"opus", "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-sonnet-5-5","OTHER":"never-show"},
        "includeCoAuthoredBy":false, "attribution":{"pr":""}, "hooks":{"start":"never-show"}
    }));
    let report = config(&env, &[]);
    let text = run(&env, &["config"]);
    for (target, key) in [
        ("modelAliases.opus", "env.ANTHROPIC_DEFAULT_OPUS_MODEL"),
        ("attribution.commit", "includeCoAuthoredBy"),
        ("attribution.pr", "attribution.pr"),
    ] {
        let source = format!("pending import from ~/.claude/settings.json ({key})");
        assert_eq!(report["effective"][target]["source"], source);
        assert!(text.contains(&source), "{text}");
    }
    assert_eq!(report["model"], "claude-sonnet-5-5");
    assert_eq!(report["unused_claude_keys"][0]["keys"], json!(["hooks"]));
    assert!(!text.contains("never-show") && !report.to_string().contains("never-show"));
    assert!(!env.fusor_dir().join(STATE).exists());
}

#[test]
fn sidekick_alias_refusal_keeps_the_reported_lead_and_is_said_once() {
    for committed in [false, true] {
        let env = if committed {
            Env::git(&[])
        } else {
            let env = Env::new();
            fs::remove_dir(env.repo_path().join(".git")).unwrap();
            env
        };
        run(&env, &["trust"]);
        env.write_claude_settings(json!({"env":{"ANTHROPIC_DEFAULT_FABLE_MODEL":"my fable"}}));
        let flags = ["--model", "sonnet", "--sidekick-model", "fable"];
        let report = config(&env, &flags);
        env.respond(end_turn("done", usage(10, 0, 0, 5)));
        let out = env
            .fusor()
            .args(["-p", "hello"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(if committed { 2 } else { 0 }),
            "{out:?}"
        );
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            err.matches("skipped env.ANTHROPIC_DEFAULT_FABLE_MODEL")
                .count(),
            1,
            "{err}"
        );
        if !committed {
            assert!(err.contains("the lead works alone"), "{err}");
            assert_eq!(body(&env.requests()[0])["model"], "claude-sonnet-5-5");
        }
        assert_eq!(report["model"], "claude-sonnet-5-5", "{report}");
        assert!(report["model_error"].is_null());
        let rows = &report["effective"];
        assert_eq!(rows["lead.model"]["value"], SONNET);
        assert_eq!(rows["lead.model"]["source"], "--model");
        assert!(rows["sidekick.model"]["value"].is_null());
        assert!(
            rows["sidekick.model"]["error"]
                .as_str()
                .unwrap()
                .contains("alias fable")
        );
        assert_eq!(rows["delegation.scouting"]["value"], "unavailable");
        assert!(!report.to_string().contains("my fable"));
        let command = env.fusor().arg("config").args(flags).output().unwrap();
        let text = String::from_utf8(command.stdout).unwrap();
        assert!(text.contains(SONNET), "{text}");
        assert_eq!(
            text.matches("skipped env.ANTHROPIC_DEFAULT_FABLE_MODEL")
                .count(),
            1,
            "{text}"
        );
    }
}
