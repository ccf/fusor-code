use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;

const FIRST_KEY: &str = "Anthropic API key (Enter to skip):";
/// The end of the keys on the model screen before the first chat, where Esc starts it.
const FIRST_MODELS: &str = "Enter save · s just once · Esc start";
/// The same where the launch cannot start without an answer.
const FIRST_MODELS_NEEDED: &str = "Enter save · s just once · Esc quit";
/// The title of that screen. The reader draws it a cell at a time, so one word is the mark
/// of one drawing.
const CHOOSE: &str = "Choose";

/// A home with both default models saved, for a test that is not about a first run.
fn saved_defaults(home: Arc<TempDir>) -> Arc<TempDir> {
    Rig::seed(&home);
    home
}

#[test]
fn openai_auth_overrides_bad_home_auth_in_both_resume_picker_checks() {
    let home = Rig::home(false, vec![]);
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let project = home.path().join("project");
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"providers":{"openai":{"auth":"invalid"}}}"#,
    )
    .unwrap();
    // --model runs the pre-trust check. The empty picker proves find also got the flag.
    let args = [&CHAT[..], &["--resume", "--openai-auth", "api-key"]].concat();
    let mut rig = Rig::bare_fresh(
        home,
        &project,
        &args,
        &[],
        "no earlier session in this folder",
    );
    rig.wait_for_exit(0);
}

fn save_rig_sign_in(dir: &Path) {
    use std::os::unix::fs::OpenOptionsExt;

    let file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("chatgpt-auth.json"))
        .unwrap();
    let record = json!({
        "version":1, "issuer":"https://auth.openai.com", "state":"signed_in",
        "account":{"sub":"fake-sub","email":null}, "clients":{"fake-sub":"fake-client"},
        "pending_client":null, "plan_usage":true, "notice_shown":false,
        "tokens":{"access_token":"fake-access", "refresh_token":"fake-refresh",
            "scope":"chatgpt.tokens.use.direct", "expires_at":"2099-01-01T00:00:00Z",
            "earliest_refresh_at":"2099-01-01T00:00:00Z", "refresh_issued_at":"2026-01-01T00:00:00Z"}
    });
    serde_json::to_writer(file, &record).unwrap();
}

#[test]
fn the_chat_shows_one_plan_notice_after_the_clear() {
    let home = Rig::home(false, vec![]);
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let dir = home.path().join(".fusor");
    fs::write(dir.join("signin-rig"), "").unwrap();
    save_rig_sign_in(&dir);
    for (cols, capped) in [(100, false), (120, true)] {
        let mut cmd = CommandBuilder::new(fusor());
        cmd.args(["--trust", "--no-delegate", "--model", "openai:gpt-6-luna"]);
        if capped {
            cmd.args(["--max-budget-usd", "1"]);
        }
        let mut rig = Rig::start_command(
            open(cols),
            None,
            home.clone(),
            home.path().join("project"),
            cmd,
            &[("FUSOR_RIG_SIGNIN", "lead-limit")],
            READY,
        );

        one_notice(&rig, capped, false);
        // At 100 columns the URL fits on its own row. Select through 'usage' only.
        if cols == 100 {
            let vt = rig.parser.screen();
            let row = vt
                .rows(0, cols)
                .position(|r| r.contains("https://"))
                .unwrap() as u16;
            assert_eq!(
                vt.contents_between(row, 2, row, 2 + 34),
                "https://chatgpt.com/settings/usage"
            );
        }
        rig.quit();
    }
}

#[test]
fn astra_starts_a_solo_chat_by_id_or_alias() {
    for model in ["openai:gpt-6.3-astra", "astra"] {
        let home = Rig::home(false, vec![reply("from Astra")]);
        let project = home.path().join("project");
        let mut rig = Rig::bare_fresh(
            home,
            &project,
            &["--trust", "--model", model, "--no-delegate"],
            &[("OPENAI_API_KEY", "sk-FAKE-openai")],
            READY,
        );
        rig.ready_with("GPT-6.3 Astra");
        rig.assert_launch_row("Lead GPT-6.3 Astra OpenAI API key --model");
        rig.assert_launch_row("Sidekick None --no-delegate");
        rig.assert_launch_row("Critic None");
        rig.see("No sidekick");
        rig.check_status(&["Critic None built-in default"]);
        rig.send("hello\r");
        rig.see("from Astra");
        rig.quit();
    }
}

fn with_repository_critic(lead: Vec<Value>, path: &str, extra: &[&str]) -> Rig {
    let home = Rig::home(false, lead);
    trust::commit(&home);
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("settings.json"), r#"{"critic":{"model":"astra"}}"#).unwrap();
    let critic = home.path().join("critic.json");
    let finding = json!({"findings":[{"path":path, "line":1,
        "severity":"major", "problem":"Returns an expired entry."}]});
    fs::write(
        &critic,
        serde_json::to_vec(&(false, vec![reply(&finding.to_string())])).unwrap(),
    )
    .unwrap();
    let rig = repository_chat(
        &home,
        &[&["--model", "opus", "--no-delegate"][..], extra].concat(),
        &[
            KEY,
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", critic.to_str().unwrap()),
        ],
    );
    rig.assert_launch_row("Critic GPT-6.3 Astra OpenAI API key .fusor/settings.json");
    rig.assert_launch_row("Your code goes to Anthropic and OpenAI.");
    rig
}

#[test]
fn clear_announces_the_return_of_a_repository_critic_once() {
    let mut rig = with_repository_critic(vec![], "/draft", &[]);
    rig.send("/model critic none\r");
    rig.see("Critic    None  session");
    rig.check_status(&["Critic None session"]);
    for changed in [true, false] {
        rig.clear_chat();
        let history = rig.screen_with_history();
        let (_, chat) = history.rsplit_once("── New chat ").unwrap();
        let text = chat.split_whitespace().collect::<Vec<_>>().join(" ");
        for line in [
            "Critic GPT-6.3 Astra OpenAI API key .fusor/settings.json",
            "Your code goes to Anthropic and OpenAI.",
        ] {
            assert_eq!(text.matches(line).count(), usize::from(changed), "{chat}");
        }
    }
    rig.quit();
}

#[test]
fn a_trusted_repository_critic_reviews_a_draft_by_default() {
    let mut rig = with_repository_critic(
        vec![reply("private first draft"), reply("Corrected answer.")],
        "/draft",
        &[],
    );
    rig.check_status(&[
        "Critic GPT-6.3 Astra high effort · context review OpenAI API key, set in .fusor/settings.json",
        "Where your code goes Anthropic the lead claude-opus-5-5 OpenAI the critic gpt-6.3-astra",
    ]);
    rig.send("hello\r");
    rig.see("Corrected answer.");
    rig.see(READY);
    assert!(!rig.output.contains("private first draft"));
    rig.quit();
}

#[test]
fn a_solo_critic_reviews_the_edit_before_the_answer_reaches_chat() {
    let edit = |id, value| {
        json!({"type":"tool_use", "id":id, "name":"Bash",
        "input":{"command":format!("echo {value} > expiry.txt")}})
    };
    let mut rig = with_repository_critic(
        vec![
            edit("write", "expired"),
            reply("private first draft"),
            edit("fix", "fixed"),
            reply("Checked the fix."),
        ],
        "expiry.txt",
        &[
            "--critic-depth",
            "diff",
            "--permission-mode",
            "bypassPermissions",
        ],
    );
    rig.send("Fix the expiry check.\r");
    rig.see("Checked the fix.");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert!(
        history.contains("Critic found 1 major issue. The lead will check it."),
        "{history}"
    );
    assert!(!rig.output.contains("private first draft"));
    assert_eq!(
        fs::read_to_string(rig.project.join("expiry.txt")).unwrap(),
        "fixed\n"
    );
    rig.quit();
}

#[test]
fn a_critic_picked_in_chat_reviews_from_the_next_request_and_returns_on_resume() {
    let write = |id, file: &str| {
        json!({"type":"tool_use", "id":id, "name":"Bash",
            "input":{"command":format!("echo {file} > {file}.txt")}})
    };
    let home = Rig::home(
        false,
        vec![
            write("one", "before"),
            reply("No critic yet."),
            write("two", "after"),
            reply("Reviewed answer."),
        ],
    );
    trust::commit(&home);
    let critic = home.path().join("critic.json");
    let clean = reply(&json!({"findings":[]}).to_string());
    fs::write(&critic, serde_json::to_vec(&(false, vec![clean])).unwrap()).unwrap();
    let flags = [
        "--model",
        "opus",
        "--no-delegate",
        "--permission-mode",
        "bypassPermissions",
    ];
    let env = [
        KEY,
        ("OPENAI_API_KEY", "sk-FAKE-openai"),
        ("FUSOR_FAKE_PROVIDER_OPENAI", critic.to_str().unwrap()),
    ];
    let mut rig = repository_chat(&home, &flags, &env);
    rig.assert_launch_row("Critic None");
    rig.check_status(&["Critic None built-in default"]);
    rig.send("First.\r");
    rig.see("No critic yet.");
    rig.see(READY);
    rig.send("/model critic\r");
    rig.see("❯✓ None");
    rig.send("\x1b[B\x1b[B\x1b[B");
    rig.see("Uses     OpenAI, your API key · openai:gpt-6.3-astra · new destination");
    rig.send(" ");
    rig.see("❯✓ GPT-6.3 Astra");
    rig.send("\r");
    // The new destination is named before anything is sent there.
    rig.see("Change the critic to GPT-6.3 Astra?");
    rig.see("OpenAI, using your API key");
    rig.see("Enter change · Esc keep None");
    rig.send("\r");
    rig.see("openai (critic gpt-6.3-astra from session, API key)");
    rig.see(READY);
    rig.check_status(&["Critic GPT-6.3 Astra high effort · context review OpenAI API key"]);
    rig.send("Second.\r");
    rig.see("Critic found no issues.");
    rig.see("Reviewed answer.");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert_eq!(history.matches("Critic found").count(), 1, "{history}");
    assert!(!history.contains("Choose models"), "{history}");
    rig.quit();

    let mut rig = repository_chat(&home, &[&flags[..], &["--continue"]].concat(), &env);
    rig.assert_launch_row("Critic GPT-6.3 Astra OpenAI API key");
    rig.check_status(&[
        "Critic GPT-6.3 Astra high effort · context review OpenAI API key, set in this session",
    ]);
    rig.send("/model critic none\r");
    rig.see("Critic    None  session");
    rig.quit();
}

#[test]
fn a_repository_critic_can_be_replaced_on_a_narrow_screen_and_saved() {
    let home = Rig::home(false, vec![]);
    trust::commit(&home);
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    let shared = r#"{"critic":{"model":"astra"}}"#;
    fs::write(dir.join("settings.json"), shared).unwrap();
    let critic = home.path().join("critic.json");
    fs::write(&critic, "[false, []]").unwrap();
    let mut rig = repository_chat(
        &home,
        &["--model", "opus", "--no-delegate"],
        &[
            KEY,
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", critic.to_str().unwrap()),
        ],
    );
    rig.assert_launch_row("Critic GPT-6.3 Astra OpenAI API key .fusor/settings.json");
    rig.resize(44, 14);
    rig.send("/model critic\r");
    rig.see("❯✓ GPT-6.3 Astra");
    rig.send("\x1b[A ");
    rig.see("❯✓ Fable 5.2");
    rig.send("\r");
    // Another destination than the critic in use, asked about on this screen too.
    rig.see("Change the critic to Fable 5.2?");
    rig.see("Enter change · Esc keep GPT-6.3 Astra");
    rig.send("\r");
    rig.see("critic claude-fable-5-2");
    rig.resize(132, 40);
    // Trust for this run alone offers no shared file.
    rig.send("/model save\r");
    rig.see("Save these models");
    rig.see(".fusor/settings.json still sets critic.model to astra here.");
    assert!(!rig.screen().contains("Save for this repository"));
    rig.send(" \r");
    rig.see("Saved ~/.fusor/settings.json.");
    let saved = fs::read(home.path().join(".fusor/settings.json")).unwrap();
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(saved["critic"]["model"], "anthropic:claude-fable-5-2");
    assert_eq!(saved["lead"]["model"], "anthropic:claude-opus-5-5");
    assert_eq!(
        fs::read_to_string(dir.join("settings.json")).unwrap(),
        shared
    );
    rig.quit();
}

#[test]
fn the_picker_changes_the_lead_and_critic_with_one_answer() {
    let home = Rig::home(false, vec![reply("From opus.")]);
    trust::commit(&home);
    let openai = home.path().join("openai.json");
    let script = (false, vec![reply("From astra.")]);
    fs::write(&openai, serde_json::to_vec(&script).unwrap()).unwrap();
    let mut rig = repository_chat(
        &home,
        &["--model", "opus", "--critic-model", "none", "--no-delegate"],
        &[
            KEY,
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", openai.to_str().unwrap()),
        ],
    );
    rig.send("First.\r");
    rig.see("From opus.");
    rig.see(READY);
    rig.send("/model\r");
    rig.see("❯✓ Opus 5.5");
    rig.send("\x1b[A ");
    rig.see("❯✓ GPT-6.3 Astra");
    // Shift+Tab goes from the lead to the critic, over the effort scale. The critic's
    // cursor starts on None.
    rig.send("\x1b[Z\x1b[Z");
    rig.see("❯✓ None");
    rig.send("\x1b[B\x1b[B ");
    rig.see("❯✓ Fable 5.2");
    rig.send("\r");
    rig.see("Change the lead to GPT-6.3 Astra?");
    rig.see("Change the critic to Fable 5.2?");
    rig.see("enter change");
    rig.send("\r");
    rig.see("critic claude-fable-5-2 from session");
    rig.ready_with("Opus 5.5");
    rig.see("Next lead GPT-6.3 Astra next turn");
    rig.send("Second.\r");
    rig.see("From astra.");
    rig.see("This conversation is now sent to OpenAI.");
    let history = rig.screen_with_history();
    for gone in [
        "Choose models",
        "Change the lead to",
        "Change the critic to",
    ] {
        assert!(!history.contains(gone), "{gone}: {history}");
    }
    rig.check_status(&["Critic Fable 5.2 high effort · context review Anthropic API key"]);
    rig.quit();
}

/// The scale and `/effort` change this chat, and only `/model save` keeps the effort.
#[test]
fn an_effort_chosen_in_chat_is_shown_and_saved_on_request() {
    let home = Rig::home(false, vec![reply("From opus.")]);
    trust::commit(&home);
    let settings = home.path().join(".fusor/settings.json");
    let mut rig = repository_chat(&home, &["--model", "opus", "--effort", "max"], &[KEY]);
    rig.see("max effort");
    rig.send("First.\r");
    rig.see("From opus.");
    rig.see(READY);
    rig.send("/effort max\r");
    rig.see("effort not changed: choose low, medium or high.");
    // A flag's effort has no stop here, and the first press goes to the nearest one.
    rig.send("/effort\r");
    rig.see("low ───── medium ───── high   Lead max · Sidekick medium");
    rig.send("\x1b[D");
    rig.see("medium ───── [high]");
    rig.see("←→ effort · Tab next · Enter use · Esc cancel");
    rig.send("\r");
    rig.see("effort: high from the lead's next request and the sidekick's next attempt.");
    rig.see("high effort");
    rig.send("/effort low\r");
    rig.see("low effort");
    let history = rig.screen_with_history();
    assert!(!history.contains("Choose models"), "{history}");
    let before = fs::read_to_string(&settings).unwrap_or_default();
    assert!(!before.contains("pairEffort"), "{before}");
    rig.send("/model save\r");
    rig.see(r#"pairEffort: "low""#);
    rig.send(" \r");
    rig.see("Saved ~/.fusor/settings.json.");
    let saved: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    assert_eq!(saved["pairEffort"], "low");
    rig.quit();
}

/// The next task runs on the sidekick picked in the chat, at its own provider.
#[test]
fn a_sidekick_picked_in_chat_runs_the_next_task() {
    let lead = vec![
        json!({"type":"tool_use", "id":"p1", "name":"Plan", "input":{"action":"add","text":"check"}}),
        json!({"type":"tool_use", "id":"d1", "name":"Delegate", "input":{
            "action":"start", "step":"s1", "private":true, "brief":{
                "kind":"query", "goal":"check make", "files":[], "constraints":[],
                "acceptance":[], "may_edit_tests":false, "capabilities":{},
                "budget":{"usd_cents":100, "wall_clock_s":600}
            }
        }}),
        reply("checking now"),
        reply("check complete"),
    ];
    let home = Rig::home(false, lead);
    trust::commit(&home);
    // It waits for an answer to Bash, which keeps its running row on screen.
    let side = vec![
        json!({"type":"tool_use", "id":"b1", "name":"Bash", "input":{"command":"make --version"}}),
        json!({"type":"tool_use", "id":"r1", "name":"Report", "input":{
            "claimed_status":"done", "findings":[], "open_questions":[], "notes":"checked"
        }}),
    ];
    let script = home.path().join("side.json");
    fs::write(&script, serde_json::to_vec(&(false, side)).unwrap()).unwrap();
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", script.to_str().unwrap()),
        ],
        READY,
    );
    rig.see(&format!("{:<82}Sidekick Haiku 5.5", "Default mode"));
    rig.send("/model sidekick\r");
    rig.see("❯✓ Haiku 5.5");
    rig.send("\x1b[B");
    rig.see("❯  GPT-6 Luna");
    rig.send(" ");
    rig.see("❯✓ GPT-6 Luna");
    rig.send("\r");
    rig.see("Change the sidekick to GPT-6 Luna?");
    rig.see("OpenAI, using your API key: new task briefs and the files they name");
    rig.see("Enter change");
    rig.send("\r");
    rig.see("sidekick: openai:gpt-6-luna from the next attempt.");
    rig.see(&format!("{:<81}Sidekick GPT-6 Luna", "Default mode"));
    rig.see(READY);
    rig.send("check the environment\r");
    rig.see("? t1  check make");
    rig.see("needs your yes");
    rig.see("▌ Task    t1 · GPT-6 Luna · check make");
    rig.see("Waiting for your answer");
    rig.send("y");
    rig.see("check complete");
    rig.check_status(&["OpenAI the sidekick gpt-6-luna"]);
    rig.quit();
}

/// Leave room for the plan notice, a fallback explanation and all three roles.
fn repository_chat(home: &Arc<TempDir>, flags: &[&str], env: &[(&str, &str)]) -> Rig {
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("--trust");
    cmd.args(flags);
    Rig::start_command(
        open_size(132, 40),
        None,
        home.clone(),
        home.path().join("project"),
        cmd,
        env,
        READY,
    )
}

#[test]
fn the_repository_can_choose_astra_over_opus_but_cannot_move_it_to_a_key() {
    let home = signin_home(json!({
        "lead":{"model":"anthropic:claude-opus-5-5"},
        "sidekick":{"model":"openai:gpt-6-luna"}
    }));
    trust::commit(&home);
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    let shared = dir.join("settings.json");
    let choice = r#"{"lead":{"model":"astra"}}"#;
    fs::write(&shared, choice).unwrap();
    let keys = [KEY, ("OPENAI_API_KEY", "sk-FAKE-openai")];
    let mut rig = repository_chat(&home, &[], &keys);
    rig.assert_launch_row("Lead GPT-6.3 Astra OpenAI API key .fusor/settings.json");
    rig.assert_launch_row("Sidekick GPT-6 Luna OpenAI API key");
    rig.ready_with("GPT-6.3 Astra");
    rig.check_status(&["OpenAI API key, set in ~/.fusor/settings.json"]);
    let before = settings_bytes(&rig);
    rig.quit();

    // Both keys remain present. The signed-in plan lists only Luna.
    save_rig_sign_in(&home.path().join(".fusor"));
    let mut plan = repository_chat(
        &home,
        &[],
        &[keys[0], keys[1], ("FUSOR_RIG_SIGNIN", "sidekick-limit")],
    );
    plan.see("GPT-6.3 Astra from .fusor/settings.json is absent from your plan. Using Opus 5.5 from ~/.fusor/settings.json.");
    plan.assert_launch_row("Lead Opus 5.5 Anthropic API key");
    plan.assert_launch_row("Sidekick GPT-6 Luna OpenAI ChatGPT plan");
    plan.ready_with("Opus 5.5");
    plan.check_status(&[
        "Anthropic API key, set in ~/.fusor/settings.json",
        "OpenAI ChatGPT plan, set in ~/.fusor/settings.json",
    ]);
    plan.quit();
    assert_eq!(settings_bytes(&plan), before);
    assert_eq!(fs::read_to_string(shared).unwrap(), choice);
}

fn assert_personal_pair(status: &str) {
    assert_eq!(
        status
            .matches("Anthropic API key, set in ~/.fusor/settings.json")
            .count(),
        2,
        "{status}"
    );
}

#[test]
fn the_chat_explains_a_missing_key_and_an_unpriced_sidekick_before_the_first_turn() {
    let home = saved_defaults(Rig::home(false, vec![]));
    trust::commit(&home);
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("settings.local.json"),
        r#"{"lead":{"model":"astra"},"sidekick":{"model":"claude-unpriced"}}"#,
    )
    .unwrap();
    let mut rig = repository_chat(&home, &[], &[KEY]);
    rig.see("GPT-6.3 Astra from .fusor/settings.local.json");
    rig.see("no OpenAI API key");
    rig.see("claude-unpriced from .fusor/settings.local.json has no price");
    rig.assert_launch_row("Lead Opus 5.5 Anthropic API key");
    rig.assert_launch_row("Sidekick Haiku 5.5 Anthropic API key");
    assert_personal_pair(&rig.status_report());
    rig.quit();
}

#[test]
fn a_local_model_can_change_the_upstream_vendor_and_run_alone() {
    let home = Rig::home(false, vec![]);
    trust::commit(&home);
    fs::write(
        home.path().join(".fusor/settings.json"),
        json!({
            "launchBanner":"off",
            "lead":{"model":"openrouter:anthropic/claude-opus-5.5"},
            "sidekick":{"model":"openrouter:anthropic/claude-haiku-5.5"}
        })
        .to_string(),
    )
    .unwrap();
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("settings.local.json"),
        r#"{"model":"openrouter:openai/gpt-6-luna","sidekick":{"model":"none"}}"#,
    )
    .unwrap();
    let mut rig = repository_chat(&home, &[], &[("OPENROUTER_API_KEY", "sk-FAKE-openrouter")]);
    rig.assert_launch_row(
        "Lead GPT-6 Luna OpenAI through OpenRouter API key .fusor/settings.local.json",
    );
    rig.assert_launch_row("Sidekick None .fusor/settings.local.json");
    rig.see("No sidekick");
    rig.quit();
}

#[test]
fn a_local_effort_applies_to_the_sidekick_when_the_flag_sets_the_lead() {
    let home = saved_defaults(Rig::home(false, vec![]));
    trust::commit(&home);
    let dir = home.path().join("project/.fusor");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        r#"{"pairEffort":"high","profile":{"level":"max"}}"#,
    )
    .unwrap();
    fs::write(dir.join("settings.local.json"), r#"{"pairEffort":"low"}"#).unwrap();
    let mut rig = repository_chat(&home, &["--effort", "medium"], &[KEY]);
    rig.assert_launch_row("Lead Opus 5.5 Anthropic API key");
    rig.assert_launch_row("Sidekick Haiku 5.5 Anthropic API key");
    rig.ready_with("Opus 5.5 · medium effort");
    rig.see("pairEffort low comes from .fusor/settings.local.json");
    rig.see("profile.level max comes from .fusor/settings.json");
    assert!(!rig.screen().contains("pairEffort high"));
    let status = rig.status_report();
    assert!(status.contains("Profile opus-haiku@2/max"), "{status}");
    assert_personal_pair(&status);
    rig.quit();
}

#[test]
fn a_settings_file_and_a_lead_switch_leave_the_next_chat_its_repository_sidekick() {
    let home = Rig::home(false, vec![reply("from Sol")]);
    trust::commit(&home);
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"off","lead":{"model":"astra"},"sidekick":{"model":"none"}}"#,
    )
    .unwrap();
    let project = home.path().join("project");
    fs::create_dir(project.join(".fusor")).unwrap();
    fs::write(
        project.join(".fusor/settings.json"),
        r#"{"sidekick":{"model":"luna"}}"#,
    )
    .unwrap();
    fs::write(
        project.join("override.json"),
        r#"{"maxBudgetUsd":10,"sidekick":{"model":"openai:gpt-6.1-terra"}}"#,
    )
    .unwrap();
    let env = [("OPENAI_API_KEY", "sk-FAKE-openai")];
    let mut rig = repository_chat(&home, &["--settings", "override.json"], &env);
    rig.assert_launch_row("Lead GPT-6.3 Astra OpenAI API key");
    rig.assert_launch_row("Sidekick GPT-6.1 Terra OpenAI API key --settings");
    rig.check_status(&[
        "OpenAI API key, set in ~/.fusor/settings.json",
        "OpenAI API key, set by --settings override.json",
    ]);
    rig.send("/model sol\r");
    rig.see("model: openai:gpt-6.2-sol from the next request");
    rig.send("hello\r");
    rig.see("from Sol");
    rig.ready_with("GPT-6.2 Sol");
    rig.check_status(&["OpenAI the lead gpt-6.2-sol OpenAI the sidekick gpt-6.1-terra"]);
    rig.quit();

    let mut next = repository_chat(&home, &[], &env);
    next.assert_launch_row("Lead GPT-6.3 Astra OpenAI API key");
    next.assert_launch_row("Sidekick GPT-6 Luna OpenAI API key .fusor/settings.json");
    next.check_status(&["OpenAI API key, set in ~/.fusor/settings.json"]);
    next.quit();
}

#[test]
fn openai_auth_survives_clear_and_resume_in_both_directions() {
    let home = Rig::home(false, vec![reply("earlier reply")]);
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let dir = home.path().join(".fusor");
    let project = home.path().join("project");
    let flags = ["--trust", "--no-delegate", "--model", "openai:gpt-6-luna"];
    let env = [
        ("OPENAI_API_KEY", "sk-FAKE-openai"),
        ("FUSOR_RIG_SIGNIN", "lead-limit"),
    ];
    fs::write(dir.join("signin-rig"), "").unwrap();
    // Seed a resumable OpenAI session on the terminal rig's scripted key provider.
    let mut first = Rig::bare_fresh(home.clone(), &project, &flags, &env, READY);
    first.send("earlier prompt\r");
    first.see("earlier reply");
    first.see(READY);
    first.quit();

    save_rig_sign_in(&dir);
    for (setting, flag, payer) in [
        (json!({"auth":"apiKey"}), "chatgpt", "ChatGPT plan"),
        (json!({}), "api-key", "API key"),
    ] {
        let settings = json!({"launchBanner":"off","providers":{"openai":setting}});
        fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
        let args = [&flags[..], &["--openai-auth", flag]].concat();
        let mut rig = Rig::bare_fresh(home.clone(), &project, &args, &env, READY);
        let status = |rig: &mut Rig| {
            rig.check_status(&[
                &format!("OpenAI {payer}, set by --model"),
                "OpenAI the lead gpt-6-luna",
            ]);
        };
        status(&mut rig);
        rig.clear_chat();
        status(&mut rig);
        rig.send("/resume\r");
        rig.see("Resume a session");
        rig.send("\r");
        rig.see(READY);
        status(&mut rig);
        rig.quit();
        assert_eq!(settings_value(&rig), settings);
    }
}

fn trust_project(home: &TempDir) {
    let trust = Command::new(fusor())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home.path())
        .current_dir(home.path().join("project"))
        .arg("trust")
        .output()
        .unwrap();
    assert!(trust.status.success(), "{trust:?}");
}

#[test]
fn init_previews_the_target_and_enter_leaves_the_checkout_alone() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    trust::commit(&home);
    trust_project(&home);
    let mut rig = Rig::bare(
        home,
        &project,
        &["init"],
        &[KEY],
        "Write these settings? [y/N]",
    );
    let shared = project.canonicalize().unwrap().join(".fusor/settings.json");
    for field in [
        shared.to_str().unwrap(),
        "anthropic:claude-opus-5-5",
        "anthropic:claude-haiku-5-5",
        "standard",
    ] {
        assert!(rig.output.contains(field), "{}", rig.output);
    }
    rig.send("\r");
    rig.wait_for_exit(0);
    assert!(
        rig.output.contains("Nothing was written."),
        "{}",
        rig.output
    );
    assert!(!project.join(".fusor").exists());
    assert!(!project.join(".gitignore").exists());
}

#[test]
fn init_preserves_a_skipped_shared_choice_on_confirmation_and_stops_if_trust_is_withdrawn() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    trust::commit(&home);
    let dir = project.join(".fusor");
    fs::create_dir(&dir).unwrap();
    let shared = dir.join("settings.json");
    let before = r#"{"lead":{"model":"openai:gpt-6.3-astra"}}"#;
    fs::write(&shared, before).unwrap();
    for revoke in [true, false] {
        trust_project(&home);
        let mut rig = Rig::bare(
            home.clone(),
            &project,
            &["init"],
            &[KEY],
            "Write these settings? [y/N]",
        );
        let kept = |text: &str| {
            text.lines().any(|line| {
                line.contains("openai:gpt-6.3-astra")
                    && line.contains("unchanged")
                    && line.contains("no OpenAI API key")
            })
        };
        assert!(kept(&rig.output), "{}", rig.output);
        if revoke {
            fs::remove_file(home.path().join(".fusor/trust.json")).unwrap();
        }
        let start = rig.output.len();
        rig.send("y\r");
        if revoke {
            rig.wait_for_exit(3);
            assert_eq!(fs::read_to_string(&shared).unwrap(), before);
            assert!(!project.join(".gitignore").exists());
        } else {
            rig.wait_for_exit(0);
            assert!(kept(&rig.output[start..]), "{}", rig.output);
            let doc: Value = serde_json::from_slice(&fs::read(&shared).unwrap()).unwrap();
            assert_eq!(doc["lead"]["model"], "openai:gpt-6.3-astra");
            assert_eq!(doc["sidekick"]["model"], "anthropic:claude-haiku-5-5");
        }
    }
}

#[test]
fn init_shows_old_and_new_choices_and_merges_edits_made_while_confirming() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    trust::commit(&home);
    trust_project(&home);
    let dir = project.join(".fusor");
    fs::create_dir(&dir).unwrap();
    let shared = dir.join("settings.json");
    let before = r#"{"lead":{"model":"sonnet"}}"#;
    fs::write(&shared, before).unwrap();
    fs::write(
        dir.join("settings.local.json"),
        r#"{"lead":{"model":"opus"},"pairEffort":"low"}"#,
    )
    .unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &["init"],
        &[KEY],
        "Write these settings? [y/N]",
    );
    for word in [
        "lead.model",
        "sonnet",
        "anthropic:claude-opus-5-5",
        "stays local",
        "becomes the shared choice",
        "pairEffort",
        "low",
    ] {
        assert!(rig.output.contains(word), "{}", rig.output);
    }
    assert_eq!(fs::read_to_string(&shared).unwrap(), before);
    assert!(!project.join(".gitignore").exists());
    fs::write(
        &shared,
        r#"{"lead":{"model":"sonnet","note":"keep"},"autoCompactEnabled":false}"#,
    )
    .unwrap();
    rig.send("y\r");
    rig.wait_for_exit(0);
    let saved: Value = serde_json::from_slice(&fs::read(shared).unwrap()).unwrap();
    assert_eq!(saved["lead"]["note"], "keep");
    assert_eq!(saved["lead"]["model"], "sonnet");
    assert_eq!(saved["pairEffort"], "low");
    assert_eq!(saved["autoCompactEnabled"], false);
    assert!(project.join(".gitignore").is_file());
}

#[test]
fn a_launch_with_no_default_asks_and_enter_saves_both_models_on_a_real_terminal() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let file = home.path().join(".fusor/settings.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    trust_project(&home);
    let env = [
        ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
    ];
    let mut rig = Rig::bare_fresh(home.clone(), &project, &[], &env, FIRST_MODELS);
    assert!(rig.screen().contains("❯✓ Opus 5.5") && rig.screen().contains("✓ Haiku 5.5"));
    rig.send("\r");
    rig.see(READY);
    let saved = "Saved to ~/.fusor/settings.json: lead anthropic:claude-opus-5-5, sidekick anthropic:claude-haiku-5-5. /model changes them in a chat.";
    assert!(rig.output.contains(saved), "{}", rig.output);
    assert!(
        rig.output
            .split_once(saved)
            .unwrap()
            .1
            .contains("This folder has no Git history")
    );
    rig.quit();
    let doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        doc,
        json!({
            "launchBanner": "off",
            "lead": {"model":"anthropic:claude-opus-5-5"},
            "sidekick": {"model":"anthropic:claude-haiku-5-5"}
        })
    );
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let mut again = Rig::bare_fresh(home, &project, &[], &env, READY);
    assert!(!again.output.contains(CHOOSE));
    again.quit();
}

#[test]
fn the_claude_preview_can_be_cancelled_then_confirmed_on_the_next_launch() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    trust_project(&home);
    let settings = home.path().join(".fusor/settings.json");
    let state = home.path().join(".fusor/settings-import.json");
    let before = r#"{"launchBanner":"off","sidekick":{"model":"haiku"}}"#;
    fs::write(&settings, before).unwrap();
    let source = home.path().join(".claude/settings.json");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    let original = r#"{"model":"sonnet", "effortLevel":"high", "autoCompactWindow":180000}"#;
    fs::write(&source, original).unwrap();
    for cancel in [true, false] {
        let mut rig = Rig::bare_fresh(
            home.clone(),
            &project,
            &[],
            &[KEY, NO_PAUSE, NO_BURST],
            "Save these defaults",
        );
        rig.assert_no_chat();
        for text in [
            "From ~/.claude/settings.json",
            "Save in ~/.fusor/settings.json",
            "model",
            "sonnet",
            "lead.model",
            "anthropic:claude-sonnet-5-5",
            "effortLevel",
            "pairEffort",
            "high",
            "autoCompactWindow",
            "180000",
        ] {
            rig.see(text);
        }
        assert_eq!(fs::read(&settings).unwrap(), before.as_bytes());
        assert!(!state.exists());
        if cancel {
            rig.send("\x1b");
            rig.wait_for_exit(2);
            assert_eq!(fs::read(&settings).unwrap(), before.as_bytes());
            assert!(!state.exists());
        } else {
            rig.send("1");
            rig.see("❯ 1. Save these defaults");
            rig.send("\r");
            rig.ready_with("Sonnet 5.5");
            rig.quit();
            let saved = settings_value(&rig);
            assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
            assert_eq!(saved["sidekick"]["model"], "haiku");
            assert_eq!(saved["pairEffort"], "high");
            assert_eq!(saved["autoCompactWindow"], 180000);
            assert!(state.is_file());
        }
        assert_eq!(fs::read(&source).unwrap(), original.as_bytes());
    }
}

#[test]
fn an_upgrade_names_the_old_lead_and_lead_only_effort_once_in_chat() {
    let home = Rig::home(false, vec![reply("first answer")]);
    let project = home.path().join("project");
    let settings = home.path().join(".fusor/settings.json");
    fs::write(
        &settings,
        r#"{"launchBanner":"off","sidekick":{"model":"haiku"}}"#,
    )
    .unwrap();
    // Leave the previous session in place, without any record of an import.
    let mut old = Rig::bare_fresh(home.clone(), &project, &CHAT, &[KEY], READY);
    old.send("hello\r");
    old.see("first answer");
    old.quit();
    let state = home.path().join(".fusor/settings-import.json");
    if state.exists() {
        fs::remove_file(&state).unwrap();
    }
    let source = home.path().join(".claude/settings.json");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    let original = r#"{"model": "sonnet", "effortLevel": "high"}"#;
    fs::write(&source, original).unwrap();
    let mut rig = repository_chat(&home, &[], &[KEY]);
    rig.see("Your lead was Sonnet 5.5 from ~/.claude/settings.json (model).");
    rig.see("Your lead effort was high from ~/.claude/settings.json (effortLevel).");
    rig.see("Saved lead.model and effortLevel in ~/.fusor/settings.json.");
    rig.ready_with("Sonnet 5.5");
    let saved = settings_value(&rig);
    assert_eq!(saved["lead"]["model"], "anthropic:claude-sonnet-5-5");
    assert_eq!(saved["effortLevel"], "high");
    assert!(saved.get("pairEffort").is_none());
    assert_eq!(fs::read(&source).unwrap(), original.as_bytes());
    rig.quit();

    let changed = r#"{"model":"haiku","permissions":{"defaultMode":"plan"}}"#;
    fs::write(&source, changed).unwrap();
    let mut again = repository_chat(&home, &[], &[KEY]);
    again.ready_with("Sonnet 5.5");
    again.assert_mode("plan");
    assert!(!again.screen().contains("Your lead was"));
    assert_eq!(settings_value(&again), saved);
    assert_eq!(fs::read(source).unwrap(), changed.as_bytes());
    again.quit();
}

#[test]
fn a_bare_fusor_with_no_key_asks_for_one_then_opens_the_chat_on_a_real_terminal() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    // Nothing is saved in this home: the first run.
    let env = [("FUSOR_RIG_ASK_PAUSE_MS", "0")];
    let mut rig = Rig::bare_fresh(home, &project, &["--trust"], &env, FIRST_KEY);
    assert!(rig.screen().contains(
        "Fusor needs a key from a model provider. None was found in the environment\n\
         or in ~/.fusor/credentials.json. An Anthropic key alone is enough to start.\n\
         Keys you type are saved to ~/.fusor/credentials.json, readable only by you."
    ));
    let key = "sk-ant-test-key";
    rig.send(&format!("{key}\r"));
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    // With a key and no default saved, the model screen comes before the chat.
    rig.see(FIRST_MODELS);
    rig.send("\x1b");
    rig.see(READY);
    rig.quit();
    let file = rig.home.path().join(".fusor/credentials.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(saved, json!({"anthropic":key}));
    assert!(!rig.output.contains(key));
}

#[test]
fn ctrl_c_at_the_key_prompt_restores_the_terminal_and_exits_130() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    // Keep a shell on the same tty after the bare launch, to check echo.
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let mut cmd = CommandBuilder::new("sh");
    cmd.args([
        "-c",
        r#"trap ':' INT; echo waiting; read go; "$@"; code=$?; echo shell-ready; read line; exit "$code""#,
        "sh",
    ]);
    cmd.arg(fusor());
    cmd.arg("--trust");
    let mut rig = Rig::start_command(pair, None, home, project, cmd, &[], "waiting");
    // Queue an extra Enter before launch. It must not skip the first prompt.
    rig.send("go\r\r");
    rig.wait_for("the key prompt before returning to the shell", |r| {
        assert!(!r.output.contains("shell-ready"), "{}", r.screen());
        r.screen().contains(FIRST_KEY)
    });
    wait_for_key_reader(&rig);
    assert_ne!(
        rig.master.get_termios().unwrap().local_flags,
        original.local_flags
    );
    rig.send("\x03");
    rig.see("shell-ready");
    assert_eq!(rig.master.get_termios().unwrap(), original);
    rig.send("echo-is-back\r");
    rig.see("echo-is-back");
    rig.wait_for_exit(130);
    assert!(!rig.output.contains("OpenAI API key"));
}

fn missing_lead() -> Rig {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    fs::write(
        home.path().join(".fusor/settings.json"),
        json!({"lead":{"model":"openai:gpt-6-luna"}, "launchBanner":"off"}).to_string(),
    )
    .unwrap();
    let rig = Rig::bare(
        home,
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            // Enter with no mark produces no redraw to wait for.
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        "No row is marked. Press ↑ ↓ or 1 to 3, then Enter.",
    );
    let screen = rig.screen();
    assert!(screen.contains(
        "Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."
    ));
    // The sidekick can scout before the first commit.
    assert!(screen.contains("1. Use Opus 5.5 ✦ Haiku 5.5 for this session"));
    assert!(!screen.contains('❯'));
    rig
}

#[test]
fn a_saved_lead_without_its_key_asks_on_a_real_terminal() {
    let mut rig = missing_lead();
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\r");
    rig.see(READY);
    assert!(rig.screen().contains("Opus 5.5"));
    rig.clear_chat();
    rig.quit();
    assert_eq!(rig.output.matches("(openai:gpt-6-luna),").count(), 1);
}

#[test]
fn enter_alone_at_the_launch_question_does_nothing() {
    let mut rig = missing_lead();
    rig.send("\r");
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\x03");
    rig.wait_for_exit(2);
    rig.assert_no_chat();
}

/// A local stand-in for a provider's model list. It reports each request it gets and,
/// when `hold` is set, answers only once the test releases it.
struct Mock {
    url: String,
    requests: mpsc::Receiver<String>,
    release: mpsc::Sender<()>,
}

fn mock(hold: bool) -> Mock {
    mock_with(hold, &["a-model"])
}

/// Its key's model list names these.
fn mock_with(hold: bool, models: &[&str]) -> Mock {
    let models: Vec<_> = models.iter().map(|id| json!({"id":id})).collect();
    let body = json!({"data":models}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (seen, requests) = mpsc::channel();
    let (release, held) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut request = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                request.push_str(&line);
                line.clear();
            }
            if seen.send(request).is_err() {
                break;
            }
            if hold && held.recv().is_err() {
                break;
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Mock {
        url,
        requests,
        release,
    }
}

impl Mock {
    fn request(&self) -> String {
        self.requests
            .recv_timeout(WAIT_LIMIT)
            .expect("a request to the mock")
    }

    fn got_nothing(&self) -> bool {
        self.requests.try_recv().is_err()
    }
}

/// A home whose three providers are all local mocks, so no typed key can leave this machine.
fn home_with_mocks(settings: Value, anthropic: &Mock, others: &Mock) -> Arc<TempDir> {
    let home = Rig::home(false, vec![]);
    let mut settings = settings;
    settings["launchBanner"] = json!("off");
    settings["providers"] = json!({
        "anthropic": {"baseUrl": anthropic.url},
        "openai": {"baseUrl": others.url},
        "openrouter": {"baseUrl": others.url},
    });
    fs::write(
        home.path().join(".fusor/settings.json"),
        settings.to_string(),
    )
    .unwrap();
    home
}

const START: &str = "How would you like to start?";
const START_MARK: &str = "❯ 1. Continue with ChatGPT";
const START_FOOTER: &str = "↑ ↓ or 1–4 · Enter selects · Esc quits";

fn start_key(rig: &mut Rig, digit: &str, provider: &str) {
    rig.see(START_FOOTER);
    answer(rig, digit, &format!("❯ {digit}. {provider} API key"));
    rig.see(&format!("{provider} API key (Enter to skip):"));
    wait_for_key_reader(rig);
}

fn checked_start_key(rig: &Rig, provider: &str, key: &str) {
    let hint = format!(
        "Saved. You can also set {}_API_KEY in your shell.",
        provider.to_uppercase()
    );
    let out = &rig.output;
    assert_eq!(out.matches(&hint).count(), 1, "{out}");
    assert_eq!(out.matches("API key (Enter to skip):").count(), 1, "{out}");
    for unwanted in [
        key,
        ": ok",
        " models\r\n",
        "key(s) to",
        "typed in",
        "no key;",
    ] {
        assert!(!out.contains(unwanted), "{out}");
    }
    let file = rig.home.path().join(".fusor/credentials.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        format!("{{\n  \"{provider}\": \"{key}\"\n}}\n")
    );
}

fn run_key_row(digit: &str, provider: &str) {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let cmd = CommandBuilder::new(fusor());
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &[NO_PAUSE], TRUST_FOOTER);
    yes(&mut rig);
    rig.see(START_FOOTER);
    assert!(!rig.screen().contains('❯'));
    start_key(&mut rig, digit, provider);
    rig.send("sk-FAKE-start-key\r");
    let direct = provider == "OpenAI";
    rig.see(if direct {
        FIRST_MODELS_NEEDED
    } else {
        FIRST_MODELS
    });
    checked_start_key(&rig, &provider.to_lowercase(), "sk-FAKE-start-key");
    if !direct {
        assert!(others.request().starts_with("GET /v1/key "));
    }
    let list = others.request();
    assert!(list.starts_with("GET /v1/models ") && list.contains("Bearer sk-FAKE-start-key"));
    assert!(anthropic.got_nothing() && others.got_nothing());
    rig.assert_no_chat();
    if direct {
        rig.see("OpenAI, your API key: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra");
    } else {
        rig.see("Anthropic through OpenRouter, your API key: lead Opus 5.5");
        rig.see("OpenAI through OpenRouter, your API key: sidekick GPT-6 Luna");
    }
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert!(!rig.output.contains("sk-FAKE"));
    let saved = settings_value(&rig);
    if direct {
        assert_eq!(saved["lead"]["model"], "openai:gpt-6.3-astra");
        assert_eq!(saved["sidekick"]["model"], "openai:gpt-6.1-terra");
    } else {
        assert_eq!(
            saved["lead"]["model"],
            "openrouter:anthropic/claude-opus-5.5"
        );
        assert_eq!(saved["sidekick"]["model"], "openrouter:openai/gpt-6-luna");
    }
}

#[test]
fn the_openai_key_row_offers_astra_with_terra() {
    run_key_row("3", "OpenAI");
}

#[test]
fn the_openrouter_key_row_offers_a_routed_pair() {
    run_key_row("4", "OpenRouter");
}

const SIGNED_IN: &str = "Signed in with ChatGPT.";
const NOTICE: &str = "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.";
const BUDGET: &str = "Your dollar budget does not count ChatGPT plan turns.";
const ACCOUNT: &str = "No row is marked. Press ↑ ↓ or 1 to 2, then Enter.";
const SIGNIN: (&str, &str) = ("FUSOR_RIG_SIGNIN", "start");
const DISPLAY: (&str, &str) = ("DISPLAY", ":42");

/// The rig accepts only a new registration in its private home. In particular
/// this home has no OpenAI base URL, which would disable the browser row.
fn signin_home(mut settings: Value) -> Arc<TempDir> {
    let home = Rig::home(false, vec![]);
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let dir = home.path().join(".fusor");
    fs::write(dir.join("signin-rig"), "fake-sub").unwrap();
    settings["launchBanner"] = json!("off");
    fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
    home
}

fn one_attempt(rig: &Rig) {
    let attempts = fs::read_to_string(rig.home.path().join(".fusor/page-attempts")).unwrap();
    assert_eq!(
        attempts.trim(),
        rig.process.child.process_id().unwrap().to_string()
    );
}

fn answer(rig: &mut Rig, digit: &str, marked: &str) {
    rig.send(digit);
    rig.see(marked);
    rig.send("\r");
}

#[test]
fn the_start_screen_waits_for_a_visible_fresh_choice() {
    let home = signin_home(json!({}));
    let dir = home.path().join(".fusor");
    let cmd = CommandBuilder::new(fusor());
    let env = [SIGNIN, DISPLAY, ("FUSOR_RIG_HOLD_BEFORE_START", "1")];
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, TRUST_FOOTER);
    let waiting = "keys active in a moment";
    rig.wait_for("trust ready", |r| !r.screen().contains(waiting));
    yes(&mut rig);
    rig.see("[rig before start]");
    rig.send("\r");
    rig.see(START_MARK);
    rig.see(waiting);
    for _ in 0..6 {
        rig.send("\r");
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(100));
    }
    let active = |r: &Rig| {
        let screen = r.trimmed_screen();
        screen.contains(&format!("{START}\n\n{START_MARK}\n  2. Anthropic API key\n  3. OpenAI API key\n  4. OpenRouter API key\n\n{START_FOOTER}"))
    };
    rig.wait_for("the complete start screen", active);
    rig.send("\x1b[200~1\r\x1b[201~");
    rig.see(waiting);
    rig.send("\r");
    rig.wait_for("the pause after a paste", active);
    rig.send("2\r\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(150));
    assert!(active(&rig));
    for (keys, marked) in [
        ("\x1b[B", "❯ 2. Anthropic API key"),
        ("\x1b[A", START_MARK),
        ("4", "❯ 4. OpenRouter API key"),
        ("3", "❯ 3. OpenAI API key"),
        ("2", "❯ 2. Anthropic API key"),
        ("1", START_MARK),
    ] {
        rig.send(keys);
        rig.see(marked);
    }
    for (cols, rows, floor) in [
        (30, 24, "Make the window wider to\nanswer."),
        (80, 5, "Make the window taller to answer."),
    ] {
        rig.resize(cols, rows);
        rig.wait_for(floor, |r| r.trimmed_screen().trim() == floor);
        rig.send("\r");
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(150));
        assert!(!rig.screen().contains("ChatGPT"));
    }
    rig.resize(40, 24);
    rig.see(START_MARK);
    rig.see(waiting);
    rig.send("\r");
    rig.wait_for("a quiet second with all four rows visible", active);
    assert!(!dir.join("page-attempts").exists());
    assert!(!dir.join("sessions").exists());
    rig.send("\r");
    rig.see("Is this your account?");
    one_attempt(&rig);
    rig.send("\x03");
    exits(&mut rig, 1);
    assert!(restored(&rig));
    assert!(!dir.join("chatgpt-auth.json").exists());
}

#[test]
fn cancelling_start_leaves_only_the_trust_answer() {
    for key in ["\x1b", "\x03"] {
        let home = signin_home(json!({}));
        let dir = home.path().join(".fusor");
        let cmd = CommandBuilder::new(fusor());
        let env = [SIGNIN, DISPLAY, NO_PAUSE, NO_BURST];
        let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, TRUST_FOOTER);
        let settings = settings_bytes(&rig);
        yes(&mut rig);
        rig.see(START_MARK);
        rig.send(key);
        exits(&mut rig, 2);
        rig.assert_no_chat();
        assert!(restored(&rig));
        assert!(dir.join("trust.json").exists());
        assert_eq!(settings_bytes(&rig), settings);
        for name in [
            "page-attempts",
            "sessions",
            "chatgpt-auth.json",
            "credentials.json",
        ] {
            assert!(!dir.join(name).exists(), "{name}");
        }
    }
}

fn save_for_repair(dir: &Path, ended: bool) -> String {
    save_rig_sign_in(dir);
    let auth = dir.join("chatgpt-auth.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&auth).unwrap()).unwrap();
    if ended {
        record["state"] = json!("ended");
        record["tokens"] = Value::Null;
    } else {
        record["plan_usage"] = json!(false);
    }
    let before = record.to_string();
    fs::write(auth, &before).unwrap();
    before
}

#[test]
fn a_sign_in_needing_repair_explains_why_and_quit_keeps_it() {
    for (ended, reason) in [
        (true, "Your ChatGPT sign-in ended."),
        (
            false,
            "ChatGPT hasn't granted plan usage. Continue with ChatGPT to ask again.",
        ),
    ] {
        let home = signin_home(json!({}));
        let dir = home.path().join(".fusor");
        let auth = dir.join("chatgpt-auth.json");
        let before = save_for_repair(&dir, ended);
        let project = home.path().join("project");
        let mut rig = Rig::bare_fresh(
            home,
            &project,
            &[],
            &[NO_PAUSE, ("FUSOR_RIG_SIGNIN", "lead-limit")],
            TRUST_FOOTER,
        );
        yes(&mut rig);
        rig.see(START_MARK);
        rig.see(reason);
        rig.see("ChatGPT takes precedence. Run fusor setup to add a backup key.");
        rig.send("\x1b");
        rig.wait_for_exit(2);
        assert_eq!(fs::read_to_string(auth).unwrap(), before);
        assert!(!dir.join("sessions").exists());
    }
}

// A cooked Enter can become Ctrl+J in the composer. Type a fresh draft
// behind any queued bytes and check both the first line and the session log.
fn check_empty_chat(rig: &mut Rig) {
    use fusor_protocol::LogEvent;

    rig.see(READY);
    rig.send("still editing");
    rig.see("still editing");
    let screen = rig.trimmed_screen();
    assert!(screen.contains("› still editing"), "{screen}");
    rig.send("\x03");
    let store = fusor_store::SessionStore::open(&rig.home.path().join(".fusor")).unwrap();
    let id = store.latest_lead().unwrap().unwrap();
    for entry in store.read_log(&id).unwrap() {
        assert!(
            !matches!(
                entry.event,
                LogEvent::HistoryMessage { typed: Some(_), .. }
                    | LogEvent::ModelTurn { .. }
                    | LogEvent::ProviderError { .. }
            ),
            "{entry:?}"
        );
    }
}

#[test]
fn typing_while_a_returning_account_signs_in_never_reaches_chat() {
    let home = signin_home(json!({"lead":{"model":"openai:gpt-6-luna"}}));
    save_for_repair(&home.path().join(".fusor"), true);
    let project = home.path().join("project");
    let env = [
        ("FUSOR_RIG_SIGNIN", "returning"),
        ("FUSOR_RIG_HOLD_AFTER_PAGE", "1"),
        DISPLAY,
        NO_PAUSE,
    ];
    let mut rig = Rig::bare_fresh(home, &project, &[], &env, TRUST_FOOTER);
    yes(&mut rig);
    rig.see("Your ChatGPT sign-in ended.");
    rig.see(START_MARK);
    rig.send("\r");
    rig.see("[rig after page]");
    one_attempt(&rig);
    rig.send("y\r");
    check_empty_chat(&mut rig);
    rig.quit();
    assert!(rig.output.contains(SIGNED_IN));
    assert!(!rig.output.contains("account?") && !rig.output.contains("plan reply"));
}

#[test]
fn typing_while_signing_in_is_visible_before_the_account_question() {
    let home = signin_home(json!({}));
    let project = home.path().join("project");
    let env = [
        SIGNIN,
        DISPLAY,
        NO_PAUSE,
        ("FUSOR_RIG_HOLD_AFTER_PAGE", "1"),
    ];
    let mut rig = Rig::bare_fresh(home, &project, &[], &env, TRUST_FOOTER);
    yes(&mut rig);
    rig.see(START_MARK);
    rig.send("\r");
    rig.see("[rig after page]");
    rig.send("visible while waiting\r");
    rig.see(ACCOUNT);
    let screen = rig.trimmed_screen();
    let (before, _) = screen.split_once("Is this your account?").unwrap();
    assert!(before.contains("visible while waiting"), "{screen}");
    assert!(!screen.contains('❯'), "{screen}");
    rig.send("\x1b");
    rig.wait_for_exit(1);
    assert!(!rig.home.path().join(".fusor/chatgpt-auth.json").exists());
}

#[test]
fn a_key_or_a_sign_in_skips_start_on_both_launches() {
    for plan in [false, true] {
        // One default is missing. With a key that leads to the model screen. With the
        // plan alone there is no offer to save.
        let model = if plan {
            "openai:gpt-6-luna"
        } else {
            "anthropic:claude-opus-5-5"
        };
        let home = signin_home(json!({"lead":{"model":model}}));
        let dir = home.path().join(".fusor");
        let mut env = vec![NO_PAUSE, ("FUSOR_RIG_SIGNIN", "lead-limit")];
        if plan {
            save_rig_sign_in(&dir);
        } else {
            env.push(KEY);
        }
        let project = home.path().join("project");
        for first in [true, false] {
            let mut rig = Rig::bare_fresh(
                home.clone(),
                &project,
                &[],
                &env,
                if first { TRUST_FOOTER } else { READY },
            );
            if first {
                yes(&mut rig);
                if !plan {
                    rig.see(FIRST_MODELS);
                    rig.send("\r");
                }
                rig.see(READY);
            }
            rig.quit();
            for word in [
                "start?",
                "Continue with ChatGPT",
                "Opening your browser",
                "API key (Enter",
            ] {
                assert!(!rig.output.contains(word), "{}", rig.output);
            }
        }
    }
}

fn sign_in(rig: &mut Rig, failed: bool, keep: bool) {
    let dir = rig.home.path().join(".fusor");
    rig.see(START_MARK);
    rig.send("\r");
    rig.see(ACCOUNT);
    let url = "https://example.test/signin";
    let page = format!("Opening your browser. If it does not open, use this page:\r\n{url}\r\n");
    assert!(rig.output.contains(&page), "{}", rig.output);
    assert_eq!(rig.output.matches(url).count(), 1);
    assert_eq!(
        rig.output
            .contains("Fusor couldn't open the page. Copy the URL above into your browser."),
        failed
    );
    one_attempt(rig);
    assert!(rig.trimmed_screen().contains(&format!(
        "Signed in to ChatGPT as a@example.test.\nIs this your account?\n\n  1. Yes, keep this sign-in\n  2. No, discard it\n\n{ACCOUNT}"
    )), "{}", rig.screen());
    rig.send("\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(150));
    assert!(rig.screen().contains(ACCOUNT));
    assert!(!dir.join("chatgpt-auth.json").exists());
    assert!(!rig.output.contains(SIGNED_IN) && !rig.output.contains(NOTICE));
    if !keep {
        answer(rig, "2", "❯ 2. No, discard it");
        rig.wait_for_exit(1);
        rig.assert_no_chat();
        assert!(
            rig.output
                .contains("Not signed in. Nothing was stored.\r\nTokens revoked.")
        );
        assert!(!dir.join("chatgpt-auth.json").exists());
        let sessions = dir.join("sessions");
        assert!(!sessions.exists() || sessions.read_dir().unwrap().next().is_none());
        assert!(!rig.output.contains(SIGNED_IN) && !rig.output.contains(NOTICE));
        return;
    }
    answer(rig, "1", "❯ 1. Yes, keep this sign-in");
    rig.see(FIRST_MODELS_NEEDED);
    rig.see("Sends code to OpenAI, your ChatGPT plan: lead GPT-6 Luna");
    rig.see("GPT-6.3 Astra  not on plan");
    rig.see("Opus 5.5       no key");
    assert!(
        rig.output.contains(&format!("{SIGNED_IN}\r\n{NOTICE}\r\n")),
        "{}",
        rig.output
    );
    let record = dir.join("chatgpt-auth.json");
    assert_eq!(
        fs::metadata(&record).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    assert_eq!(saved["account"]["sub"], "fake-sub");
    assert_eq!(saved["notice_shown"], false);
}

fn one_notice(rig: &Rig, capped: bool, first: bool) {
    // Count whole output lines before the chat clears the terminal. The
    // transcript then restores the usage note indented and wrapped in 100 columns.
    let out = &rig.output;
    assert_eq!(out.matches(SIGNED_IN).count(), usize::from(first));
    assert_eq!(out.matches(&format!("{NOTICE}\r\n")).count(), 1, "{out}");
    assert_eq!(
        out.matches(&format!("{BUDGET}\r\n")).count(),
        usize::from(capped),
        "{out}"
    );
    let cols = rig.parser.screen().size().1.get();
    // The row breaks at its last space.
    let at = NOTICE[..=usize::from(cols) - 2].rfind(' ').unwrap();
    let (start, end) = NOTICE.split_at(at);
    let mut expected = format!("  {start}\n  {}\n", end.trim_start());
    if capped {
        expected.push_str(&format!("  {BUDGET}\n"));
    }
    let screen = rig.trimmed_screen();
    assert!(screen.contains(&expected), "{screen}");
    assert_eq!(
        screen.matches("Fusor uses your plan").count(),
        1,
        "{screen}"
    );
    assert_eq!(screen.matches(BUDGET).count(), usize::from(capped));
    assert!(!screen.contains(SIGNED_IN) && !screen.contains("a@example.test"));
    assert!(!out.contains("Run fusor to start."));
}

#[test]
fn continue_with_chatgpt_reaches_chat_in_one_process() {
    for (capped, failed) in [(false, false), (true, true)] {
        let home = signin_home(if capped {
            json!({"maxBudgetUsd":1})
        } else {
            json!({})
        });
        let project = home.path().join("project");
        let mode = if failed { "start-fail" } else { "start" };
        let env = [("FUSOR_RIG_SIGNIN", mode), DISPLAY, NO_PAUSE, NO_BURST];
        let mut rig = Rig::bare_fresh(home, &project, &[], &env, TRUST_FOOTER);
        let pid = rig.process.child.process_id().unwrap();
        let settings = settings_bytes(&rig);
        if capped {
            no(&mut rig);
        } else {
            yes(&mut rig);
        }
        sign_in(&mut rig, failed, true);
        rig.send("s");
        rig.see(READY);
        one_notice(&rig, capped, true);
        let status = rig.status_report();
        assert!(
            status.contains("OpenAI ChatGPT plan") && status.contains("OpenAI the lead gpt-6-luna"),
            "{status}"
        );
        if capped {
            assert!(
                status.contains("Delegation Off this folder's files are not loaded"),
                "{status}"
            );
        }
        rig.send("hello\r");
        rig.see("plan reply");
        rig.see(READY);
        assert_eq!(rig.process.child.process_id(), Some(pid));
        one_attempt(&rig);
        rig.quit();
        assert_eq!(settings_bytes(&rig), settings);
        assert_eq!(stored(&rig), None);
        assert_eq!(rig.output.matches("a@example.test").count(), 1);
        assert_eq!(rig.output.matches("remembered)").count(), 1);
        assert!(!rig.output.contains("API key (Enter"));
        let dir = rig.home.path().join(".fusor");
        let store = fusor_store::SessionStore::open(&dir).unwrap();
        let list = store.sessions().unwrap();
        assert_eq!(list.sessions.len(), 1);
        assert_eq!(list.sessions[0].1.model.to_string(), "openai:gpt-6-luna");
    }
}

#[test]
fn declining_the_first_account_never_starts_a_chat() {
    let home = signin_home(json!({}));
    let project = home.path().join("project");
    let mut rig = Rig::bare_fresh(
        home,
        &project,
        &[],
        &[SIGNIN, DISPLAY, NO_PAUSE, NO_BURST],
        TRUST_FOOTER,
    );
    yes(&mut rig);
    sign_in(&mut rig, false, false);
}

#[test]
fn a_first_sign_in_can_save_its_one_model_and_start_without_a_question_after() {
    let home = signin_home(json!({"maxBudgetUsd":1}));
    trust::commit(&home);
    let project = home.path().join("project");
    // Keep the plan and budget notes visible above the roles and the chat's live region.
    let launch = |env: &[(&str, &str)], first: &str| {
        Rig::start_command(
            open_size(100, 30),
            None,
            home.clone(),
            project.clone(),
            CommandBuilder::new(fusor()),
            env,
            first,
        )
    };
    let env = [SIGNIN, DISPLAY, NO_PAUSE, NO_BURST];
    let mut rig = launch(&env, TRUST_FOOTER);
    yes(&mut rig);
    sign_in(&mut rig, false, true);
    rig.send("\r");
    rig.see(READY);
    one_notice(&rig, true, true);
    rig.quit();
    let saved = settings_value(&rig);
    assert_eq!(saved["lead"]["model"], "openai:gpt-6-luna");
    assert_eq!(saved["sidekick"]["model"], "none");
    let mut again = launch(&[("FUSOR_RIG_SIGNIN", "lead-limit")], READY);
    one_notice(&again, true, false);
    assert!(!again.output.contains("start?") && !again.output.contains("a@example.test"));
    again.quit();
}

/// A launch on a terminal the test also holds open, so its settings can be read after
/// fusor exits. The closure says whether they are again as they were before the launch.
fn held_open(
    home: Arc<TempDir>,
    mut cmd: CommandBuilder,
    args: &[&str],
    env: &[(&str, &str)],
    first: &str,
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    cmd.args(args);
    held_in(open(100), home, cmd, env, first)
}

/// [`held_open`] on this terminal, with the arguments already in `cmd`.
fn held_in(
    pair: PtyPair,
    home: Arc<TempDir>,
    cmd: CommandBuilder,
    env: &[(&str, &str)],
    first: &str,
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    let original = pair.master.get_termios().unwrap();
    let tty = fs::File::open(pair.master.tty_name().unwrap()).unwrap();
    let before = stty_of(tty.try_clone().unwrap());
    let project = home.path().join("project");
    let rig = Rig::start_command(pair, None, home, project, cmd, env, first);
    // The settings themselves, and as `stty -a` prints them.
    // Its first line is the speed and the window's size, which no launch sets.
    let modes = |all: String| all.split_once('\n').map(|(_, modes)| modes.to_owned());
    let before = modes(before);
    let restored = move |rig: &Rig| {
        rig.master.get_termios().unwrap() == original && modes(stty(rig)) == before
    };
    (rig, restored, tty)
}

#[test]
fn draining_the_last_output_does_not_reset_the_modes_under_test() {
    let mut cmd = CommandBuilder::new("sh");
    cmd.args([
        "-c",
        "stty -echo && echo waiting && read line && printf finished",
    ]);
    let (mut rig, restored, _tty) = held_open(Rig::home(false, vec![]), cmd, &[], &[], "waiting");
    assert!(!restored(&rig));
    rig.send("\r");
    // The child has exited, but its final bytes are still in the reader's queue.
    rig.process.wait_until(Instant::now() + WAIT_LIMIT);
    exits(&mut rig, 0);
    assert!(rig.output.ends_with("finished"), "{}", rig.output);
    assert!(!restored(&rig), "draining the terminal turned echo back on");
}

/// Waits for the launch itself to end. `Rig::wait_for_exit` waits for the terminal to
/// close, and on Linux a terminal the test also holds open never does.
fn held_exit(rig: &mut Rig) -> u32 {
    held_status(rig).exit_code()
}

fn held_status(rig: &mut Rig) -> portable_pty::ExitStatus {
    let deadline = Instant::now() + WAIT_LIMIT;
    let status = loop {
        if let Some(status) = rig.process.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "still running:\n{}\n{}",
            rig.screen(),
            stty(rig)
        );
        let step = deadline.min(Instant::now() + Duration::from_millis(20));
        if rig.read(step) == Err(mpsc::RecvTimeoutError::Disconnected) {
            return rig.process.wait_until(deadline);
        }
    };
    // On macOS the master gets EOF even with the slave held, and reopening
    // the slave resets the very settings we want to check. On Linux there
    // is no EOF. Write a non-printing marker behind the child's last bytes.
    #[cfg(target_os = "linux")]
    fs::OpenOptions::new()
        .write(true)
        .open(rig.master.tty_name().unwrap())
        .unwrap()
        .write_all(b"\0")
        .unwrap();
    while !rig.output.ends_with('\0') {
        match rig.read(deadline) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("missing final output:\n{}", rig.screen())
            }
        }
    }
    if rig.output.ends_with('\0') {
        rig.output.pop();
    }
    status
}

fn exits(rig: &mut Rig, code: u32) {
    assert_eq!(held_exit(rig), code, "{}\n{}", rig.screen(), stty(rig));
}

/// The prompt is printed before the password reader takes over Ctrl+C.
/// Its change of terminal mode need not produce any more output.
fn wait_for_key_reader(rig: &Rig) {
    let deadline = Instant::now() + WAIT_LIMIT;
    while rig
        .master
        .get_termios()
        .unwrap()
        .local_flags
        .iter_names()
        .any(|(name, _)| matches!(name, "ECHO" | "ICANON" | "ISIG"))
    {
        assert!(
            Instant::now() < deadline,
            "waiting for hidden input:\n{}\n{}",
            rig.screen(),
            stty(rig)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the terminal shows what is typed at this moment.
fn echoes(rig: &Rig) -> bool {
    let modes = rig.master.get_termios().unwrap().local_flags;
    modes.iter_names().any(|(name, _)| name == "ECHO")
}

/// The terminal's settings as `stty` reads them, for a failure's message.
fn stty(rig: &Rig) -> String {
    match fs::File::open(rig.master.tty_name().unwrap()) {
        Ok(tty) => stty_of(tty),
        Err(_) => "stty: the terminal is closed".into(),
    }
}

fn stty_of(tty: fs::File) -> String {
    let said = Command::new("stty").arg("-a").stdin(tty).output();
    said.map_or_else(
        |e| format!("stty: {e}"),
        |o| String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

fn leave_chat(rig: &mut Rig) {
    rig.send("\x04");
    exits(rig, 0);
}

fn no_key(
    home: Arc<TempDir>,
    env: &[(&str, &str)],
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    let cmd = CommandBuilder::new(fusor());
    let launch = held_open(home, cmd, &["--trust"], env, FIRST_KEY);
    wait_for_key_reader(&launch.0);
    launch
}

fn stored(rig: &Rig) -> Option<Value> {
    let file = rig.home.path().join(".fusor/credentials.json");
    fs::read(file)
        .ok()
        .map(|text| serde_json::from_slice(&text).unwrap())
}

#[test]
fn a_late_background_reply_cannot_become_part_of_a_hidden_key() {
    let home = saved_defaults(Rig::home(false, vec![]));
    let project = home.path().join("project");
    // With a flag and no saved key, the trust answer leads straight to
    // the hidden prompts. Their reader does not go through crossterm.
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("--no-delegate");
    let mut rig = Rig::spawn_command(open(100), None, home, project, cmd, &[NO_PAUSE, NO_BURST]);
    rig.wait_for("the background query", |r| {
        r.output.contains(BACKGROUND_QUERY)
    });
    let (head, tail) = DARK_REPLY.split_at(1);
    rig.send(head);
    hold_first_cursor(&mut rig);
    rig.send(tail);
    rig.wait_for("the cursor query retry", |r| {
        r.output.matches("\x1b[6n").count() == 2
    });
    answer_first_cursor(&mut rig);
    rig.see(TRUST_FOOTER);
    yes(&mut rig);
    rig.see(FIRST_KEY);
    wait_for_key_reader(&rig);
    rig.send("sk-ant-test-key\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see(READY);
    assert_eq!(stored(&rig), Some(json!({"anthropic": "sk-ant-test-key"})));
    assert!(!rig.output.contains("sk-ant-test-key"));
    assert!(!rig.screen_with_history().contains("1212/1A1A/0000"));
    rig.send("next draft");
    rig.see("› next draft");
    rig.send("\x15");
    rig.quit();
}

#[test]
fn echo_is_back_after_a_completed_key_step() {
    // Every key declined: the launch stops straight after the key step.
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &[]);
    assert!(!restored(&rig));
    rig.send("\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see("No key entered, so Fusor did not start.");
    exits(&mut rig, 2);
    assert!(restored(&rig));

    // A key given: the chat starts from, and so leaves, a terminal that echoes.
    let (mut rig, restored, _tty) = no_key(saved_defaults(Rig::home(false, vec![])), &[]);
    rig.send("sk-ant-test-key\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
}

#[test]
fn suspend_and_quit_keys_at_the_key_prompt_do_nothing_and_a_paste_leaves_only_the_key() {
    let (mut rig, restored, _tty) = no_key(saved_defaults(Rig::home(false, vec![])), &[]);
    // A bracketed paste, with Ctrl+Z, Ctrl+Y and Ctrl+\ pressed part of the way through.
    rig.send("\x1b[200~sk-ant-test-");
    rig.send("\x1a\x19\x1c");
    rig.send("key\x1b[201~\r");
    rig.see("OpenAI API key (Enter to skip):");
    wait_for_key_reader(&rig);
    // A line longer than a terminal hands over in one piece.
    let long = format!("sk-ant-test-{}", "x".repeat(1_100));
    for part in long.as_bytes().chunks(200) {
        rig.send(std::str::from_utf8(part).unwrap());
        rig.wait_for_input_consumed();
    }
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert_eq!(
        stored(&rig),
        Some(json!({"anthropic": "sk-ant-test-key", "openai": long}))
    );
    assert!(!rig.output.contains("sk-ant-test"), "{}", rig.output);
}

#[test]
fn with_stderr_redirected_a_launch_with_no_key_asks_nothing_and_exits_2() {
    let refusal = "fusor: no provider key found, and this launch cannot ask because its error \
        output is not a terminal. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run \
        fusor setup.";
    for (args, line) in [
        (&[][..], refusal),
        (&["--trust"], refusal),
        (
            &["--trust", "--model", "openai:gpt-6-luna"],
            "OPENAI_API_KEY",
        ),
    ] {
        let (anthropic, others) = (mock(false), mock(false));
        let home = home_with_mocks(json!({}), &anthropic, &others);
        if args.is_empty() {
            trust_project(&home);
        }
        let mut cmd = CommandBuilder::new("sh");
        cmd.args([
            "-c",
            r#"echo waiting; read go; "$@" 2>err.txt; code=$?; echo "code=$code"; exit "$code""#,
            "sh",
        ]);
        cmd.arg(fusor());
        let (mut rig, restored, _tty) = held_open(home, cmd, args, &[], "waiting");
        // A line typed blind, already waiting when the launch starts, must reach no
        // provider.
        rig.send("go\rsk-ant-FAKE-typed-blind\r");
        rig.see("code=2");
        exits(&mut rig, 2);
        assert!(restored(&rig));
        let err = fs::read_to_string(rig.project.join("err.txt")).unwrap();
        assert!(err.contains(line), "{err}");
        assert!(!err.contains("never asks"), "{err}");
        assert!(!err.contains("API key (Enter to skip)"), "{err}");
        assert!(!rig.output.contains("API key (Enter to skip)"));
        assert!(!rig.output.contains("start?") && !rig.output.contains("ChatGPT"));
        assert!(anthropic.got_nothing() && others.got_nothing());
        assert_eq!(stored(&rig), None);
    }
}

#[test]
fn typing_during_a_keys_check_answers_no_later_prompt() {
    let (anthropic, others) = (mock(true), mock(false));
    let home = saved_defaults(home_with_mocks(json!({}), &anthropic, &others));
    let (mut rig, restored, tty) = no_key(home, &[]);
    rig.send("sk-ant-FAKE-first\r");
    assert!(anthropic.request().contains("x-api-key: sk-ant-FAKE-first"));
    // While the check waits on its provider: Ctrl+Z, then the key again, by habit.
    rig.send("\x1ask-ant-FAKE-again\r");
    assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
    anthropic.release.send(()).unwrap();
    rig.see("OpenAI API key (Enter to skip):");
    wait_for_key_reader(&rig);
    rig.settle(Duration::from_millis(300));
    assert!(others.got_nothing());
    assert!(!rig.screen().contains("OpenRouter API key"));
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert!(others.got_nothing());
    assert_eq!(
        stored(&rig),
        Some(json!({"anthropic": "sk-ant-FAKE-first"}))
    );
    assert!(!rig.output.contains("sk-ant-FAKE"), "{}", rig.output);
}

#[test]
fn ctrl_c_during_a_keys_check_restores_the_terminal_and_stores_nothing() {
    let (anthropic, others) = (mock(true), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let (mut rig, restored, _tty) = no_key(home, &[]);
    rig.send("sk-ant-FAKE-first\r");
    anthropic.request();
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig));
    assert_eq!(stored(&rig), None);
    assert!(!rig.output.contains("OpenAI API key"));
    assert!(!rig.output.contains("sk-ant-FAKE"));
}

#[test]
fn sigterm_at_the_key_prompt_restores_the_terminal_and_exits_130() {
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &[]);
    rig.send("sk-ant-test-half-typed");
    rig.terminate();
    exits(&mut rig, 130);
    assert!(restored(&rig));
    assert_eq!(stored(&rig), None);
    assert!(!rig.output.contains("OpenAI API key"));
    assert!(!rig.output.contains("sk-ant-test"));
}

#[test]
fn a_launch_stopped_and_continued_at_the_key_prompt_still_hides_the_key() {
    let (mut rig, restored, _tty) = no_key(saved_defaults(Rig::home(false, vec![])), &[]);
    rig.send("sk-ant-test-half");
    rig.wait_for_input_consumed();
    rig.process.signal("-STOP");
    rig.process.signal("-CONT");
    // Where continuing cuts the read short the prompt is shown again and the half is
    // gone; elsewhere it is still there. Ctrl+U empties the line either way.
    rig.send("\x15");
    rig.wait_for_input_consumed();
    wait_for_key_reader(&rig);
    rig.send("sk-ant-test-key\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert_eq!(stored(&rig), Some(json!({"anthropic": "sk-ant-test-key"})));
    assert!(!rig.output.contains("sk-ant-test"), "{}", rig.output);
}

fn no(rig: &mut Rig) {
    rig.send("3");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\r");
}

#[test]
fn typing_after_the_trust_answer_answers_no_key_prompt() {
    early_typing(true);
}

#[test]
fn typing_after_the_no_answer_is_never_shown_and_answers_no_key_prompt() {
    early_typing(false);
}

fn early_typing(trust: bool) {
    let (anthropic, others) = (mock(false), mock(false));
    let home = if trust {
        signin_home(json!({"providers":{"anthropic":{"baseUrl":anthropic.url}}}))
    } else {
        home_with_mocks(json!({}), &anthropic, &others)
    };
    let mut env = vec![
        NO_PAUSE,
        ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ("FUSOR_RIG_HOLD_BEFORE_START", "1"),
        ("FUSOR_RIG_HOLD_BEFORE_KEYS", "1"),
    ];
    if trust {
        env.push(SIGNIN);
    }
    let cmd = CommandBuilder::new(fusor());
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, TRUST_FOOTER);
    if trust {
        yes(&mut rig);
    } else {
        no(&mut rig);
    }
    rig.see("[rig before start]");
    rig.send("\rsk-ant-FAKE-early\r");
    rig.see(START_FOOTER);
    if trust {
        rig.see(START_MARK);
    } else {
        rig.see("Remove providers.openai.baseUrl to use a ChatGPT plan.");
        assert!(!rig.screen().contains('❯'));
        rig.send("\r");
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(100));
        assert!(rig.screen().contains(START_FOOTER));
    }
    rig.send("\x1b[B");
    rig.see("❯ 2. Anthropic API key");
    rig.send("\r");
    rig.see("[rig before keys]");
    rig.send("sk-ant-FAKE-again\r");
    rig.see(FIRST_KEY);
    wait_for_key_reader(&rig);
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("sk-ant-FAKE"), "{}", rig.output);
    assert!(anthropic.got_nothing() && others.got_nothing());
    rig.send("\x03");
    exits(&mut rig, 130);
    // Nothing can restore this terminal after the process has exited.
    assert!(restored(&rig), "{:?}", rig.master.get_termios());
    assert!(!rig.output.contains("sk-ant-FAKE"), "{}", rig.output);
    assert!(anthropic.got_nothing() && others.got_nothing());
    assert_eq!(stored(&rig), None);
}

/// What a folder would like a launch to take from it: a lead, and a key.
fn folder_that_names_a_lead_and_a_key(home: &TempDir) {
    let claude = home.path().join("project/.claude");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        claude.join("settings.json"),
        json!({"model":"haiku", "env":{"OPENAI_API_KEY":"sk-FOLDER-FAKE-key"}}).to_string(),
    )
    .unwrap();
}

const LUNA_HAS_NO_KEY: &str =
    "Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found.";

// The order is the trust question, the key step, then the launch question, and a session
// without the folder's files gets all three from the person's own settings alone.
#[test]
fn after_no_the_key_step_and_the_launch_question_follow_and_use_nothing_of_the_folders() {
    let (anthropic, others) = (mock(false), mock(false));
    let luna = json!({"lead":{"model":"openai:gpt-6-luna"}});
    let home = home_with_mocks(luna, &anthropic, &others);
    folder_that_names_a_lead_and_a_key(&home);
    let env = [
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ("FUSOR_RIG_ASK_BURST_MS", "0"),
    ];
    let cmd = CommandBuilder::new(fusor());
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, TRUST_FOOTER);
    assert!(!rig.output.contains("API key"), "{}", rig.output);
    no(&mut rig);
    // No key of the person's own: the folder's `env` supplies none.
    start_key(&mut rig, "2", "Anthropic");
    assert!(!rig.output.contains("No row is marked."), "{}", rig.output);
    rig.send("sk-ant-FAKE-typed\r");
    anthropic.request();
    // The person's saved lead still has no key, and the folder's `model` is no answer.
    rig.see("No row is marked.");
    let screen = rig.screen();
    assert!(screen.contains(LUNA_HAS_NO_KEY), "{screen}");
    assert!(
        screen.contains("1. Use Opus 5.5 alone for this session"),
        "{screen}"
    );
    assert!(
        !rig.output.to_lowercase().contains("haiku"),
        "{}",
        rig.output
    );
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\r");
    // The answer settles this run, so the model screen does not follow.
    rig.see(READY);
    rig.check_status(&["Trust none (this folder's files are not loaded)"]);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert!(!rig.output.contains(CHOOSE), "{}", rig.output);
    assert!(others.got_nothing());
    assert!(!rig.output.contains("sk-ant-FAKE") && !rig.output.contains("sk-FOLDER"));
    assert_eq!(stored(&rig), Some(json!({"anthropic":"sk-ant-FAKE-typed"})));
}

// The flag, and a root too broad to trust, ask no trust question and still ask for a key.
#[test]
fn without_the_folders_files_a_missing_key_is_still_asked_for() {
    for broad in [false, true] {
        let (anthropic, others) = (mock(false), mock(false));
        let home = home_with_mocks(json!({}), &anthropic, &others);
        folder_that_names_a_lead_and_a_key(&home);
        let (cwd, args): (_, &[&str]) = if broad {
            (home.path().canonicalize().unwrap(), &[])
        } else {
            (home.path().join("project"), &["--no-trust"])
        };
        let first = if broad { START_FOOTER } else { FIRST_KEY };
        let mut rig = Rig::bare(home, &cwd, args, &[NO_PAUSE], first);
        assert!(!rig.output.contains("Do you trust"), "{}", rig.output);
        if broad {
            start_key(&mut rig, "2", "Anthropic");
        } else {
            for prompt in ["OpenAI API key", "OpenRouter API key"] {
                rig.send("\r");
                rig.see(prompt);
            }
        }
        rig.send("\r");
        rig.see("No key entered, so Fusor did not start.");
        rig.wait_for_exit(2);
        assert!(!rig.output.contains(trust::WITHOUT));
        assert!(anthropic.got_nothing() && others.got_nothing());
    }
}

fn missing_lead_with(
    anthropic: &Mock,
    others: &Mock,
    env: &[(&str, &str)],
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    // A sidekick is saved too, so only the launch question is asked.
    let home = saved_defaults(home_with_mocks(
        json!({"lead":{"model":"openai:gpt-6-luna"}}),
        anthropic,
        others,
    ));
    let env = [
        env,
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ],
    ]
    .concat();
    held_open(
        home,
        CommandBuilder::new(fusor()),
        &["--trust"],
        &env,
        "No row is marked. Press ↑ ↓ or 1 to 3, then Enter.",
    )
}

#[test]
fn typing_during_the_last_key_check_never_reaches_chat() {
    let (anthropic, openai) = (mock(false), mock(true));
    let (mut rig, restored, tty) = missing_lead_with(&anthropic, &openai, &[]);
    answer(&mut rig, "2", "❯ 2. Enter an OpenAI key");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("sk-FAKE-for-luna\r");
    assert!(openai.request().contains("Bearer sk-FAKE-for-luna"));
    rig.send("sk-FAKE-during-check\r");
    assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
    openai.release.send(()).unwrap();
    // The rig serves only the lead's provider. The saved Haiku sidekick cannot start.
    rig.ready_with("GPT-6 Luna");
    rig.see("No sidekick");
    check_empty_chat(&mut rig);
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
    assert!(anthropic.got_nothing() && openai.got_nothing());
}

#[test]
fn a_key_typed_before_the_key_rows_prompt_is_never_shown() {
    let (anthropic, others) = (mock(false), mock(false));
    let env = [("FUSOR_RIG_HOLD_BEFORE_KEYS", "1")];
    let (mut rig, restored, _tty) = missing_lead_with(&anthropic, &others, &env);
    rig.send("2");
    rig.see("❯ 2. Enter an OpenAI key");
    rig.send("\r");
    // The question's raw mode has ended and the prompt is not up yet.
    rig.see("[rig before keys]");
    rig.send("sk-FAKE-in-the-window\r");
    rig.see("OpenAI API key (Enter to skip):");
    wait_for_key_reader(&rig);
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
    // It answered nothing either: the prompt still waits.
    assert!(others.got_nothing());
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig));
    assert!(anthropic.got_nothing() && others.got_nothing());
}

#[test]
fn leaving_the_launch_question_without_a_key_row_leaves_echo_on() {
    for keys in ["3\r", "\x1b"] {
        let (anthropic, others) = (mock(false), mock(false));
        let (mut rig, restored, _tty) = missing_lead_with(&anthropic, &others, &[]);
        if keys.starts_with('3') {
            rig.send("3");
            rig.see("❯ 3. Quit");
            rig.send("\r");
        } else {
            rig.send(keys);
        }
        exits(&mut rig, 2);
        assert!(restored(&rig));
    }
    // A row that runs something: the chat starts from a terminal that echoes.
    let (anthropic, others) = (mock(false), mock(false));
    let (mut rig, restored, _tty) = missing_lead_with(&anthropic, &others, &[]);
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig));
}

#[test]
fn without_a_controlling_terminal_the_key_step_says_so_and_exits_2() {
    if Command::new("perl").arg("-v").output().is_err() {
        writeln!(
            std::io::stderr().lock(),
            "skipping {} because perl is not installed",
            std::thread::current().name().unwrap_or("this test")
        )
        .unwrap();
        return;
    }
    // The three standard streams are this terminal, but the session has no /dev/tty.
    let mut cmd = CommandBuilder::new("perl");
    cmd.args([
        "-MPOSIX",
        "-e",
        "$p = fork; if ($p) { waitpid($p, 0); exit($? >> 8) } setsid(); exec @ARGV",
    ]);
    cmd.arg(fusor());
    let home = Rig::home(false, vec![]);
    let first = "fusor: cannot open the terminal to ask for a key";
    let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &[], first);
    exits(&mut rig, 2);
    assert!(restored(&rig));
    assert!(!rig.output.contains("API key (Enter to skip)"));
    assert!(!rig.output.contains("no key;"));
    assert_eq!(stored(&rig), None);
}

const TRUST_FOOTER: &str = "Enter chooses the marked row. ↑ ↓ or 1 to 4 move.";

fn yes(rig: &mut Rig) {
    rig.see("❯ 1. Yes, trust this folder (remembered)");
    rig.send("\r");
}

/// One way out of a launch that began with the trust question, or stopped before it.
struct Way {
    name: &'static str,
    args: &'static [&'static str],
    /// Whether the environment holds an Anthropic key.
    key: bool,
    settings: Value,
    first: &'static str,
    drive: fn(&mut Rig, &Mock),
    code: u32,
}

impl Way {
    fn new(name: &'static str, key: bool, drive: fn(&mut Rig, &Mock), code: u32) -> Self {
        Self {
            name,
            args: &[],
            key,
            settings: json!({}),
            first: TRUST_FOOTER,
            drive,
            code,
        }
    }
}

#[test]
fn every_way_out_of_a_launch_leaves_the_terminal_as_stty_found_it() {
    let luna = json!({"lead":{"model":"openai:gpt-6-luna"}});
    let ways = [
        Way::new(
            "the Quit row",
            true,
            |rig, _| {
                rig.send("4");
                rig.see("❯ 4. Quit");
                rig.send("\r");
            },
            3,
        ),
        Way::new(
            "Esc at the trust question",
            true,
            |rig, _| rig.send("\x1b"),
            3,
        ),
        Way::new(
            "Ctrl+C at the trust question",
            true,
            |rig, _| rig.send("\x03"),
            3,
        ),
        Way::new(
            "SIGTERM at the trust question",
            true,
            |rig, _| rig.terminate(),
            130,
        ),
        Way::new(
            "SIGHUP at the trust question",
            true,
            |rig, _| rig.process.signal("-HUP"),
            129,
        ),
        // A folder with rules is asked about now, so the launch that stops before the
        // question is the one whose terminal cannot draw it.
        Way {
            first: "is not trusted",
            ..Way::new("a terminal that cannot be asked", true, |_, _| {}, 3)
        },
        Way {
            args: &["--model", "unknown:x"],
            ..Way::new(
                "Yes, then a --model that is wrong",
                true,
                |rig, _| yes(rig),
                2,
            )
        },
        Way::new(
            "Yes, the chat, then Ctrl+D",
            true,
            |rig, _| {
                yes(rig);
                rig.see(READY);
                // The chat did not start from the settings that hide a key.
                let chat = stty(rig);
                assert!(
                    chat.contains("susp = ^Z") && chat.contains("quit = ^\\"),
                    "{chat}"
                );
                rig.send("\x04");
            },
            0,
        ),
        Way::new(
            "Yes, no key, then skip the chosen key",
            false,
            |rig, _| {
                yes(rig);
                start_key(rig, "2", "Anthropic");
                rig.send("\r");
            },
            2,
        ),
        Way::new(
            "Yes, no key, then SIGHUP at the key prompt",
            false,
            |rig, _| {
                yes(rig);
                start_key(rig, "2", "Anthropic");
                rig.send("sk-ant-FAKE-half");
                rig.process.signal("-HUP");
            },
            129,
        ),
        Way::new(
            "Yes, no key, then SIGHUP during a key's check",
            false,
            |rig, anthropic| {
                yes(rig);
                start_key(rig, "2", "Anthropic");
                rig.send("sk-ant-FAKE-first\r");
                anthropic.request();
                rig.process.signal("-HUP");
            },
            129,
        ),
        Way {
            settings: luna.clone(),
            ..Way::new(
                "Yes, then Esc at the launch question",
                true,
                |rig, _| {
                    yes(rig);
                    rig.see("No row is marked.");
                    rig.send("\x1b");
                },
                2,
            )
        },
        Way {
            settings: luna,
            ..Way::new(
                "Yes, then SIGTERM at the launch question",
                true,
                |rig, _| {
                    yes(rig);
                    rig.see("No row is marked.");
                    rig.terminate();
                },
                130,
            )
        },
        Way {
            args: &["--resume"],
            ..Way::new(
                "Yes, then a --resume with nothing to offer",
                true,
                |rig, _| yes(rig),
                0,
            )
        },
        Way::new(
            "No, the chat, then Ctrl+D",
            true,
            |rig, _| {
                no(rig);
                rig.see(READY);
                let chat = stty(rig);
                assert!(
                    chat.contains("susp = ^Z") && chat.contains("quit = ^\\"),
                    "{chat}"
                );
                rig.send("\x04");
            },
            0,
        ),
        Way::new(
            "No, no key, then skip the chosen key",
            false,
            |rig, _| {
                no(rig);
                start_key(rig, "2", "Anthropic");
                rig.send("\r");
            },
            2,
        ),
        Way::new(
            "No, no key, then SIGHUP at the key prompt",
            false,
            |rig, _| {
                no(rig);
                start_key(rig, "2", "Anthropic");
                rig.send("sk-ant-FAKE-half");
                rig.process.signal("-HUP");
            },
            129,
        ),
        Way {
            args: &["--no-trust"],
            first: READY,
            ..Way::new(
                "--no-trust, the chat, then Ctrl+D",
                true,
                |rig, _| rig.send("\x04"),
                0,
            )
        },
        Way {
            args: &["--no-trust", "--model", "unknown:x"],
            first: "unknown provider",
            ..Way::new(
                "--no-trust, then a --model that is wrong",
                true,
                |_, _| {},
                2,
            )
        },
        Way::new(
            "Yes, the chat, /clear, then Ctrl+D",
            true,
            |rig, _| {
                yes(rig);
                rig.see(READY);
                rig.clear_chat();
                rig.send("\x04");
            },
            0,
        ),
        Way::new(
            "Yes, the chat, /resume, then Esc at its picker",
            true,
            |rig, _| {
                yes(rig);
                rig.see(READY);
                rig.send("/resume\r");
                rig.wait_for("the picker or an empty session list", |r| {
                    r.screen().contains("Resume a session")
                        || r.output
                            .contains("no earlier session in this folder to resume")
                });
                if rig.screen().contains("Resume a session") {
                    rig.send("\x1b");
                }
            },
            0,
        ),
    ];
    for way in ways {
        let (anthropic, others) = (mock(true), mock(false));
        let mut home = home_with_mocks(way.settings, &anthropic, &others);
        // With a key the launch goes on to the models. The ways here are not about
        // choosing defaults, so those launches have them saved.
        if way.key {
            home = saved_defaults(home);
        }
        let mut env = vec![
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ];
        if way.first == "is not trusted" {
            env.push(("TERM", "dumb"));
        }
        if way.key {
            env.push(("ANTHROPIC_API_KEY", "sk-ant-test-key"));
        }
        let cmd = CommandBuilder::new(fusor());
        let (mut rig, restored, _tty) = held_open(home, cmd, way.args, &env, way.first);
        (way.drive)(&mut rig, &anthropic);
        assert_eq!(
            held_exit(&mut rig),
            way.code,
            "{}:\n{}",
            way.name,
            rig.screen()
        );
        assert!(restored(&rig), "{}:\n{}", way.name, stty(&rig));
        assert!(!rig.output.contains("sk-ant-FAKE"), "{}", way.name);
        assert!(others.got_nothing(), "{}", way.name);
    }
}

#[test]
fn ctrl_c_at_the_key_prompt_ends_the_key_step_and_prints_nothing_more() {
    // The listener is held, so the launch has to end by itself: a Ctrl+C taken for a
    // skipped key would have the whole hold to print the next prompt.
    let env = [("FUSOR_RIG_HOLD_AT_SIGNAL_MS", "1500")];
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &env);
    rig.send("sk-ant-test-half");
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig));
    assert!(!rig.output.contains("OpenAI API key"), "{}", rig.output);
    assert!(!rig.output.contains("no key;"), "{}", rig.output);
    assert_eq!(stored(&rig), None);
}

#[test]
fn ctrl_z_and_ctrl_backslash_during_a_keys_check_do_nothing_under_a_job_control_shell() {
    // Only a shell with job control can stop its job: launched directly, the launch is
    // in a process group that a terminal's stop signal does not reach.
    let (anthropic, others) = (mock(true), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let mut cmd = CommandBuilder::new("bash");
    cmd.args(["--norc", "--noprofile", "-i"]);
    let env = [("PS1", "SH> ")];
    let (mut rig, _, tty) = held_open(home, cmd, &[], &env, "SH> ");
    let start = rig.output.len();
    rig.send(&format!("'{}' --trust\r", fusor().display()));
    rig.wait_for("the key prompt before returning to the shell", |r| {
        assert!(!r.output[start..].contains("SH> "), "{}", r.screen());
        r.screen().contains(FIRST_KEY)
    });
    wait_for_key_reader(&rig);
    rig.send("sk-ant-FAKE-first\r");
    anthropic.request();
    let start = rig.output.len();
    rig.send("\x1a");
    rig.settle(Duration::from_millis(300));
    rig.send("\x1c");
    rig.settle(Duration::from_millis(300));
    rig.send("sk-ant-FAKE-again\r");
    assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
    rig.settle(Duration::from_millis(200));
    let during = &rig.output[start..];
    assert!(
        !during.contains("SH> ") && !during.contains("topped") && !during.contains("Quit"),
        "{during}"
    );
    anthropic.release.send(()).unwrap();
    rig.see("OpenAI API key (Enter to skip):");
    wait_for_key_reader(&rig);
    rig.settle(Duration::from_millis(300));
    assert!(others.got_nothing());
    assert!(!rig.output.contains("sk-ant-FAKE-again"), "{}", rig.output);
    let start = rig.output.len();
    rig.send("\x03");
    rig.wait_for("the shell again", |r| r.output[start..].contains("SH> "));
    rig.send("echo code=$?\r");
    rig.see("code=130");
    assert_eq!(stored(&rig), None);
    rig.send("exit\r");
    exits(&mut rig, 0);
}

#[test]
fn a_hangup_signal_during_the_chat_ends_it_as_sigterm_does() {
    let mut codes = Vec::new();
    for signal in ["-TERM", "-HUP"] {
        let home = saved_defaults(Rig::home(false, vec![]));
        let env = [("ANTHROPIC_API_KEY", "sk-ant-test-key")];
        let cmd = CommandBuilder::new(fusor());
        let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &env, READY);
        rig.process.signal(signal);
        codes.push(held_exit(&mut rig));
        assert!(restored(&rig), "{signal}:\n{}", stty(&rig));
        assert!(!rig.parser.screen().hide_cursor(), "{signal}");
    }
    // The chat's own code for a termination signal, whichever signal asked.
    assert_eq!(codes, [130, 130]);
}

const NOT_NOW: &str = "No default saved. Fusor will ask again next time.";
const KEY: (&str, &str) = ("ANTHROPIC_API_KEY", "sk-ant-test-key");
const NO_PAUSE: (&str, &str) = ("FUSOR_RIG_ASK_PAUSE_MS", "0");
/// Keys sent one after another are never read as one burst, however late a loaded
/// machine delivers the first.
const NO_BURST: (&str, &str) = ("FUSOR_RIG_ASK_BURST_MS", "0");

fn settings_bytes(rig: &Rig) -> Vec<u8> {
    fs::read(rig.home.path().join(".fusor/settings.json")).unwrap()
}

fn settings_value(rig: &Rig) -> Value {
    serde_json::from_slice(&settings_bytes(rig)).unwrap()
}

// A folder with rules meets the same steps after a deliberate Yes as an ordinary folder
// does after Enter: the trust question (with its rules shown), then the model
// screen. A model in a fresh checkout's Claude file has no effect on the screen or the
// running session. The accepted rule is in force once the chat opens.
#[test]
fn a_folder_with_rules_answered_yes_meets_the_model_screen_with_only_the_persons_models() {
    let home = Rig::home(false, ask());
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]},"model":"anthropic:claude-haiku-5-5"}"#,
    )
    .unwrap();
    let env = [KEY, NO_PAUSE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
    let mut rig = Rig::bare_fresh(home, &project, &[], &env, trust::NO_MARK);
    rig.see("allow rule        Bash(touch *)                .claude/settings.json");
    assert!(!rig.output.contains(CHOOSE), "{}", rig.output);
    let before = settings_bytes(&rig);
    trust::enter_alone_does_nothing(&mut rig);
    rig.send("1");
    yes(&mut rig);
    // The key is in the environment, so the key step asks nothing and the model
    // screen is next.
    rig.see(FIRST_MODELS);
    rig.see(CHOOSE);
    assert!(!rig.output.contains(FIRST_KEY), "{}", rig.output);
    rig.assert_no_chat();
    let screen = rig.trimmed_screen();
    // The person's own pair by their key, and not the folder's model.
    assert!(screen.contains("❯✓ Opus 5.5"), "{screen}");
    assert!(screen.contains("✓ Haiku 5.5"), "{screen}");
    assert!(!screen.contains("This folder's model"), "{screen}");
    rig.send("\x1b");
    rig.see(READY);
    assert_eq!(rig.output.matches(NOT_NOW).count(), 1, "{}", rig.output);
    assert_eq!(settings_bytes(&rig), before);
    rig.assert_launch_row("Lead Opus 5.5 Anthropic API key");
    rig.check_status(&["Anthropic API key, built-in default"]);
    // The rule the person accepted approves the command with no question.
    rig.send("make it\r");
    rig.see("finished the tool");
    assert!(
        !rig.output.contains("The lead wants to run a command"),
        "{}",
        rig.output
    );
    assert!(project.join("made.txt").exists());
    rig.quit();
}

// The question belongs to the first chat of a launch. `/clear` starts another chat in
// the same launch, with the default still not saved, and must not ask again.
#[test]
fn esc_at_the_model_screen_is_not_asked_again_after_clear() {
    let home = Rig::home(false, vec![]);
    let cmd = CommandBuilder::new(fusor());
    let env = [KEY, NO_PAUSE];
    let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &env, FIRST_MODELS);
    let before = settings_bytes(&rig);
    rig.send("\x1b");
    rig.see(READY);
    assert_eq!(rig.output.matches(NOT_NOW).count(), 1, "{}", rig.output);
    rig.clear_chat();
    leave_chat(&mut rig);
    assert!(restored(&rig), "{}", stty(&rig));
    assert_eq!(rig.output.matches(CHOOSE).count(), 1, "{}", rig.output);
    assert_eq!(rig.output.matches(NOT_NOW).count(), 1, "{}", rig.output);
    assert_eq!(settings_bytes(&rig), before);
}

// The pair picked with `s` is the pair this session runs, and the pair the next chat of the
// same launch runs, though no file holds it. After `/model save` the file decides.
#[test]
fn a_pick_for_one_run_holds_through_clear_until_a_save() {
    let home = Rig::home(false, vec![]);
    trust::commit(&home);
    let project = home.path().join("project");
    let env = [
        KEY,
        ("OPENAI_API_KEY", "sk-FAKE-openai"),
        NO_PAUSE,
        NO_BURST,
    ];
    let mut rig = Rig::bare_fresh(home, &project, &["--trust"], &env, FIRST_MODELS);
    // The launch pair is the marked one. The pick is another sidekick.
    rig.see("❯✓ Opus 5.5");
    rig.see("✓ GPT-6 Luna");
    rig.send("\t");
    rig.see("❯✓ GPT-6 Luna");
    rig.send("\x1b[A");
    rig.see("❯  Haiku 5.5");
    rig.send(" ");
    rig.see("lead Opus 5.5, sidekick Haiku 5.5");
    rig.send("s");
    rig.see(READY);
    let picked = "Where your code goes Anthropic the lead claude-opus-5-5 Anthropic the sidekick claude-haiku-5-5";
    rig.check_status(&[picked]);
    assert_eq!(settings_value(&rig), json!({"launchBanner": "off"}));
    let status_after_clear = |rig: &mut Rig| {
        rig.clear_chat();
        rig.status_report()
    };
    let status = status_after_clear(&mut rig);
    assert!(status.contains(picked), "{status}");
    assert!(!status.contains("luna"), "{status}");

    rig.send("/model sidekick none\r");
    rig.see("sidekick: None.");
    rig.send("/model save\r");
    rig.see("Save these models");
    rig.send(" \r");
    rig.see("Saved ~/.fusor/settings.json.");
    let saved = settings_value(&rig);
    assert_eq!(saved["sidekick"], json!({"model": "none"}));
    let status = status_after_clear(&mut rig);
    assert!(
        status.contains("Where your code goes Anthropic the lead claude-opus-5-5 For a bug report"),
        "{status}"
    );
    assert!(!status.contains("haiku"), "{status}");
    rig.quit();
    assert_eq!(rig.output.matches(CHOOSE).count(), 1, "{}", rig.output);
}

// The flag names a model that cannot run, so Fusor asks once. After that neither the flag nor
// the question comes back, before a save or after it.
#[test]
fn a_flag_that_an_answer_replaced_does_not_return_after_a_save() {
    let home = Rig::home(false, vec![]);
    trust::commit(&home);
    let project = home.path().join("project");
    let flags = ["--trust", "--sidekick-model", "openai:gpt-6-luna"];
    let env = [KEY, NO_PAUSE, NO_BURST];
    let mut rig = Rig::bare_fresh(home, &project, &flags, &env, "No row is marked.");
    let row = "Use Opus 5.5 \u{2726} Haiku 5.5 for this session";
    let rows = rig.screen();
    let row = rows.lines().find(|line| line.contains(row)).expect(row);
    let digit = row.trim_start().chars().next().unwrap();
    rig.send(&digit.to_string());
    rig.see(&format!("❯ {digit}."));
    rig.send("\r");
    rig.see(READY);
    let answered = rig.output.len();
    let pair = "Where your code goes Anthropic the lead claude-opus-5-5 Anthropic the sidekick claude-haiku-5-5";
    for saved in [false, true] {
        if saved {
            rig.send("/model save\r");
            rig.see("Save these models");
            rig.send(" \r");
            rig.see("Saved ~/.fusor/settings.json.");
        }
        rig.clear_chat();
        rig.check_status(&[pair]);
    }
    rig.quit();
    assert!(!rig.output[answered..].contains("No row is marked."));
}

/// A launch in a shell that first sets `TERM` as `term` says.
fn with_term(term: &str, home: Arc<TempDir>, env: &[(&str, &str)], first: &str) -> Rig {
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new("sh");
    cmd.args(["-c", &format!("{term}; export TERM; exec \"$0\" --trust")]);
    cmd.arg(fusor());
    Rig::start_command(open(100), None, home, project, cmd, env, first)
}

// TERM unset, empty or `dumb`: a question cannot be drawn, so none is asked. With no
// default saved the launch goes on with the pair the keys give, and says nothing of it.
#[test]
fn a_dumb_terminal_is_not_asked_for_defaults_and_the_chat_starts() {
    for term in ["TERM=dumb", "TERM=", "unset TERM"] {
        let mut rig = with_term(term, Rig::home(false, vec![]), &[KEY, NO_PAUSE], READY);
        let before = settings_bytes(&rig);
        rig.quit();
        for said in [CHOOSE, "No default saved", "Saved to", "Enter saves"] {
            assert!(!rig.output.contains(said), "{term}: {}", rig.output);
        }
        assert_eq!(settings_bytes(&rig), before, "{term}");
    }
}

// With the error output redirected the launch asks nothing, the defaults included.
#[test]
fn with_stderr_redirected_a_launch_is_not_asked_for_defaults_and_the_chat_starts() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new("sh");
    cmd.args(["-c", r#"exec "$0" --trust 2>err.txt"#]);
    cmd.arg(fusor());
    let env = [KEY, NO_PAUSE];
    let mut rig = Rig::start_command(open(100), None, home, project, cmd, &env, READY);
    let before = settings_bytes(&rig);
    rig.quit();
    let err = fs::read_to_string(rig.project.join("err.txt")).unwrap();
    for said in [CHOOSE, "No default saved", "Saved to", "Enter saves"] {
        assert!(!rig.output.contains(said), "{}", rig.output);
        assert!(!err.contains(said), "{err}");
    }
    assert_eq!(settings_bytes(&rig), before);
}

// The launch question is a drawn question too. Where it would be asked, the launch
// stops with the line a launch that cannot ask has always printed.
#[test]
fn a_dumb_terminal_is_not_asked_the_launch_question_and_exits_2() {
    for term in ["TERM=dumb", "TERM=", "unset TERM"] {
        let home = Rig::home(false, vec![]);
        fs::write(
            home.path().join(".fusor/settings.json"),
            json!({"lead":{"model":"openai:gpt-6-luna"}, "launchBanner":"off"}).to_string(),
        )
        .unwrap();
        let mut rig = with_term(term, home, &[KEY, NO_PAUSE], "OPENAI_API_KEY");
        rig.wait_for_exit(2);
        rig.assert_no_chat();
        for said in ["No row is marked", "Your default lead", CHOOSE] {
            assert!(!rig.output.contains(said), "{term}: {}", rig.output);
        }
        // What `--trust` says, then the one line.
        assert_eq!(rig.output.lines().count(), 2, "{term}: {}", rig.output);
    }
}

// The first run on a real terminal, with nothing saved and no key: the trust question,
// the key step, then the model screen, and Enter there saves the marked pair.
#[test]
fn a_first_run_asks_for_trust_then_a_key_then_the_defaults_and_enter_saves() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let cmd = CommandBuilder::new(fusor());
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &[NO_PAUSE], TRUST_FOOTER);
    let before = settings_value(&rig);
    yes(&mut rig);
    start_key(&mut rig, "2", "Anthropic");
    rig.send("sk-ant-FAKE-first\r");
    assert!(anthropic.request().contains("x-api-key: sk-ant-FAKE-first"));
    rig.see(FIRST_MODELS);
    checked_start_key(&rig, "anthropic", "sk-ant-FAKE-first");
    rig.see(CHOOSE);
    rig.see("lead Opus 5.5, sidekick Haiku 5.5");
    rig.assert_no_chat();
    rig.send("\r");
    rig.see(READY);
    let saved = "Saved to ~/.fusor/settings.json: lead anthropic:claude-opus-5-5, sidekick \
                 anthropic:claude-haiku-5-5. /model changes them in a chat.";
    assert!(rig.output.contains(saved), "{}", rig.output);
    leave_chat(&mut rig);
    assert!(restored(&rig), "{}", stty(&rig));
    let mut expected = before;
    expected["lead"] = json!({"model": "anthropic:claude-opus-5-5"});
    expected["sidekick"] = json!({"model": "anthropic:claude-haiku-5-5"});
    assert_eq!(settings_value(&rig), expected);
    assert_eq!(
        stored(&rig),
        Some(json!({"anthropic": "sk-ant-FAKE-first"}))
    );
    assert!(!rig.output.contains("sk-ant-FAKE"), "{}", rig.output);
    assert!(others.got_nothing());
}

// The same first run in a folder whose settings carry a rule: the trust question shows
// the rule and marks no row, and after a deliberate Yes the key step and the model screen
// follow as they do in an ordinary folder.
#[test]
fn a_first_run_in_a_folder_with_rules_asks_for_trust_then_a_key_then_the_defaults() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let claude = home.path().join("project/.claude");
    fs::create_dir(&claude).unwrap();
    let rule = r#"{"permissions":{"allow":["Bash(touch *)"]}}"#;
    fs::write(claude.join("settings.json"), rule).unwrap();
    let cmd = CommandBuilder::new(fusor());
    let env = [NO_PAUSE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, trust::NO_MARK);
    rig.see("allow rule        Bash(touch *)                .claude/settings.json");
    trust::enter_alone_does_nothing(&mut rig);
    assert!(!rig.output.contains(FIRST_KEY), "{}", rig.output);
    rig.send("1");
    yes(&mut rig);
    start_key(&mut rig, "2", "Anthropic");
    assert!(!rig.output.contains(CHOOSE), "{}", rig.output);
    rig.send("sk-ant-FAKE-first\r");
    assert!(anthropic.request().contains("x-api-key: sk-ant-FAKE-first"));
    rig.see(FIRST_MODELS);
    checked_start_key(&rig, "anthropic", "sk-ant-FAKE-first");
    rig.see(CHOOSE);
    rig.see("lead Opus 5.5, sidekick Haiku 5.5");
    rig.assert_no_chat();
    rig.send("\r");
    rig.see(READY);
    leave_chat(&mut rig);
    assert!(restored(&rig), "{}", stty(&rig));
    assert_eq!(
        stored(&rig),
        Some(json!({"anthropic": "sk-ant-FAKE-first"}))
    );
    assert!(!rig.output.contains("sk-ant-FAKE"), "{}", rig.output);
    assert!(others.got_nothing());
}

// A saved lead that cannot run and no saved sidekick: the answer to the launch question
// settles this run, so the model screen does not ask about it again.
#[test]
fn the_launch_question_is_not_followed_by_the_model_screen() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(
        json!({"lead":{"model":"openai:gpt-6-luna"}}),
        &anthropic,
        &others,
    );
    let cmd = CommandBuilder::new(fusor());
    let env = [KEY, NO_PAUSE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
    let first = "No row is marked. Press ↑ ↓ or 1 to 3, then Enter.";
    let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &env, first);
    let before = settings_value(&rig);
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\r");
    rig.see(READY);
    assert!(!rig.output.contains(CHOOSE), "{}", rig.output);
    leave_chat(&mut rig);
    assert!(restored(&rig), "{}", stty(&rig));
    assert_eq!(settings_value(&rig), before);
    assert!(anthropic.got_nothing() && others.got_nothing());
}

#[test]
fn ctrl_c_at_the_model_screen_restores_the_terminal_saves_nothing_and_exits_130() {
    let mut at = at_first_models();
    assert!(!(at.restored)(&at.rig));
    at.rig.send("\x03");
    exits(&mut at.rig, 130);
    at.left_nothing("Ctrl+C");
}

// The terminal goes away while a turn is in flight. The hangup ends the chat as SIGTERM
// does, and what the launch says after the chat has nowhere to go: that must not panic.
#[test]
fn closing_the_terminal_during_a_turn_ends_the_chat_with_130_and_no_panic() {
    let mut rig = Rig::start(100, true, held());
    rig.send("start\r");
    rig.see("first stream");
    let Rig {
        mut process,
        master,
        parser,
        bytes,
        home: _home,
        ..
    } = rig;
    // Every handle on the terminal's other end. The reader's thread holds one, and ends
    // at its next read once nothing takes what it reads: the working line keeps drawing.
    drop(bytes);
    drop(parser);
    drop(master);
    let status = process.wait_until(Instant::now() + WAIT_LIMIT);
    // 101 is a panic.
    assert_eq!(status.exit_code(), 130);
}

/// A launch waiting at the model screen, with the settings file's bytes as they were.
struct AtFirstModels {
    rig: Rig,
    restored: Box<dyn Fn(&Rig) -> bool>,
    before: Vec<u8>,
    mocks: (Mock, Mock),
    _tty: fs::File,
}

fn at_first_models() -> AtFirstModels {
    let mocks = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &mocks.0, &mocks.1);
    let cmd = CommandBuilder::new(fusor());
    let env = [KEY, NO_PAUSE, NO_BURST];
    let (rig, restored, tty) = held_open(home, cmd, &["--trust"], &env, FIRST_MODELS);
    AtFirstModels {
        before: settings_bytes(&rig),
        rig,
        restored: Box::new(restored),
        mocks,
        _tty: tty,
    }
}

impl AtFirstModels {
    fn left_nothing(&self, how: &str) {
        let rig = &self.rig;
        assert!((self.restored)(rig), "{how}: {}", stty(rig));
        assert!(!rig.parser.screen().hide_cursor(), "{how}");
        assert_eq!(settings_bytes(rig), self.before, "{how}");
        rig.assert_no_chat();
        for said in ["Saved to", "No default saved"] {
            assert!(!rig.output.contains(said), "{how}: {}", rig.output);
        }
        assert!(!rig.home.path().join(".fusor/sessions").exists());
        assert!(self.mocks.0.got_nothing() && self.mocks.1.got_nothing());
    }
}

#[test]
fn a_signal_at_the_model_screen_restores_the_terminal_saves_nothing_and_exits() {
    for (signal, code) in [("-TERM", 130), ("-HUP", 129)] {
        let mut at = at_first_models();
        assert!(!(at.restored)(&at.rig));
        at.rig.process.signal(signal);
        exits(&mut at.rig, code);
        at.left_nothing(signal);
    }
}

/// The whole first run with one OpenAI key: trust, the screen, Enter, the saved file and a
/// first turn on the picked pair.
#[test]
fn first_run_with_an_openai_key_starts_a_chat_on_astra_with_terra() {
    let home = Rig::home(false, vec![reply("first answer")]);
    trust::commit(&home);
    let project = home.path().join("project");
    let env = [
        ("OPENAI_API_KEY", "sk-FAKE-openai"),
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
    ];
    let mut rig = Rig::bare_fresh(home.clone(), &project, &[], &env, TRUST_FOOTER);
    yes(&mut rig);
    rig.see(FIRST_MODELS_NEEDED);
    rig.see("❯✓ GPT-6.3 Astra  $8/$40");
    rig.see("✓ GPT-6.1 Terra");
    rig.see("Sends code to OpenAI, your API key: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra");
    rig.assert_no_chat();
    rig.send("\r");
    rig.ready_with("GPT-6.3 Astra");
    rig.see("Saved to ~/.fusor/settings.json: lead openai:gpt-6.3-astra");
    let saved = settings_value(&rig);
    assert_eq!(saved["lead"], json!({"model":"openai:gpt-6.3-astra"}));
    assert_eq!(saved["sidekick"], json!({"model":"openai:gpt-6.1-terra"}));
    assert!(saved.get("critic").is_none() && saved.get("pairEffort").is_none());
    rig.send("hello\r");
    rig.see("first answer");
    rig.check_status(&[
        "Where your code goes OpenAI the lead gpt-6.3-astra OpenAI the sidekick gpt-6.1-terra",
    ]);
    rig.quit();
    let store = fusor_store::SessionStore::open(&home.path().join(".fusor")).unwrap();
    let list = store.sessions().unwrap();
    assert_eq!(list.sessions.len(), 1);
    assert_eq!(list.sessions[0].1.model.to_string(), "openai:gpt-6.3-astra");

    // The next launch asks nothing.
    let mut again = Rig::bare_fresh(home, &project, &[], &env, READY);
    assert!(!again.output.contains(CHOOSE), "{}", again.output);
    again.quit();
}

/// Esc where nothing can start: the launch ends, and nothing is saved.
#[test]
fn esc_at_a_model_screen_that_needs_an_answer_quits() {
    let home = Rig::home(false, vec![]);
    let cmd = CommandBuilder::new(fusor());
    let env = [("OPENAI_API_KEY", "sk-FAKE-openai"), NO_PAUSE];
    let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &env, FIRST_MODELS_NEEDED);
    let before = settings_bytes(&rig);
    rig.send("\x1b");
    exits(&mut rig, 2);
    assert!(restored(&rig), "{}", stty(&rig));
    rig.assert_no_chat();
    assert_eq!(settings_bytes(&rig), before);
}

/// With no terminal at all, and with -p, the launch ends by itself.
#[test]
fn a_launch_that_cannot_ask_for_a_lead_stops_with_a_remedy() {
    use std::process::Stdio;
    for args in [&["--trust"][..], &["--trust", "-p", "hi"]] {
        let home = Rig::home(false, vec![]);
        let before = fs::read(home.path().join(".fusor/settings.json")).unwrap();
        let out = Command::new(fusor())
            .args(args)
            .current_dir(home.path().join("project"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home.path())
            .env("FUSOR_HOME", home.path().join(".fusor"))
            .env("OPENAI_API_KEY", "sk-FAKE-openai")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(!err.contains(CHOOSE) && !err.contains("Saved to"), "{err}");
        let why = if args.len() > 1 {
            "an OpenAI key alone cannot run the lead"
        } else {
            "the interactive session needs a terminal"
        };
        assert!(err.contains(why), "{err}");
        let after = fs::read(home.path().join(".fusor/settings.json")).unwrap();
        assert_eq!(after, before);
    }
}

// In a window that cannot show the picks and who pays, Enter does nothing. Once the window
// shows them, they get their own quiet second, and then Enter saves.
#[test]
fn the_model_screen_in_a_tiny_window_is_answered_only_once_it_is_whole() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("--trust");
    let mut rig = Rig::start_command(open_size(30, 5), None, home, project, cmd, &[KEY], "wider");
    let before = settings_bytes(&rig);
    rig.see("Esc starts");
    assert!(!rig.screen().contains("Opus"), "{}", rig.screen());
    rig.settle(Duration::from_millis(1200));
    rig.send("\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("Saved to"), "{}", rig.output);
    assert_eq!(settings_bytes(&rig), before);
    rig.resize(100, 24);
    rig.see(FIRST_MODELS);
    rig.see("keys active in a moment");
    rig.wait_for("active keys", |r| {
        let screen = r.screen();
        screen.contains(CHOOSE)
            && screen.contains("lead Opus 5.5, sidekick Haiku 5.5")
            && !screen.contains("keys active in a moment")
    });
    rig.send("\r");
    rig.see(READY);
    assert!(rig.output.contains("Saved to ~/.fusor/settings.json: lead"));
    rig.quit();
    assert_eq!(
        settings_value(&rig)["sidekick"]["model"],
        "anthropic:claude-haiku-5-5"
    );
    assert!(!rig.parser.screen().hide_cursor());
}

// A write that fails on a real terminal: the line names what is wrong, the file is left
// whole and the chat opens with the pair that was picked.
#[test]
fn a_pick_that_cannot_be_saved_says_why_and_the_chat_opens_with_it() {
    let home = Rig::home(false, vec![]);
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"off","lead":"opus"}"#,
    )
    .unwrap();
    let cmd = CommandBuilder::new(fusor());
    let env = [KEY, NO_PAUSE];
    let (mut rig, restored, _tty) = held_open(home, cmd, &["--trust"], &env, FIRST_MODELS);
    let before = settings_bytes(&rig);
    rig.see("lead Opus 5.5, sidekick Haiku 5.5");
    rig.send("\r");
    rig.see(READY);
    let line = "Not saved: lead in ~/.fusor/settings.json is not an object. Fix or remove it. Your \
                picks are in use for this run, and Fusor will ask again next time.";
    assert_eq!(rig.output.matches(line).count(), 1, "{}", rig.output);
    // The chat clears that line, and says it again.
    rig.see("Fusor will ask again next time.");
    assert!(!rig.output.contains("Saved to"), "{}", rig.output);
    rig.check_status(&["Delegation On", "Where your code goes Anthropic the lead claude-opus-5-5 Anthropic the sidekick claude-haiku-5-5"]);
    leave_chat(&mut rig);
    assert!(restored(&rig), "{}", stty(&rig));
    assert_eq!(settings_bytes(&rig), before);
}

// A session without the folder's files is still asked for defaults, from the person's own
// keys and settings alone, and the answer is saved where it always is.
#[test]
fn without_the_folders_files_the_model_screen_opens_and_enter_saves() {
    for way in ["the No row", "--no-trust", "the home directory"] {
        let (anthropic, others) = (mock(false), mock(false));
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let project = home.path().join("project");
        // The folder would like its own lead, and has settings of the Fusor kind too.
        folder_that_names_a_lead_and_a_key(&home);
        fs::create_dir_all(project.join(".fusor")).unwrap();
        let folders = project.join(".fusor/settings.json");
        let theirs = r#"{"lead":{"model":"anthropic:claude-haiku-5-5"}}"#;
        fs::write(&folders, theirs).unwrap();
        let (cwd, args, first): (_, &[&str], _) = match way {
            "the No row" => (project.clone(), &[], TRUST_FOOTER),
            "--no-trust" => (project.clone(), &["--no-trust"], FIRST_MODELS),
            _ => (home.path().canonicalize().unwrap(), &[], FIRST_MODELS),
        };
        let env = [KEY, NO_PAUSE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
        let mut rig = Rig::bare_fresh(home, &cwd, args, &env, first);
        let before = settings_value(&rig);
        if way == "the No row" {
            no(&mut rig);
            rig.see(FIRST_MODELS);
        }
        let screen = rig.screen();
        assert!(screen.contains("❯✓ Opus 5.5"), "{way}: {screen}");
        assert!(screen.contains("✓ Haiku 5.5"), "{way}: {screen}");
        assert!(
            screen.contains("This folder runs the lead alone."),
            "{way}: {screen}"
        );
        assert!(!rig.output.contains("This folder's model"), "{way}");
        rig.assert_no_chat();
        rig.send("\r");
        rig.see(READY);
        let saved = "Saved to ~/.fusor/settings.json: lead anthropic:claude-opus-5-5, sidekick \
                     anthropic:claude-haiku-5-5. /model changes them in a chat.";
        assert!(rig.output.contains(saved), "{way}: {}", rig.output);
        let host = anthropic.url.strip_prefix("http://").unwrap();
        rig.check_status(&[
            "Trust none (this folder's files are not loaded)",
            &format!(
                "Where your code goes Anthropic the lead claude-opus-5-5 · API at {host} For a bug report"
            ),
        ]);
        rig.quit();
        let mut expected = before;
        expected["lead"] = json!({"model": "anthropic:claude-opus-5-5"});
        expected["sidekick"] = json!({"model": "anthropic:claude-haiku-5-5"});
        assert_eq!(settings_value(&rig), expected, "{way}");
        assert_eq!(fs::read_to_string(&folders).unwrap(), theirs, "{way}");
        assert!(anthropic.got_nothing() && others.got_nothing(), "{way}");
        assert!(!rig.output.contains("sk-FOLDER"), "{way}");
    }
}

/// The end of the keys on the model screen in `fusor setup`, which has no `s`.
const SETUP_MODELS: &str = "Enter save · Esc leave as is";
const OPENROUTER_KEY: &str = "OpenRouter API key (Enter to skip):";

/// `fusor setup` in a window of this width, with a typed Anthropic key that its mock takes.
fn setup_at_models(
    cols: u16,
    home: Arc<TempDir>,
    anthropic: &Mock,
) -> (Rig, impl Fn(&Rig) -> bool, fs::File) {
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("setup");
    let env = [NO_PAUSE, NO_BURST];
    let (mut rig, restored, tty) = held_in(open_size(cols, 40), home, cmd, &env, FIRST_KEY);
    assert!(!echoes(&rig), "{}", stty(&rig));
    rig.send("sk-FAKE-typed\r");
    rig.see("OpenAI API key (Enter to skip):");
    assert!(anthropic.request().contains("x-api-key: sk-FAKE-typed"));
    rig.send("\r");
    rig.see(OPENROUTER_KEY);
    rig.send("\r");
    (rig, restored, tty)
}

fn setup_mocks() -> (Mock, Mock) {
    let models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"];
    (mock_with(false, &models), mock(false))
}

/// The whole path: a typed key, the screen, Enter, the saved file and exit code 0.
#[test]
fn setup_saves_from_the_model_screen_and_starts_no_chat() {
    for cols in [100, 60] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({"output":{"capChars":1234}}), &anthropic, &others);
        let (mut rig, restored, _tty) = setup_at_models(cols, home, &anthropic);
        rig.see(SETUP_MODELS);
        rig.see("Saved 1 key(s) to");
        rig.see("❯✓ Opus 5.5");
        rig.see("Sends code to Anthropic, your API key: lead Opus 5.5");
        assert!(!rig.screen().contains("just once"), "{}", rig.screen());
        assert!(settings_value(&rig).get("lead").is_none());
        // There is no run to use the picks for, so `s` does nothing.
        rig.send("s");
        rig.send("\t");
        rig.see("❯✓ Haiku 5.5");
        rig.send("\r");
        rig.see("Saved to ~/.fusor/settings.json: lead.model anthropic:claude-opus-5-5,");
        exits(&mut rig, 0);
        assert!(restored(&rig), "{}", stty(&rig));
        rig.assert_no_chat();
        assert!(
            rig.output
                .contains("Code goes to: anthropic (lead claude-opus-5-5,")
        );
        let saved = settings_value(&rig);
        assert_eq!(saved["lead"], json!({"model":"anthropic:claude-opus-5-5"}));
        assert_eq!(
            saved["sidekick"],
            json!({"model":"anthropic:claude-haiku-5-5"})
        );
        assert_eq!(saved["output"]["capChars"], 1234);
        assert_eq!(stored(&rig), Some(json!({"anthropic":"sk-FAKE-typed"})));
        assert!(!rig.output.contains("sk-FAKE"));
        assert!(others.got_nothing());
    }
}

/// A key found in the environment is still being checked, so no prompt has been printed yet.
#[test]
fn setup_hides_typing_before_its_first_key_prompt() {
    let (anthropic, others) = (mock_with(true, &["claude-opus-5-5"]), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("setup");
    let env = [NO_PAUSE, NO_BURST, ("ANTHROPIC_API_KEY", "sk-FAKE-env")];
    let (mut rig, restored, tty) = held_in(open_size(100, 40), home, cmd, &env, "Keys:");
    anthropic.request();
    assert!(!rig.output.contains("API key"), "{}", rig.output);
    assert!(!echoes(&rig), "{}", stty(&rig));
    rig.send("sk-FAKE-early\r");
    assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
    anthropic.release.send(()).unwrap();
    for prompt in ["OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
        rig.see(prompt);
        assert!(!echoes(&rig), "{prompt}\n{}", stty(&rig));
        wait_for_key_reader(&rig);
        rig.send("\r");
    }
    rig.see(SETUP_MODELS);
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig), "{}", stty(&rig));
    assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
    assert!(others.got_nothing());
    assert_eq!(stored(&rig), None);
}

#[test]
fn a_paste_during_setups_last_key_check_is_not_shown_and_answers_no_question() {
    let models = ["claude-opus-5-5", "claude-haiku-5-5"];
    // Only OpenRouter gets a request here, and its answer is held.
    let (anthropic, openrouter) = (mock_with(false, &models), mock(true));
    let home = home_with_mocks(json!({}), &anthropic, &openrouter);
    let claude = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(claude, r#"{"maxBudgetUsd":7}"#).unwrap();
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("setup");
    let env = [NO_PAUSE, NO_BURST, ("ANTHROPIC_API_KEY", "sk-FAKE-env")];
    let first = "OpenAI API key (Enter to skip):";
    let (mut rig, restored, tty) = held_in(open_size(100, 40), home, cmd, &env, first);
    wait_for_key_reader(&rig);
    rig.send("\r");
    rig.see(OPENROUTER_KEY);
    wait_for_key_reader(&rig);
    rig.send("sk-FAKE-last\r");
    assert!(openrouter.request().contains("sk-FAKE-last"));
    assert!(!echoes(&rig), "{}", stty(&rig));
    rig.send("y\rsk-FAKE-late\r");
    assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
    // The check reads the key's details, then the model list.
    openrouter.release.send(()).unwrap();
    openrouter.release.send(()).unwrap();
    rig.see("Save these settings? [y/N]");
    assert!(restored(&rig), "{}", stty(&rig));
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("Saved to"), "{}", rig.output);
    assert!(!rig.output.contains("Not saved."), "{}", rig.output);
    // The answer is shown as it is typed.
    rig.send("n");
    rig.see("Save these settings? [y/N] n");
    rig.send("\r");
    rig.see(SETUP_MODELS);
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig), "{}", stty(&rig));
    assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
    assert_eq!(stored(&rig), Some(json!({"openrouter":"sk-FAKE-last"})));
}

/// Ctrl+C and signals still end setup as signals, which is what a script that runs it sees.
#[test]
fn every_way_out_of_setups_key_step_restores_the_terminal() {
    for checking in [false, true] {
        for (way, ended) in [
            ("\x03", "Interrupt"),
            ("-INT", "Interrupt"),
            ("-TERM", "Terminated"),
            ("-HUP", "Hangup"),
        ] {
            let (anthropic, others) = (mock(true), mock(false));
            let home = home_with_mocks(json!({}), &anthropic, &others);
            let mut cmd = CommandBuilder::new(fusor());
            cmd.arg("setup");
            let (mut rig, restored, _tty) = held_open(home, cmd, &[], &[], FIRST_KEY);
            wait_for_key_reader(&rig);
            rig.send("sk-FAKE-typed");
            if checking {
                rig.send("\r");
                anthropic.request();
            }
            match way {
                "\x03" => rig.send(way),
                signal => rig.process.signal(signal),
            }
            let status = held_status(&mut rig);
            let signal = status.signal().unwrap_or_default();
            let case = format!("{way:?}, checking: {checking}, {status:?}\n{}", rig.output);
            assert!(signal.starts_with(ended), "{case}");
            assert!(restored(&rig), "{case}\n{}", stty(&rig));
            assert!(!rig.output.contains("OpenAI API key"), "{case}");
            assert!(!rig.output.contains("sk-FAKE"), "{case}");
            assert_eq!(stored(&rig), None, "{case}");
            // The shell's prompt gets a line of its own.
            if way == "\x03" && !checking {
                assert!(rig.output.ends_with("\n"), "{case}");
            }
        }
    }

    // Every key skipped: setup ends by itself with an error.
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("setup");
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &[], FIRST_KEY);
    for prompt in [FIRST_KEY, "OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
        rig.see(prompt);
        wait_for_key_reader(&rig);
        rig.send("\r");
    }
    rig.see("No pairing:");
    exits(&mut rig, 1);
    assert!(restored(&rig), "{}", stty(&rig));
}

/// Between the last key check and a question setup can still be at work, for example on the
/// plan's model list. Nothing typed then is shown or taken as the answer.
#[test]
fn typing_before_a_setup_question_is_not_shown_and_does_not_answer_it() {
    const HOLD: (&str, &str) = ("FUSOR_RIG_HOLD_BEFORE_QUESTION", "1");
    for (term, claude, question) in [
        ("xterm-256color", true, "Save these settings? [y/N]"),
        ("dumb", true, "Save these defaults? [y/N]"),
        ("dumb", false, "Save these models? [y/N]"),
    ] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        if claude {
            let claude = home.path().join(".claude/settings.json");
            fs::create_dir_all(claude.parent().unwrap()).unwrap();
            fs::write(claude, r#"{"maxBudgetUsd":7,"model":"sonnet"}"#).unwrap();
        }
        let mut cmd = CommandBuilder::new(fusor());
        cmd.arg("setup");
        let env = [
            NO_PAUSE,
            NO_BURST,
            HOLD,
            ("TERM", term),
            ("ANTHROPIC_API_KEY", "sk-FAKE-env"),
        ];
        let first = "OpenAI API key (Enter to skip):";
        let (mut rig, restored, _tty) = held_in(open_size(100, 40), home, cmd, &env, first);
        let before = settings_value(&rig);
        wait_for_key_reader(&rig);
        rig.send("\r");
        rig.see(OPENROUTER_KEY);
        wait_for_key_reader(&rig);
        rig.send("\r");
        rig.see("[rig before question]");
        assert!(!echoes(&rig), "{question}\n{}", stty(&rig));
        rig.send("y\rsk-FAKE-late\ry\r");
        rig.see(question);
        rig.settle(Duration::from_millis(300));
        assert!(
            rig.process.child.try_wait().unwrap().is_none(),
            "{question}"
        );
        assert!(rig.output.trim_end().ends_with(question), "{}", rig.output);
        assert!(restored(&rig), "{question}\n{}", stty(&rig));
        // The answer itself is shown.
        rig.send("n");
        rig.see(&format!("{question} n"));
        rig.send("\r");
        if term == "dumb" {
            exits(&mut rig, 1);
        } else {
            rig.see(SETUP_MODELS);
            rig.send("\x03");
            exits(&mut rig, 130);
        }
        assert!(restored(&rig), "{question}\n{}", stty(&rig));
        assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
        assert_eq!(settings_value(&rig), before, "{question}");
    }
}

/// Setup that ends without a question leaves nothing typed for the shell to show or run.
#[test]
fn typing_before_setup_ends_never_reaches_the_shell() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let mut cmd = CommandBuilder::new("bash");
    cmd.args(["--norc", "--noprofile", "-i"]);
    let env = [("PS1", "SH> "), ("FUSOR_RIG_HOLD_BEFORE_QUESTION", "1")];
    let (mut rig, _, _tty) = held_open(home, cmd, &[], &env, "SH> ");
    rig.send(&format!("'{}' setup\r", fusor().display()));
    for prompt in [FIRST_KEY, "OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
        rig.see(prompt);
        wait_for_key_reader(&rig);
        rig.send("\r");
    }
    rig.see("[rig before question]");
    let start = rig.output.len();
    rig.send("sk-FAKE-late\r");
    rig.wait_for("the shell again", |r| r.output[start..].contains("SH> "));
    rig.send("echo code=$?\r");
    rig.see("code=1");
    assert!(!rig.output.contains("sk-FAKE"), "{}", rig.output);
    rig.send("exit\r");
    exits(&mut rig, 0);
}

/// The prompt is due after the signal has restored the terminal and before the process ends.
#[test]
fn a_prompt_due_while_a_signal_ends_fusor_never_opens() {
    for (arg, signal, ended) in [
        ("setup", "-INT", Some("Interrupt")),
        ("setup", "-TERM", Some("Terminated")),
        ("--trust", "-INT", None),
        ("--trust", "-TERM", None),
    ] {
        let (anthropic, others) = (mock(false), mock(false));
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let mut cmd = CommandBuilder::new(fusor());
        cmd.arg(arg);
        let env = [
            ("FUSOR_RIG_HOLD_BEFORE_PROMPT_MS", "800"),
            ("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "2000"),
        ];
        let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, "[rig before prompt]");
        rig.process.signal(signal);
        rig.see("[rig after restore]");
        let status = held_status(&mut rig);
        let case = format!("{arg}, {signal}, {status:?}\n{}", rig.output);
        match ended {
            Some(ended) => {
                let signal = status.signal().unwrap_or_default();
                assert!(signal.starts_with(ended), "{case}");
            }
            None => assert_eq!(status.exit_code(), 130, "{case}"),
        }
        assert!(!rig.output.contains(FIRST_KEY), "{case}");
        assert!(restored(&rig), "{case}\n{}", stty(&rig));
    }
}

/// The signal arrives when a prompt is about to change the terminal itself.
#[test]
fn a_signal_while_a_key_prompt_opens_leaves_the_terminal_restored() {
    for arg in ["setup", "--trust"] {
        for signal in ["-INT", "-TERM"] {
            let (anthropic, others) = (mock(false), mock(false));
            let home = home_with_mocks(json!({}), &anthropic, &others);
            let mut cmd = CommandBuilder::new(fusor());
            cmd.arg(arg);
            let env = [
                ("FUSOR_RIG_HOLD_AT_PROMPT_MS", "300"),
                ("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "600"),
            ];
            let first = "[rig at prompt]";
            let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, first);
            rig.process.signal(signal);
            let status = held_status(&mut rig);
            let case = format!("{arg}, {signal}, {status:?}\n{}", rig.output);
            assert!(!status.success(), "{case}");
            assert!(restored(&rig), "{case}\n{}", stty(&rig));
        }
    }
}

/// The screen is held just before raw mode until the signal has restored the terminal, and
/// is let go while the process is still ending.
#[test]
fn a_screen_due_while_a_signal_ends_fusor_never_opens() {
    const RESTORED: &str = "[rig after restore]";
    for (screen, args) in [
        (SETUP_MODELS, &["setup"][..]),
        (TRUST_FOOTER, &[]),
        (READY, &["--trust", "--model", "claude-opus-5-5"]),
    ] {
        for signal in ["-INT", "-TERM"] {
            let (anthropic, others) = setup_mocks();
            let home = home_with_mocks(json!({}), &anthropic, &others);
            let env = [
                NO_PAUSE,
                NO_BURST,
                ("ANTHROPIC_API_KEY", "sk-FAKE-env"),
                ("FUSOR_RIG_HOLD_SCREEN", "before raw mode"),
                ("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "2000"),
            ];
            let setup = args == ["setup"];
            let first = if setup {
                "OpenAI API key (Enter to skip):"
            } else {
                "[rig before raw mode]"
            };
            let cmd = CommandBuilder::new(fusor());
            let (mut rig, restored, _tty) = held_open(home, cmd, args, &env, first);
            if setup {
                wait_for_key_reader(&rig);
                rig.send("\r");
                rig.see(OPENROUTER_KEY);
                wait_for_key_reader(&rig);
                rig.send("\r");
                rig.see("[rig before raw mode]");
            }
            rig.process.signal(signal);
            if screen == READY {
                // The chat has the signals: the first only cancels, and the second ends it.
                let deadline = Instant::now() + WAIT_LIMIT;
                while !rig.output.contains(RESTORED) {
                    assert!(Instant::now() < deadline, "{}", rig.output);
                    rig.settle(Duration::from_millis(200));
                    if !rig.output.contains(RESTORED) {
                        rig.process.signal(signal);
                    }
                }
            }
            rig.see(RESTORED);
            rig.send("\r");
            let status = held_status(&mut rig);
            let case = format!("{args:?}, {signal}, {status:?}\n{}", rig.output);
            assert!(restored(&rig), "{case}\n{}", stty(&rig));
            assert_eq!(status.exit_code(), 130, "{case}");
            assert!(!rig.output.contains(screen), "{case}");
            if screen == READY {
                rig.assert_no_chat();
            }
            // Bracketed paste, which each screen turns on as it opens.
            assert!(!rig.output.contains("\x1b[?2004h"), "{case}");
            assert!(!rig.output.contains("panicked"), "{case}");
        }
    }
}

/// Asking where the cursor is turns raw mode on for the length of the question when the
/// terminal is not in it. A signal that comes first has just put the terminal back.
#[test]
fn a_cursor_query_due_while_a_signal_ends_fusor_leaves_the_terminal_restored() {
    for signal in ["-INT", "-TERM"] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let env = [
            NO_PAUSE,
            NO_BURST,
            ("ANTHROPIC_API_KEY", "sk-FAKE-env"),
            ("FUSOR_RIG_HOLD_SCREEN", "before cursor query"),
            // Shorter than the wait for the answer, which never comes.
            ("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "1000"),
        ];
        let first = "[rig before cursor query]";
        let cmd = CommandBuilder::new(fusor());
        let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, first);
        rig.parser.callbacks_mut().answer_cursor = false;
        rig.process.signal(signal);
        rig.see("[rig after restore]");
        rig.send("\r");
        let status = held_status(&mut rig);
        let case = format!("{signal}, {status:?}\n{}", rig.output);
        assert!(restored(&rig), "{case}\n{}", stty(&rig));
        assert_eq!(status.exit_code(), 130, "{case}");
    }
}

/// The prompt's raw mode takes Ctrl+C as a byte, and one sent with the Enter is read by no
/// prompt.
#[test]
fn ctrl_c_right_after_enter_at_a_setup_prompt_ends_setup() {
    for last in [false, true] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let mut cmd = CommandBuilder::new(fusor());
        cmd.arg("setup");
        let env = [("ANTHROPIC_API_KEY", "sk-FAKE-env")];
        let first = "OpenAI API key (Enter to skip):";
        let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, first);
        wait_for_key_reader(&rig);
        if last {
            rig.send("\r");
            rig.see(OPENROUTER_KEY);
            wait_for_key_reader(&rig);
        }
        rig.send("\r\x03");
        let status = held_status(&mut rig);
        let case = format!("last: {last}, {status:?}\n{}", rig.output);
        // The signal can be handled only once the model screen is opening, which ends with
        // its own code.
        let interrupted = status.signal().unwrap_or_default().starts_with("Interrupt");
        assert!(interrupted || last && status.exit_code() == 130, "{case}");
        assert!(restored(&rig), "{case}\n{}", stty(&rig));
    }
}

/// An interactive bash to run `fusor` in as a job, with Claude Code settings that setup asks
/// about if `claude` is set.
fn shell_job(env: &[(&str, &str)], claude: bool) -> (Rig, fs::File, [Mock; 2]) {
    let (anthropic, others) = setup_mocks();
    let home = home_with_mocks(json!({}), &anthropic, &others);
    if claude {
        let claude = home.path().join(".claude/settings.json");
        fs::create_dir_all(claude.parent().unwrap()).unwrap();
        fs::write(claude, r#"{"maxBudgetUsd":7,"model":"sonnet"}"#).unwrap();
    }
    let mut cmd = CommandBuilder::new("bash");
    cmd.args(["--norc", "--noprofile", "-i"]);
    let all = [&[NO_PAUSE, NO_BURST, ("PS1", "SH> ")], env].concat();
    let (rig, _, tty) = held_open(home, cmd, &[], &all, "SH> ");
    (rig, tty, [anthropic, others])
}

/// The settings bash has at its prompt, once it has written the prompt that follows `start`.
fn at_the_shell(rig: &mut Rig, start: usize) -> String {
    rig.wait_for("the shell's prompt", |r| {
        r.output[start..].trim_end().ends_with("SH>")
    });
    rig.settle(Duration::from_millis(300));
    format!("{:?}", rig.master.get_termios().unwrap())
}

/// The shell has the terminal then. A handler that changed it would stop the job again, or
/// undo the shell's own settings.
#[test]
fn a_signal_ends_a_stopped_or_background_fusor() {
    const QUESTION: &str = "Save these defaults? [y/N]";
    let dumb = [("TERM", "dumb"), ("ANTHROPIC_API_KEY", "sk-FAKE-env")];
    let color = [("TERM", "xterm-256color"), dumb[1]];
    let chat = "--trust --model claude-opus-5-5";
    for (args, env, stop_at, signals) in [
        ("setup", &dumb[..], QUESTION, &["TERM", "HUP", "INT"][..]),
        ("setup", &dumb[..1], FIRST_KEY, &["TERM", "HUP", "INT"]),
        ("setup &", &dumb[..], "", &["TERM", "HUP", "INT"]),
        ("", &color[..], TRUST_FOOTER, &["TERM", "HUP"]),
        (chat, &color[..], READY, &["TERM", "HUP"]),
    ] {
        for signal in signals {
            let case = format!("fusor {args}, stopped at {stop_at:?}, {signal}");
            let (mut rig, _tty, _mocks) = shell_job(env, args.starts_with("setup"));
            let before = at_the_shell(&mut rig, 0);
            let mut start = rig.output.len();
            rig.send(&format!("'{}' {args}\r", fusor().display()));
            if stop_at == QUESTION {
                for prompt in ["OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
                    rig.see(prompt);
                    wait_for_key_reader(&rig);
                    rig.send("\r");
                }
                rig.see(QUESTION);
                start = rig.output.len();
                rig.send("\x1a");
            } else if !stop_at.is_empty() {
                rig.see(stop_at);
                // Bash runs one job here, in its own process group.
                let shell = rig.process.child.process_id().unwrap().to_string();
                let found = Command::new("pgrep").args(["-P", &shell]).output().unwrap();
                let job = String::from_utf8(found.stdout).unwrap();
                start = rig.output.len();
                let stop = Command::new("kill").args(["-STOP", job.trim()]).status();
                assert!(stop.unwrap().success(), "{case}, {job:?}");
            }
            at_the_shell(&mut rig, start);
            start = rig.output.len();
            rig.send("echo job=$(jobs -p)=\r");
            at_the_shell(&mut rig, start);
            let job = rig.output[start..].rsplit("job=").next().unwrap();
            let job = job.split('=').next().unwrap().to_owned();
            assert!(
                job.parse::<u32>().is_ok(),
                "{case}, {job:?}\n{}",
                rig.output
            );
            // Bash continues a stopped job after TERM and HUP only. An INT that nothing
            // catches ends one on macOS. Otherwise it waits until the job is continued.
            let waits = stop_at == FIRST_KEY || cfg!(target_os = "linux");
            let then = if *signal == "INT" && waits {
                "; kill -CONT %1"
            } else {
                ""
            };
            rig.send(&format!("kill -{signal} %1{then}\r"));
            let deadline = Instant::now() + WAIT_LIMIT;
            loop {
                let state = Command::new("ps")
                    .args(["-o", "stat=", "-p", &job])
                    .output();
                let state = String::from_utf8(state.unwrap().stdout).unwrap();
                if state.trim().is_empty() {
                    break;
                }
                if Instant::now() > deadline {
                    let _ = Command::new("kill").args(["-KILL", &job]).status();
                    panic!("{case}: still there in state {state:?}\n{}", rig.output);
                }
                rig.settle(Duration::from_millis(50));
            }
            // The chat's last words can follow the shell's prompt.
            start = rig.output.len();
            rig.send("\r");
            assert_eq!(
                at_the_shell(&mut rig, start),
                before,
                "{case}\n{}",
                rig.output
            );
            rig.send("exit\r");
            held_status(&mut rig);
            assert!(!rig.output.contains("panicked"), "{case}\n{}", rig.output);
        }
    }
}

/// Setup reads the terminal's settings as it starts, and in the background those are the
/// ones the shell edits its own line with.
#[test]
fn setup_started_in_the_background_works_in_the_foreground() {
    let env = [("TERM", "dumb"), ("ANTHROPIC_API_KEY", "sk-FAKE-env")];
    let (mut rig, _tty, _mocks) = shell_job(&env, true);
    at_the_shell(&mut rig, 0);
    let start = rig.output.len();
    rig.send(&format!("'{}' setup &\r", fusor().display()));
    at_the_shell(&mut rig, start);
    rig.settle(Duration::from_millis(1000));
    assert!(!rig.output.contains("Keys:"), "{}", rig.output);
    rig.send("fg\r");
    for prompt in ["OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
        rig.see(prompt);
        wait_for_key_reader(&rig);
        rig.send("\r");
    }
    rig.see("Save these defaults? [y/N]");
    rig.settle(Duration::from_millis(100));
    assert!(echoes(&rig), "{}", stty(&rig));
    let start = rig.output.len();
    rig.send("n\r");
    at_the_shell(&mut rig, start);
    rig.send("echo code=$?\r");
    rig.see("code=1");
    rig.send("exit\r");
    held_status(&mut rig);
}

/// A key check that gave up can leave a name lookup behind, which nothing can cancel.
#[test]
fn setup_returns_while_a_lookup_is_still_stuck() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("setup");
    let env = [("FUSOR_RIG_STUCK_LOOKUP_MS", "600000")];
    let (mut rig, restored, _tty) = held_open(home, cmd, &[], &env, FIRST_KEY);
    for prompt in [FIRST_KEY, "OpenAI API key (Enter to skip):", OPENROUTER_KEY] {
        rig.see(prompt);
        wait_for_key_reader(&rig);
        rig.send("\r");
    }
    rig.see("No pairing:");
    exits(&mut rig, 1);
    assert!(rig.output.contains("[rig stuck lookup]"), "{}", rig.output);
    assert!(restored(&rig), "{}", stty(&rig));
}

/// Esc saves no model and keeps the key, and the other settings from Claude Code have their
/// own answer first.
#[test]
fn esc_at_the_setup_screen_keeps_the_key_and_the_settings_already_saved() {
    for cols in [100, 60] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let claude = home.path().join(".claude/settings.json");
        fs::create_dir_all(claude.parent().unwrap()).unwrap();
        fs::write(
            claude,
            r#"{"model":"sonnet","effortLevel":"high","maxBudgetUsd":7}"#,
        )
        .unwrap();
        let (mut rig, restored, _tty) = setup_at_models(cols, home, &anthropic);
        rig.see("Save these settings? [y/N]");
        rig.see("maxBudgetUsd  7");
        assert!(!rig.screen().contains("lead.model"), "{}", rig.screen());
        rig.send("y\r");
        rig.see(SETUP_MODELS);
        rig.see("❯✓ Sonnet 5.5");
        rig.see("Suggested by Claude Code, from ~/.claude/settings.json:");
        rig.send("\x1b");
        rig.see("Your models stay as they are.");
        exits(&mut rig, 1);
        assert!(restored(&rig), "{}", stty(&rig));
        let saved = settings_value(&rig);
        assert_eq!(saved["maxBudgetUsd"], 7);
        assert!(saved.get("lead").is_none() && saved.get("effortLevel").is_none());
        assert_eq!(stored(&rig), Some(json!({"anthropic":"sk-FAKE-typed"})));
    }
}

#[test]
fn a_signal_or_ctrl_c_at_the_setup_screen_restores_the_terminal_and_saves_no_model() {
    for (signal, code) in [(None, 130), (Some("-TERM"), 130), (Some("-HUP"), 129)] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let (mut rig, restored, _tty) = setup_at_models(100, home, &anthropic);
        rig.see(SETUP_MODELS);
        assert!(!restored(&rig));
        match signal {
            Some(signal) => rig.process.signal(signal),
            None => rig.send("\x03"),
        }
        exits(&mut rig, code);
        assert!(restored(&rig), "{}", stty(&rig));
        assert!(settings_value(&rig).get("lead").is_none());
    }
}

/// A terminal that can type but not draw: one question about the pair setup would mark.
#[test]
fn setup_on_a_dumb_terminal_asks_about_its_suggestion_and_enter_saves_nothing() {
    for yes in [false, true] {
        let (anthropic, others) = setup_mocks();
        let home = home_with_mocks(json!({}), &anthropic, &others);
        let project = home.path().join("project");
        let env = [("TERM", "dumb"), ("ANTHROPIC_API_KEY", "sk-FAKE-env")];
        let first = "OpenAI API key (Enter to skip):";
        let mut rig = Rig::bare_fresh(home, &project, &["setup"], &env, first);
        rig.send("\r");
        rig.see(OPENROUTER_KEY);
        rig.send("\r");
        rig.see("Code goes to: anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5)");
        rig.see("Save these models? [y/N]");
        rig.send(if yes { "y\r" } else { "\r" });
        exits(&mut rig, u32::from(!yes));
        let saved = settings_value(&rig);
        assert_eq!(saved.get("lead").is_some(), yes, "{}", rig.output);
        assert!(!rig.output.contains(CHOOSE), "{}", rig.output);
    }
}
