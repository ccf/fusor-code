//! Sharing the current models with a trusted checkout needs no provider requests.
mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Output;

use common::{Env, OPENAI_TEST_KEY, OPENROUTER_TEST_KEY, TEST_KEY};
use serde_json::{Value, json};

const SHARED: &str = ".fusor/settings.json";
const LOCAL: &str = ".fusor/settings.local.json";
const IGNORE: &str = "/.fusor/settings.local.json";

fn trusted(files: &[(&str, &str)]) -> Env {
    let env = Env::git(files);
    env.fusor().arg("trust").assert().success();
    env
}

fn message(output: Output, code: i32) -> String {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains(TEST_KEY));
    stderr
}

fn init(env: &Env, code: i32) -> String {
    message(env.fusor().args(["init", "--yes"]).output().unwrap(), code)
}

#[test]
fn local_overrides_leave_each_existing_shared_setting_alone() {
    let shared = r#"{"lead":{"model":"openai:gpt-6.3-astra"},"sidekick":{"model":"openai:gpt-6-luna"},"pairEffort":"high","profile":{"level":"max"}}"#;
    let local = r#"{"model":"haiku","sidekick":{"model":"none"},"pairEffort":"low","profile":{"level":"standard"}}"#;
    let env = trusted(&[(SHARED, shared), (LOCAL, local)]);
    let text = init(&env, 0);
    assert_eq!(
        fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
        shared
    );
    assert_eq!(
        fs::read_to_string(env.repo_path().join(LOCAL)).unwrap(),
        local
    );
    for (key, mine, theirs) in [
        ("lead.model", "haiku", "openai:gpt-6.3-astra"),
        ("sidekick.model", "none", "openai:gpt-6-luna"),
        ("pairEffort", "low", "high"),
        ("profile.level", "standard", "max"),
    ] {
        let count = text
            .lines()
            .filter(|line| {
                line.contains(key)
                    && line.contains(mine)
                    && line.contains(theirs)
                    && line.contains("stays local")
            })
            .count();
        assert_eq!(
            count, 2,
            "{key} should be explained in the preview and the result: {text}"
        );
    }
}

#[test]
fn a_local_lead_protects_either_shared_spelling_when_the_sidekick_falls_back() {
    for shared in [
        r#"{"model":"openai:gpt-6.3-astra","sidekick":{"model":"openai:gpt-6-luna"}}"#,
        r#"{"lead":{"model":"openai:gpt-6.3-astra"},"sidekick":{"model":"openai:gpt-6-luna"}}"#,
    ] {
        let env = trusted(&[(SHARED, shared), (LOCAL, r#"{"lead":{"model":"haiku"}}"#)]);
        let text = init(&env, 0);
        assert!(
            text.contains("stays local")
                && text.contains("openai:gpt-6.3-astra")
                && text.contains("haiku")
                && text.contains("no OpenAI API key"),
            "{text}"
        );
        let saved: Value =
            serde_json::from_slice(&fs::read(env.repo_path().join(SHARED)).unwrap()).unwrap();
        let before: Value = serde_json::from_str(shared).unwrap();
        for key in ["model", "lead", "sidekick"] {
            assert_eq!(saved.get(key), before.get(key), "{key}");
        }
    }
}

#[test]
fn local_values_can_fill_only_missing_shared_fields_and_the_preview_says_so() {
    let env = trusted(&[
        (
            SHARED,
            r#"{"lead":{"note":"preserve"},"profile":{"future":1}}"#,
        ),
        (
            LOCAL,
            r#"{"lead":{"model":"haiku"},"sidekick":{"model":"none"},"pairEffort":"low","profile":{"level":"max"}}"#,
        ),
    ]);
    let text = init(&env, 0);
    for (key, value) in [
        ("lead.model", "anthropic:claude-haiku-5-5"),
        ("sidekick.model", "none"),
        ("pairEffort", "low"),
        ("profile.level", "max"),
    ] {
        let count = text
            .lines()
            .filter(|line| {
                line.contains(key)
                    && line.contains(value)
                    && line.contains("becomes the shared choice")
            })
            .count();
        assert_eq!(count, 2, "{key}: {text}");
    }
    let file = env.repo_path().join(SHARED);
    let saved = fs::read(&file).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({
            "lead":{"note":"preserve","model":"anthropic:claude-haiku-5-5"},
            "sidekick":{"model":"none"},"pairEffort":"low","profile":{"future":1,"level":"max"}
        })
    );
    assert!(init(&env, 0).contains("Nothing needed changing"));
    assert_eq!(fs::read(file).unwrap(), saved);
}

#[test]
fn local_choices_are_explained_even_when_only_the_settings_write_succeeds() {
    let env = trusted(&[
        (SHARED, r#"{"lead":{"model":"sonnet"}}"#),
        (LOCAL, r#"{"lead":{"model":"haiku"},"pairEffort":"high"}"#),
    ]);
    let root = env.repo_path();
    fs::create_dir(root.join(".gitignore")).unwrap();
    let text = init(&env, 1);
    let (_, result) = text.split_once("Saved .fusor/settings.json").unwrap();
    for phrase in [
        "Could not update .gitignore",
        "stays local",
        "sonnet",
        "haiku",
        "pairEffort",
        "high",
        "becomes the shared choice",
    ] {
        assert!(result.contains(phrase), "{phrase}: {text}");
    }
    let saved: Value = serde_json::from_slice(&fs::read(root.join(SHARED)).unwrap()).unwrap();
    assert_eq!(saved["lead"]["model"], "sonnet");
    assert_eq!(saved["pairEffort"], "high");
}

#[test]
fn a_repeat_with_two_skipped_roles_and_a_shareable_setting_still_succeeds() {
    let shared =
        r#"{"lead":{"model":"openai:gpt-6.3-astra"},"sidekick":{"model":"openai:gpt-6-luna"}}"#;
    for settings in [
        json!({"pairEffort":"high"}),
        json!({"profile":{"level":"standard"}}),
    ] {
        let env = trusted(&[(SHARED, shared)]);
        env.write_fusor_settings(settings.clone());
        let first = init(&env, 0);
        assert!(first.contains("Saved"), "{first}");
        let path = env.repo_path().join(SHARED);
        let saved = fs::read(&path).unwrap();
        let mut expected: Value = serde_json::from_str(shared).unwrap();
        expected
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), expected);
        let second = init(&env, 0);
        assert!(
            second.contains("Nothing needed changing") && !second.contains("Saved"),
            "{second}"
        );
        assert_eq!(fs::read(path).unwrap(), saved);
    }
}

#[test]
fn unavailable_shared_models_are_named_twice_and_never_replaced_with_personal_fallbacks() {
    let before =
        r#"{"lead":{"model":"openai:gpt-6.3-astra"},"sidekick":{"model":"openai:gpt-6-luna"}}"#;
    let env = trusted(&[(SHARED, before)]);
    env.write_fusor_settings(json!({"lead":{"model":"sonnet"}}));
    let text = init(&env, 1);
    for name in ["openai:gpt-6.3-astra", "openai:gpt-6-luna"] {
        assert!(
            text.lines()
                .filter(|line| line.contains(name)
                    && line.contains("no OpenAI API key")
                    && line.contains("unchanged"))
                .count()
                >= 2,
            "{text}"
        );
    }
    assert!(!text.contains("Saved"), "{text}");
    assert_eq!(
        fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
        before
    );
    assert!(!env.repo_path().join(".gitignore").exists());
}

#[test]
fn skipping_a_shared_role_preserves_its_spelling_but_saves_the_other_role() {
    for (before, kept, expected, reason) in [
        (
            r#"{"model":"astra"}"#,
            "astra",
            json!({"model":"astra","sidekick":{"model":"anthropic:claude-haiku-5-5"},"profile":{"level":"standard"}}),
            "no OpenAI API key",
        ),
        (
            r#"{"sidekick":{"model":"openai:unknown"}}"#,
            "openai:unknown",
            json!({"lead":{"model":"anthropic:claude-opus-5-5"},"sidekick":{"model":"openai:unknown"},"profile":{"level":"standard"}}),
            "has no price",
        ),
    ] {
        let env = trusted(&[(SHARED, before)]);
        let text = init(&env, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(env.repo_path().join(SHARED)).unwrap())
                .unwrap(),
            expected
        );
        assert!(
            text.lines()
                .filter(|line| line.contains(kept)
                    && line.contains(reason)
                    && line.contains("unchanged"))
                .count()
                >= 2,
            "{text}"
        );
        assert!(text.contains("Saved"), "{text}");
    }
}

#[test]
fn skipping_only_a_local_choice_keeps_the_working_shared_choice_eligible() {
    let env = trusted(&[
        (SHARED, r#"{"lead":{"model":"sonnet"}}"#),
        (LOCAL, r#"{"lead":{"model":"astra"}}"#),
    ]);
    let text = init(&env, 0);
    let saved: Value =
        serde_json::from_slice(&fs::read(env.repo_path().join(SHARED)).unwrap()).unwrap();
    assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
    assert!(
        text.contains(LOCAL) && text.contains("no OpenAI API key"),
        "{text}"
    );
}

#[test]
fn a_partial_write_still_reports_the_protected_role_when_both_files_were_skipped() {
    let env = trusted(&[
        (SHARED, r#"{"lead":{"model":"openai:gpt-6.3-astra"}}"#),
        (LOCAL, r#"{"lead":{"model":"openai:local-unpriced"}}"#),
    ]);
    fs::create_dir(env.repo_path().join(".gitignore")).unwrap();
    let text = init(&env, 1);
    assert_eq!(text.matches("has no price").count(), 1, "{text}");
    assert_eq!(
        text.matches("unchanged (openai:gpt-6.3-astra)").count(),
        2,
        "{text}"
    );
    assert_eq!(text.matches("no OpenAI API key").count(), 2, "{text}");
    assert!(
        text.contains("Saved") && text.contains("Could not update .gitignore"),
        "{text}"
    );
}

#[test]
fn a_repeat_reports_no_change_and_an_ignore_only_write_does_not_claim_it_saved_settings() {
    let env = trusted(&[]);
    init(&env, 0);
    let text = init(&env, 0);
    assert!(
        text.contains("Nothing needed changing") && !text.contains("Saved"),
        "{text}"
    );
    fs::remove_file(env.repo_path().join(".gitignore")).unwrap();
    let text = init(&env, 0);
    assert!(
        text.contains("Updated .gitignore") && !text.contains("Saved"),
        "{text}"
    );
}

#[test]
fn git_decides_whether_an_equivalent_rule_already_ignores_the_local_settings() {
    for rule in [
        ".fusor/settings.local.json\n",
        "settings.local.*\n",
        ".fusor/\n",
    ] {
        let env = trusted(&[(".gitignore", rule)]);
        let text = init(&env, 0);
        assert_eq!(
            fs::read_to_string(env.repo_path().join(".gitignore")).unwrap(),
            rule
        );
        assert_eq!(
            text.lines().any(|line| line.contains("warning")
                && line.contains(SHARED)
                && line.contains("ignores")),
            rule == ".fusor/\n",
            "{text}"
        );
    }
}

#[test]
fn a_negation_that_exposes_the_local_file_is_reported_even_after_a_repeat() {
    let rules = "/.fusor/settings.local.json\n!/.fusor/settings.local.json\n";
    let env = trusted(&[(".gitignore", rules)]);
    for _ in 0..2 {
        let text = init(&env, 0);
        assert!(
            text.lines().any(|line| line.contains("warning")
                && line.contains(LOCAL)
                && line.contains("negation")),
            "{text}"
        );
        assert_eq!(
            fs::read_to_string(env.repo_path().join(".gitignore")).unwrap(),
            rules
        );
    }
}

#[test]
fn init_shares_only_full_model_ids_explicit_pair_effort_and_level_at_the_root() {
    let env = trusted(&[]);
    env.write_fusor_settings(json!({
        "lead": {"model":"opus[1m]"},
        "modelAliases": {"opus":"claude-sonnet-5-5"},
        "sidekick": {"model":"haiku","keepRemoteCredentials":true},
        "pairEffort":"xhigh",
        "profile":{"level":"max"},
        "maxBudgetUsd":8, "launchBanner":"static", "updateCheck":false,
        "autoCompactEnabled":false, "permissions":{"deny":["Read"]}
    }));
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    let root = env.repo_path();
    let subdir = root.join("subdir");
    fs::create_dir(&subdir).unwrap();
    let output = env
        .fusor()
        .current_dir(&subdir)
        .args(["init", "--yes"])
        .output()
        .unwrap();
    let text = message(output, 0);
    for word in [
        SHARED,
        "anthropic:claude-sonnet-5-5[1m]",
        "anthropic:claude-haiku-5-5",
        "xhigh",
        "max",
    ] {
        assert!(text.contains(word), "{text}");
    }
    let shared = root.join(SHARED);
    let ignore = root.join(".gitignore");
    let bytes = fs::read(&shared).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({
            "lead": {"model":"anthropic:claude-sonnet-5-5[1m]"},
            "sidekick": {"model":"anthropic:claude-haiku-5-5"},
            "pairEffort":"xhigh", "profile":{"level":"max"}
        })
    );
    let ignored = fs::read_to_string(&ignore).unwrap();
    assert_eq!(ignored.lines().collect::<Vec<_>>(), [IGNORE]);
    init(&env, 0);
    assert_eq!(fs::read(shared).unwrap(), bytes);
    assert_eq!(fs::read_to_string(ignore).unwrap(), ignored);
    assert_eq!(fs::read(personal).unwrap(), before);
    assert!(!root.join(LOCAL).exists());
    assert!(!subdir.join(".fusor").exists());
    assert!(!subdir.join(".gitignore").exists());
    assert!(env.requests().is_empty());
    assert!(env.sessions().is_empty());
}

#[test]
fn update_preserves_order_siblings_and_modes_and_warns_about_tracked_local_choices() {
    let local = r#"{"lead":{"model":"haiku"},"sidekick":{"model":"none"}}"#;
    let env = trusted(&[
        (
            SHARED,
            r#"{"z":0,"lead":{"note":"keep","model":"opus"},"a":1,"profile":{"future":true}}"#,
        ),
        (LOCAL, local),
        (".gitignore", "*.log"),
    ]);
    env.write_fusor_settings(json!({"effortLevel":"high"}));
    let root = env.repo_path();
    let shared = root.join(SHARED);
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
    let text = init(&env, 0);
    for word in [
        "already tracked",
        "cannot untrack",
        "settings.local.json",
        "takes precedence",
    ] {
        assert!(text.contains(word), "{text}");
    }
    let bytes = fs::read(&shared).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value,
        json!({
            "z":0, "lead":{"note":"keep","model":"opus"},
            "a":1, "profile":{"future":true, "level":"standard"}, "sidekick":{"model":"none"}
        })
    );
    let keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(&keys[..4], ["z", "lead", "a", "profile"]);
    assert_eq!(
        fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
        0o640
    );
    init(&env, 0);
    assert_eq!(fs::read_to_string(root.join(LOCAL)).unwrap(), local);
    assert_eq!(fs::read(&shared).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        format!("*.log\n{IGNORE}\n")
    );
    assert_eq!(env.git_cmd(&["ls-files", LOCAL]), LOCAL);

    // Even a subsequent, different shared choice cannot override the local file.
    fs::write(shared, r#"{"lead":{"model":"sonnet"}}"#).unwrap();
    let report = env
        .fusor()
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    assert!(report.status.success(), "{report:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&report.stdout).unwrap()["model"],
        "claude-haiku-5-5"
    );
}

#[test]
fn yes_cannot_grant_trust_and_piped_input_cannot_confirm() {
    let env = Env::git(&[]);
    let text = init(&env, 3);
    assert!(text.contains("fusor trust"), "{text}");
    let root = env.repo_path();
    assert!(!root.join(".fusor").exists());
    assert!(!root.join(".gitignore").exists());

    env.fusor().arg("trust").assert().success();
    let text = message(
        env.fusor()
            .arg("init")
            .write_stdin("yes\n")
            .output()
            .unwrap(),
        2,
    );
    assert!(text.contains("--yes"), "{text}");
    assert!(!root.join(".fusor").exists());
    assert!(!root.join(".gitignore").exists());
}

#[test]
fn a_remembered_checkout_keeps_the_sidekick_before_the_first_commit_and_rechecks_new_rules() {
    let env = Env::new();
    env.git_cmd(&["init", "-q", "-b", "main"]);
    let root = env.repo_path();
    fusor_config::TrustStore::load(&env.fusor_dir(), env.home.path())
        .unwrap()
        .remember(&root, &Default::default())
        .unwrap();
    init(&env, 0);
    let shared = root.join(SHARED);
    let saved = fs::read(&shared).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap()["sidekick"]["model"],
        "anthropic:claude-haiku-5-5"
    );
    fs::write(
        root.join(LOCAL),
        r#"{"lead":{"model":"sonnet"},"permissions":{"allow":["Write"]}}"#,
    )
    .unwrap();
    let text = init(&env, 3);
    assert!(text.contains("fusor trust"), "{text}");
    assert_eq!(fs::read(shared).unwrap(), saved);
}

#[test]
fn a_credential_in_a_model_id_is_neither_shown_nor_shared() {
    let env = trusted(&[]);
    env.write_fusor_settings(json!({"lead":{"model":format!("anthropic:claude-{TEST_KEY}")}}));
    let output = env.fusor().args(["init", "--yes"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8(output.stderr).unwrap().contains(TEST_KEY));
    assert!(!env.repo_path().join(SHARED).exists());
    assert!(!env.repo_path().join(".gitignore").exists());
}

#[test]
fn malformed_settings_are_named_and_left_alone() {
    let before = r#"{"lead": "#;
    let env = trusted(&[(SHARED, before)]);
    let text = init(&env, 1);
    assert!(text.contains(SHARED) && text.contains("JSON"), "{text}");
    assert_eq!(
        fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
        before
    );
    assert!(!env.repo_path().join(".gitignore").exists());
}

#[test]
fn unsafe_json_edits_name_the_offending_number_or_duplicate_key() {
    for (before, detail) in [
        (r#"{"count":1e999}"#, "1e999"),
        (r#"{"rating":2,"rating":3}"#, "rating"),
    ] {
        let env = trusted(&[(SHARED, before)]);
        let text = init(&env, 1);
        assert!(text.contains(SHARED) && text.contains(detail), "{text}");
        assert_eq!(
            fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
            before
        );
        assert!(!env.repo_path().join(".gitignore").exists());
    }
}

#[test]
fn links_to_claude_settings_and_outside_directories_are_refused() {
    let env = trusted(&[(".claude/settings.json", "{}")]);
    let root = env.repo_path();
    let dir = root.join(".fusor");
    let shared = root.join(SHARED);
    let claude = root.join(".claude/settings.json");
    fs::create_dir(&dir).unwrap();
    symlink(&claude, &shared).unwrap();
    let text = init(&env, 1);
    assert!(text.contains("symlink"), "{text}");
    assert_eq!(fs::read_link(&shared).unwrap(), claude);
    assert_eq!(fs::read_to_string(claude).unwrap(), "{}");
    fs::remove_file(shared).unwrap();
    fs::remove_dir(&dir).unwrap();
    symlink(env.markers.path(), &dir).unwrap();
    let text = init(&env, 1);
    assert!(text.contains("symlink"), "{text}");
    assert!(env.markers().is_empty());
    assert!(!root.join(".gitignore").exists());
}

#[test]
fn git_never_waits_for_a_writer_on_an_ignore_fifo() {
    use std::process::Command;
    use std::time::Duration;

    for name in [".gitignore", ".fusor/.gitignore"] {
        let env = trusted(&[(SHARED, "{}")]);
        let fifo = env.repo_path().join(name);
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let output = env
            .fusor()
            .args(["init", "--yes"])
            .timeout(Duration::from_secs(4))
            .output()
            .unwrap();
        // Release any Git process left behind by a regression after the timeout.
        drop(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap(),
        );
        let text = message(output, 1);
        assert!(text.contains("Saved") && text.contains(name), "{text}");
        assert_ne!(
            fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
            "{}"
        );
    }
}

#[test]
fn failed_ignore_update_reports_the_successful_settings_write() {
    let env = trusted(&[]);
    let root = env.repo_path();
    fs::create_dir(root.join(".gitignore")).unwrap();
    let text = init(&env, 1);
    let saved = text
        .lines()
        .any(|line| line.contains(SHARED) && (line.contains("Saved") || line.contains("Wrote")));
    assert!(saved, "{text}");
    assert!(text.contains(".gitignore"), "{text}");
    assert!(root.join(".gitignore").is_dir());
    let before = fs::read(root.join(SHARED)).unwrap();
    fs::remove_dir(root.join(".gitignore")).unwrap();
    init(&env, 0);
    assert_eq!(fs::read(root.join(SHARED)).unwrap(), before);
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap().trim(),
        IGNORE
    );
}

#[test]
fn an_old_choice_in_the_preview_is_redacted_before_escaping() {
    let env = trusted(&[(SHARED, "{}"), (LOCAL, r#"{"lead":{"model":"opus"}}"#)]);
    let token = "old-token-\\with-\"punctuation";
    let old = json!({"model":token,"lead":{"model":token}});
    fs::write(env.repo_path().join(SHARED), old.to_string()).unwrap();
    let text = message(
        env.fusor()
            .args(["init", "--yes"])
            .env("MY_TOKEN", token)
            .output()
            .unwrap(),
        0,
    );
    assert!(
        text.contains("redacted") && !text.contains("punctuation"),
        "{text}"
    );
}

#[test]
fn malformed_shared_json_is_diagnosed_even_if_no_pair_is_available() {
    let env = trusted(&[(SHARED, "{")]);
    let output = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .args(["init", "--yes"])
        .output()
        .unwrap();
    let text = message(output, 1);
    assert!(text.contains(SHARED) && text.contains("JSON"), "{text}");
    assert_eq!(
        fs::read_to_string(env.repo_path().join(SHARED)).unwrap(),
        "{"
    );
    assert!(!env.repo_path().join(".gitignore").exists());
}

#[test]
fn per_clone_excludes_still_need_a_shared_ignore_entry() {
    for (source, rule) in [
        (".git/info/exclude", ".fusor/settings.local.json\n"),
        // A private excludes file can have a name that looks like a source
        // and line number in the human-readable check-ignore output.
        (".gitignore:1:private", "settings.local.json\n"),
        // An excluded parent can keep winning even after init adds the line.
        (".git/info/exclude", ".fusor/\n"),
    ] {
        let env = trusted(&[(".gitignore", "*.log\n")]);
        let root = env.repo_path();
        let exclude = root.join(source);
        fs::write(&exclude, rule).unwrap();
        if source != ".git/info/exclude" {
            env.git_cmd(&["config", "--local", "core.excludesFile", source]);
        }
        env.git_cmd(&["check-ignore", "--quiet", "--no-index", LOCAL]);
        for _ in 0..2 {
            init(&env, 0);
            assert_eq!(
                fs::read_to_string(root.join(".gitignore")).unwrap(),
                format!("*.log\n{IGNORE}\n"),
                "{source} {rule:?}"
            );
        }
        assert_eq!(fs::read_to_string(&exclude).unwrap(), rule);
        fs::remove_file(exclude).unwrap();
        env.git_cmd(&["check-ignore", "--quiet", "--no-index", LOCAL]);
    }
}

#[test]
fn a_nested_worktree_gitignore_can_supply_the_local_rule() {
    let env = trusted(&[(".fusor/.gitignore", "settings.local.json\n")]);
    init(&env, 0);
    assert!(!env.repo_path().join(".gitignore").exists());
    env.git_cmd(&["check-ignore", "--quiet", "--no-index", LOCAL]);
}

fn shared(env: &Env) -> Value {
    serde_json::from_slice(&fs::read(env.repo_path().join(SHARED)).unwrap()).unwrap()
}

#[test]
fn a_deliberate_critic_is_shared_by_full_name_without_any_personal_limit() {
    for (choice, saved) in [
        ("fable", "anthropic:claude-fable-5-2"),
        ("best[1m]", "anthropic:claude-sonnet-5-5[1m]"),
        ("auto", "auto"),
        ("none", "none"),
    ] {
        let env = trusted(&[]);
        env.write_fusor_settings(json!({
            "modelAliases":{"opus":"claude-sonnet-5-5"},
            "lead":{"model":"anthropic:claude-opus-5-5"},
            "critic":{"model":choice,"depth":"diff","timeoutSeconds":20,"contextPercent":50,
                "rounds":2,"maxFindings":9,"maxProblemChars":80},
            "maxBudgetUsd":8
        }));
        let text = init(&env, 0);
        assert!(
            text.contains(&format!("critic.model: \"{saved}\"")),
            "{text}"
        );
        let doc = shared(&env);
        assert_eq!(doc["critic"], json!({"model":saved}));
        assert!(doc.get("maxBudgetUsd").is_none());
        let bytes = fs::read(env.repo_path().join(SHARED)).unwrap();
        assert!(init(&env, 0).contains("Nothing needed changing"));
        assert_eq!(fs::read(env.repo_path().join(SHARED)).unwrap(), bytes);
        assert_eq!(
            fs::read_to_string(env.repo_path().join(".gitignore")).unwrap(),
            format!("{IGNORE}\n")
        );
        assert!(env.requests().is_empty() && env.openai_requests().is_empty());
    }
}

#[test]
fn an_inherited_critic_stays_out_of_the_shared_file() {
    let env = trusted(&[(SHARED, r#"{"critic":{"future":1}}"#)]);
    // Controls alone choose no critic.
    env.write_fusor_settings(json!({"critic":{"rounds":2}}));
    let text = init(&env, 0);
    assert!(!text.contains("critic"), "{text}");
    assert_eq!(shared(&env)["critic"], json!({"future":1}));
}

#[test]
fn a_local_critic_fills_a_gap_but_never_replaces_the_shared_one() {
    let before = r#"{"z":1,"critic":{"note":"keep","model":"fable"},"a":2}"#;
    let env = trusted(&[(SHARED, before), (LOCAL, r#"{"critic":{"model":"none"}}"#)]);
    let file = env.repo_path().join(SHARED);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let text = init(&env, 0);
    let kept =
        r#"critic.model: local override "none" stays local. Shared choice "fable" unchanged."#;
    assert_eq!(text.matches(kept).count(), 2, "{text}");
    let doc = shared(&env);
    assert_eq!(doc["critic"], json!({"note":"keep","model":"fable"}));
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );

    fs::write(&file, r#"{"z":1,"critic":{"note":"keep"},"a":2}"#).unwrap();
    let text = init(&env, 0);
    let filled = r#"critic.model: local value "none" becomes the shared choice."#;
    assert_eq!(text.matches(filled).count(), 2, "{text}");
    let doc = shared(&env);
    assert_eq!(doc["critic"], json!({"note":"keep","model":"none"}));
    let keys: Vec<_> = doc.as_object().unwrap().keys().take(3).collect();
    assert_eq!(keys, ["z", "critic", "a"]);
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::read_to_string(env.repo_path().join(LOCAL)).unwrap(),
        r#"{"critic":{"model":"none"}}"#
    );
}

#[test]
fn an_unavailable_shared_critic_is_kept_instead_of_the_personal_fallback() {
    for (name, reason) in [
        ("astra", "no OpenAI API key"),
        ("openai:unknown", "has no price"),
        ("opus", "must be different from the lead"),
    ] {
        let before = json!({"critic":{"model":name}}).to_string();
        let env = trusted(&[(SHARED, &before)]);
        env.write_fusor_settings(json!({"lead":{"model":"opus"},"critic":{"model":"fable"}}));
        let text = init(&env, 0);
        let kept = format!("critic.model unchanged ({name}).");
        assert_eq!(
            text.lines()
                .filter(|l| l.contains(&kept) && l.contains(reason))
                .count(),
            2,
            "{text}"
        );
        let doc = shared(&env);
        assert_eq!(doc["critic"]["model"], name);
        assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5");
        assert!(!text.contains("fable"), "{text}");
    }
}

#[test]
fn an_unavailable_local_critic_is_explained_and_the_next_choice_is_shared() {
    let env = trusted(&[(LOCAL, r#"{"critic":{"model":"astra"}}"#)]);
    env.write_fusor_settings(json!({"critic":{"model":"fable"}}));
    let text = init(&env, 0);
    assert!(
        text.contains("GPT-6.3 Astra from .fusor/settings.local.json cannot run"),
        "{text}"
    );
    assert_eq!(
        shared(&env)["critic"]["model"],
        "anthropic:claude-fable-5-2"
    );
}

#[test]
fn a_critic_that_would_match_the_shared_lead_is_left_out() {
    // A teammate without the local lead would find Fable reviewing itself.
    for lead in [
        r#"{"lead":{"model":"fable"}}"#,
        r#"{"model":"claude-fable-5-2"}"#,
    ] {
        let env = trusted(&[(SHARED, lead), (LOCAL, r#"{"lead":{"model":"opus"}}"#)]);
        env.write_fusor_settings(json!({"critic":{"model":"fable"}}));
        let text = init(&env, 0);
        let line = "critic.model not saved. Fable 5.2 must be different from the shared lead.";
        assert_eq!(text.matches(line).count(), 2, "{text}");
        assert!(shared(&env).get("critic").is_none());
    }
    // The person's own lead and critic already conflict.
    let env = trusted(&[]);
    env.write_fusor_settings(json!({"lead":{"model":"opus"},"critic":{"model":"best"}}));
    let text = init(&env, 0);
    for line in [
        "fusor: Critic anthropic:claude-opus-5-5 must be different from the lead.",
        "critic.model not saved. Opus 5.5 must be different from the shared lead.",
    ] {
        assert!(text.contains(line), "{text}");
    }
    let doc = shared(&env);
    assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5");
    assert!(doc.get("critic").is_none());
}

#[test]
fn a_routed_critic_matches_the_shared_lead_with_or_without_a_long_window() {
    for (lead, critic, suffix) in [("opus[1m]", "opus", "[1m]"), ("opus", "best[1m]", "")] {
        let env = trusted(&[]);
        env.write_fusor_settings(json!({"lead":{"model":lead},"critic":{"model":critic}}));
        let out = env
            .fusor()
            .env_remove("ANTHROPIC_API_KEY")
            .env("OPENROUTER_API_KEY", OPENROUTER_TEST_KEY)
            .args(["init", "--yes"])
            .output()
            .unwrap();
        let text = message(out, 0);
        assert!(
            text.contains("critic.model not saved."),
            "{lead}, {critic}: {text}"
        );
        let doc = shared(&env);
        assert_eq!(
            doc["lead"]["model"],
            format!("openrouter:anthropic/claude-opus-5.5{suffix}")
        );
        assert!(doc.get("critic").is_none(), "{doc}");
    }
}

#[test]
fn a_new_shared_lead_that_matches_the_shared_critic_is_explained() {
    let line = "critic.model unchanged. Fable 5.2 must be different from the shared lead.";
    for (critic, local) in [
        ("fable", r#"{"critic":{"model":"none"}}"#),
        ("fable", r#"{"critic":{"model":"astra"}}"#),
        // Only a local lead keeps the shared critic usable here.
        ("anthropic:claude-fable-5-2", r#"{"lead":{"model":"opus"}}"#),
    ] {
        let mut before = json!({"critic":{"model":critic}});
        if local.contains("lead") {
            before["lead"] = json!({"model":"anthropic:claude-fable-5-2"});
        }
        let env = trusted(&[(SHARED, &before.to_string()), (LOCAL, local)]);
        env.write_fusor_settings(json!({"lead":{"model":"fable"}}));
        let out = env
            .fusor()
            .env("OPENAI_API_KEY", OPENAI_TEST_KEY)
            .args(["init", "--yes"])
            .output()
            .unwrap();
        let text = message(out, 0);
        assert_eq!(text.matches(line).count(), 2, "{local}: {text}");
        assert!(!text.contains("critic.model not saved"), "{text}");
        let doc = shared(&env);
        assert_eq!(doc["critic"]["model"], critic);
        assert_eq!(doc["lead"]["model"], "anthropic:claude-fable-5-2");
    }
}

#[test]
fn a_critic_that_cannot_be_resolved_does_not_stop_the_other_choices() {
    let env = trusted(&[]);
    env.write_fusor_settings(json!({"critic":{"model":"no such model"}}));
    let text = init(&env, 0);
    assert!(text.contains("critic.model not saved."), "{text}");
    let doc = shared(&env);
    assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5");
    assert!(doc.get("critic").is_none());
}

#[test]
fn a_critic_name_holding_a_credential_is_neither_shown_nor_shared() {
    let env = trusted(&[]);
    env.write_fusor_settings(json!({"critic":{"model":format!("anthropic:claude-{TEST_KEY}")}}));
    let text = init(&env, 1);
    assert!(text.contains("containing a credential"), "{text}");
    assert!(!env.repo_path().join(SHARED).exists());
    assert!(!env.repo_path().join(".gitignore").exists());
}

#[test]
fn a_critic_choice_is_never_written_through_a_link() {
    let env = trusted(&[]);
    env.write_fusor_settings(json!({"critic":{"model":"auto"}}));
    let personal = env.fusor_dir().join("settings.json");
    let before = fs::read(&personal).unwrap();
    fs::create_dir(env.repo_path().join(".fusor")).unwrap();
    symlink(&personal, env.repo_path().join(SHARED)).unwrap();
    let text = init(&env, 1);
    assert!(text.contains("symlink"), "{text}");
    assert_eq!(fs::read(&personal).unwrap(), before);
    assert!(!env.repo_path().join(".gitignore").exists());
}
