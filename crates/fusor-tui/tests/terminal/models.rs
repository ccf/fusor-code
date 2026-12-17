use super::*;
use std::os::unix::fs::PermissionsExt;

const FIRST_KEY: &str = "Anthropic API key (Enter to skip):";

#[test]
fn a_bare_fusor_with_no_key_asks_for_one_then_opens_the_chat_on_a_real_terminal() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut rig = Rig::bare(home, &project, &["--trust"], &[], FIRST_KEY);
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
    rig.see("ready (");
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
    rig.see(FIRST_KEY);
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
    // This repository has no commit.
    assert!(screen.contains("1. Use Opus 5.5 alone for this session"));
    assert!(!screen.contains('❯'));
    rig
}

#[test]
fn a_saved_lead_without_its_key_asks_on_a_real_terminal() {
    let mut rig = missing_lead();
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\r");
    rig.see("ready (");
    assert!(rig.screen().contains("Opus 5.5"));
    rig.send("/clear\r");
    rig.wait_for("the second chat", |r| {
        r.output
            .split_once("cleared; starting a new session")
            .is_some_and(|(_, after)| after.contains("ready ("))
    });
    rig.quit();
    assert_eq!(rig.output.matches("Your default lead").count(), 1);
}

#[test]
fn enter_alone_at_the_launch_question_does_nothing() {
    let mut rig = missing_lead();
    rig.send("\r");
    rig.send("1");
    rig.see("❯ 1. Use Opus 5.5");
    rig.send("\x03");
    rig.wait_for_exit(2);
    assert!(!rig.output.contains("ready ("));
}
