//! `fusor setup`: finds or asks for keys, tests each against a mock of its provider's model
//! list, picks the pairing, writes it, and says where code goes and what is not available.

mod common;

use std::fs;
use std::io::Write;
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
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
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

// A `~/.fusor/settings.json` that is a link is written through the link, whatever file
// it names: here the person keeps one settings file for both tools.
#[test]
fn setup_writes_through_a_link_to_the_claude_settings_file() {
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
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let saved: Value = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
    assert_eq!(saved["lead"]["model"], "anthropic:claude-opus-5-5");
    assert_eq!(saved["sidekick"]["model"], "anthropic:claude-haiku-5-5");
    assert_eq!(saved["output"]["capChars"], 1234);
    assert_eq!(saved["updateCheck"], false);
    assert_eq!(saved["providers"], shared["providers"]);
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
    all_models(&env);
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
    assert!(
        all.contains("Saved lead.model and sidekick.model to"),
        "{all}"
    );
}

#[test]
fn setup_replaces_a_saved_lead_that_cannot_run_and_says_why() {
    let env = Env::new();
    all_models(&env);
    save_models(
        &env,
        Some("openai:gpt-6-luna"),
        Some("anthropic:claude-haiku-5-5"),
    );
    let out = setup(
        &env,
        &[("ANTHROPIC_API_KEY", TEST_KEY)],
        &["--non-interactive"],
        "",
    );
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    let s = settings(&env);
    assert_eq!(s["lead"], json!({"model": "anthropic:claude-opus-5-5"}));
    assert_eq!(
        s["sidekick"],
        json!({"model": "anthropic:claude-haiku-5-5", "keepRemoteCredentials": []})
    );
    assert_eq!(s["output"]["capChars"], 1234);
    assert!(
        all.contains(
            "Replacing your saved lead openai:gpt-6-luna with anthropic:claude-opus-5-5: \
             no working OpenAI key was found.\n"
        ),
        "{all}"
    );
    assert!(
        all.contains("Keeping your saved sidekick: anthropic:claude-haiku-5-5.\n"),
        "{all}"
    );
    assert!(
        all.contains("Saved lead.model and sidekick.model to"),
        "{all}"
    );
}
