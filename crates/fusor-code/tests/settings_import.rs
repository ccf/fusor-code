//! One-time imports through the real print-mode launch, using local providers.
mod common;

use std::fs;
use std::process::Output;

use common::{Env, TEST_KEY, body, end_turn, usage};
use serde_json::{Value, json};

const STATE: &str = "settings-import.json";

fn home() -> Env {
    let env = Env::new();
    env.respond(end_turn("ok", usage(10, 0, 0, 5)));
    env
}

fn read(env: &Env, file: &str) -> Value {
    serde_json::from_slice(&fs::read(env.fusor_dir().join(file)).unwrap()).unwrap()
}

fn launch(env: &Env) -> Output {
    env.fusor()
        .args(["-p", "hello", "--trust", "--no-delegate"])
        .output()
        .unwrap()
}

fn success(env: &Env) -> String {
    let out = launch(env);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ok\n");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn invalid_personal_values_do_not_mask_valid_claude_choices() {
    for invalid in [
        json!({"model":5}),
        json!({"lead":{"model":false}}),
        json!({"effortLevel":"bogus"}),
        json!({"pairEffort":42}),
    ] {
        let env = home();
        env.write_fusor_settings(invalid.clone());
        env.write_claude_settings(json!({"model":"sonnet","effortLevel":"low"}));
        for _ in 0..2 {
            success(&env);
            let request = body(env.requests().last().unwrap());
            assert_eq!(request["model"], "claude-sonnet-5-5", "{invalid}");
            assert_eq!(request["output_config"]["effort"], "low", "{invalid}");
            let saved = read(&env, "settings.json");
            assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
            assert_eq!(saved["effortLevel"], "low");
        }
    }
}

#[test]
fn a_corrupt_state_file_explains_recovery_and_never_starts_a_request() {
    let env = home();
    let file = env.fusor_dir().join(STATE);
    fs::write(&file, "{").unwrap();
    let out = launch(&env);
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        err.contains(STATE) && err.to_lowercase().contains("delete") && err.contains("Claude"),
        "{err}"
    );
    assert_eq!(fs::read(file).unwrap(), b"{");
    assert!(env.requests().is_empty());
}

#[test]
fn a_future_import_state_version_is_refused_like_corrupt_state() {
    let env = home();
    success(&env);
    let mut value = read(&env, STATE);
    assert_eq!(value["version"], 1);
    value["version"] = json!(999);
    fs::write(env.fusor_dir().join(STATE), value.to_string()).unwrap();
    let out = launch(&env);
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        err.contains(STATE)
            && err.contains("999")
            && err.to_lowercase().contains("delete")
            && err.contains("Claude"),
        "{err}"
    );
    assert_eq!(env.requests().len(), 1);
    assert_eq!(read(&env, STATE), value);
}

#[test]
fn special_claude_models_leave_the_pairing_dynamic_and_are_not_reconsidered() {
    for name in ["default", "opusplan"] {
        let env = home();
        env.write_claude_settings(json!({"model":name}));
        let first = success(&env);
        assert!(
            first.lines().any(|l| l.contains(name)
                && l.contains("default pairing")
                && l.contains("~/.claude/settings.json")),
            "{first}"
        );
        assert!(read(&env, "settings.json").get("lead").is_none());
        env.write_claude_settings(json!({"model":"sonnet"}));
        let next = success(&env);
        assert!(!next.contains("~/.claude/settings.json"), "{next}");
        assert_eq!(
            body(env.requests().last().unwrap())["model"],
            "claude-opus-5-5"
        );
        assert!(read(&env, "settings.json").get("lead").is_none());
    }
}

#[test]
fn refused_alias_never_pins_a_different_model_and_can_be_repaired() {
    for (value, why) in [(TEST_KEY, "secret"), ("a bad id", "whitespace")] {
        let env = home();
        env.write_claude_settings(
            json!({"model":"best","env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":value}}),
        );
        let out = launch(&env);
        let err = String::from_utf8(out.stderr).unwrap();
        let lines = err
            .lines()
            .filter(|s| s.contains("ANTHROPIC_DEFAULT_OPUS_MODEL"))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{err}");
        assert!(
            lines[0].contains("~/.claude/settings.json") && lines[0].contains(why),
            "{err}"
        );
        assert!(!err.contains(value));
        assert!(read(&env, "settings.json").get("lead").is_none());
        assert!(!read(&env, "settings.json").to_string().contains(value));
        env.write_claude_settings(
            json!({"model":"best","env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-haiku-5-5"}}),
        );
        success(&env);
        assert_eq!(
            read(&env, "settings.json")["lead"]["model"],
            "anthropic:claude-haiku-5-5"
        );
    }
}

#[test]
fn an_unrelated_secret_override_is_reported_once_without_showing_the_value() {
    let env = home();
    env.write_claude_settings(
        json!({"model":"sonnet","env":{"ANTHROPIC_DEFAULT_FABLE_MODEL":TEST_KEY}}),
    );
    let err = success(&env);
    assert!(!err.contains(TEST_KEY));
    assert_eq!(
        err.lines()
            .filter(|s| s.contains("ANTHROPIC_DEFAULT_FABLE_MODEL") && s.contains("secret"))
            .count(),
        1,
        "{err}"
    );
    assert_eq!(
        read(&env, "settings.json")["lead"]["model"],
        "anthropic:claude-sonnet-5-5"
    );
}

#[test]
fn unreadable_session_metadata_or_journal_is_named_once_on_stderr() {
    for name in ["meta.json", "journal.jsonl"] {
        let env = home();
        success(&env);
        let session = env.sessions().pop().unwrap();
        let id = session.file_name().unwrap().to_str().unwrap();
        // Valid JSON with the wrong schema is a committed unreadable
        // record. A torn final line is intentionally ignored by the store.
        fs::write(session.join(name), b"{}\n").unwrap();
        fs::remove_file(env.fusor_dir().join(STATE)).unwrap();
        let err = success(&env);
        assert_eq!(
            err.lines()
                .filter(|s| s.contains(id) && s.contains(name) && s.contains("skipped"))
                .count(),
            1,
            "{err}"
        );
    }
}
