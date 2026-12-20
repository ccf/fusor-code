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
