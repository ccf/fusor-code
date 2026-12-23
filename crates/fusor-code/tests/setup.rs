//! `fusor setup`: finds or asks for keys, tests each against a mock of its provider's model
//! list, picks the pairing, writes it, and says where code goes and what is not available.

mod common;

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Output, Stdio};

use common::{Env, OPENAI_TEST_KEY, OPENROUTER_TEST_KEY, TEST_KEY};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

const LUNA: &str = "gpt-6-luna";
const OPUS: &str = "claude-opus-5-5";
const HAIKU: &str = "claude-haiku-5-5";

/// Serves each provider's model list to its test key only; any other key gets a 401.
fn serve_models(env: &Env, anthropic: &[&str], openai: &[&str], openrouter: &[&str]) {
    let list =
        |ids: &[&str]| json!({"data": ids.iter().map(|i| json!({"id": i})).collect::<Vec<_>>()});
    let refused = || {
        ResponseTemplate::new(401).set_body_json(json!({
            "type": "error", "error": {"type": "authentication_error", "message": "invalid key"}
        }))
    };
    env.rt.block_on(async {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", TEST_KEY))
            .respond_with(ResponseTemplate::new(200).set_body_json(list(anthropic)))
            .mount(&env.mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header(
                "authorization",
                format!("Bearer {OPENAI_TEST_KEY}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(list(openai)))
            .mount(&env.openai)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/key"))
            .and(header(
                "authorization",
                format!("Bearer {OPENROUTER_TEST_KEY}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": {"limit": null}})),
            )
            .mount(&env.openrouter)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(list(openrouter)))
            .mount(&env.openrouter)
            .await;
        for server in [&env.mock, &env.openai, &env.openrouter] {
            Mock::given(method("GET"))
                .respond_with(refused())
                .with_priority(10)
                .mount(server)
                .await;
        }
    });
}

fn all_models(env: &Env) {
    serve_models(
        env,
        &[OPUS, HAIKU],
        &[LUNA],
        &["anthropic/claude-opus-5.5", "openai/gpt-6-luna"],
    );
}

/// `fusor setup` plus `args`, with no provider key in the environment unless `keys` sets
/// one, and `stdin` piped in.
fn setup(env: &Env, keys: &[(&str, &str)], args: &[&str], stdin: &str) -> Output {
    let mut cmd = env.fusor_std();
    cmd.env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENROUTER_API_KEY");
    for (k, v) in keys {
        cmd.env(k, v);
    }
    let mut child = cmd
        .arg("setup")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Setup can stop before it reads the answers, and then the pipe is closed.
    if let Err(e) = child.stdin.take().unwrap().write_all(stdin.as_bytes()) {
        assert_eq!(e.kind(), ErrorKind::BrokenPipe, "{e}");
    }
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn settings(env: &Env) -> Value {
    serde_json::from_str(&fs::read_to_string(env.fusor_dir().join("settings.json")).unwrap())
        .unwrap()
}

fn no_key_printed(out: &Output) {
    let all = text(out);
    for key in [TEST_KEY, OPENAI_TEST_KEY, OPENROUTER_TEST_KEY] {
        assert!(!all.contains(key), "a key was printed: {all}");
    }
}

#[test]
fn setup_writes_pairing_and_credentials_0600() {
    let env = Env::new();
    all_models(&env);
    let mut s = settings(&env);
    s["output"] = json!({"capChars": 1234});
    fs::write(env.fusor_dir().join("settings.json"), s.to_string()).unwrap();
    // The three keys, typed in order.
    let typed = format!("{TEST_KEY}\n{OPENAI_TEST_KEY}\n{OPENROUTER_TEST_KEY}\n");
    let out = setup(&env, &[], &[], &typed);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    no_key_printed(&out);

    let s = settings(&env);
    assert_eq!(s["lead"]["model"], "anthropic:claude-opus-5-5", "{s:#}");
    assert_eq!(s["sidekick"]["model"], "openai:gpt-6-luna", "{s:#}");
    // Its other keys are kept.
    assert_eq!(s["output"]["capChars"], 1234, "{s:#}");
    assert_eq!(
        s["providers"]["anthropic"]["baseUrl"],
        env.mock.uri(),
        "{s:#}"
    );

    let file = env.fusor_dir().join("credentials.json");
    let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let creds: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        creds,
        json!({"anthropic": TEST_KEY, "openai": OPENAI_TEST_KEY, "openrouter": OPENROUTER_TEST_KEY})
    );

    // A run then uses the stored keys and the written pairing with no key in its
    // environment.
    let env_run = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .args(["config", "report", "--json"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&env_run.stdout).unwrap();
    assert_eq!(report["model"], "claude-opus-5-5", "{report:#}");
}

#[test]
fn setup_non_interactive_never_prompts() {
    let env = Env::new();
    all_models(&env);
    // Only the environment's Anthropic key; stdin holds a key that must not be read.
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        &format!("{OPENAI_TEST_KEY}\n"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let all = text(&out);
    assert!(!all.contains("Enter to skip"), "{all}");
    no_key_printed(&out);
    let s = settings(&env);
    assert_eq!(s["lead"]["model"], "anthropic:claude-opus-5-5", "{s:#}");
    assert_eq!(
        s["sidekick"]["model"], "anthropic:claude-haiku-5-5",
        "{s:#}"
    );
    assert!(all.contains("same-vendor fallback"), "{all}");
    // A key from the environment is never stored.
    assert!(!env.fusor_dir().join("credentials.json").exists());
    assert!(env.openai_requests().is_empty());
}

#[test]
fn setup_reports_bad_key_and_keeps_going() {
    let env = Env::new();
    all_models(&env);
    let out = setup(
        &env,
        &[
            ("ANTHROPIC_API_KEY", "wrong-anthropic-key-000"),
            ("OPENAI_API_KEY", OPENAI_TEST_KEY),
            ("OPENROUTER_API_KEY", OPENROUTER_TEST_KEY),
        ],
        &["--non-interactive"],
        "",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = |p: &str| {
        stdout
            .lines()
            .find(|l| l.trim_start().starts_with(p))
            .unwrap_or_else(|| panic!("{p}: {stdout}"))
            .to_owned()
    };
    let bad = line("anthropic:");
    assert!(bad.contains("auth"), "{bad}");
    assert!(bad.contains("check the key"), "{bad}");
    // A key from the environment is changed there, not by running setup again.
    assert!(bad.contains("set ANTHROPIC_API_KEY"), "{bad}");
    assert!(!bad.contains("wrong-anthropic-key-000"), "{bad}");
    assert!(line("openai:").contains("ok"), "{stdout}");
    assert!(line("openrouter:").contains("ok"), "{stdout}");
    // Without a working Anthropic key, the pairing goes through OpenRouter.
    let s = settings(&env);
    assert_eq!(
        s["lead"]["model"], "openrouter:anthropic/claude-opus-5.5",
        "{s:#}"
    );
    assert_eq!(
        s["sidekick"]["model"], "openrouter:openai/gpt-6-luna",
        "{s:#}"
    );
}

#[test]
fn setup_prints_destinations_and_not_available_lines() {
    let env = Env::new();
    all_models(&env);
    let out = setup(
        &env,
        &[
            ("ANTHROPIC_API_KEY", TEST_KEY),
            ("OPENAI_API_KEY", OPENAI_TEST_KEY),
        ],
        &["--non-interactive"],
        "",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    for want in [
        "Pairing: lead anthropic:claude-opus-5-5, sidekick openai:gpt-6-luna",
        "Code goes to: anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna)",
        "Prices: as of 2026-11-11",
        "Sandbox: not available in this release; commands run with your user's rights.",
        "Auto reviewer: not available in this release; auto mode asks or denies as manual mode does.",
    ] {
        assert!(stdout.lines().any(|l| l == want), "{want}\n{stdout}");
    }
    // An old table is labelled.
    let mut cmd = env.fusor_std();
    let out = cmd
        .env("OPENAI_API_KEY", OPENAI_TEST_KEY)
        .env("FUSOR_TEST_TODAY", "2027-06-01")
        .args(["setup", "--non-interactive"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        stdout.contains("Prices: as of 2026-11-11 (estimate may be stale)"),
        "{stdout}"
    );
}

#[test]
fn setup_flags_retired_pairing_model_with_replacement() {
    let env = Env::new();
    // The key no longer offers Opus 5.5, but a newer Opus.
    serve_models(&env, &["claude-opus-6-0", HAIKU], &[LUNA], &[]);
    let out = setup(
        &env,
        &[
            ("ANTHROPIC_API_KEY", TEST_KEY),
            ("OPENAI_API_KEY", OPENAI_TEST_KEY),
        ],
        &["--non-interactive"],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let all = text(&out);
    assert!(
        all.contains("model claude-opus-5-5 is retired; try claude-opus-6-0"),
        "{all}"
    );
    // The pairing is not written.
    assert!(settings(&env).get("lead").is_none());
}

#[test]
fn setup_replaces_a_refused_stored_key() {
    let env = Env::new();
    all_models(&env);
    let file = env.fusor_dir().join("credentials.json");
    fs::write(
        &file,
        json!({"anthropic": "revoked-anthropic-key-000"}).to_string(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    // The stored Anthropic key is refused, so setup asks for a replacement first; then the
    // OpenAI key; then Enter skips OpenRouter.
    let typed = format!("{TEST_KEY}\n{OPENAI_TEST_KEY}\n\n");
    let out = setup(&env, &[], &[], &typed);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    no_key_printed(&out);
    let all = text(&out);
    assert!(all.contains("Enter to keep the stored key"), "{all}");
    assert!(!all.contains("revoked-anthropic-key-000"), "{all}");

    let creds: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        creds,
        json!({"anthropic": TEST_KEY, "openai": OPENAI_TEST_KEY})
    );
    let s = settings(&env);
    assert_eq!(s["lead"]["model"], "anthropic:claude-opus-5-5", "{s:#}");
    assert_eq!(s["sidekick"]["model"], "openai:gpt-6-luna", "{s:#}");
}

#[test]
fn setup_non_interactive_names_where_a_refused_stored_key_lives() {
    let env = Env::new();
    all_models(&env);
    let file = env.fusor_dir().join("credentials.json");
    fs::write(
        &file,
        json!({"anthropic": "revoked-anthropic-key-000"}).to_string(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let out = setup(&env, &[], &["--non-interactive"], "");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("anthropic:"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(line.contains("credentials.json"), "{line}");
    assert!(!line.contains("run fusor setup again"), "{line}");
}

#[test]
fn setup_no_pairing_does_not_send_you_to_setup() {
    let env = Env::new();
    all_models(&env);
    let out = setup(&env, &[], &["--non-interactive"], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout
        .lines()
        .find(|l| l.starts_with("No pairing:"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(!line.contains("fusor setup"), "{line}");
}

/// A credentials file that is not a JSON object of keys, mode 0600 as Fusor writes it.
fn broken_credentials(env: &Env) -> std::path::PathBuf {
    let file = env.fusor_dir().join("credentials.json");
    fs::write(&file, "{\"anthropic\": \"half-written").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    file
}

#[test]
fn setup_replaces_a_broken_credentials_file_and_keeps_a_copy() {
    let env = Env::new();
    all_models(&env);
    let file = broken_credentials(&env);
    let typed = format!("{TEST_KEY}\n{OPENAI_TEST_KEY}\n\n");
    let out = setup(&env, &[], &[], &typed);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    no_key_printed(&out);
    let all = text(&out);
    assert!(all.contains("credentials.json.bad"), "{all}");

    let creds: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        creds,
        json!({"anthropic": TEST_KEY, "openai": OPENAI_TEST_KEY})
    );
    let bad = env.fusor_dir().join("credentials.json.bad");
    assert_eq!(
        fs::read_to_string(&bad).unwrap(),
        "{\"anthropic\": \"half-written"
    );
    let mode = fs::metadata(&bad).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let s = settings(&env);
    assert_eq!(s["lead"]["model"], "anthropic:claude-opus-5-5", "{s:#}");
}

#[test]
fn setup_non_interactive_stops_at_a_broken_credentials_file() {
    let env = Env::new();
    all_models(&env);
    let file = broken_credentials(&env);
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    no_key_printed(&out);
    let all = text(&out);
    // What to do: run setup interactively to replace it, or move it aside.
    assert!(all.contains("without --non-interactive"), "{all}");
    assert!(all.contains("credentials.json.bad"), "{all}");
    // Nothing was checked or written.
    assert!(env.requests().is_empty(), "{all}");
    assert!(settings(&env).get("lead").is_none());
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "{\"anthropic\": \"half-written"
    );
}

#[test]
fn setup_says_a_key_it_could_not_reach_its_provider_for_was_not_checked() {
    let env = Env::new();
    all_models(&env);
    // Nothing listens on port 1, so the check is dropped before any answer.
    let mut s = settings(&env);
    s["providers"]["anthropic"]["baseUrl"] = json!("http://127.0.0.1:1");
    fs::write(env.fusor_dir().join("settings.json"), s.to_string()).unwrap();
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    no_key_printed(&out);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("anthropic:"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(line.contains("could not be checked"), "{line}");
    assert!(line.contains("try again"), "{line}");
    assert!(!line.contains("refused"), "{line}");
}

// A shared symlink must not turn a Fusor save into an edit of Claude's settings.
#[test]
fn setup_does_not_write_through_a_link_to_the_claude_settings_file() {
    let env = Env::new();
    all_models(&env);
    let link = env.fusor_dir().join("settings.json");
    let mut shared = settings(&env);
    shared["updateCheck"] = json!(false);
    shared["output"] = json!({"capChars": 1234});
    let claude = env.home.path().join(".claude");
    fs::create_dir_all(&claude).unwrap();
    let target = claude.join("settings.json");
    fs::write(&target, shared.to_string()).unwrap();
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(target).unwrap(), shared.to_string());
}

#[test]
fn setup_writes_nothing_when_both_config_directories_name_the_same_folder() {
    let env = Env::new();
    all_models(&env);
    let dir = env.fusor_dir();
    let before = fs::read(settings_file(&env)).unwrap();
    let out = setup(
        &env,
        &[("CLAUDE_CONFIG_DIR", dir.to_str().unwrap())],
        &[],
        &format!("{TEST_KEY}\n\n\n"),
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    assert!(!dir.join("credentials.json").exists());
}

const FABLE: &str = "claude-fable-5-2";

/// Saves these models in `~/.fusor/settings.json`, beside the mock endpoints and one
/// other key, and returns the file's bytes.
fn save_models(env: &Env, lead: Option<&str>, sidekick: Option<&str>) -> Vec<u8> {
    let mut s = settings(env);
    s["output"] = json!({"capChars": 1234});
    if let Some(lead) = lead {
        s["lead"] = json!({"model": lead});
    }
    if let Some(sidekick) = sidekick {
        s["sidekick"] = json!({"model": sidekick, "keepRemoteCredentials": []});
    }
    let file = env.fusor_dir().join("settings.json");
    fs::write(&file, s.to_string()).unwrap();
    fs::read(file).unwrap()
}

const BOTH_KEYS: [(&str, &str); 2] = [
    ("ANTHROPIC_API_KEY", TEST_KEY),
    ("OPENAI_API_KEY", OPENAI_TEST_KEY),
];

// A pair chosen at the chat's question is not replaced by the recommended one: with an
// OpenAI key too, setup used to move the sidekick to OpenAI with no question asked.
#[test]
fn setup_keeps_saved_models_that_can_run_and_leaves_the_file_alone() {
    for args in [&["--non-interactive"][..], &[]] {
        let env = Env::new();
        all_models(&env);
        let before = save_models(
            &env,
            Some("anthropic:claude-opus-5-5"),
            Some("anthropic:claude-haiku-5-5"),
        );
        // Interactive setup asks only for the key that is not in the environment.
        let out = setup(&env, &BOTH_KEYS, args, "\n");
        let all = text(&out);
        assert_eq!(out.status.code(), Some(0), "{all}");
        let file = env.fusor_dir().join("settings.json");
        assert_eq!(fs::read(&file).unwrap(), before, "{all}");
        let kept = format!(
            "Keeping your saved models: lead anthropic:claude-opus-5-5, sidekick \
             anthropic:claude-haiku-5-5. Change them with lead.model and sidekick.model in {}.",
            file.display()
        );
        assert_eq!(all.lines().filter(|l| *l == kept).count(), 1, "{all}");
        assert!(
            all.contains(
                "Code goes to: anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5)"
            ),
            "{all}"
        );
        assert!(!all.contains("gpt-6-luna"), "{all}");
        assert!(!all.contains("Saved lead.model"), "{all}");
        assert!(!all.contains("Pairing:"), "{all}");
        no_key_printed(&out);
    }
}

#[test]
fn setup_fills_a_missing_sidekick_and_keeps_the_saved_lead() {
    let env = Env::new();
    serve_models(&env, &[OPUS, HAIKU, FABLE], &[LUNA], &[]);
    save_models(&env, Some("anthropic:claude-fable-5-2"), None);
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    let s = settings(&env);
    assert_eq!(s["lead"], json!({"model": "anthropic:claude-fable-5-2"}));
    assert_eq!(s["sidekick"], json!({"model": "openai:gpt-6-luna"}));
    assert_eq!(s["output"]["capChars"], 1234);
    assert!(
        all.contains("Keeping your saved lead: anthropic:claude-fable-5-2.\n"),
        "{all}"
    );
    assert!(
        all.contains(&format!(
            "Pairing: lead anthropic:{FABLE}, sidekick openai:gpt-6-luna\n"
        )),
        "{all}"
    );
    assert!(!all.contains("Replacing"), "{all}");
    assert!(all.contains("Saved sidekick.model to"), "{all}");
    assert!(!all.contains("Saved lead.model"), "{all}");
}

const SAVED_OPUS: &str = "anthropic:claude-opus-5-5";
const SAVED_HAIKU: &str = "anthropic:claude-haiku-5-5";

fn settings_file(env: &Env) -> std::path::PathBuf {
    env.fusor_dir().join("settings.json")
}

#[test]
fn setup_previews_the_mapping_before_saving_and_cancel_leaves_it_for_next_time() {
    let env = Env::new();
    serve_models(&env, &[OPUS, HAIKU, FABLE], &[LUNA], &[]);
    let original = json!({
        "model": "best",
        "effortLevel": "max",
        "autoCompactEnabled": false,
        "autoCompactWindow": 165000,
        "maxBudgetUsd": 0,
        "env": {
            "ANTHROPIC_DEFAULT_OPUS_MODEL": FABLE,
            "ANTHROPIC_API_KEY": "sk-ant-test-never-import",
            "OTHER": "unrelated-value"
        },
        "hooks": {"PreToolUse": "unsafe-command"}
    });
    env.write_claude_settings(original.clone());
    let claude = env.home.path().join(".claude/settings.json");
    let before = fs::read(settings_file(&env)).unwrap();
    let out = setup(
        &env,
        &[],
        &[],
        &format!("{TEST_KEY}\n{OPENAI_TEST_KEY}\n\nn\n"),
    );
    let all = text(&out);
    no_key_printed(&out);
    for shown in [
        "~/.claude/settings.json",
        "~/.fusor/settings.json",
        "best",
        "lead.model",
        "anthropic:claude-fable-5-2",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "modelAliases.opus",
        "effortLevel",
        "pairEffort",
        "max",
        "autoCompactEnabled",
        "false",
        "autoCompactWindow",
        "165000",
        "maxBudgetUsd",
    ] {
        assert!(all.contains(shown), "missing {shown}: {all}");
    }
    for forbidden in [
        "sk-ant-test-never-import",
        "unrelated-value",
        "unsafe-command",
    ] {
        assert!(!all.contains(forbidden), "{all}");
    }
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    assert!(!env.fusor_dir().join("credentials.json").exists());
    assert_eq!(fs::read_to_string(&claude).unwrap(), original.to_string());

    let out = setup(&env, &BOTH_KEYS, &[], "\ny\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let mut saved = settings(&env);
    assert_eq!(saved["lead"]["model"], "anthropic:claude-fable-5-2");
    assert_eq!(saved["sidekick"]["model"], "openai:gpt-6-luna");
    assert_eq!(saved["pairEffort"], "max");
    assert_eq!(saved["modelAliases"], json!({"opus": FABLE}));
    assert_eq!(saved["autoCompactEnabled"], false);
    assert_eq!(saved["autoCompactWindow"], 165000);
    assert_eq!(saved["maxBudgetUsd"], 0);
    for key in ["env", "hooks", "effortLevel", "model"] {
        assert!(saved.get(key).is_none());
    }
    assert_eq!(fs::read_to_string(&claude).unwrap(), original.to_string());

    saved.as_object_mut().unwrap().remove("pairEffort");
    fs::write(settings_file(&env), saved.to_string()).unwrap();
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!text(&out).contains("effortLevel"));
    assert_eq!(settings(&env), saved);
    assert_eq!(fs::read_to_string(&claude).unwrap(), original.to_string());
}

#[test]
fn setup_keeps_explicit_fusor_settings_and_only_brings_across_missing_values() {
    let env = Env::new();
    all_models(&env);
    let existing = json!({
        "model": "haiku", "sidekick": {"model":"none"},
        "effortLevel":"low", "autoCompactWindow": 180000, "maxBudgetUsd": 3,
        "modelAliases": {"opus": OPUS},
        "env": {"ANTHROPIC_DEFAULT_HAIKU_MODEL": HAIKU}
    });
    env.write_fusor_settings(existing);
    let mut expected = settings(&env);
    expected["autoCompactEnabled"] = json!(false);
    expected["modelAliases"]["haiku"] = json!(HAIKU);
    let original = json!({
        "model":"opus", "effortLevel":"high", "autoCompactEnabled":false,
        "autoCompactWindow":220000, "maxBudgetUsd":5,
        "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL": FABLE, "ANTHROPIC_DEFAULT_HAIKU_MODEL": FABLE}
    });
    env.write_claude_settings(original.clone());
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("ANTHROPIC_DEFAULT_HAIKU_MODEL"));
    assert_eq!(settings(&env), expected);
    assert_eq!(
        fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
        original.to_string()
    );
}

// Without the model screen there is one question about the pair, and no names to type.
#[test]
fn a_piped_setup_offers_its_own_pair_when_the_suggested_lead_is_unavailable() {
    let env = Env::new();
    all_models(&env);
    env.write_claude_settings(json!({"model":"fable", "effortLevel":"xhigh"}));
    let out = setup(&env, &BOTH_KEYS, &[], "\ny\n");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(all.contains(FABLE) && all.contains("not offered"), "{all}");
    assert!(all.contains("Save these defaults? [y/N] "), "{all}");
    let saved = settings(&env);
    assert_eq!(saved["lead"]["model"], SAVED_OPUS);
    assert_eq!(saved["sidekick"]["model"], "openai:gpt-6-luna");
    assert_eq!(saved["pairEffort"], "xhigh");

    let env = Env::new();
    serve_models(&env, &[HAIKU], &[], &[]);
    let before = fs::read(settings_file(&env)).unwrap();
    env.write_claude_settings(json!({"model":"fable"}));
    let out = setup(&env, &BOTH_KEYS, &[], "\ne\nhaiku\nnone\ny\n");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(
        all.contains("run fusor setup in a terminal that can show the model screen"),
        "{all}"
    );
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
}

#[test]
fn a_piped_setup_with_openai_alone_offers_astra_and_terra_and_saves_neither_unasked() {
    let env = Env::new();
    let models = ["gpt-6.3-astra", "gpt-6.1-terra", LUNA];
    serve_models(&env, &[], &models, &[]);
    let before = fs::read(settings_file(&env)).unwrap();
    // The first two lines skip the other keys.
    for answer in ["\n\n", "\n\nn\n"] {
        let out = setup(&env, &BOTH_KEYS[1..], &[], answer);
        let all = text(&out);
        assert_eq!(out.status.code(), Some(1), "{all}");
        assert!(
            all.contains("Code goes to: openai (lead gpt-6.3-astra, sidekick gpt-6.1-terra)\n"),
            "{all}"
        );
        assert!(all.contains("Save these models? [y/N] "), "{all}");
        assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    }
    let out = setup(&env, &BOTH_KEYS[1..], &["--non-interactive"], "y\ny\ny\n");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    let out = setup(&env, &BOTH_KEYS[1..], &[], "\n\ny\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let saved = settings(&env);
    assert_eq!(saved["lead"]["model"], "openai:gpt-6.3-astra");
    assert_eq!(saved["sidekick"]["model"], "openai:gpt-6.1-terra");
}

#[test]
fn a_piped_setup_with_openai_alone_offers_its_pair_beside_claude_code_settings() {
    for claude in [
        json!({"effortLevel":"high"}),
        json!({"maxBudgetUsd":7}),
        json!({"model":"default"}),
        json!({"model":"sonnet"}),
    ] {
        let env = Env::new();
        serve_models(&env, &[], &["gpt-6.3-astra", "gpt-6.1-terra", LUNA], &[]);
        env.write_claude_settings(claude.clone());
        let before = fs::read(settings_file(&env)).unwrap();
        let credentials = env.fusor_dir().join("credentials.json");
        let typed = |answer| format!("\n{OPENAI_TEST_KEY}\n\n{answer}");
        // No is the answer without one.
        let out = setup(&env, &[], &[], &typed("\n"));
        let all = text(&out);
        assert_eq!(out.status.code(), Some(1), "{all}");
        assert!(
            all.contains("Code goes to: openai (lead gpt-6.3-astra, sidekick gpt-6.1-terra)\n"),
            "{claude}: {all}"
        );
        assert!(all.contains("Save these defaults? [y/N] "), "{all}");
        assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
        assert!(!credentials.exists());

        let keys = &BOTH_KEYS[1..];
        let out = setup(&env, keys, &["--non-interactive"], "y\ny\ny\n");
        assert!(!text(&out).contains("gpt-6.3-astra"), "{}", text(&out));

        let env = Env::new();
        serve_models(&env, &[], &["gpt-6.3-astra", "gpt-6.1-terra", LUNA], &[]);
        env.write_claude_settings(claude.clone());
        let out = setup(&env, &[], &[], &typed("y\n"));
        assert_eq!(out.status.code(), Some(0), "{claude}: {}", text(&out));
        no_key_printed(&out);
        let saved = settings(&env);
        assert_eq!(saved["lead"]["model"], "openai:gpt-6.3-astra", "{claude}");
        assert_eq!(saved["sidekick"]["model"], "openai:gpt-6.1-terra");
        assert_eq!(saved.get("pairEffort"), claude.get("effortLevel"));
        assert_eq!(saved.get("maxBudgetUsd"), claude.get("maxBudgetUsd"));
        let stored: Value =
            serde_json::from_slice(&fs::read(env.fusor_dir().join("credentials.json")).unwrap())
                .unwrap();
        assert_eq!(stored, json!({"openai": OPENAI_TEST_KEY}));
    }
}

/// The question that a setup without the screen ends with, with and without settings from
/// Claude Code to show beside it.
const OFFERS: [(Option<&str>, &str); 3] = [
    (None, "Save these models? [y/N] "),
    (Some("effortLevel"), "Save these defaults? [y/N] "),
    (Some("model"), "Save these defaults? [y/N] "),
];

fn claude_offer(env: &Env, key: Option<&str>) {
    match key {
        Some("model") => env.write_claude_settings(json!({"model":"default"})),
        Some(key) => env.write_claude_settings(json!({key:"high"})),
        None => {}
    }
}

#[test]
fn a_piped_setup_offers_another_pair_when_the_default_pairing_cannot_run() {
    for (claude, question) in OFFERS {
        let start = || {
            let env = Env::new();
            serve_models(&env, &[OPUS, HAIKU], &["gpt-6.1-terra"], &[]);
            claude_offer(&env, claude);
            env
        };
        let env = start();
        let before = fs::read(settings_file(&env)).unwrap();
        let typed = |answer| format!("{TEST_KEY}\n{OPENAI_TEST_KEY}\n\n{answer}");
        let out = setup(&env, &[], &[], &typed("n\n"));
        let all = text(&out);
        assert_eq!(out.status.code(), Some(1), "{all}");
        assert!(
            all.contains(
                "Code goes to: anthropic (lead claude-opus-5-5), openai (sidekick gpt-6.1-terra)\n"
            ) && all.contains(question),
            "{all}"
        );
        assert_eq!(
            all.contains(
                "No default pairing can run with this access. Answer y to save these models."
            ),
            claude == Some("model"),
            "{all}"
        );
        assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
        // The review of Claude Code's settings covers the keys, and says so.
        let kept = env.fusor_dir().join("credentials.json").exists();
        assert_eq!(kept, claude.is_none(), "{all}");
        assert_eq!(all.contains("No settings or keys saved."), !kept, "{all}");

        let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "y\ny\n");
        assert!(!text(&out).contains("terra"), "{}", text(&out));
        assert!(settings(&env).get("sidekick").is_none());

        let env = start();
        let out = setup(&env, &BOTH_KEYS, &[], "\ny\n");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let saved = settings(&env);
        assert_eq!(saved["lead"]["model"], SAVED_OPUS);
        assert_eq!(saved["sidekick"]["model"], "openai:gpt-6.1-terra");
    }

    // With a saved role the pair is not the person's whole choice, so nothing is offered.
    let env = Env::new();
    serve_models(&env, &[OPUS, HAIKU], &["gpt-6.1-terra"], &[]);
    save_models(&env, Some(SAVED_OPUS), None);
    let out = setup(&env, &BOTH_KEYS, &[], "\ny\n");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(!text(&out).contains("terra"), "{}", text(&out));
}

#[test]
fn a_piped_setup_offers_one_usable_model_as_a_lead_working_alone() {
    for (claude, question) in OFFERS {
        let env = Env::new();
        serve_models(&env, &[], &[LUNA], &[]);
        claude_offer(&env, claude);
        let before = fs::read(settings_file(&env)).unwrap();
        for (answer, code) in [("\n\n\n", 1), ("\n\ny\n", 0)] {
            assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
            let out = setup(&env, &BOTH_KEYS[1..], &[], answer);
            let all = text(&out);
            assert_eq!(out.status.code(), Some(code), "{all}");
            assert!(
                all.contains(
                    "Code goes to: openai (lead gpt-6-luna)\nNo sidekick: the lead works alone.\n"
                ) && all.contains(question),
                "{all}"
            );
        }
        let saved = settings(&env);
        assert_eq!(saved["lead"]["model"], "openai:gpt-6-luna");
        assert_eq!(saved["sidekick"]["model"], "none");
    }
}

#[test]
fn setup_does_not_run_a_saved_role_whose_alias_is_refused() {
    let claude = json!({"env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"a bad id"}});
    for (lead, sidekick, role) in [("opus", HAIKU, "lead"), (OPUS, "opus", "sidekick")] {
        for (cap, args) in [
            (false, &[][..]),
            (false, &["--non-interactive"]),
            (true, &["--non-interactive"]),
        ] {
            let env = Env::new();
            all_models(&env);
            let full = |m: &str| match m {
                "opus" => m.to_owned(),
                _ => format!("anthropic:{m}"),
            };
            let before = save_models(&env, Some(&full(lead)), Some(&full(sidekick)));
            let mut claude = claude.clone();
            if cap {
                claude["maxBudgetUsd"] = json!(7);
            }
            env.write_claude_settings(claude);
            let out = setup(&env, &BOTH_KEYS[..1], args, "\n\n\n");
            let all = text(&out);
            assert_eq!(out.status.code(), Some(1), "{role} {args:?}: {all}");
            assert!(
                all.contains(&format!(
                    "our saved {role} opus cannot run: Fusor cannot use alias opus (anthropic:a bad \
                     id). Fusor skipped env.ANTHROPIC_DEFAULT_OPUS_MODEL in \
                     ~/.claude/settings.json because it contains whitespace"
                )) || all.contains(&format!("Kept your saved {role} opus, which cannot run: Fusor \
                     cannot use alias opus (anthropic:a bad id).")),
                "{all}"
            );
            assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
        }
    }
}

#[test]
fn unattended_setup_keeps_the_imported_effort_on_the_lead_alone() {
    let env = Env::new();
    all_models(&env);
    save_models(&env, Some(SAVED_OPUS), Some(SAVED_HAIKU));
    let mut expected = settings(&env);
    expected["effortLevel"] = json!("max");
    let original = json!({"effortLevel":"max"});
    env.write_claude_settings(original.clone());
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert_eq!(settings(&env), expected, "{all}");
    assert!(
        all.contains("effortLevel")
            && !all.contains("pairEffort")
            && !all.contains("Shared effort"),
        "{all}"
    );
    assert_eq!(
        fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
        original.to_string()
    );
}

#[test]
fn unattended_setup_leaves_an_unresolvable_lead_pending_and_saves_independent_settings() {
    let env = Env::new();
    all_models(&env);
    let original = json!({"model":"bogus-model", "maxBudgetUsd":0, "effortLevel":"high"});
    env.write_claude_settings(original.clone());
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.lines().any(|line| line.contains("bogus-model")
            && line.contains("names no provider")
            && line.contains("pending")),
        "{all}"
    );
    let saved = settings(&env);
    assert!(
        saved.get("lead").is_none() && saved.get("sidekick").is_none(),
        "{saved}"
    );
    assert_eq!(saved["maxBudgetUsd"], 0);
    assert_eq!(saved["effortLevel"], "high");
    assert_eq!(
        fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
        original.to_string()
    );

    env.write_claude_settings(json!({"model":"haiku", "maxBudgetUsd":4}));
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(settings(&env)["lead"]["model"], SAVED_HAIKU);
    assert_eq!(settings(&env)["maxBudgetUsd"], 0);
}

fn setup_repairs_a_saved_lead_with_an_import(args: &[&str], stdin: &str) {
    for import in [false, true] {
        let env = Env::new();
        all_models(&env);
        let unpriced = "anthropic:claude-unpriced-9-9";
        save_models(&env, Some(unpriced), Some("haiku"));
        let mut expected = settings(&env);
        expected["lead"]["model"] = json!(SAVED_OPUS);
        if import {
            env.write_claude_settings(json!({"maxBudgetUsd":5}));
            expected["maxBudgetUsd"] = json!(5);
        }
        let out = setup(&env, &BOTH_KEYS, args, stdin);
        let all = text(&out);
        assert!(out.status.success(), "import={import}: {all}");
        assert_eq!(settings(&env), expected, "{all}");
        assert!(
            all.contains(unpriced) && all.contains("no price") && all.contains(SAVED_OPUS),
            "{all}"
        );
    }
}

#[test]
fn interactive_setup_repairs_a_saved_lead_with_an_import() {
    setup_repairs_a_saved_lead_with_an_import(&[], "\ny\n");
}

#[test]
fn unattended_setup_repairs_a_saved_lead_with_an_import() {
    setup_repairs_a_saved_lead_with_an_import(&["--non-interactive"], "");
}

#[test]
fn an_import_does_not_authorize_moving_a_saved_model_to_a_different_provider() {
    let env = Env::new();
    all_models(&env);
    let before = save_models(
        &env,
        Some(SAVED_OPUS),
        Some("anthropic:claude-unpriced-9-9"),
    );
    env.write_claude_settings(json!({"maxBudgetUsd":5}));
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    let out = setup(&env, &BOTH_KEYS, &[], "\ny\n");
    assert!(out.status.success(), "{}", text(&out));
    let saved = settings(&env);
    assert_eq!(saved["sidekick"]["model"], "openai:gpt-6-luna");
    assert_eq!(saved["lead"]["model"], SAVED_OPUS);
    assert_eq!(saved["maxBudgetUsd"], 5);
}

#[test]
fn setup_can_cancel_the_repair_and_the_import_together() {
    let env = Env::new();
    all_models(&env);
    let before = save_models(&env, Some("anthropic:claude-unpriced-9-9"), Some("haiku"));
    env.write_claude_settings(json!({"maxBudgetUsd":5}));
    let out = setup(&env, &BOTH_KEYS, &[], "\nn\n");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("Save these defaults?"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    assert!(!env.fusor_dir().join("settings-import.json").exists());
}

#[test]
fn unattended_setup_leaves_an_unavailable_lead_pending_for_the_next_run() {
    let env = Env::new();
    all_models(&env);
    let original = json!({"model":"fable", "maxBudgetUsd":0});
    env.write_claude_settings(original.clone());
    let file = env.home.path().join(".claude/settings.json");
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert!(all.contains(FABLE) && all.contains("not offered"), "{all}");
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pending"),
        "{all}"
    );
    let saved = settings(&env);
    assert!(saved.get("lead").is_none(), "{all}");
    assert_eq!(saved["maxBudgetUsd"], 0);
    assert_eq!(fs::read_to_string(&file).unwrap(), original.to_string());

    // No Anthropic key, and no default pairing to offer instead.
    let out = setup(&env, &BOTH_KEYS[1..], &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(
        all.contains(FABLE) && all.contains("no Anthropic API key"),
        "{all}"
    );
    assert_eq!(settings(&env), saved);

    // The same key now has access to Fable.
    env.rt.block_on(env.mock.reset());
    serve_models(&env, &[OPUS, HAIKU, FABLE], &[LUNA], &[]);
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        settings(&env)["lead"]["model"],
        format!("anthropic:{FABLE}")
    );
    assert_eq!(fs::read_to_string(file).unwrap(), original.to_string());
}

#[test]
fn setup_does_not_pin_the_pairings_lead_for_a_default_claude_choice() {
    for name in ["default", "opusplan"] {
        for args in [&["--non-interactive"][..], &[]] {
            let env = Env::new();
            all_models(&env);
            let original = json!({"model":name});
            env.write_claude_settings(original.clone());
            let before = fs::read(settings_file(&env)).unwrap();
            let out = setup(&env, &BOTH_KEYS, args, "\ny\n");
            let all = text(&out);
            assert!(out.status.success(), "{all}");
            assert!(settings(&env).get("lead").is_none(), "{name}: {all}");
            assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
            assert!(all.contains(name), "{all}");
            assert!(!all.contains("Saved defaults to"), "{all}");
            let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
            let all = text(&out);
            assert!(out.status.success(), "{all}");
            assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
            assert!(!all.contains("Saved defaults to"), "{all}");
            assert_eq!(
                fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
                original.to_string()
            );
        }
    }
}

#[test]
fn unattended_setup_keeps_the_route_and_window_request_on_a_second_setup() {
    let env = Env::new();
    all_models(&env);
    let original = json!({"model":"opus[1m]"});
    env.write_claude_settings(original.clone());
    for first in [true, false] {
        let out = setup(
            &env,
            &[("OPENROUTER_API_KEY", OPENROUTER_TEST_KEY)],
            &["--non-interactive"],
            "",
        );
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        assert_eq!(text(&out).contains("~/.claude/settings.json"), first);
        assert_eq!(
            settings(&env)["lead"]["model"],
            "openrouter:anthropic/claude-opus-5.5[1m]"
        );
        assert_eq!(
            fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
            original.to_string()
        );
    }
}

// A check that got no answer says nothing about the key. The saved pair is kept, and
// setup says it was not checked.
#[test]
fn setup_keeps_saved_models_at_a_provider_it_could_not_reach() {
    let env = Env::new();
    all_models(&env);
    let mut s = settings(&env);
    // Nothing listens on port 1.
    s["providers"]["anthropic"]["baseUrl"] = json!("http://127.0.0.1:1");
    s["lead"] = json!({"model": SAVED_OPUS});
    s["sidekick"] = json!({"model": SAVED_HAIKU});
    fs::write(settings_file(&env), s.to_string()).unwrap();
    let before = fs::read(settings_file(&env)).unwrap();
    let keys = [
        ("ANTHROPIC_API_KEY", TEST_KEY),
        ("OPENROUTER_API_KEY", OPENROUTER_TEST_KEY),
    ];
    let out = setup(&env, &keys, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
    assert!(all.contains("could not be checked"), "{all}");
    for role in ["lead", "sidekick"] {
        let line =
            format!("Your saved {role} was not checked, because Anthropic could not be reached.\n");
        assert_eq!(all.matches(&line).count(), 1, "{all}");
    }
    assert!(
        all.contains("Keeping your saved models: lead anthropic:claude-opus-5-5, sidekick"),
        "{all}"
    );
    assert!(
        all.contains("Code goes to: anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5)"),
        "{all}"
    );
    for wrong in ["Replacing", "openrouter:anthropic", "no working"] {
        assert!(!all.contains(wrong), "{all}");
    }
}

/// Saved Opus and Haiku at Anthropic, an Anthropic key its provider refuses and an
/// OpenRouter key that works: the recommended pair is at another destination.
fn refused_anthropic(args: &[&str], stdin: &str) -> (Env, Vec<u8>, Output) {
    let env = Env::new();
    all_models(&env);
    let before = save_models(&env, Some(SAVED_OPUS), Some(SAVED_HAIKU));
    let keys = [
        ("ANTHROPIC_API_KEY", "sk-ant-FAKE-refused"),
        ("OPENROUTER_API_KEY", OPENROUTER_TEST_KEY),
    ];
    let out = setup(&env, &keys, args, stdin);
    (env, before, out)
}

fn kept_line(role: &str, saved: &str, new: &str, fix: &str) -> String {
    format!(
        "Kept your saved {role} {saved}, which cannot run: no working Anthropic key was found. \
         Setup did not replace it with {new}, because that sends code somewhere else. {fix}\n"
    )
}

#[test]
fn non_interactive_setup_moves_no_code_to_a_new_destination() {
    let (env, before, out) = refused_anthropic(&["--non-interactive"], "y\ny\ny\n");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
    let file = settings_file(&env);
    for (role, saved, new) in [
        ("lead", SAVED_OPUS, "openrouter:anthropic/claude-opus-5.5"),
        ("sidekick", SAVED_HAIKU, "openrouter:openai/gpt-6-luna"),
    ] {
        let fix = format!(
            "Set ANTHROPIC_API_KEY to a working key, or change {role}.model in {}.",
            file.display()
        );
        let line = kept_line(role, saved, new, &fix);
        assert_eq!(all.matches(&line).count(), 1, "{all}");
    }
    for wrong in ["Replacing", "Code goes to", "Pairing:", "Saved ", "[y/N]"] {
        assert!(!all.contains(wrong), "{all}");
    }
}

#[test]
fn setup_asks_before_moving_a_saved_model_to_another_destination() {
    let question = "Your saved lead anthropic:claude-opus-5-5 cannot run: no working Anthropic key \
                    was found.\n\
                    Your saved sidekick anthropic:claude-haiku-5-5 cannot run: no working Anthropic \
                    key was found.\n\
                    Replace the lead with openrouter:anthropic/claude-opus-5.5 and the sidekick \
                    with openrouter:openai/gpt-6-luna? Code would then go to: openrouter (lead \
                    anthropic/claude-opus-5.5, sidekick openai/gpt-6-luna). [y/N] ";
    // The first line answers the OpenAI key prompt. No is the default.
    for no in ["\n\n", "\nn\n", "\nmaybe\n", "\n"] {
        let (env, before, out) = refused_anthropic(&[], no);
        let all = text(&out);
        assert_eq!(out.status.code(), Some(1), "{no:?}: {all}");
        assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
        let asked = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains(&question[..question.find("Replace the").unwrap()]),
            "{asked}"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains(&question[question.find("Replace the").unwrap()..]),
            "{asked}"
        );
        assert!(
            all.contains("Kept your saved lead anthropic:claude-opus-5-5,"),
            "{all}"
        );
        assert!(
            all.contains("Kept your saved sidekick anthropic:claude-haiku-5-5,"),
            "{all}"
        );
        for wrong in ["Replacing", "Code goes to:", "Pairing:", "Saved "] {
            assert!(!all.contains(wrong), "{all}");
        }
    }
    for yes in ["\ny\n", "\nYES\n"] {
        let (env, _, out) = refused_anthropic(&[], yes);
        let all = text(&out);
        assert_eq!(out.status.code(), Some(0), "{all}");
        let s = settings(&env);
        assert_eq!(
            s["lead"],
            json!({"model": "openrouter:anthropic/claude-opus-5.5"})
        );
        assert_eq!(
            s["sidekick"],
            json!({"model": "openrouter:openai/gpt-6-luna", "keepRemoteCredentials": []})
        );
        assert_eq!(s["output"]["capChars"], 1234);
        assert!(all.contains("[y/N] "), "{all}");
        assert!(
            all.contains(
                "Code goes to: openrouter (lead anthropic/claude-opus-5.5, sidekick \
                 openai/gpt-6-luna)\n"
            ),
            "{all}"
        );
        assert!(
            all.contains("Saved lead.model and sidekick.model to"),
            "{all}"
        );
        assert!(!all.contains("Kept your saved"), "{all}");
    }
}

// A saved model with no price row cannot run, and the recommended one is at the same
// provider: setup replaces it and says so, and leaves the other role as it is stored.
#[test]
fn setup_replaces_a_saved_model_at_the_same_destination_and_says_why() {
    let env = Env::new();
    all_models(&env);
    let unpriced = "anthropic:claude-unpriced-9-9";
    save_models(&env, Some(unpriced), Some("haiku"));
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    let s = settings(&env);
    assert_eq!(s["lead"], json!({"model": SAVED_OPUS}));
    assert_eq!(
        s["sidekick"],
        json!({"model": "haiku", "keepRemoteCredentials": []})
    );
    assert!(
        all.contains(&format!(
            "Replacing your saved lead {unpriced} with {SAVED_OPUS}: it has no price row, so \
             Fusor cannot price its turns.\n"
        )),
        "{all}"
    );
    assert!(
        all.contains("Keeping your saved sidekick: haiku (anthropic:claude-haiku-5-5).\n"),
        "{all}"
    );
    assert!(all.contains("Saved lead.model to"), "{all}");
    assert!(
        all.contains(
            "Pairing: lead anthropic:claude-opus-5-5, sidekick anthropic:claude-haiku-5-5\n"
        ),
        "{all}"
    );
}

// A saved `default` names no model of its own: a launch runs the recommended lead for
// it, so writing that lead changes no destination.
#[test]
fn setup_replaces_a_saved_default_with_the_model_it_stands_for() {
    let env = Env::new();
    all_models(&env);
    save_models(&env, Some("default"), Some(SAVED_HAIKU));
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(settings(&env)["lead"], json!({"model": SAVED_OPUS}));
    assert!(
        all.contains(&format!(
            "Replacing your saved lead default with {SAVED_OPUS}: it names no one model.\n"
        )),
        "{all}"
    );
}

#[test]
fn setup_keeps_a_saved_model_whose_provider_is_not_in_this_build_and_exits_1() {
    let env = Env::new();
    all_models(&env);
    let before = save_models(&env, Some("local:llama"), Some(SAVED_HAIKU));
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
    assert!(
        all.contains(&format!(
            "Kept your saved lead local:llama, which cannot run: its provider is not in this \
             build. Setup did not replace it with {SAVED_OPUS}, because that sends code somewhere \
             else. Change lead.model in {}.\n",
            settings_file(&env).display()
        )),
        "{all}"
    );
}

// Aliases are kept as they are stored, and shown with what they name today.
#[test]
fn setup_keeps_saved_aliases_as_stored() {
    let env = Env::new();
    all_models(&env);
    let before = save_models(&env, Some("opus"), Some("haiku"));
    let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
    assert!(
        all.contains(
            "Keeping your saved models: lead opus (anthropic:claude-opus-5-5), sidekick haiku \
             (anthropic:claude-haiku-5-5). Change them with"
        ),
        "{all}"
    );
}

// Writing the other role must not turn a kept alias into the model it names today:
// without the variable it would name another model later.
#[test]
fn setup_leaves_a_kept_alias_as_stored_when_it_writes_the_other_role() {
    let env = Env::new();
    serve_models(&env, &[OPUS, HAIKU, FABLE], &[LUNA], &[]);
    save_models(&env, Some("opus"), None);
    let keys = [
        BOTH_KEYS[0],
        BOTH_KEYS[1],
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", FABLE),
    ];
    let out = setup(&env, &keys, &["--non-interactive"], "");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    let s = settings(&env);
    assert_eq!(s["lead"], json!({"model": "opus"}));
    assert_eq!(s["sidekick"], json!({"model": "openai:gpt-6-luna"}));
    assert!(
        all.contains("Keeping your saved lead: opus (anthropic:claude-fable-5-2).\n"),
        "{all}"
    );
    assert!(all.contains("Saved sidekick.model to"), "{all}");
}

// A kept model is checked against its provider's own list, as the recommended pair is.
#[test]
fn setup_says_a_saved_model_is_retired_or_not_offered_and_exits_1() {
    for (lists, line) in [
        (
            &["claude-opus-6-0", HAIKU][..],
            "model claude-opus-5-5 is retired; try claude-opus-6-0\n",
        ),
        (
            &[OPUS][..],
            "model claude-haiku-5-5 is not offered to this anthropic key; pick another with \
             --model or --sidekick-model\n",
        ),
    ] {
        let env = Env::new();
        serve_models(&env, lists, &[LUNA], &[]);
        let before = save_models(&env, Some(SAVED_OPUS), Some(SAVED_HAIKU));
        let out = setup(&env, &BOTH_KEYS, &["--non-interactive"], "");
        let all = text(&out);
        assert_eq!(out.status.code(), Some(1), "{all}");
        assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
        assert_eq!(all.matches(line).count(), 1, "{all}");
        for wrong in ["Keeping your saved models", "Code goes to", "Saved "] {
            assert!(!all.contains(wrong), "{all}");
        }
    }
}

// The line names the key that is not an object, where it used to say the file was not one.
#[test]
fn setup_names_a_lead_that_is_not_an_object() {
    let env = Env::new();
    all_models(&env);
    let mut s = settings(&env);
    s["lead"] = json!("opus");
    fs::write(settings_file(&env), s.to_string()).unwrap();
    let before = fs::read(settings_file(&env)).unwrap();
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before);
    assert!(
        all.contains(&format!(
            "Could not save the pairing: lead in {} is not an object; fix or remove it and run \
             fusor setup again\n",
            settings_file(&env).canonicalize().unwrap().display()
        )),
        "{all}"
    );
}

// A saved name that cannot be read as a model sends code nowhere Fusor can name, so its
// replacement is the person's to make.
#[test]
fn setup_keeps_a_saved_name_it_cannot_read_and_exits_1() {
    let env = Env::new();
    all_models(&env);
    let before = save_models(&env, Some("nosuch:model"), Some(SAVED_HAIKU));
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert_eq!(fs::read(settings_file(&env)).unwrap(), before, "{all}");
    assert!(
        all.contains("Kept your saved lead nosuch:model, which cannot run: "),
        "{all}"
    );
    assert!(
        all.contains(&format!(
            "because that sends code somewhere else. Change lead.model in {}.\n",
            settings_file(&env).display()
        )),
        "{all}"
    );
}
