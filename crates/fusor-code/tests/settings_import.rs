//! One-time imports through the real print-mode launch, using local providers.
mod common;

use std::fs;
use std::process::Output;
use std::time::{Duration, Instant};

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
fn attribution_opt_outs_apply_to_the_first_request_and_are_only_imported_once() {
    let env = home();
    env.write_claude_settings(json!({"includeCoAuthoredBy":false,"attribution":{"pr":""}}));
    let err = success(&env);
    assert!(
        err.contains("Saved attribution.commit and attribution.pr"),
        "{err}"
    );
    assert_eq!(
        read(&env, "settings.json")["attribution"],
        json!({"commit":"","pr":""})
    );
    let system = || body(env.requests().last().unwrap())["system"].to_string();
    let first = system();
    assert!(!first.contains("noreply@fusorcode.ai"));
    assert!(!first.contains("Generated with [Fusor]"));

    env.write_fusor_settings(json!({}));
    assert!(!success(&env).contains("Saved attribution"));
    let next = system();
    assert!(next.contains("Co-Authored-By: Fusor <noreply@fusorcode.ai>"));
    assert!(next.contains("🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)"));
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
        err.contains(STATE)
            && err.to_lowercase().contains("delete")
            && err.contains("Claude")
            && err.contains("repository choices not yet carried over"),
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
            && err.contains("Claude")
            && err.contains("repository choices not yet carried over"),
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
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(err.contains(value), value != TEST_KEY, "{err}");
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

/// As `fusor setup` leaves the record when the person leaves the suggested effort.
#[test]
fn refused_alias_stops_a_launch_until_it_is_repaired_while_setup_holds_other_settings() {
    for value in [TEST_KEY, "a bad id"] {
        for (own, flags) in [
            (json!({"lead":{"model":"opus"}}), &[][..]),
            (
                json!({"lead":{"model":"sonnet"},"critic":{"model":"opus"}}),
                &[],
            ),
            (
                json!({"lead":{"model":"sonnet"}}),
                &["--critic-model", "opus"],
            ),
        ] {
            let env = home();
            env.write_fusor_settings(own.clone());
            let before = read(&env, "settings.json");
            let claude = |id: &str| {
                env.write_claude_settings(
                    json!({"effortLevel":"high","env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":id}}),
                );
            };
            claude(value);
            let state = json!({
                "version": 1, "personal": ["effortLevel", "opus"], "folders": {},
                "imported_lead": null, "defaults_chosen": false, "attribution_seeded": true,
                "left_in_setup": ["effortLevel"]
            });
            fs::write(env.fusor_dir().join(STATE), state.to_string()).unwrap();
            let run = || {
                env.fusor()
                    .args(["-p", "hello", "--trust", "--no-delegate"])
                    .args(flags)
                    .output()
                    .unwrap()
            };
            for _ in 0..2 {
                let out = run();
                let err = String::from_utf8(out.stderr).unwrap();
                assert_eq!(out.status.code(), Some(2), "{own}: {err}");
                assert!(err.contains("cannot use alias opus"), "{own}: {err}");
                assert!(!err.contains(TEST_KEY), "{err}");
                assert!(env.requests().is_empty());
            }
            assert_eq!(read(&env, "settings.json"), before);
            let state = read(&env, STATE);
            assert_eq!(state["personal"], json!(["effortLevel", "opus"]));
            assert_eq!(state["left_in_setup"], json!(["effortLevel"]));

            claude("claude-haiku-5-5");
            let out = run();
            let err = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{own}: {err}");
            assert!(
                err.contains("Your modelAliases.opus was claude-haiku-5-5")
                    && err.contains("Saved modelAliases.opus in"),
                "{own}: {err}"
            );
            assert!(
                env.requests()
                    .iter()
                    .any(|r| body(r)["model"] == "claude-haiku-5-5"),
                "{own}: {err}"
            );
            let mut expected = before;
            expected["modelAliases"] = json!({"opus": "claude-haiku-5-5"});
            assert_eq!(read(&env, "settings.json"), expected);
            assert_eq!(read(&env, STATE)["left_in_setup"], json!(["effortLevel"]));
        }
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

#[test]
fn an_unused_rejected_alias_is_reported_only_on_the_first_launch() {
    let env = home();
    let key = "ANTHROPIC_DEFAULT_FABLE_MODEL";
    env.write_claude_settings(json!({"model":"sonnet","env":{key:"my fable"}}));
    for expected in [1, 0, 0] {
        let err = success(&env);
        assert_eq!(
            err.lines().filter(|s| s.contains(key)).count(),
            expected,
            "{err}"
        );
        assert_eq!(
            body(env.requests().last().unwrap())["model"],
            "claude-sonnet-5-5"
        );
        assert!(!err.contains("my fable"));
    }
}

// Keep a regression to unbounded locking from hanging the test suite.
// Exit 5 proves we got through launch and the zero cap stayed in force.
fn capped_launch(env: &Env) -> String {
    let out = env
        .fusor()
        .args(["-p", "hello", "--trust", "--no-delegate"])
        .timeout(Duration::from_secs(12))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(env.requests().is_empty());
    String::from_utf8(out.stderr).unwrap()
}

fn check_busy_line(err: &str, action: &str) {
    let lines: Vec<_> = err
        .lines()
        .filter(|line| line.contains("waited 5 seconds for the lock on"))
        .collect();
    assert_eq!(lines.len(), 1, "{err}");
    assert!(!lines[0].contains("so try again"), "{err}");
    assert!(
        lines[0].contains(".fusor") && lines[0].contains(action),
        "{err}"
    );
}

#[test]
fn a_busy_shared_snapshot_uses_the_saved_cap_and_says_so_once() {
    let env = home();
    env.write_fusor_settings(json!({"maxBudgetUsd":0}));
    // Nothing left to import, so only the shared reader can contend.
    capped_launch(&env);
    let state = fs::read(env.fusor_dir().join(STATE)).unwrap();
    let held = fs::File::open(env.fusor_dir()).unwrap();
    held.lock().unwrap();
    let start = Instant::now();
    let err = capped_launch(&env);
    assert!(start.elapsed() >= Duration::from_secs(5), "{err}");
    check_busy_line(&err, "settings as read");
    assert_eq!(fs::read(env.fusor_dir().join(STATE)).unwrap(), state);
}

#[test]
fn a_busy_exclusive_import_keeps_the_old_choices_then_retries_both_files() {
    let env = home();
    env.write_claude_settings(json!({"model":"sonnet","effortLevel":"low","maxBudgetUsd":0}));
    let settings = env.fusor_dir().join("settings.json");
    let before = fs::read(&settings).unwrap();
    let state = env.fusor_dir().join(STATE);
    // A shared reader can still take its snapshot. Only the two-file
    // commit's exclusive lock should time out.
    let held = fs::File::open(env.fusor_dir()).unwrap();
    held.lock_shared().unwrap();
    let start = Instant::now();
    let err = capped_launch(&env);
    assert!(start.elapsed() >= Duration::from_secs(5), "{err}");
    assert_lead_source(&err, "~/.claude/settings.json");
    check_busy_line(&err, "retry");
    assert!(err.contains("Keeping the old settings"), "{err}");
    assert_eq!(fs::read(&settings).unwrap(), before);
    assert!(!state.exists());
    let meta: Value =
        serde_json::from_slice(&fs::read(env.sessions()[0].join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["model"]["model"], "claude-sonnet-5-5", "{meta}");
    assert_eq!(meta["effort"], "low");
    drop(held);
    let retry = capped_launch(&env);
    assert!(retry.contains("Saved lead.model"), "{retry}");
    assert_lead_source(&retry, "~/.fusor/settings.json");
    let saved = read(&env, "settings.json");
    assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
    assert_eq!(saved["effortLevel"], "low");
    assert_eq!(saved["maxBudgetUsd"], 0);
    assert!(state.is_file());
    let next = capped_launch(&env);
    assert!(!next.contains("Your lead was"), "{next}");
}

fn assert_lead_source(err: &str, expected: &str) {
    let line = err
        .lines()
        .find(|s| s.starts_with("fusor: Lead "))
        .unwrap_or_else(|| panic!("{err}"));
    assert!(line.contains(expected), "{line}");
}

#[test]
fn a_busy_snapshot_names_the_folder_that_supplied_the_unsaved_lead() {
    let env = home();
    env.write_fusor_settings(json!({"maxBudgetUsd":0}));
    capped_launch(&env);
    fs::remove_file(env.fusor_dir().join(STATE)).unwrap();
    let dir = env.repo_path().join(".claude");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("settings.local.json"), r#"{"model":"sonnet"}"#).unwrap();
    env.write_claude_settings(json!({"model":"opus"}));
    let held = fs::File::open(env.fusor_dir()).unwrap();
    held.lock().unwrap();
    let err = capped_launch(&env);
    assert_lead_source(&err, ".claude/settings.local.json");
    assert!(!env.fusor_dir().join(STATE).exists());
    assert!(read(&env, "settings.json").get("lead").is_none());
}

#[test]
fn an_unsaved_personal_fallback_is_also_named_in_the_skipped_model_line() {
    let env = home();
    env.write_fusor_settings(json!({"lead":false}));
    env.write_claude_settings(json!({"model":"sonnet","maxBudgetUsd":0}));
    let dir = env.repo_path().join(".fusor");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        r#"{"lead":{"model":"claude-unpriced"}}"#,
    )
    .unwrap();
    let err = capped_launch(&env);
    assert_lead_source(&err, "~/.claude/settings.json");
    assert!(
        err.contains("Using Sonnet 5.5 from ~/.claude/settings.json."),
        "{err}"
    );
    assert!(
        !err.contains("Using Sonnet 5.5 from ~/.fusor/settings.json."),
        "{err}"
    );
}
