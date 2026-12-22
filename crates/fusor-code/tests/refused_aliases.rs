//! A refused Claude override must not silently select the built-in model.
mod common;

use std::fs;
use std::process::Output;

use common::{Env, TEST_KEY, body, end_turn, usage};
use serde_json::json;

const FABLE: &str = "ANTHROPIC_DEFAULT_FABLE_MODEL";
const OPUS: &str = "ANTHROPIC_DEFAULT_OPUS_MODEL";
const SOLO: &[&str] = &["--no-delegate"];

fn fixture(key: &str, value: &str) -> Env {
    let env = Env::git(&[]);
    env.respond(end_turn("ok", usage(10, 0, 0, 5)));
    env.write_claude_settings(json!({"model":"sonnet","env":{key:value}}));
    env
}

fn launch(env: &Env, flags: &[&str]) -> Output {
    env.fusor()
        .args(["-p", "hello", "--trust"])
        .args(flags)
        .output()
        .unwrap()
}

fn succeeds(env: &Env, flags: &[&str], model: &str) -> String {
    let out = launch(env, flags);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(body(env.requests().last().unwrap())["model"], model);
    String::from_utf8(out.stderr).unwrap()
}

fn refuses_each_time(env: &Env, flags: &[&str], key: &str, value: &str) {
    let count = env.requests().len();
    for _ in 0..2 {
        let out = launch(env, flags);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert_eq!(env.requests().len(), count);
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.contains(key) && err.contains("~/.claude/settings.json"),
            "{err}"
        );
        if value == TEST_KEY {
            assert!(err.contains("secret") && !err.contains(TEST_KEY), "{err}");
        } else {
            assert!(err.contains(value), "{err}");
        }
    }
}

#[test]
fn an_alias_flag_cannot_lose_its_refused_override_on_first_or_later_launch() {
    let env = fixture(FABLE, "my fable");
    let flags = &["--no-delegate", "--model", "fable"];
    refuses_each_time(&env, flags, FABLE, "my fable");
    let warning = succeeds(&env, SOLO, "claude-sonnet-5-5");
    assert!(warning.contains(FABLE), "{warning}");
    refuses_each_time(&env, flags, FABLE, "my fable");
}

#[test]
fn a_saved_alias_is_checked_even_after_the_unused_warning_has_been_seen() {
    let env = fixture(FABLE, "my fable");
    succeeds(&env, SOLO, "claude-sonnet-5-5");
    env.write_fusor_settings(json!({"lead":{"model":"fable"}}));
    refuses_each_time(&env, SOLO, FABLE, "my fable");
    // Overriding the saved choice with a literal ID does not consult its alias.
    succeeds(
        &env,
        &["--no-delegate", "--model", "anthropic:claude-fable-5-2"],
        "claude-fable-5-2",
    );
}

#[test]
fn only_an_active_sidekick_depends_on_its_alias() {
    let env = fixture(FABLE, "my fable");
    env.write_fusor_settings(json!({"sidekick":{"model":"fable"}}));
    succeeds(&env, SOLO, "claude-sonnet-5-5");
    env.respond(end_turn("ok", usage(10, 0, 0, 5)));
    let warning = succeeds(&env, &["--land", "hold"], "claude-sonnet-5-5");
    assert!(warning.contains("the lead works alone") && warning.contains("cannot use alias fable"));
    assert_eq!(warning.matches(FABLE).count(), 1);
    env.write_fusor_settings(json!({"lead":{"model":"sonnet"}}));
    refuses_each_time(
        &env,
        &["--land", "hold", "--sidekick-model", "fable"],
        FABLE,
        "my fable",
    );
}

#[test]
fn best_uses_the_opus_override_and_never_discloses_a_secret() {
    let env = fixture(OPUS, TEST_KEY);
    let warning = succeeds(&env, SOLO, "claude-sonnet-5-5");
    assert!(!warning.contains(TEST_KEY));
    refuses_each_time(
        &env,
        &["--no-delegate", "--model", "anthropic:best[1m]"],
        OPUS,
        TEST_KEY,
    );
    let state = fs::read_to_string(env.fusor_dir().join("settings-import.json")).unwrap();
    assert!(!state.contains(TEST_KEY));
}

#[test]
fn changing_an_unused_bad_alias_reports_the_new_value_once() {
    let env = fixture(FABLE, "my fable");
    for value in ["my fable", "other fable"] {
        env.write_claude_settings(json!({"model":"sonnet", "env":{FABLE:value}}));
        for expected in [1, 0] {
            let err = succeeds(&env, SOLO, "claude-sonnet-5-5");
            assert_eq!(err.matches(FABLE).count(), expected, "{err}");
            assert!(!err.contains(value), "{err}");
        }
    }
}

#[test]
fn a_lower_environment_error_cannot_hide_the_refused_override() {
    let env = fixture(FABLE, "my fable");
    let out = env
        .fusor()
        .env(FABLE, "opus")
        .args([
            "-p",
            "hello",
            "--trust",
            "--no-delegate",
            "--model",
            "fable",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("my fable") && err.contains("~/.claude/settings.json"),
        "{err}"
    );
    assert!(env.requests().is_empty());
}

#[test]
fn rejected_alias_is_checked_only_for_the_winning_repository_choice() {
    let env = fixture(FABLE, "my fable");
    env.write_fusor_settings(json!({"lead":{"model":"fable"}}));
    let shared = env.repo_path().join(".fusor/settings.json");
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::write(&shared, r#"{"lead":{"model":"sonnet"}}"#).unwrap();
    succeeds(&env, SOLO, "claude-sonnet-5-5");
    fs::write(&shared, r#"{"lead":{"model":"claude-unpriced-9-9"}}"#).unwrap();
    refuses_each_time(&env, SOLO, FABLE, "my fable");
    env.write_fusor_settings(json!({"lead":{"model":"sonnet"}}));
    fs::write(&shared, r#"{"lead":{"model":"fable"}}"#).unwrap();
    refuses_each_time(&env, SOLO, FABLE, "my fable");
}

#[test]
fn an_explicit_literal_with_brackets_does_not_look_up_the_alias() {
    let env = fixture(FABLE, "my fable");
    let out = launch(
        &env,
        &["--no-delegate", "--model", "anthropic:fable[custom]"],
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        err.contains("no price for model `anthropic:fable[custom]`"),
        "{err}"
    );
    assert!(!err.contains("my fable"), "{err}");
}

#[test]
fn the_report_refuses_a_critic_alias_for_the_same_reason_as_launch() {
    let env = fixture(FABLE, "my fable");
    let flags = &["--no-delegate", "--critic-model", "fable"];
    let out = env
        .fusor()
        .args(["config", "--json"])
        .args(flags)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["effective"]["lead.model"]["value"],
        "anthropic:claude-sonnet-5-5"
    );
    let entry = &doc["effective"]["critic.model"];
    assert!(entry["value"].is_null(), "{entry}");
    let error = entry["error"].as_str().unwrap();
    assert!(error.contains(FABLE), "{entry}");
    let out = launch(&env, flags);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    // Only the report withholds the rejected value.
    assert!(!error.contains("my fable"), "{entry}");
    let (alias, _) = error.split_once(" (").unwrap();
    let (_, reason) = error.split_once(" Fusor skipped").unwrap();
    assert!(
        err.contains(alias) && err.contains(reason),
        "{error}: {err}"
    );
}
