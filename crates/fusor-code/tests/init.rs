//! Sharing the current models with a trusted checkout needs no provider requests.
mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Output;

use common::{Env, TEST_KEY};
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
