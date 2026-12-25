//! Real keystrokes and rendered screens, including the terminal on either side of the UI.
//! Run with `cargo test -p fusor-tui --features test-rig --test terminal`.

#![cfg(unix)]

#[path = "terminal/approvals.rs"]
mod approvals;
#[path = "terminal/extensions.rs"]
mod extensions;
#[path = "terminal/models.rs"]
mod models;
#[path = "terminal/picture.rs"]
mod picture;
#[path = "terminal/trust.rs"]
mod trust;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtyPair, PtySize, native_pty_system};
use serde_json::{Value, json};
use tempfile::TempDir;

// Only a ceiling for progress. Tests of silence keep their own observation windows.
const WAIT_LIMIT: Duration = Duration::from_secs(60);

fn reply(text: &str) -> Value {
    json!({"type":"text", "text":text})
}

// HeldProvider streams only the first line. No timeouts or sleeps in the script.
fn held() -> Vec<Value> {
    vec![
        reply("first stream\nunreachable"),
        reply("second stream\nunreachable"),
    ]
}

fn ask() -> Vec<Value> {
    vec![
        json!({"type":"tool_use", "id":"b1", "name":"Bash", "input":{"command":"touch made.txt"}}),
        reply("finished the tool"),
    ]
}

// Look for the status on a parsed screen. Raw output has colour escapes between
// the spans, and even the trust question can contain "Ready" in a folder name.
const READY: &str = "Ready  ";
/// The flags that take a launch straight to the chat.
const CHAT: [&str; 4] = [
    "--trust",
    "--no-delegate",
    "--model",
    "anthropic:claude-opus-5-5",
];
const MODES: [(&str, &str); 6] = [
    ("default", "Default"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan"),
    ("auto", "Auto"),
    ("dontAsk", "Don't ask"),
    ("bypassPermissions", "Bypass permissions"),
];

fn ready(screen: &str) -> bool {
    let rows: Vec<_> = screen.lines().collect();
    let Some(editor) = rows.iter().rposition(|row| row.starts_with('›')) else {
        return false;
    };
    // A draft can continue below the cursor and short screens lose the rules.
    // A visible list still separates the input from the status after delivery.
    let task = |row: &str| {
        let mut words = row.split_whitespace();
        matches!(
            words.next(),
            Some("✓" | "✗" | "?" | "○" | "●" | "◆" | "‖" | "◷" | "⋅" | "✦" | "✧")
        ) && words
            .next()
            .is_some_and(|id| id.parse::<fusor_protocol::task::TaskId>().is_ok())
    };
    let mut status = rows[editor + 1..].iter().skip_while(|row| {
        row.trim().is_empty()
            || row.starts_with("  ")
            || row.starts_with('─')
            || task(row)
            || (row.starts_with("… ") && row.ends_with(" more"))
    });
    let Some(state) = status.next() else {
        return false;
    };
    // Very narrow windows drop the lead. With just two rows the editor and
    // state take the whole screen and there is no mode row to wait for.
    if !state.starts_with(READY) && !matches!(state.trim_end(), "Ready" | "Ready…") {
        return false;
    }
    if rows.len() == 2 {
        return true;
    }
    let Some(mode) = status.next() else {
        return false;
    };
    let mode = mode.trim_end();
    MODES.iter().any(|&(_, name)| {
        mode.starts_with(&format!("{} ", mode_title(name)))
            || mode == mode_title(name)
            || mode == name
            || name.split_whitespace().next() == Some(mode)
            || mode
                .strip_suffix('…')
                .is_some_and(|s| !s.is_empty() && name.starts_with(s))
    })
}

fn mode_title(name: &str) -> String {
    if name == "Bypass permissions" {
        name.to_owned()
    } else {
        format!("{name} mode")
    }
}

#[test]
fn only_the_chat_status_signals_readiness() {
    assert!(!ready(
        "Do you trust the files in this folder?\n/tmp/Ready/project"
    ));
    assert!(!ready("Trusted /tmp/Ready/project for this session."));
    assert!(!ready(
        "Ready  Opus 5.5 · $0.00\nDefault mode\n›\n⋅ Working"
    ));
    assert!(!ready("›\nReady  Opus 5.5 · $0.00\nStill drawing"));
    assert!(ready("›\n─────\nReady  Opus 5.5 · $0.00\nDefault mode"));
    assert!(ready("›\nReady  $0.00"));
    assert!(ready("›\nReady\nDefault…"));
    assert!(ready("›\nReady\nAccept"));
    assert!(ready("›\nReady\nDefa…"));
    assert!(!ready("›\nReady\nStill drawing"));
    assert!(ready("›\nReady"));
    assert!(ready(
        "›\n─────\n✓ t1  check make    delivered   4s  $0.00\n\nReady  $0.00\nDefault mode"
    ));
    assert!(!ready(
        "›\n\n✧ t1  Ready     running   4s\n\n✧ Working\nDefault mode"
    ));
}

const TAGLINE: &str = "a lead plans  ·  sidekicks do the legwork";
const LAST_LINE: &str = "╚═╝      ╚═════╝ ╚══════╝ ╚═════╝ ╚═╝  ╚═╝";
const TAG_COLOUR: vt100::Color = vt100::Color::Rgb(140, 140, 148);
const EMPTY_INPUT: &str = "› Ask for a change, or type / for commands";
const SOLO_LAUNCH: [&str; 5] = [
    "  Lead      Opus 5.5  Anthropic API key  --model",
    "  Sidekick  None      --no-delegate",
    "  Critic    None",
    "",
    "  Your code goes to Anthropic.",
];

fn banner_home(setting: &str) -> Arc<TempDir> {
    let home = Rig::home(false, vec![reply("earlier reply")]);
    fs::write(
        home.path().join(".fusor/settings.json"),
        json!({"launchBanner": setting}).to_string(),
    )
    .unwrap();
    home
}

// Hold the fuse halfway through, even if the rig is slow to send the event.
fn animating_banner() -> Rig {
    Rig::launch(
        open(100),
        false,
        banner_home("animated"),
        &[],
        None,
        &[("FUSOR_RIG_WAIT", "banner")],
    )
}

#[test]
fn the_chat_opens_with_the_banner() {
    let mut rig = Rig::spawn_in(open(100), false, banner_home("animated"), &[]);
    rig.assert_animated_first_frame();
    rig.wait_for_resting_banner();
    assert_eq!(
        rig.foreground(LAST_LINE),
        Some(vt100::Color::Rgb(32, 86, 140))
    );
    assert_eq!(rig.foreground("✦"), Some(vt100::Color::Rgb(255, 243, 176)));
    rig.quit();
    // Clearing the live region on exit leaves the complete resting banner behind.
    assert_eq!(rig.foreground(TAGLINE), Some(TAG_COLOUR));
    assert_eq!(rig.screen().matches(LAST_LINE).count(), 1);
}

#[test]
fn the_banner_shows_the_version_and_the_working_directory() {
    // Read fusor-code's version, excluding the optional commit shown by --version.
    let output = Command::new(fusor()).arg("--version").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let version = stdout.split_whitespace().nth(1).unwrap();

    let mut rig = Rig::spawn_in(open(100), false, banner_home("animated"), &[]);
    rig.wait_for_resting_banner();
    let project = rig.project.strip_prefix(rig.home.path()).unwrap();
    let screen = rig.screen();
    let rows = screen.lines().map(str::trim_end).collect::<Vec<_>>();
    // At 24 rows the separator, five launch lines and live region
    // leave eight rows of the ten-row banner on screen.
    assert_eq!(
        &rows[5..8],
        [
            format!("  {TAGLINE}"),
            String::new(),
            format!("  Fusor Code v{version}  ~/{}", project.display()),
        ],
        "{screen}"
    );
    assert_eq!(rows[8], "");
    assert_eq!(&rows[9..14], SOLO_LAUNCH);
    assert!(!screen.contains("/extensions"), "{screen}");
    let screen = rig.parser.screen();
    let name = screen.cell(7, 2).unwrap();
    assert_eq!(name.fgcolor(), vt100::Color::Default);
    assert!(name.bold());
    let number = screen.cell(7, 13).unwrap();
    assert_eq!(number.fgcolor(), vt100::Color::Default);
    assert!(!number.bold() && !number.dim());
    let folder = screen.cell(7, 16 + version.len() as u16).unwrap();
    assert_eq!(folder.contents(), "~");
    assert!(folder.dim());
    rig.quit();
}

#[test]
fn the_chat_starts_on_a_clear_screen_at_the_top() {
    // Leave room for the whole banner, launch lines, separator and live region.
    let mut rig = Rig::launch(
        open_size(100, 30),
        false,
        banner_home("static"),
        &[],
        Some(r#"printf 'old-1\nold-2\nold-3\n'; exec "$@""#),
        &[],
    );
    rig.see(READY);
    let screen = rig.screen();
    assert!(!screen.contains("old-"), "{screen}");
    assert!(screen.starts_with("  ███████╗"), "{screen}");
    let history = rig.screen_with_history();
    for line in ["old-1", "old-2", "old-3"] {
        assert_eq!(history.matches(line).count(), 1, "{history}");
    }
    // A later chat in the same process does not clear what the first one left.
    rig.clear_chat();
    let history = rig.screen_with_history();
    assert_eq!(history.matches(LAST_LINE).count(), 1);
    assert_eq!(history.matches(SOLO_LAUNCH[0]).count(), 1, "{history}");
    assert_eq!(history.matches(SOLO_LAUNCH[4]).count(), 1, "{history}");
    assert!(!history.contains("› /clear"), "{history}");
    // The input area can grow while the name is typed, which moves the logo up into the history.
    assert!(rig.screen().contains(SOLO_LAUNCH[0]), "{}", rig.screen());
    rig.quit();
}

fn delegating_chat(cols: u16, rows: u16, script: Vec<Value>) -> Rig {
    // Rig::launch disables delegation. Start with the default pair in a committed repo.
    let home = Rig::home(false, script);
    Rig::seed(&home);
    trust::commit(&home);
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("--trust");
    Rig::start_command(
        open_size(cols, rows),
        None,
        home,
        project,
        cmd,
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        READY,
    )
}

#[test]
fn a_short_answer_stays_visible_above_the_delegating_chat() {
    for (cols, rows) in [(60, 18), (100, 19)] {
        let mut rig = delegating_chat(cols, rows, vec![reply("Short answer")]);
        rig.send("start\r");
        rig.see("Short answer");
        rig.see(READY);
        let screen = rig.screen();
        assert!(screen.contains("● Short answer"), "{cols}×{rows}: {screen}");
        rig.quit();
    }
}

#[test]
fn the_first_frame_at_80_by_24_has_two_status_rows_below_the_editor() {
    let mut rig = delegating_chat(80, 24, vec![]);
    let first = rig.parser.callbacks().first_frame.as_deref().unwrap();
    let rows: Vec<_> = first.trim_end().lines().map(str::trim_end).collect();
    let editor = rows.iter().position(|&row| row == EMPTY_INPUT).unwrap();
    assert_eq!(rows[editor + 1], "─".repeat(80));
    assert_eq!(
        &rows[editor + 2..],
        [
            format!(
                "{:<35}Opus 5.5 · medium effort · 0% context · $0.00",
                "Ready"
            ),
            format!("{:<62}Sidekick Haiku 5.5", "Default mode"),
        ],
        "{first}"
    );
    rig.quit();
}

#[test]
fn a_sidekick_waits_above_the_status_rows_and_leaves_on_the_next_prompt() {
    // Switch only the lead so concurrent requests draw from independent scripts.
    // The sidekick waits for our answer to Bash, keeping the running row observable.
    let home = Rig::home(
        false,
        vec![
            json!({"type":"tool_use", "id":"b1", "name":"Bash", "input":{"command":"make --version"}}),
            json!({"type":"tool_use", "id":"r1", "name":"Report", "input":{
                "claimed_status":"done", "findings":[], "open_questions":[], "notes":"checked"
            }}),
        ],
    );
    trust::commit(&home);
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
        reply("you're welcome"),
    ];
    let script = home.path().join("lead.json");
    fs::write(&script, serde_json::to_vec(&(false, lead)).unwrap()).unwrap();
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", script.to_str().unwrap()),
        ],
        READY,
    );
    rig.send("/model openai:gpt-6-luna\r");
    rig.see("enter change");
    rig.send("\r");
    rig.see(NEXT_LEAD);
    rig.send("check the environment\r");
    rig.see("Waiting for your answer");
    rig.see("? t1  check make");
    rig.see("needs your yes");
    let screen = rig.screen();
    let rows: Vec<_> = screen.trim_end().lines().map(str::trim_end).collect();
    let [.., "", task, "", state, mode] = rows.as_slice() else {
        panic!("{screen}");
    };
    assert!(state.starts_with("Waiting for your answer"), "{screen}");
    assert!(mode.ends_with("Sidekick Haiku 5.5"), "{screen}");
    assert!(task.starts_with("? t1  check make"), "{screen}");
    assert!(
        task.contains("needs your yes") && task.ends_with("$0.00"),
        "{screen}"
    );
    assert!(
        !task.contains("Haiku") && !screen.contains("Task approvals"),
        "{screen}"
    );
    assert!(screen.contains("▌ y") && screen.contains("▌ n"), "{screen}");
    rig.send("y");
    rig.see("check complete");
    rig.see(READY);
    rig.see("✓ t1  check make");
    rig.see("delivered");
    let completed = rig.screen();
    let rows: Vec<_> = completed.trim_end().lines().map(str::trim_end).collect();
    let [.., EMPTY_INPUT, rule, task, "", state, _] = rows.as_slice() else {
        panic!("{completed}");
    };
    assert!(rule.starts_with('─'), "{completed}");
    assert!(
        task.starts_with("✓ t1  check make") && task.contains("delivered"),
        "{completed}"
    );
    assert!(state.starts_with("Ready"), "{completed}");
    assert!(!completed.contains("Task approvals"), "{completed}");
    rig.send("thanks\r");
    rig.see("you're welcome");
    rig.see(READY);
    let screen = rig.screen();
    assert!(screen.trim_end().ends_with(mode), "{screen}");
    assert!(!screen.contains("check make  "), "{screen}");
    rig.quit();
}

#[test]
fn a_live_scout_asks_in_place_and_shows_its_checked_evidence_with_or_without_git() {
    for repo in ["folder", "unborn", "commit"] {
        let home = Rig::home(
            false,
            vec![
                json!({"type":"tool_use","id":"file","name":"Read","input":{"file_path":"live.log"}}),
                json!({"type":"tool_use","id":"report","name":"Report","input":{
                    "claimed_status":"done","open_questions":[],"notes":"done","findings":[
                        {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"release at noon"},
                        {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"fabricated"}
                    ]
                }}),
            ],
        );
        let project = home.path().join("project");
        match repo {
            "folder" => fs::remove_dir_all(project.join(".git")).unwrap(),
            "commit" => trust::commit(&home),
            _ => {}
        }
        fs::write(project.join("live.log"), "release at noon\n").unwrap();
        fs::write(
            home.path().join(".fusor/settings.json"),
            r#"{"launchBanner":"off","permissions":{"ask":["Read"]}}"#,
        )
        .unwrap();
        let lead = vec![
            json!({"type":"tool_use","id":"plan","name":"Plan","input":{"action":"add","text":"check"}}),
            json!({"type":"tool_use","id":"ask","name":"Delegate","input":{
                "action":"start","step":"s1","brief":{
                    "kind":"query","goal":"When is the release?","files":[],"constraints":[],
                    "acceptance":[],"may_edit_tests":false,"capabilities":{},
                    "budget":{"usd_cents":100,"wall_clock_s":600}
                }
            }}),
            reply("checking now"),
            reply("check complete"),
        ];
        let script = home.path().join("lead.json");
        fs::write(&script, serde_json::to_vec(&(false, lead)).unwrap()).unwrap();
        let mut rig = Rig::bare(
            home.clone(),
            &project,
            &["--trust"],
            &[
                ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
                ("FUSOR_FAKE_PROVIDER_OPENAI", script.to_str().unwrap()),
            ],
            READY,
        );
        rig.see("The sidekick edits in a private copy.");
        if repo != "commit" {
            rig.see("This folder has no Git history.");
        }
        rig.check_status(&[
            "Delegation On Scouts read this folder as it is. Edits use a private copy.",
        ]);
        rig.send("/model openai:gpt-6-luna\r");
        rig.see("enter change");
        rig.send("\r");
        rig.see(NEXT_LEAD);
        rig.send("check the release\r");
        for part in [
            "1 scout",
            "Waiting for your answer",
            "When is the release?",
            "Allow Read?",
            "live.log",
            "Live scout",
            "checking now",
        ] {
            rig.see(part);
        }
        rig.send("y");
        rig.see("check complete");
        rig.see("Checked");
        rig.see("release at noon");
        rig.see("1 dropped");
        rig.see(READY);
        assert!(!rig.screen().contains("1 scout"));
        assert!(!rig.output.contains("fabricated"));
        rig.quit();
        assert!(!home.path().join(".local/state/fusor/tasks").exists());
        assert!(!home.path().join(".fusor/repos").exists());
    }
}

const BACKGROUND_QUERY: &str = "\x1b]11;?";
const DARK_REPLY: &str = "\x1b]11;rgb:1212/1A1A/0000\x07";
const LIGHT_REPLY: &str = "\x1b]11;rgba:f/ee/FFF/ffff\x1b\\";
const ON_DARK: vt100::Color = vt100::Color::Rgb(59, 157, 255);
const ON_LIGHT: vt100::Color = vt100::Color::Rgb(0, 85, 170);
const DARK_GREY: vt100::Color = vt100::Color::Rgb(75, 83, 93);
const LIGHT_GREY: vt100::Color = vt100::Color::Rgb(175, 184, 193);

// Stop before the first cursor query so the test can answer OSC 11 itself.
fn background_query(args: &[&str], fgbg: &str, before: &str) -> Rig {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new(fusor());
    cmd.args(args);
    let mut env = vec![
        ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ("COLORFGBG", fgbg),
    ];
    if !before.is_empty() {
        env.push(("FUSOR_RIG_HOLD_SCREEN", "before background query"));
    }
    let mut rig = Rig::spawn_command(open(100), None, home, project, cmd, &env);
    if !before.is_empty() {
        rig.see("[rig before background query]");
        rig.send(before);
    }
    rig.wait_for("the background query", |r| {
        r.output.contains("\x1b]11;?\x07") || r.output.contains("\x1b]11;?\x1b\\")
    });
    assert!(!rig.output.contains("\x1b[6n"));
    assert!(rig.parser.callbacks().first_frame.is_none());
    rig
}

fn assert_chat_colours(rig: &Rig, accent: vt100::Color, grey: Option<vt100::Color>) {
    let screen = rig.parser.screen();
    let (editor, _) = screen.cursor_position();
    let prompt = screen.cell(editor, 0).unwrap();
    assert_eq!(prompt.contents(), "›");
    assert_eq!(prompt.fgcolor(), accent);
    for y in [editor - 1, editor + 1] {
        let rule = screen.cell(y, 0).unwrap();
        assert_eq!(rule.contents(), "─");
        assert_eq!(rule.fgcolor(), grey.unwrap_or(vt100::Color::Default));
        assert_eq!(rule.dim(), grey.is_none());
    }
    assert_eq!(rig.output.matches(BACKGROUND_QUERY).count(), 1);
}

// The terminal replies in query order. Delaying the cursor report lets
// us send a late background colour before the first viewport is placed.
fn hold_first_cursor(rig: &mut Rig) {
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.wait_for("the cursor query", |r| r.output.contains("\x1b[6n"));
}

fn answer_first_cursor(rig: &mut Rig) {
    let (y, x) = rig.parser.screen().cursor_position();
    rig.parser.callbacks_mut().answer_cursor = true;
    rig.send(&format!("\x1b[{};{}R", y + 1, x + 1));
}

#[test]
fn the_background_answer_overrides_colorfgbg_with_either_terminator() {
    for (hint, answer, accent, grey) in [
        ("0;15", DARK_REPLY, ON_DARK, DARK_GREY),
        ("15;0", LIGHT_REPLY, ON_LIGHT, LIGHT_GREY),
    ] {
        let mut rig = background_query(&CHAT, hint, "");
        // Force separate reads at Escape, the first digit and midway
        // through the colour without sleeping through the 200 ms wait.
        for chunk in [&answer[..1], &answer[1..3], &answer[3..12]] {
            rig.send(chunk);
            rig.wait_for_input_consumed();
        }
        rig.send(&answer[12..]);
        rig.see(READY);
        assert_chat_colours(&rig, accent, Some(grey));
        rig.quit();
    }
}

#[test]
fn the_model_screen_and_first_chat_share_one_background_answer() {
    let mut rig = background_query(&["--trust"], "15;0", "");
    rig.send(LIGHT_REPLY);
    rig.see("Enter save · s just once");
    assert_eq!(rig.foreground("❯✓ Opus 5.5"), Some(ON_LIGHT));
    rig.send("\r");
    rig.see(READY);
    assert_chat_colours(&rig, ON_LIGHT, Some(LIGHT_GREY));
    rig.quit();
}

#[test]
fn keys_before_during_and_after_the_background_wait_arrive_in_order() {
    let mut rig = background_query(&CHAT, "0;15", "before");
    rig.send(&format!(
        " during\x1b[200~ paste\x1b[201~{DARK_REPLY} after"
    ));
    rig.see("› before during paste after");
    assert_chat_colours(&rig, ON_DARK, Some(DARK_GREY));
    rig.send("\x15");
    rig.quit();
}

#[test]
fn a_silent_terminal_uses_the_hint_and_a_late_background_reply_changes_nothing() {
    let mut silent = background_query(&CHAT, "0;15", "");
    silent.see(READY);
    assert_chat_colours(&silent, ON_LIGHT, None);
    silent.quit();

    let mut rig = background_query(&CHAT, "0;15", "");
    hold_first_cursor(&mut rig);
    rig.send(&format!("before{DARK_REPLY}after"));
    answer_first_cursor(&mut rig);
    rig.see("› beforeafter");
    assert_chat_colours(&rig, ON_LIGHT, None);
    assert!(!rig.screen_with_history().contains("11;rgb:"));
    rig.send("\x15");
    rig.quit();
}

#[test]
fn a_split_background_reply_cannot_leak_across_the_end_of_the_wait() {
    // The cursor query marks the timeout without a race against a sleep. Split
    // just after Escape, inside the prefix, inside the body and inside ST.
    for split in [1, 3, 12, LIGHT_REPLY.len() - 1] {
        let mut rig = background_query(&CHAT, "15;0", "");
        let (head, tail) = LIGHT_REPLY.split_at(split);
        rig.send(&format!("before{head}"));
        hold_first_cursor(&mut rig);
        rig.send(&format!("{tail}after"));
        if split == 1 {
            // The retry proves more than HOLD elapsed before Fusor could
            // see the tail that crossterm queued during the cursor query.
            rig.wait_for("the cursor query retry", |r| {
                r.output.matches("\x1b[6n").count() == 2
            });
        }
        answer_first_cursor(&mut rig);
        rig.see("› beforeafter");
        assert_chat_colours(&rig, ON_DARK, None);
        assert!(!rig.screen_with_history().contains("11;rgba:"));
        rig.send("\x15");
        rig.quit();
    }
}

#[test]
fn after_cursor_fallback_the_late_background_and_cursor_replies_still_arrive_in_order() {
    let mut rig = background_query(&CHAT, "0;15", "");
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.see(READY);
    assert_eq!(rig.output.matches("\x1b[6n").count(), 2);
    rig.send(&format!("before{DARK_REPLY}{SPLIT_REPORT}after"));
    rig.see("› beforeafter");
    assert_chat_colours(&rig, ON_LIGHT, None);
    rig.send("\x15");
    rig.quit();
}

#[test]
fn an_unparsable_key_followed_by_typing_does_not_lose_the_typing() {
    let mut rig = background_query(&CHAT, "15;0", "");
    // Crossterm discards this CSI and can wait inside the same poll
    // until the next key. Stdin keeps its original blocking mode.
    rig.send("\x1b[999z");
    rig.wait_for_input_consumed();
    rig.send("typed");
    rig.see("› typed");
    assert_chat_colours(&rig, ON_DARK, None);
    rig.send("\x15");
    rig.quit();
}

#[test]
fn a_real_escape_before_a_late_background_reply_leaves_the_model_screen() {
    let mut rig = background_query(&["--trust"], "15;0", "");
    hold_first_cursor(&mut rig);
    // CSI-u gives crossterm two separate events here. Two adjacent raw
    // Escape bytes in one read would be reported as a single Escape.
    rig.send(&format!("\x1b[27u{LIGHT_REPLY}"));
    answer_first_cursor(&mut rig);
    rig.see(READY);
    assert!(rig.output.contains("No default saved."), "{}", rig.output);
    assert_chat_colours(&rig, ON_DARK, None);
    rig.send("draft");
    rig.see("› draft");
    assert!(!rig.screen_with_history().contains("11;rgba:"));
    rig.send("\x15");
    rig.quit();
}

#[test]
fn the_background_query_is_skipped_without_colour_or_terminal_support() {
    for env in [("NO_COLOR", "1"), ("TERM", "dumb"), ("TERM", "linux")] {
        let mut rig = Rig::launch(
            open(100),
            false,
            Rig::home(false, vec![]),
            &[],
            None,
            &[env],
        );
        assert!(!rig.output.contains(BACKGROUND_QUERY), "{env:?}");
        rig.quit();
    }
}

#[test]
fn only_the_last_colorfgbg_field_selects_light_background_accents() {
    for (fgbg, act) in [
        ("0;7", (0, 85, 170)),
        ("8;0;15", (0, 85, 170)),
        ("15;0", (59, 157, 255)),
        ("0;17", (59, 157, 255)),
    ] {
        let mut rig = Rig::launch(
            open(100),
            false,
            Rig::home(false, vec![]),
            &[],
            None,
            &[("COLORFGBG", fgbg)],
        );
        let screen = rig.parser.screen();
        let y = screen.cursor_position().0 + 2;
        let (r, g, b) = act;
        let prompt = screen.cell(y - 2, 0).unwrap();
        assert_eq!(prompt.contents(), "›");
        assert_eq!(prompt.fgcolor(), vt100::Color::Rgb(r, g, b), "{fgbg}");
        let cell = |x| screen.cell(y, x).unwrap();
        assert_eq!(cell(0).fgcolor(), vt100::Color::Default, "{fgbg}");
        assert!(cell(0).bold());
        assert!(cell(64).dim() && cell(66).dim());
        assert_eq!(cell(55).fgcolor(), vt100::Color::Default);
        assert!(!cell(55).dim());
        rig.quit();
    }
}

#[test]
fn no_color_leaves_both_status_rows_plain() {
    let mut rig = Rig::launch(
        open(100),
        false,
        Rig::home(false, vec![]),
        &[],
        None,
        &[("NO_COLOR", "1")],
    );
    let screen = rig.parser.screen();
    let (editor, _) = screen.cursor_position();
    for (y, prefix) in [(editor + 2, READY), (editor + 3, "Default mode")] {
        assert!(
            screen
                .rows(0, 100)
                .nth(usize::from(y))
                .unwrap()
                .starts_with(prefix)
        );
        for x in 0..100 {
            let cell = screen.cell(y, x).unwrap();
            assert_eq!(cell.fgcolor(), vt100::Color::Default);
            assert_eq!(cell.bgcolor(), vt100::Color::Default);
            assert!(!cell.dim());
        }
    }
    rig.quit();
}

#[test]
fn the_input_is_framed_on_screen() {
    for (env, dim) in [
        (&[][..], true),
        (&[("COLORTERM", "256color")], true),
        (&[("NO_COLOR", "1")], false),
    ] {
        let mut rig = Rig::launch(open(80), false, Rig::home(false, vec![]), &[], None, env);
        let screen = rig.parser.screen();
        let (editor, col) = screen.cursor_position();
        assert_eq!(col, 2);
        assert_eq!(screen.cell(editor, 0).unwrap().contents(), "›");
        for y in [editor - 1, editor + 1] {
            for x in 0..80 {
                let cell = screen.cell(y, x).unwrap();
                assert_eq!(cell.contents(), "─", "{}", rig.screen());
                assert_eq!(cell.fgcolor(), vt100::Color::Default);
                assert_eq!(cell.dim(), dim);
            }
        }
        rig.quit();
    }
}

#[test]
fn a_terminal_one_row_taller_than_the_live_region_does_not_tear() {
    let answer = "reply-1\nreply-2\nreply-3\nreply-4\nreply-5\nreply-6";
    for rows in [11, 12] {
        let mut rig = Rig::spawn(open_size(80, rows), false, vec![reply(answer)], false);
        if rows != 11 {
            rig.resize(80, 11);
        }
        let before = rig.trimmed_screen();
        let status = &before[before.find(READY).unwrap()..];
        rig.send("start\r");
        rig.wait_for("the last reply line", |r| {
            r.screen_with_history().contains("reply-6")
        });
        rig.see(READY);
        let screen = rig.trimmed_screen();
        let history = rig.screen_with_history();
        assert_eq!(screen.matches(&"─".repeat(80)).count(), 2, "{history}");
        assert_eq!(history.matches('─').count(), 2 * 80, "{history}");
        assert!(screen.ends_with(status), "{history}");
        assert_eq!(history.matches(READY).count(), 1, "{history}");
        for line in answer.lines() {
            assert_eq!(history.matches(line).count(), 1, "{history}");
        }
        assert!(!rig.output.contains("\x1b[1;1r"), "{history}");
        rig.quit();
    }
}

#[test]
fn the_picker_opens_and_closes_on_a_real_terminal() {
    // Room for the opening, the reply and the board with all its gaps.
    let mut rig = Rig::spawn(open_size(100, 30), false, vec![reply("hello")], false);
    rig.send("start\r");
    rig.see("hello");
    rig.see(READY);
    let before = rig.trimmed_screen();
    rig.send("/model\r");
    rig.see("Choose models");
    assert!(!ready(&rig.screen()), "{}", rig.screen());
    rig.send("\x1b");
    rig.see(READY);
    assert_eq!(rig.trimmed_screen(), before);
    let history = rig.screen_with_history();
    assert!(!history.contains("Choose models"), "{history}");
    assert!(!history.contains("› /model"), "{history}");
    assert_eq!(history.matches("hello").count(), 1, "{history}");
    assert_eq!(history.matches('─').count(), 200, "{history}");
    assert!(!rig.output.contains("\x1b[1;1r"), "{history}");
    rig.quit();
}

#[test]
fn the_picker_lists_the_bundled_models_on_a_real_terminal() {
    let mut rig = Rig::launch(
        open_size(100, 30),
        false,
        Rig::home(false, vec![]),
        &[],
        None,
        &[("ANTHROPIC_API_KEY", "sk-FAKE-anthropic")],
    );
    rig.send("/model\r");
    rig.see("❯✓ Opus 5.5       $4/$20");
    rig.see("Sonnet 5.5     $2/$10");
    rig.see("Fable 5.2      $8/$40");
    rig.send("\x1b[A\x1b[A ");
    rig.see("❯✓ Fable 5.2");
    rig.send("\r");
    rig.see("from the next request");
    let history = rig.screen_with_history();
    assert!(!history.contains("Choose models"), "{history}");
    rig.quit();
}

fn before_the_warning() -> Rig {
    let answer = format!("{}\ndone", "x".repeat(69_995));
    let mut rig = Rig::start(100, false, vec![reply(&answer)]);
    rig.send("start\r");
    rig.see("done");
    rig.see(READY);
    rig
}

#[test]
fn the_warning_is_answered_on_a_real_terminal() {
    let mut rig = before_the_warning();
    // A doubled Enter opens the warning and answers nothing.
    rig.send("/model sonnet\r\r");
    rig.see("Change the lead to Sonnet 5.5?");
    rig.see("1h cache write");
    // The answers take the hint's place once no key has come for a second.
    rig.see("keys active in a moment · esc keep Opus 5.5");
    rig.see("enter change");
    let history = rig.screen_with_history();
    assert!(!history.contains("from the next request"), "{history}");
    rig.send("\r");
    rig.see("from the next request");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert!(!history.contains("Change the lead to"), "{history}");
    rig.quit();
}

#[test]
fn the_lead_moves_to_another_provider_on_a_real_terminal() {
    let home = Rig::home(false, vec![reply("from opus")]);
    let luna = home.path().join("luna.json");
    fs::write(
        &luna,
        serde_json::to_vec(&(false, vec![reply("from luna")])).unwrap(),
    )
    .unwrap();
    let mut rig = Rig::launch(
        open(100),
        false,
        home,
        &[],
        None,
        &[("FUSOR_FAKE_PROVIDER_OPENAI", luna.to_str().unwrap())],
    );
    rig.send("start\r");
    rig.see("from opus");
    rig.see(READY);
    rig.send("/model openai:gpt-6-luna\r");
    rig.see("Change the lead to GPT-6 Luna?");
    rig.see("OpenAI as well, from the next turn");
    // The answer row appears after a full second without a key.
    rig.see("enter change");
    rig.send("\r");
    rig.ready_with("Opus 5.5");
    rig.see(NEXT_LEAD);
    rig.see("from the next turn");
    rig.send("continue\r");
    rig.see("from luna");
    rig.see("This conversation is now sent to OpenAI.");
    let history = rig.screen_with_history();
    assert!(!history.contains("Change the lead to"), "{history}");
    assert!(!history.contains("Choose models"), "{history}");
    rig.quit();
}

/// A chat on Opus in a terminal of this size, with a second script for OpenAI.
fn with_openai(cols: u16, rows: u16) -> Rig {
    let home = Rig::home(false, vec![reply("from opus")]);
    let luna = home.path().join("luna.json");
    fs::write(
        &luna,
        serde_json::to_vec(&(false, vec![reply("from luna")])).unwrap(),
    )
    .unwrap();
    Rig::launch(
        open_size(cols, rows),
        false,
        home,
        &[],
        None,
        &[("FUSOR_FAKE_PROVIDER_OPENAI", luna.to_str().unwrap())],
    )
}

const SENT_TO_OPENAI: &str = "Sent to    OpenAI as well, from the next turn";
const ASKED: &str = "GPT-6 Luna next turn";
const NEXT_LEAD: &str = "Next lead GPT-6 Luna next turn";

// On 7 rows the warning does not fit, and what is written above the area leaves the
// screen at once. The row that names where the conversation goes stays in the area, and
// `screen` holds only what the terminal shows: none of its scrollback.
#[test]
fn a_short_terminal_shows_where_the_conversation_goes_before_it_takes_the_answer() {
    let mut rig = with_openai(80, 7);
    rig.send("/model gpt-6-luna\r");
    rig.see("Change the lead to GPT-6 Luna?");
    rig.see(SENT_TO_OPENAI);
    // The answer row appears after a full second without a key.
    rig.see("enter change");
    let screen = rig.screen();
    assert!(screen.contains(SENT_TO_OPENAI), "{screen}");
    let history = rig.screen_with_history();
    assert!(!history.contains(ASKED), "{history}");
    rig.send("\r");
    rig.see(NEXT_LEAD);
    rig.quit();
}

// Two rows cannot hold the title, the `Sent to` row and the answers. Enter is not taken
// there, however long the person waits, and is taken once the window shows the row.
#[test]
fn a_terminal_too_small_to_show_where_the_conversation_goes_takes_no_answer() {
    let mut rig = with_openai(80, 2);
    rig.send("/model gpt-6-luna\r");
    rig.see("window too small to confirm · esc keep Opus 5.5");
    for answer in ["\r", "c"] {
        rig.settle(Duration::from_millis(1300));
        rig.send(answer);
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(300));
        let history = rig.screen_with_history();
        assert!(!history.contains(ASKED), "{history}");
        assert!(!history.contains("Compacting"), "{history}");
        let screen = rig.screen();
        assert!(screen.contains("window too small to confirm"), "{screen}");
    }
    rig.resize(80, 7);
    rig.see(SENT_TO_OPENAI);
    rig.see("enter change");
    rig.send("\r");
    rig.see(NEXT_LEAD);
    rig.quit();
}

#[test]
fn a_line_typed_on_after_a_model_change_answers_nothing_on_a_real_terminal() {
    let mut rig = before_the_warning();
    // One write, as from a person who types on without looking up. The `c` of "check" does
    // not compact, the last Enter does not confirm, and the warning swallows the line as
    // the picker does: it is neither a draft nor a message.
    rig.send("/model sonnet\rplease check the diff\r");
    rig.see("Change the lead to Sonnet 5.5?");
    // Shown a second after the last key of the write was taken.
    rig.see("enter change");
    rig.send("\x1b");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert!(!history.contains("from the next request"), "{history}");
    assert!(!history.contains("Compacting"), "{history}");
    assert!(!history.contains("please check"), "{history}");
    assert!(!history.contains("Change the lead to"), "{history}");
    let screen = rig.trimmed_screen();
    assert!(screen.contains("Opus 5.5"), "{screen}");
    assert!(!screen.contains("Sonnet 5.5"), "{screen}");
    rig.quit();
}

#[test]
fn under_10_rows_the_picker_says_so_on_a_real_terminal() {
    let mut rig = Rig::spawn(open_size(80, 8), false, vec![], false);
    rig.send("/model\r");
    let note = "The picker needs 10 rows; this terminal has 8. Use /model NAME.";
    rig.wait_for(note, |r| r.screen_with_history().contains(note));
    let history = rig.screen_with_history();
    assert_eq!(history.matches(note).count(), 1, "{history}");
    rig.quit();
}

// The picker's frame places no cursor. A row written above it leaves the terminal's cursor
// on that row, and a resize places the live area from where the cursor is.
#[test]
fn a_resize_under_the_picker_keeps_the_rows_that_arrived_while_it_was_open() {
    for rows in [30, 14] {
        let (mut rig, mut release) = gated_tool(open(120));
        rig.send("/model\r");
        rig.see("Choose models");
        writeln!(release, "tool done").unwrap();
        rig.see("finished the tool");
        rig.resize(120, rows);
        rig.send("\x1b");
        rig.see(READY);
        let history = rig.screen_with_history();
        assert_eq!(
            history.matches("finished the tool").count(),
            1,
            "{rows} rows:\n{history}"
        );
        rig.quit();
    }
}

// A terminal that grows pulls rows back out of its scrollback, and the cursor moves down with
// them, before the program can know. A frame that changes nothing must leave that cursor
// alone: its next answer is what places the area under the rows that moved.
#[test]
fn a_frame_that_changes_nothing_keeps_the_cursor_of_a_terminal_that_just_grew() {
    let (mut rig, mut release) = gated_tool(open(120));
    rig.send("/model\r");
    rig.see("Choose models");
    writeln!(release, "tool done").unwrap();
    rig.see("finished the tool");
    rig.settle(Duration::from_millis(300));
    let below = |rig: &Rig| rig.parser.screen().cursor_position().0;
    let before = below(&rig);
    // Only the terminal has the new size yet.
    rig.parser
        .set_size(30.try_into().unwrap(), 120.try_into().unwrap());
    let moved = below(&rig);
    assert!(moved > before, "{moved} after {before}");
    // The picker has no use for this key, and draws for it all the same.
    rig.output.clear();
    rig.send("z");
    rig.wait_for("a frame", |r| r.output.contains("\x1b[?2026l"));
    rig.settle(Duration::from_millis(300));
    assert_eq!(below(&rig), moved, "{:?}", rig.output);
    rig.resize(120, 30);
    rig.send("\x1b");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert_eq!(history.matches("finished the tool").count(), 1, "{history}");
    rig.quit();
}

// An inline resize scrolls the top of an area that no longer fits into the scrollback. A
// long reply puts the picker at the bottom of the screen, where the terminal moves its rows.
#[test]
fn a_terminal_made_shorter_than_the_open_picker_keeps_none_of_it_after_it_closes() {
    let long = (1..=30)
        .map(|i| format!("line-{i}."))
        .collect::<Vec<_>>()
        .join("\n");
    for (answer, last) in [("hello", "hello"), (long.as_str(), "line-30.")] {
        for rows in [11, 10] {
            let mut rig = Rig::spawn(open_size(120, 24), false, vec![reply(answer)], false);
            rig.send("start\r");
            rig.see(last);
            rig.see(READY);
            rig.send("/model\r");
            rig.see("Choose models");
            rig.resize(120, rows);
            rig.see("Choose models");
            rig.send("\x1b");
            rig.see(READY);
            let history = rig.screen_with_history();
            let case = format!("{rows} rows");
            for text in ["Choose models", "Esc cancel"] {
                assert!(!history.contains(text), "{case}: {text}\n{history}");
            }
            for line in answer.lines().chain(["› start"]) {
                assert_eq!(history.matches(line).count(), 1, "{case}:\n{history}");
            }
            assert_eq!(history.matches('─').count(), 240, "{case}:\n{history}");
            rig.quit();
        }
    }
}

// An approval prompt's frame places no cursor either. Without delegation the only rows that
// arrive above a prompt already on screen are a width change's replay.
#[test]
fn a_resize_under_an_approval_prompt_keeps_the_rows_replayed_above_it() {
    for rows in [30, 14] {
        let mut rig = Rig::start(100, false, ask());
        rig.send("markerline\r");
        rig.see("Waiting for your answer");
        rig.output.clear();
        rig.resize(110, 24);
        rig.wait_for("the replayed message", |r| {
            r.output.contains("markerline") && r.screen().contains("markerline")
        });
        rig.see("Waiting for your answer");
        let before = rig.screen_with_history().matches("markerline").count();
        rig.output.clear();
        rig.resize(110, rows);
        rig.wait_for("the prompt drawn again", |r| {
            r.output.contains("Waiting for your answer")
                && r.screen().contains("Waiting for your answer")
        });
        let history = rig.screen_with_history();
        assert_eq!(
            history.matches("markerline").count(),
            before,
            "{rows} rows:\n{history}"
        );
        rig.send("y");
        rig.see("finished the tool");
        rig.quit();
    }
}

#[test]
fn exit_leaves_no_rule_behind() {
    let mut rig = Rig::start(80, false, vec![reply(&"long reply\n".repeat(40))]);
    assert!(rig.screen().contains('─'), "{}", rig.screen());
    // Push the conversation into scrollback before clearing the live region.
    rig.send("start\r");
    rig.see("long reply");
    rig.see(READY);
    rig.quit();
    let history = rig.screen_with_history();
    assert!(history.contains("long reply"), "{history}");
    assert!(!history.contains('─'), "{history}");
}

#[test]
fn no_color_shows_a_plain_banner() {
    for env in [[("NO_COLOR", "1")], [("COLORTERM", "256color")]] {
        let mut rig = Rig::launch(open(100), false, banner_home("animated"), &[], None, &env);
        for text in [LAST_LINE, "✦", TAGLINE, "Fusor Code v", "~/project"] {
            assert_eq!(rig.foreground(text), Some(vt100::Color::Default), "{text}");
        }
        // Check the actual glyphs, so a shifted banner cannot pass this
        // assertion by leaving unstyled space at the old coordinates.
        let folder = 16 + env!("CARGO_PKG_VERSION").len() as u16;
        for (x, ch) in [(2, "F"), (13, "v"), (folder, "~")] {
            let cell = rig.parser.screen().cell(7, x).unwrap();
            assert_eq!(cell.contents(), ch);
            assert!(!cell.bold() && !cell.dim());
        }
        rig.quit();
    }
}

#[test]
fn a_narrow_terminal_gets_no_banner() {
    let home = banner_home("static");
    for (cols, rows, shown) in [
        (45, 21, true),
        (44, 21, false),
        (45, 20, false),
        (45, 19, false),
    ] {
        let mut rig = Rig::spawn_in(open_size(cols, rows), false, home.clone(), &[]);
        let screen = rig.screen();
        assert_eq!(rig.output.contains('█'), shown, "{screen}");
        for text in ["Fusor Code v", "~/project"] {
            assert_eq!(screen.contains(text), shown, "{screen}");
        }
        rig.quit();
    }
}

#[test]
fn a_key_typed_during_the_banner_is_not_lost() {
    for (keys, draft) in [("x", "› x"), ("\x1b[200~pasted\x1b[201~", "› pasted")] {
        let mut rig = animating_banner();
        let screen = rig.screen();
        assert!(
            screen.contains('█') && !screen.contains(TAGLINE),
            "{screen}"
        );
        rig.send(keys);
        rig.see(draft);
        // In the same draw that shows the input, the animation has already finished.
        assert_eq!(rig.foreground(TAGLINE), Some(TAG_COLOUR));
        rig.send("\x15");
        rig.quit();
    }
}

#[test]
fn a_resize_during_the_banner_leaves_one_resting_copy() {
    for (cols, rows) in [(80, 24), (120, 24), (100, 25), (100, 20), (40, 24)] {
        let mut rig = animating_banner();
        rig.resize(cols, rows);
        rig.see(READY);
        let screen = rig.screen();
        if cols < 45 {
            for text in ["█", "Fusor Code v", "~/project"] {
                assert!(!screen.contains(text), "{screen}");
            }
        } else {
            assert_eq!(rig.foreground(TAGLINE), Some(TAG_COLOUR));
            for text in ["Fusor Code v", "~/project"] {
                assert_eq!(screen.matches(text).count(), 1, "{screen}");
            }
            // Below 21 rows the wordmark has left the screen.
            assert_eq!(
                screen.matches(LAST_LINE).count(),
                usize::from(rows >= 21),
                "{screen}"
            );
            assert_eq!(rig.screen_with_history().matches(LAST_LINE).count(), 1);
        }
        rig.quit();
    }
}

#[test]
fn a_height_shrink_during_the_banner_does_not_duplicate_it() {
    // The separator, five launch lines and live region take 16 rows.
    // Exercise each of the wordmark, tagline and folder going into scrollback.
    for height in [23, 22, 21, 20, 19, 18, 17, 16] {
        let mut rig = animating_banner();
        // Shrink after the sides meet so a second copy is detectable in scrollback.
        rig.see(LAST_LINE);
        assert!(!rig.screen().contains(TAGLINE));
        rig.resize(100, height);
        rig.see(SOLO_LAUNCH[4]);
        assert_eq!(rig.foreground_with_history(TAGLINE), Some(TAG_COLOUR));
        let history = rig.screen_with_history();
        for text in [LAST_LINE, TAGLINE, "Fusor Code v", "~/project"] {
            assert_eq!(history.matches(text).count(), 1, "{history}");
        }
        let screen = rig.screen();
        let rows = screen.lines().map(str::trim_end).collect::<Vec<_>>();
        let height = usize::from(height);
        if height >= 21 {
            assert_eq!(rows[height - 21].trim(), LAST_LINE);
        } else {
            assert!(!screen.contains(LAST_LINE));
        }
        if height >= 19 {
            assert_eq!(rows[height - 19].trim(), TAGLINE);
            assert_eq!(rows[height - 18], "");
        } else {
            assert!(!screen.contains(TAGLINE));
        }
        if height >= 17 {
            assert_eq!(
                rows[height - 17],
                format!("  Fusor Code v{}  ~/project", env!("CARGO_PKG_VERSION"))
            );
        } else {
            assert!(!screen.contains("Fusor Code") && !screen.contains("~/project"));
        }
        assert_eq!(rows[height - 16], "");
        assert_eq!(&rows[height - 15..height - 10], SOLO_LAUNCH);
        rig.quit();
    }
}

#[test]
fn the_banner_respects_term_and_empty_no_color() {
    let home = banner_home("static");
    let mut rig = Rig::launch(
        open(100),
        false,
        home.clone(),
        &[],
        None,
        &[("TERM", "dumb")],
    );
    rig.assert_no_banner();
    rig.quit();
    let mut rig = Rig::launch(
        open(100),
        false,
        home,
        &[],
        None,
        &[("COLORTERM", "24BIT"), ("NO_COLOR", "")],
    );
    assert_eq!(rig.foreground(TAGLINE), Some(TAG_COLOUR));
    rig.quit();
}

#[test]
fn the_banner_is_not_shown_again_after_clear() {
    let mut rig = Rig::spawn_in(open(100), false, banner_home("static"), &[]);
    assert_eq!(rig.foreground(TAGLINE), Some(TAG_COLOUR));
    rig.clear_chat();
    // The first chat's banner stays above the line, also when the slash menu covered it.
    let history = rig.screen_with_history();
    assert_eq!(history.matches(TAGLINE).count(), 1, "{history}");
    let (_, new) = history.rsplit_once("── New chat ").unwrap();
    for text in ["█", TAGLINE, "Fusor Code", "~/project"] {
        assert!(!new.contains(text), "unexpected {text:?} in {history}");
    }
    rig.quit();
}

#[test]
fn the_banner_setting_turns_it_off() {
    let home = banner_home("static");
    let mut rig = Rig::spawn_in(open(100), false, home.clone(), &[]);
    assert!(rig.screen().contains(TAGLINE), "{}", rig.screen());
    rig.quit();
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"off"}"#,
    )
    .unwrap();
    let mut rig = Rig::spawn_in(open(100), false, home, &[]);
    rig.quit();
    rig.assert_no_banner();
}

fn banner_home_with_session(setting: &str) -> Arc<TempDir> {
    let home = banner_home(setting);
    let mut rig = Rig::spawn_in(open(100), false, home.clone(), &[]);
    rig.send("earlier prompt\r");
    rig.see("earlier reply");
    rig.see(READY);
    rig.quit();
    home
}

#[test]
fn the_banner_precedes_a_replayed_transcript_and_skips_the_picker() {
    let home = banner_home_with_session("static");
    for flag in ["--continue", "--resume"] {
        let mut rig = Rig::spawn_in(open(100), false, home.clone(), &[flag]);
        if flag == "--resume" {
            rig.assert_no_banner();
            rig.send("\r");
            rig.see(READY);
        }
        // The taller banner and the spaced transcript no longer fit one 24-row screen
        // above the live region, so the order is read from the screen and its history.
        let screen = rig.screen_with_history();
        let (_, replay) = screen
            .split_once(TAGLINE)
            .unwrap_or_else(|| panic!("{screen}"));
        assert!(replay.contains("earlier prompt"), "{screen}");
        assert_eq!(screen.matches(TAGLINE).count(), 1, "{screen}");
        rig.output.clear();
        rig.send("/resume\r");
        rig.see("Resume a session");
        rig.send("\r");
        rig.see(READY);
        rig.assert_no_banner();
        rig.quit();
    }
}

/// The wordmark and the tagline as the README's startup picture ends on them: the first
/// eight rows of the last frame of `docs/assets/fusor-startup.svg`, read back from what
/// it draws, with the indent removed.
fn pictured_logo() -> String {
    let readme = include_str!("../../../README.md");
    assert!(readme.contains(r#"<img src="docs/assets/fusor-startup.svg""#));
    let rows = picture::resting_rows(include_str!("../../../docs/assets/fusor-startup.svg"));
    assert!(rows[0].trim().starts_with('█'), "{}", rows[0]);
    assert!(rows[6].is_empty(), "{}", rows[6]);
    assert_eq!(rows[7].trim(), TAGLINE);
    let rows = rows[..8].iter().map(|row| row.trim());
    rows.collect::<Vec<_>>().join("\n")
}

#[test]
fn an_animated_banner_stays_whole_above_a_replayed_transcript() {
    let home = banner_home_with_session("animated");
    let mut rig = Rig::spawn_in(open(100), false, home, &["--continue"]);
    rig.assert_animated_first_frame();
    // The final paint inserts the replay and launch notes in the same frame.
    // At 24 rows the resting tagline is already in scrollback by then.
    rig.see("resumed session");
    let history = rig.screen_with_history();
    assert_eq!(
        rig.foreground_with_history(TAGLINE),
        Some(TAG_COLOUR),
        "{history}"
    );
    let logo = pictured_logo();
    let plain = history
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plain.contains(&logo), "{history}");
    let mut rows = history.lines();
    let header = format!("  Fusor Code v{}  ~/project", env!("CARGO_PKG_VERSION"));
    for text in ["Fusor Code v", "~/project"] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    for text in [
        LAST_LINE,
        TAGLINE,
        &header,
        "earlier prompt",
        "earlier reply",
    ]
    .into_iter()
    .chain(SOLO_LAUNCH.into_iter().filter(|line| !line.is_empty()))
    .chain(["resumed session"])
    {
        assert_eq!(history.matches(text).count(), 1, "{history}");
        assert!(rows.any(|row| row.contains(text)), "{history}");
    }
    rig.quit();
}

#[test]
fn esc_interrupts_under_a_pty() {
    let mut rig = Rig::start(100, true, held());
    rig.send("start\r");
    rig.see("first stream");
    rig.send("\x1b");
    rig.see("interrupted");
    rig.see(READY);
    rig.send("try again\r");
    rig.see("second stream");
    rig.interrupt_and_quit();
}

#[test]
fn approval_is_answerable_under_a_pty() {
    let mut rig = Rig::start(120, false, ask());
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    let screen = rig.screen();
    for part in [
        "▌ The lead wants to run a command",
        "▌   touch made.txt",
        "▌ Why     ",
        "▌ y    Yes, once",
    ] {
        assert!(screen.contains(part), "{part} missing in {screen}");
    }
    let file = rig.project.join("made.txt");
    assert!(!file.exists());
    rig.send("y");
    rig.see("finished the tool");
    assert!(file.exists(), "the approved command did not run");
    rig.quit();
}

#[test]
fn the_persons_mark_is_blue_and_the_answers_is_plain() {
    for (env, colour) in [
        (&[("COLORTERM", "256color")][..], vt100::Color::Idx(4)),
        (&[("NO_COLOR", "1")], vt100::Color::Default),
        (&[], vt100::Color::Rgb(59, 157, 255)),
    ] {
        let home = Rig::home(true, vec![reply("streaming")]);
        let mut rig = Rig::launch(open(80), false, home, &[], None, env);
        rig.send("start\r");
        rig.see("streaming");
        assert_eq!(rig.foreground("› start"), Some(colour), "{env:?}");
        for text in ["● streaming", "streaming"] {
            assert_eq!(rig.foreground(text), Some(vt100::Color::Default));
        }
        rig.send("\x1b");
        rig.see("interrupted");
        rig.see(READY);
        assert_eq!(rig.foreground("› start"), Some(colour), "{env:?}");
        rig.quit();
    }
}

#[test]
fn the_summary_is_committed_once() {
    // Push the entire run off screen. A count committed early would remain in history.
    let script = vec![
        json!({"type":"tool_use", "id":"r1", "name":"Read", "input":{"file_path":"a.txt"}}),
        json!({"type":"tool_use", "id":"g1", "name":"Glob", "input":{"pattern":"*.txt"}}),
        json!({"type":"tool_use", "id":"r2", "name":"Read", "input":{"file_path":"b.txt"}}),
        reply(&format!("{}done reading", "closing prose\n".repeat(30))),
    ];
    let mut rig = Rig::start(80, false, script);
    for name in ["a.txt", "b.txt"] {
        fs::write(rig.project.join(name), name).unwrap();
    }
    rig.send("read files\r");
    rig.see("done reading");
    rig.see(READY);
    rig.quit();
    let history = rig.screen_with_history();
    let rows: Vec<_> = history
        .lines()
        .map(str::trim_end)
        .skip_while(|line| *line != "› read files")
        .take_while(|line| !line.contains("closing prose"))
        .collect();
    assert_eq!(
        rows,
        ["› read files", "", "  Read 2 files, searched 1 pattern", ""],
        "{history}"
    );
}

#[test]
fn a_running_call_uses_the_working_spark() {
    let (mut rig, mut release) = gated_tool(open(120));
    // The rig sets launchBanner to off. Work time still advances.
    assert_eq!(rig.working_spark(), '✦');
    let running = "✦ Bash read line < gate && echo \"$line\" · ";
    rig.wait_for("a running duration of at least a second", |rig| {
        rig.screen().lines().any(|l| {
            l.trim_end()
                .strip_prefix(running)
                .is_some_and(|time| time.ends_with('s') && !time.starts_with("0."))
        })
    });
    assert_eq!(rig.working_spark(), '✦');
    let screen = rig.screen();
    let first = screen
        .lines()
        .find_map(|l| l.trim_end().strip_prefix(running))
        .unwrap_or_else(|| panic!("missing running duration:\n{screen}"));
    assert!(first.ends_with('s'), "{screen}");
    rig.wait_for("running duration to advance", |rig| {
        rig.screen().lines().any(|l| {
            l.trim_end()
                .strip_prefix(running)
                .is_some_and(|time| time.ends_with('s') && time != first)
        })
    });
    writeln!(release, "tool done").unwrap();
    rig.see("finished the tool");
    rig.see(READY);
    let history = rig.screen_with_history();
    assert!(
        history.contains("✓ Bash read line < gate && echo \"$line\" · "),
        "{history}"
    );
    assert!(!history.contains(running), "{history}");
    rig.quit();
}

#[test]
fn the_spark_pulses_while_the_lead_works() {
    for env in [
        &[][..],
        &[("NO_COLOR", "1")],
        &[("COLORTERM", "256color")],
        &[("COLORFGBG", "0;15")],
    ] {
        let home = Rig::home(true, held());
        fs::write(
            home.path().join(".fusor/settings.json"),
            r#"{"launchBanner":"animated"}"#,
        )
        .unwrap();
        let mut rig = Rig::launch(open(100), false, home, &[], None, env);
        rig.send("start\r");
        rig.see("first stream");
        let first = rig.working_spark();
        let colour = rig.foreground(&format!("{first} Working · Esc")).unwrap();
        assert_eq!(colour == vt100::Color::Default, !env.is_empty(), "{env:?}");
        assert_eq!(
            rig.foreground("Working · Esc"),
            Some(vt100::Color::Default),
            "{env:?}"
        );
        rig.wait_for("the next working spark", |r| r.working_spark() != first);
        rig.interrupt_and_quit();
    }
}

#[test]
fn only_the_resting_spark_remains_when_the_lead_is_done() {
    let mut rig = finish_working_turn();
    let history = rig.screen_with_history();
    let sparks: Vec<_> = history
        .lines()
        .filter(|row| row.starts_with(['⋅', '✧', '✦']))
        .collect();
    assert_eq!(sparks.len(), 1, "{history}");
    assert_eq!(sparks[0].trim_end(), "✦ Done in 4s", "{history}");
    rig.quit();
}

#[test]
fn an_idle_chat_stays_silent() {
    let mut rig = finish_working_turn();
    // The synchronized ready frame has ended. Even a redraw of identical cells writes bytes.
    assert_eq!(
        rig.bytes.recv_timeout(Duration::from_secs(1)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    rig.quit();
}

// Let the turn finish normally only after seeing the indicator on a busy frame.
fn finish_working_turn() -> Rig {
    let (mut rig, mut release) = gated_tool(open(120));
    rig.working_spark();
    writeln!(release, "tool done").unwrap();
    rig.see("finished the tool");
    rig.see(READY);
    rig
}

fn gated_tool(pair: PtyPair) -> (Rig, fs::File) {
    gated_tool_in(pair, |_| {})
}

fn gated_tool_in(pair: PtyPair, setup: impl FnOnce(&TempDir)) -> (Rig, fs::File) {
    let script = vec![
        json!({"type":"tool_use", "id":"b1", "name":"Bash",
            "input":{"command":"read line < gate && echo \"$line\""}}),
        reply("finished the tool"),
    ];
    let home = Rig::home(false, script);
    setup(&home);
    let mut rig = Rig::launch(
        pair,
        false,
        home,
        &[],
        None,
        &[("FUSOR_RIG_TURN_SECS", "4")],
    );
    // Hold the tool on a FIFO until the test releases it. Open both ends here
    // so a failure to start the tool can't block the test itself.
    let gate = rig.project.join("gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    rig.send("start\r");
    rig.see("Waiting for your answer");
    rig.send("y");
    rig.wait_for("running Bash", |rig| {
        rig.screen().lines().any(|line| {
            line.strip_prefix(['⋅', '✧', '✦'])
                .is_some_and(|rest| rest.starts_with(" Bash read line < gate"))
        })
    });
    (rig, release)
}

#[test]
fn an_unparsable_input_sequence_does_not_freeze_the_chat() {
    let pair = open(120);
    let original = pair.master.get_termios().unwrap();
    let (mut rig, mut release) = gated_tool(pair);
    rig.send("\x1b[999z");
    writeln!(release, "tool done").unwrap();
    rig.see("tool done");
    rig.see("finished the tool");

    // A signal must also be able to end the chat without another key waking the reader.
    rig.terminate();
    rig.wait_for_exit(130);
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

#[test]
fn exit_does_not_wait_for_a_terminal_that_never_answers() {
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let mut rig = Rig::spawn(pair, false, vec![], false);
    // The inline viewport is in place. From here the terminal sends no replies.
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.output.clear();
    rig.stall_reader();
    // A missed resize must not make the final draw query the cursor either.
    let mut size = rig.master.get_size().unwrap();
    size.cols -= 1;
    rig.master.resize(size).unwrap();
    rig.terminate();
    rig.wait_for_exit(130);
    assert!(!rig.output.contains("\x1b[6n"), "queried cursor on exit");
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

fn silent_terminal(pair: PtyPair, home: Arc<TempDir>, args: &[&str]) -> Rig {
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new(fusor());
    cmd.args(CHAT);
    cmd.args(args);
    let mut rig = Rig::spawn_command(
        pair,
        None,
        home,
        project,
        cmd,
        &[("FUSOR_RIG_SKIP_KEYS", "1")],
    );
    rig.parser.callbacks_mut().answer_cursor = false;
    rig
}

#[test]
fn the_picker_and_chat_accept_late_cursor_replies() {
    let home = banner_home_with_session("off");
    for args in [&["--resume"][..], &[]] {
        let pair = open(100);
        let original = pair.master.get_termios().unwrap();
        let mut rig = silent_terminal(pair, home.clone(), args);
        // The retry itself proves that the first wait elapsed.
        rig.wait_for("the cursor query", |r| r.output.contains("\x1b[6n"));
        let (y, x) = rig.parser.screen().cursor_position();
        let report = format!("\x1b[{};{}R", y + 1, x + 1);
        rig.wait_for("the cursor query retry", |r| {
            r.output.matches("\x1b[6n").count() >= 2
        });
        rig.send(&report);
        // The retry's response arrives alongside real keys.
        if args.is_empty() {
            rig.see(READY);
            rig.send(&format!("new{SPLIT_REPORT} draft"));
            rig.see("› new draft");
            rig.send("\x15");
        } else {
            rig.see("earlier prompt");
            let screen = rig.parser.screen();
            let gap = screen
                .rows(0, screen.size().1.get())
                .nth(usize::from(y))
                .unwrap();
            assert!(gap.trim().is_empty(), "{gap}");
            assert_eq!(
                screen
                    .rows(0, screen.size().1.get())
                    .position(|line| line.starts_with("Resume a session")),
                Some(usize::from(y) + 1),
                "{}",
                rig.screen()
            );
            rig.send(&format!("{SPLIT_REPORT}\r"));
            rig.see(READY);
        }
        assert_eq!(rig.output.matches("\x1b[6n").count(), 2);
        rig.quit();
        assert!(!rig.parser.screen().hide_cursor());
        assert_eq!(rig.master.get_termios().unwrap(), original);
    }
}

#[test]
fn the_picker_and_chat_work_without_cursor_replies() {
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let mut rig = silent_terminal(pair, banner_home_with_session("off"), &["--resume"]);
    rig.wait_for("the cursor query", |r| r.output.contains("\x1b[6n"));
    // The terminal has text on its last row when the picker reserves space.
    rig.parser.process(b"\x1b[24;1Hprevious output");
    rig.see("Resume a session");
    rig.see("earlier prompt");
    assert!(rig.screen().contains("previous output"), "{}", rig.screen());
    assert_eq!(rig.output.matches("\x1b[6n").count(), 2);
    rig.output.clear();
    rig.resize(80, 24);
    rig.wait_for("the resized picker", |r| {
        r.output.contains("Resume") && r.screen().contains("earlier prompt")
    });
    rig.send("\r");
    rig.see(READY);
    rig.send("new draft");
    rig.see("› new draft");
    assert!(
        !rig.output.contains("\x1b[6n"),
        "queried again after fallback"
    );
    rig.send("\x15");
    rig.output.clear();
    rig.quit();
    assert!(!rig.output.contains("\x1b[6n"), "queried cursor on exit");
    assert!(rig.output.contains("\x1b[?2004l"), "paste still enabled");
    assert!(!rig.parser.screen().hide_cursor());
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

// CSI-u encodes the Escape key unambiguously. Send it and the text in one
// write to produce the same events as a split report without racing the
// scheduler. The input tests supply the actual gaps between reads.
const SPLIT_REPORT: &str = "\x1b[27u[23;45R";

#[test]
fn a_cursor_reply_after_fallback_is_not_typed_into_the_chat() {
    let mut rig = silent_terminal(open(100), Rig::home(false, vec![]), &[]);
    rig.see(READY);
    rig.send(&format!("before{SPLIT_REPORT}\x1b[23;45Rafter"));
    rig.see("› beforeafter");
    // Exercise both the chat's explicit read on a shrink and ratatui's
    // automatic resize. Neither should pick up the stale report.
    rig.output.clear();
    rig.resize(100, 9);
    rig.see("› beforeafter");
    rig.resize(90, 24);
    rig.see("› beforeafter");
    assert!(!rig.output.contains("\x1b[6n"));
    assert!(!rig.screen_with_history().contains("23;45R"));
    rig.send("\x15");
    rig.quit();
}

// Without a reply the place of the area is assumed, so the cursor has to be taken there: the
// terminal may have moved it with its rows.
#[test]
fn a_resize_after_fallback_names_the_row_it_assumes() {
    let mut rig = silent_terminal(open(100), Rig::home(false, vec![]), &[]);
    rig.see(READY);
    rig.settle(Duration::from_millis(300));
    let (y, x) = rig.parser.screen().cursor_position();
    rig.output.clear();
    rig.resize(100, 30);
    let making_room = rig.output.find('\n').unwrap();
    let before = &rig.output[..making_room];
    let named = format!("\x1b[{};{}H", y + 1, x + 1);
    assert!(before.contains(&named), "{named:?} in {before:?}");
    rig.quit();
}

#[test]
fn a_split_cursor_reply_after_fallback_cannot_deny_an_approval() {
    let mut rig = Rig::start(100, false, ask());
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.resize(90, 24);
    rig.send(&format!("{SPLIT_REPORT}y"));
    rig.see("finished the tool");
    assert!(rig.project.join("made.txt").exists());
    assert!(!rig.screen_with_history().contains("23;45R"));
    rig.quit();
}

#[test]
fn a_dumb_terminal_keeps_the_picker_cursor_error() {
    let home = banner_home_with_session("off");
    for term in ["TERM=dumb", "TERM=", "unset TERM"] {
        let pair = open(100);
        let original = pair.master.get_termios().unwrap();
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", &format!(r#"{term}; exec "$0" --trust --resume"#)]);
        cmd.arg(fusor());
        let mut rig = Rig::spawn_command(
            pair,
            None,
            home.clone(),
            home.path().join("project"),
            cmd,
            &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        );
        rig.parser.callbacks_mut().answer_cursor = false;
        rig.wait_for_exit(1);
        assert!(
            rig.output
                .contains("cannot show the session picker: The cursor position could not be read"),
            "{term}: {}",
            rig.output
        );
        assert_eq!(rig.output.matches("\x1b[6n").count(), 1);
        assert_eq!(rig.master.get_termios().unwrap(), original);
    }
}

#[test]
fn a_closed_terminal_with_hangup_ignored_ends_the_chat() {
    for stalled in [false, true] {
        let mut rig = Rig::shell(r#"trap '' HUP; exec "$@""#, vec![]);
        if stalled {
            rig.stall_reader();
        }
        // Close every master handle while the child is stopped so it can't
        // read the Ctrl+D portable-pty writes on drop. Wake the rig's reader
        // from the slave end and wait for it to close the last handle.
        let mut tty = fs::File::options()
            .read(true)
            .write(true)
            .open(rig.master.tty_name().unwrap())
            .unwrap();
        rig.process.signal("-STOP");
        drop(rig.bytes);
        tty.write_all(b"x").unwrap();
        drop(rig.parser);
        drop(rig.master);
        let deadline = Instant::now() + WAIT_LIMIT;
        while fusor_tools::poll_input(&tty, Duration::ZERO).is_ok() {
            assert!(Instant::now() < deadline, "master still open");
            std::thread::sleep(Duration::from_millis(1));
        }
        rig.process.signal("-CONT");
        let status = rig.process.wait_until(deadline);
        assert_eq!(status.exit_code(), 130, "stalled={stalled}: {status}");
    }
}

#[test]
fn exit_restores_the_terminal() {
    let pair = open(120);
    let original = pair.master.get_termios().unwrap();
    let mut rig = Rig::spawn(pair, false, ask(), false);
    assert_ne!(
        rig.master.get_termios().unwrap().local_flags,
        original.local_flags
    );
    // The approval hides the cursor. Exiting from the ordinary editor already shows it.
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    assert!(rig.parser.screen().hide_cursor());
    rig.send("n\r");
    rig.see("finished the tool");
    rig.output.clear();
    rig.quit();
    // Check the teardown itself, even if the editor already showed the cursor.
    let (_, teardown) = rig
        .output
        .split_once("\x1b[?2004l")
        .expect("paste disabled");
    assert!(
        teardown.contains("\x1b[?25h"),
        "cursor not restored on exit"
    );
    assert!(!rig.parser.screen().hide_cursor());
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

#[test]
fn resize_replays_a_bounded_tail() {
    let answer = (0..250)
        .map(|i| format!("answer{i:03}\n"))
        .collect::<String>();
    let mut rig = Rig::start(100, false, vec![reply(&answer), reply("still reading")]);
    rig.send("long answer\r");
    rig.see("answer249");
    rig.see(READY);
    for cols in [72, 110] {
        rig.output.clear();
        rig.resize(cols, 24);
        rig.wait_for("replayed answer", |r| {
            r.output.contains("answer249") && r.screen().contains("answer249")
        });
        rig.see(READY);
        // Check all output since resize. Merely checking the visible screen would miss
        // a replay of the whole conversation that scrolled right off the top.
        assert_eq!(rig.output.matches("answer").count(), 200);
        assert!(!rig.output.contains("answer049"));
        assert!(rig.output.contains("answer050"));
    }
    rig.send("another turn\r");
    rig.see("still reading");
    rig.quit();
}

#[test]
fn a_drag_resize_replays_once() {
    let mut rig = Rig::start(100, false, vec![reply("resizeMarker")]);
    rig.send("start\r");
    rig.see("resizeMarker");
    rig.see(READY);
    rig.output.clear();
    // Wait for each viewport to move, so SIGWINCH coalescing can't hide a replay.
    for cols in 101..=106 {
        rig.resize(cols, 24);
    }
    assert!(!rig.output.contains("resizeMarker"));
    rig.wait_for("replay after the drag", |r| {
        r.output.contains("resizeMarker")
    });
    assert_eq!(rig.output.matches("resizeMarker").count(), 1);
    rig.resize(106, 25);
    // Watch beyond the debounce interval for an unwanted height-only replay.
    rig.settle(Duration::from_millis(250));
    assert_eq!(rig.output.matches("resizeMarker").count(), 1);
    rig.quit();
}

/// One input reader serves both chats and the picker in between.
#[test]
fn keys_reach_the_chat_and_the_picker_across_clear_and_resume() {
    let mut rig = Rig::start(100, false, vec![reply("firstReply"), reply("secondReply")]);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see(READY);
    rig.output.clear();
    rig.clear_chat();
    // The script starts over for the new session.
    rig.send("two\r");
    rig.wait_for("the new session's reply", |r| {
        r.output.contains("firstReply")
    });
    rig.see(READY);
    rig.output.clear();
    rig.send("/resume\r");
    rig.see("Resume a session");
    // The picker takes keys: down to the first session, then Enter resumes it.
    rig.send("\x1b[B");
    rig.wait_for("the first session selected", |r| {
        r.screen()
            .contains(&format!("❯ {:<83}just now  $0.00", "one"))
    });
    rig.send("\r");
    rig.see(READY);
    rig.output.clear();
    rig.send("three\r");
    rig.wait_for("the resumed session's reply", |r| {
        r.output.contains("firstReply")
    });
    rig.see(READY);
    rig.quit();
}

#[test]
fn a_line_typed_while_quitting_reaches_the_shell() {
    let mut rig = Rig::shell(
        r#"FUSOR_RIG_WAIT=finish "$@" && { printf 'shell ready\n'; read l; printf 'GOT[%s]' "$l"; }"#,
        vec![],
    );
    rig.send("\x04");
    rig.see("[rig finish]");
    rig.send("hello\n");
    rig.see("shell ready");
    // Unblock read even if fusor swallowed the first line.
    rig.send("second\n");
    rig.wait_for_exit(0);
    assert!(rig.output.contains("GOT[hello]"), "{}", rig.screen());
}

#[test]
fn a_reader_stalled_before_its_read_does_not_swallow_a_line_typed_while_quitting() {
    let mut rig = Rig::shell(
        r#"FUSOR_RIG_STALL_READER=40 FUSOR_RIG_WAIT=finish "$@" && { printf 'shell ready\n'; read l; printf 'GOT[%s]' "$l"; }"#,
        vec![],
    );
    rig.send("\x04");
    rig.see("[rig finish]");
    rig.send("hello\n");
    rig.see("shell ready");
    // Unblock read even if fusor swallowed the first line.
    rig.send("second\n");
    rig.wait_for_exit(0);
    assert!(rig.output.contains("GOT[hello]"), "{}", rig.screen());
}

#[test]
fn a_line_typed_between_chats_is_not_sent() {
    let mut rig = Rig::shell(
        r#"FUSOR_RIG_WAIT=between exec "$@""#,
        vec![reply("sentToLead")],
    );
    rig.send("/clear\r");
    rig.see("[rig between]");
    rig.send("typed between\r");
    rig.see("── New chat ─");
    rig.see(READY);
    // The cooked newline should be Ctrl+J in the new draft. Add a second
    // line so we can distinguish it from the tty's echo and the transcript.
    rig.send("still editing");
    rig.see("still editing");
    let screen = rig.trimmed_screen();
    assert!(!rig.output.contains("sentToLead"), "{screen}");
    assert!(
        screen.contains("› typed between\n  still editing"),
        "{screen}"
    );
    rig.send("\x03");
    rig.quit();
}

fn project_notices(home: &TempDir) {
    let dir = home.path().join("project/.fusor");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        json!({
            "permissions": {"defaultMode": "acceptEdits"},
            "effortLevel": "high",
            "profile": {"level": "standard"},
            "autoCompactEnabled": true,
        })
        .to_string(),
    )
    .unwrap();
}

fn assert_visible_opening(rig: &Rig) {
    let screen = rig.trimmed_screen();
    assert!(screen.contains(&SOLO_LAUNCH.join("\n")), "{screen}");
    for row in SOLO_LAUNCH.into_iter().filter(|row| !row.is_empty()) {
        rig.assert_launch_row(row);
    }
}

#[test]
fn a_key_during_the_resumed_banner_keeps_the_opening_visible() {
    let home = banner_home_with_session("animated");
    project_notices(&home);
    let mut rig = Rig::launch(
        open_size(60, 24),
        false,
        home,
        &["--continue"],
        None,
        &[("FUSOR_RIG_WAIT", "banner")],
    );
    assert!(rig.screen().contains('█') && !rig.screen().contains(TAGLINE));
    rig.send("x");
    rig.see("› x");
    assert_visible_opening(&rig);
    rig.send("\x15");
    rig.quit();
}

#[test]
fn shrinking_once_keeps_the_opening_visible() {
    for (cols, rows) in [
        (60, 24),
        (60, 25),
        (100, 20),
        (100, 21),
        (100, 22),
        (60, 14),
    ] {
        let home = banner_home("static");
        project_notices(&home);
        let height = if rows == 14 { 30 } else { 40 };
        let mut rig = Rig::spawn_in(open_size(cols, height), false, home, &[]);
        assert_visible_opening(&rig);
        rig.resize(cols, rows);
        rig.settle(Duration::from_millis(900));
        assert_visible_opening(&rig);
        if rows == 14 {
            rig.resize(cols, height);
            rig.settle(Duration::from_millis(900));
            assert_visible_opening(&rig);
        }
        rig.quit();
    }
}

#[test]
fn a_resumed_chat_shows_where_the_code_goes_next_to_the_input_once() {
    let answer = (0..20).map(|i| format!("row{i:02}\n")).collect::<String>();
    let mut rig = Rig::spawn(open_size(60, 24), false, vec![reply(&answer)], false);
    rig.send("one\r");
    rig.see("row19");
    rig.see(READY);
    rig.send("/resume\r");
    rig.see("Resume a session");
    rig.output.clear();
    rig.send("\r");
    rig.see("resumed session");
    rig.see(READY);
    let screen = rig.trimmed_screen();
    let (above, below) = screen.split_once("  Lead ").expect(&screen);
    assert!(above.contains("resumed session"), "{screen}");
    let next = below.split_once("Your code goes to Anthropic.\n");
    let (_, next) = next.unwrap_or_else(|| panic!("{screen}"));
    assert!(next.trim_start().starts_with('─'), "{screen}");
    for rows in [40, 24] {
        rig.resize(60, rows);
        // Longer than the chat waits for the size to stay the same, and for a replay.
        rig.settle(Duration::from_millis(900));
        assert_eq!(rig.output.matches("row19").count(), 1, "{rows} rows");
    }
    rig.quit();
}

const STARTING: &str = "Starting a new chat…";
const ERASE: &str = "\r\x1b[2K";

// The next launch can take seconds on a slow network.
#[test]
fn clear_says_a_new_chat_is_starting_until_it_has() {
    let mut rig = Rig::start(100, false, vec![]);
    assert!(!rig.output.contains(STARTING), "{:?}", rig.output);
    rig.output.clear();
    rig.clear_chat();
    let (before, after) = rig.output.split_once(STARTING).expect(&rig.output);
    assert!(!before.contains("New chat"), "{before:?}");
    // Nothing comes between the line and its removal.
    let after = after.trim_start_matches(' ');
    assert!(after.starts_with(ERASE), "{after:?}");
    assert!(after.contains("New chat"), "{after:?}");
    let history = rig.screen_with_history();
    assert!(!history.contains("Starting"), "{history}");
    rig.output.clear();
    rig.quit();
    assert!(!rig.output.contains(STARTING), "{:?}", rig.output);
}

#[test]
fn a_new_chat_that_cannot_start_keeps_the_line_above_the_reason() {
    let mut rig = Rig::start(100, false, vec![]);
    let settings = r#"{"sandbox":{"enabled":true}}"#;
    fs::write(rig.home.path().join(".fusor/settings.json"), settings).unwrap();
    rig.send("/clear\r");
    rig.wait_for_exit(4);
    let rows: Vec<_> = rig.parser.screen().rows(0, 100).collect();
    let line = rows.iter().position(|row| row.trim_end() == STARTING);
    let line = line.unwrap_or_else(|| panic!("{rows:?}"));
    assert!(rows[line + 1].starts_with("fusor: the sandbox"), "{rows:?}");
}

#[test]
fn a_question_before_the_new_chat_replaces_the_starting_line() {
    let mut rig = Rig::start(100, false, vec![]);
    let file = rig.home.path().join(".fusor/settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    settings["critic"] = json!({"model": "openai:gpt-6.3-astra"});
    fs::write(&file, settings.to_string()).unwrap();
    rig.send("/clear\r");
    rig.see("None for this session");
    let history = rig.screen_with_history();
    assert!(rig.output.contains(STARTING), "{:?}", rig.output);
    assert!(!history.contains("Starting"), "{history}");
    rig.send("\x03");
    rig.wait_for_exit(2);
}

#[test]
fn a_redirected_error_output_gets_no_starting_line() {
    let mut rig = Rig::shell(r#"exec "$@" 2>"$HOME/errors""#, vec![]);
    rig.clear_chat();
    rig.quit();
    let errors = fs::read_to_string(rig.home.path().join("errors")).unwrap();
    assert!(
        !errors.contains("Starting") && !errors.contains('\x1b'),
        "{errors:?}"
    );
    assert!(!rig.output.contains("Starting"), "{:?}", rig.output);
}

fn after_clear_with_parked_work() -> (Rig, fusor_store::SessionId) {
    use fusor_protocol::journal::{BranchState, JournalEntry, LandMode};
    use fusor_protocol::task::{GitSha, TaskId, TaskState};
    use fusor_store::SessionStore;

    let mut rig = Rig::start(120, false, vec![reply("firstReply")]);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see(READY);
    let store = SessionStore::open(&rig.home.path().join(".fusor")).unwrap();
    let id = store.latest_lead().unwrap().unwrap();
    rig.clear_chat();
    // The rig runs without delegation. Give the closed session a recorded park
    // before reopening it, then switch away from it again.
    let lock = store.lock_session(&id).unwrap().unwrap();
    store
        .journal_append(
            &lock,
            &JournalEntry::SessionInit {
                repo: rig.project.clone(),
                harness_repo: rig.home.path().join("harness"),
                integration_ref: format!("refs/fusor/{id}"),
                base: GitSha::parse(&"a".repeat(40)).unwrap(),
                branch: BranchState::Branch("main".into()),
                attended: true,
                land: LandMode::Attended,
                approve_exec_config: false,
                policy_hashes: Default::default(),
            },
        )
        .unwrap();
    store
        .journal_append(
            &lock,
            &JournalEntry::TaskMoved {
                task: TaskId(1),
                from: TaskState::Running,
                to: TaskState::Parked,
                event: "user_quit".into(),
                attempt: 1,
                elapsed: None,
            },
        )
        .unwrap();
    drop(lock);
    rig.send("/resume\r");
    rig.see("Resume a session");
    rig.send("\r");
    rig.see("resumed session");
    rig.see(READY);
    rig.output.clear();
    rig.clear_chat();
    rig.see(&format!("fusor --resume {id}"));
    (rig, id)
}

#[test]
fn the_exit_code_remembers_parked_work_across_a_relaunch() {
    let (mut rig, _) = after_clear_with_parked_work();
    rig.send("\x04");
    rig.wait_for_exit(7);
}

#[test]
fn exit_names_the_session_whose_journal_could_not_be_checked() {
    let (mut rig, id) = after_clear_with_parked_work();
    fs::remove_file(
        rig.home
            .path()
            .join(format!(".fusor/sessions/{id}/journal.jsonl")),
    )
    .unwrap();
    rig.output.clear();
    rig.send("\x04");
    rig.wait_for_exit(7);
    assert!(
        rig.output
            .contains(&format!("could not check session {id}")),
        "{}",
        rig.output
    );
}

#[test]
fn unparsable_input_does_not_freeze_the_picker() {
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let mut rig = Rig::spawn(pair, false, vec![reply("firstReply")], false);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see(READY);
    rig.send("/resume\r");
    rig.see("Resume a session");
    // A paste cannot choose or cancel. Check the picker is still drawing on resize.
    rig.send("\x1b[200~q\r\x1b[201~");
    rig.output.clear();
    rig.resize(80, 24);
    rig.wait_for("redrawn picker", |r| {
        r.output.contains("Resume") && r.screen().contains("Resume a session")
    });
    // Even if the reader is stuck, the picker can still resize and handle a signal.
    rig.stall_reader();
    rig.output.clear();
    rig.resize(90, 24);
    rig.wait_for("picker after junk", |r| {
        r.output.contains("Resume") && r.screen().contains("Resume a session")
    });
    rig.terminate();
    rig.wait_for_exit(130);
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

#[test]
fn a_switch_without_delegation_is_restored_on_resume() {
    let mut rig = Rig::start(120, false, vec![reply("done")]);
    rig.send("one\r");
    rig.see("done");
    rig.see(READY);
    // The rig runs with --no-delegate. Resume twice to check that a later
    // switch supersedes the more permissive one in the same session.
    for mode in ["acceptEdits", "plan"] {
        rig.send(&format!("/permissions {mode}\r"));
        rig.see(&format!("mode: {mode}"));
        let command = format!("› /permissions {mode}");
        rig.assert_command(&command, &format!("  mode: {mode}"));
        rig.send("/resume\r");
        rig.see("Resume a session");
        rig.send("\r");
        rig.see(READY);
        rig.assert_restored(mode);
        let history = rig.screen_with_history();
        assert_eq!(history.matches(&command).count(), 1, "{history}");
        assert!(!history.contains("› /resume"), "{history}");
    }
    rig.quit();
}

fn switch_from_launch_flag() -> Rig {
    let home = Rig::home(false, vec![reply("done")]);
    let mut rig = Rig::spawn_in(
        open(120),
        false,
        home,
        &["--permission-mode", "acceptEdits"],
    );
    rig.assert_mode("acceptEdits");
    rig.send("first prompt\r");
    rig.see("done");
    rig.see(READY);
    rig.send("/permissions plan\r");
    rig.see("mode: plan");
    rig
}

#[test]
fn an_in_chat_resume_keeps_a_stricter_switch_over_the_launch_flag() {
    let mut rig = switch_from_launch_flag();
    rig.send("/resume\r");
    rig.see("Resume a session");
    rig.send("\r");
    rig.see(READY);
    rig.assert_restored("plan");
    rig.quit();

    // A stale launch flag must not have become the newest journal entry.
    let mut fresh = Rig::spawn_in(open(120), false, rig.home.clone(), &["--continue"]);
    fresh.assert_restored("plan");
    fresh.quit();
}

fn resume_another_session(saved: &str, current: &str) -> (Rig, fusor_store::SessionId) {
    let home = Rig::home(false, vec![reply("done")]);
    let mut first = Rig::spawn_in(
        open(120),
        false,
        home.clone(),
        &["--permission-mode", saved],
    );
    first.assert_mode(saved);
    first.send("earlier prompt\r");
    first.see("done");
    first.see(READY);
    first.quit();
    let store = fusor_store::SessionStore::open(&home.path().join(".fusor")).unwrap();
    let id = store.latest_lead().unwrap().unwrap();

    let mut rig = Rig::spawn_in(open(120), false, home, &["--permission-mode", current]);
    rig.assert_mode(current);
    rig.send("current prompt\r");
    rig.see("done");
    rig.see(READY);
    rig.send("/resume\r");
    rig.see("Resume a session");
    // Down to the older session, then Enter.
    rig.send("\x1b[B\r");
    rig.see(&format!("resumed session {}", id.tag()));
    rig.see(READY);
    (rig, id)
}

#[test]
fn an_in_chat_resume_of_a_looser_session_keeps_the_current_mode() {
    let (mut rig, id) = resume_another_session("acceptEdits", "plan");
    rig.assert_mode("plan");
    let screen = rig.screen();
    assert!(
        screen.contains("permission mode plan") && screen.contains("stricter"),
        "{screen}"
    );
    rig.quit();

    // The stricter mode must have been recorded in the session we picked.
    let mut fresh = Rig::spawn_in(
        open(120),
        false,
        rig.home.clone(),
        &["--resume", &id.to_string()],
    );
    fresh.assert_restored("plan");
    fresh.quit();
}

#[test]
fn an_in_chat_resume_of_a_stricter_session_takes_its_mode() {
    let (mut rig, _) = resume_another_session("plan", "acceptEdits");
    rig.assert_restored("plan");
    rig.quit();
}

#[test]
fn a_clear_does_not_start_looser_than_a_stricter_setting() {
    let home = Rig::home(false, vec![]);
    let config = home.path().join(".fusor");
    fs::write(
        config.join("settings.json"),
        r#"{"launchBanner":"off","permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    let mut rig = Rig::spawn_in(
        open(120),
        false,
        home,
        &["--permission-mode", "acceptEdits"],
    );
    rig.assert_mode("acceptEdits");
    rig.output.clear();
    rig.clear_chat();
    rig.assert_mode("plan");
    rig.quit();
}

#[test]
fn a_clear_keeps_the_current_mode_not_the_launch_flag() {
    let mut rig = switch_from_launch_flag();
    rig.output.clear();
    rig.clear_chat();
    rig.assert_mode("plan");
    rig.send("second prompt\r");
    rig.wait_for("the new session's reply", |r| r.output.contains("done"));
    rig.see(READY);
    rig.quit();

    let mut fresh = Rig::spawn_in(open(120), false, rig.home.clone(), &["--continue"]);
    assert!(
        fresh.screen().contains("second prompt"),
        "{}",
        fresh.screen()
    );
    fresh.assert_restored("plan");
    fresh.quit();
}

#[test]
fn ctrl_j_newline_in_tmux() {
    let Some(mut rig) = Rig::tmux(false, vec![reply("received the message")]) else {
        return;
    };
    rig.send("first line\nsecond line");
    rig.see("second line");
    // tmux pads the row the draft overwrote; the claim is about the text.
    let screen = rig.trimmed_screen();
    assert!(screen.contains("› first line\n  second line"), "{screen}");
    assert!(!screen.contains("received the message"), "{screen}");
    rig.send("\r");
    rig.see("received the message");
    rig.quit();
}

#[test]
fn ctrl_x_ctrl_s_sends_now_in_tmux() {
    let Some(mut rig) = Rig::tmux(true, held()) else {
        return;
    };
    rig.send("start\r");
    rig.see("first stream");
    rig.send("change course\x18\x13");
    rig.see("second stream");
    let screen = rig.screen();
    assert!(
        screen.contains("interrupted") && screen.contains("› change course"),
        "{screen}"
    );
    rig.interrupt_and_quit();
}

// The resize tests above run in the vt100 crate, which is not tmux: tmux moves rows into
// its history when a pane gets shorter, pulls them back when it grows, and with
// scroll-on-clear, its default, saves the screen when it is erased from the top-left.
fn long_reply() -> String {
    (1..=30)
        .map(|i| format!("line-{i}."))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A 120 by 24 pane with a reply longer than it, then the picker over it: the rig, the pane
/// before the picker opened and the pane with it open.
fn picker_over_a_long_reply_in_tmux() -> Option<(Rig, String, String)> {
    let mut rig = Rig::tmux_sized(120, 24, vec![reply(&long_reply())])?;
    rig.send("start\r");
    rig.pane_shows("the reply", |pane| pane.contains("line-30.") && ready(pane));
    let before = rig.pane();
    rig.send("/model\r");
    rig.pane_shows("the picker", |pane| pane.contains("❯✓ Opus 5.5"));
    let open = rig.pane();
    Some((rig, before, open))
}

// tmux gives the pane its new size at once and tells the program up to a quarter of a second
// later when changes come close together, as they do while a border is dragged. The key comes
// in that time. One command holds it all, so tmux itself keeps the steps close together.
#[test]
fn a_pane_made_taller_in_steps_keeps_every_line_in_tmux() {
    for picker in [false, true] {
        for steps in [&["25", "34"][..], &["26", "28", "30", "32", "34"]] {
            let Some(mut rig) = Rig::tmux_sized(120, 24, vec![reply(&long_reply())]) else {
                return;
            };
            rig.send("start\r");
            rig.pane_shows("the reply", |pane| pane.contains("line-30.") && ready(pane));
            if picker {
                rig.send("/model\r");
                rig.pane_shows("the picker", |pane| pane.contains("❯✓ Opus 5.5"));
            }
            let mut drag: Vec<_> = steps
                .iter()
                .flat_map(|rows| {
                    let step = ["resize-window", "-x", "120", "-y", rows, ";"];
                    step.into_iter().chain(["run-shell", "sleep 0.03", ";"])
                })
                .collect();
            drag.extend(["send-keys", if picker { "Down" } else { "x" }]);
            rig.tmux_says(&drag);
            rig.resize_pane(120, 34);
            // Longer than the chat waits for the size to stay the same.
            rig.settle(Duration::from_millis(900));
            rig.send(if picker { "\x1b" } else { "\x7f" });
            rig.pane_shows("the chat", |pane| {
                ready(pane) && !pane.contains("Choose models") && !pane.contains("› x")
            });
            let case = format!("picker {picker}, steps {steps:?}");
            assert_one_copy_in_tmux(&rig, &case);
            rig.quit();
        }
    }
}

// The pane is back at its old size before the chat draws, but tmux has moved its rows and
// dropped those below the cursor.
#[test]
fn a_pane_that_returns_to_its_size_has_its_whole_chat_back_in_tmux() {
    for (cols, rows) in [(120, 22), (120, 23), (120, 30), (100, 24)] {
        let Some(mut rig) = Rig::tmux_sized(120, 24, vec![reply(&long_reply())]) else {
            return;
        };
        rig.send("start\r");
        rig.pane_shows("the reply", |pane| pane.contains("line-30.") && ready(pane));
        let (x, y) = (cols.to_string(), rows.to_string());
        let mut there = vec!["resize-window", "-x", &x, "-y", &y, ";"];
        there.extend(["run-shell", "sleep 0.08", ";"]);
        there.extend(["resize-window", "-x", "120", "-y", "24"]);
        rig.tmux_says(&there);
        // Longer than the chat waits for the size to stay the same, and for a replay.
        rig.settle(Duration::from_millis(900));
        let case = format!("by way of {cols}x{rows}");
        assert_one_copy_in_tmux(&rig, &case);
        assert!(ready(&rig.pane()), "{case}:\n{}", rig.pane());
        rig.send("x");
        rig.pane_shows("the key", |pane| {
            pane.contains("› x") && ready(&pane.replace("› x", "›"))
        });
        assert_one_copy_in_tmux(&rig, &format!("{case}, then a key"));
        rig.send("\x7f");
        rig.quit();
    }
}

// This terminal cuts its rows when it gets narrower and does not give the rest back.
#[test]
fn a_width_that_returns_shows_the_rows_it_cut_again() {
    let long = format!("{} the end", "word ".repeat(16));
    let mut rig = Rig::spawn(open_size(120, 24), false, vec![reply(&long)], false);
    rig.send("start\r");
    rig.see("the end");
    rig.see(READY);
    let mut size = rig.master.get_size().unwrap();
    for cols in [60, 120] {
        rig.parser
            .set_size(24.try_into().unwrap(), cols.try_into().unwrap());
        size.cols = cols;
        rig.master.resize(size).unwrap();
        // The chat hears of the narrow window, and does not draw in it.
        rig.settle(Duration::from_millis(80));
    }
    assert!(!rig.screen().contains("the end"), "{}", rig.screen());
    rig.see("the end");
    rig.see(READY);
    rig.quit();
}

// The chat has not drawn at the new size yet when it leaves.
#[test]
fn quitting_right_after_the_terminal_grew_keeps_the_last_lines() {
    let mut rig = Rig::spawn(open_size(120, 24), false, vec![reply(&long_reply())], false);
    rig.send("start\r");
    rig.see("line-30.");
    rig.see(READY);
    rig.parser
        .set_size(30.try_into().unwrap(), 120.try_into().unwrap());
    let mut size = rig.master.get_size().unwrap();
    size.rows = 30;
    rig.master.resize(size).unwrap();
    rig.quit();
    let history = rig.screen_with_history();
    for line in long_reply().lines() {
        assert_eq!(history.matches(line).count(), 1, "{line}\n{history}");
    }
    assert!(!history.contains('─'), "{history}");
    assert!(!history.contains(READY), "{history}");
}

/// The pane after the picker opened over a full screen and closed. The picker is taller than
/// the chat's own area, so opening it moved that many rows of the reply into the history,
/// which a program cannot pull back. The chat's area keeps its top when the picker closes,
/// and the picker's extra rows are blank below it. Both heights are read from the panes, so
/// a picker that lists more or fewer rows moves this with it.
fn closed_over(before: &str, open: &str) -> String {
    let below = |pane: &str, text: &str| {
        let at = pane.lines().position(|row| row.contains(text));
        let at = at.unwrap_or_else(|| panic!("{text} missing in\n{pane}"));
        pane.lines().count() - at
    };
    // The chat's area starts under the reply's last line, the picker one row above its title.
    let chat = below(before, "line-30.") - 1;
    let picker = below(open, "Choose models") + 1;
    assert!(
        picker > chat,
        "the picker is no taller than the chat:\n{open}"
    );
    let extra = picker - chat;
    // The picker took its extra rows from the top of the pane, and no others.
    let kept: Vec<_> = before
        .lines()
        .skip(extra)
        .take_while(|row| !row.is_empty())
        .collect();
    assert!(
        open.lines().take(kept.len()).eq(kept.iter().copied()),
        "{open}"
    );
    let rows = before
        .lines()
        .skip(extra)
        .chain(std::iter::repeat_n("", extra));
    rows.flat_map(|row| [row, "\n"]).collect()
}

#[test]
fn a_picker_closed_over_a_full_screen_gives_its_rows_back_below_in_tmux() {
    let Some((mut rig, before, open)) = picker_over_a_long_reply_in_tmux() else {
        return;
    };
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Choose models")
    });
    assert_one_copy_in_tmux(&rig, "close");
    assert_eq!(rig.pane(), closed_over(&before, &open));
    rig.quit();
}

// Closing the picker over a full screen leaves blank rows under the input: as many as the
// picker is taller than the chat's own 10 rows. The full board in this fixture takes 16 rows.
#[test]
fn a_picker_closed_over_a_full_screen_leaves_at_most_6_blank_rows_in_tmux() {
    let Some((mut rig, _before, open)) = picker_over_a_long_reply_in_tmux() else {
        return;
    };
    let rows: Vec<_> = open.lines().collect();
    let top = rows.iter().position(|row| row.contains("Choose models"));
    let gap = top.expect("the picker's title") - 1;
    assert!(rows[gap].is_empty(), "{open}");
    let picker = rows.len() - gap;
    assert!(picker <= 16, "the picker takes {picker} rows:\n{open}");
    assert_eq!(picker, 16, "{open}");
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Choose models")
    });
    let pane = rig.pane();
    let blank = pane.lines().rev().take_while(|row| row.is_empty()).count();
    assert!(blank <= 6, "{blank} blank rows under the chat:\n{pane}");
    rig.quit();
}

// A person types `/` and looks at the menu before they finish the name. The menu is taller
// than the picker, and a frame between any two letters must cost the screen nothing.
#[test]
fn a_picker_opened_from_the_slash_menu_leaves_no_more_blank_rows_in_tmux() {
    let Some(mut rig) = Rig::tmux_sized(120, 24, vec![reply(&long_reply())]) else {
        return;
    };
    rig.send("start\r");
    rig.pane_shows("the reply", |pane| pane.contains("line-30.") && ready(pane));
    let before = rig.pane();
    let menu = |pane: &str| pane.contains("/quit ") && pane.contains("› /");
    rig.send("/");
    rig.pane_shows("the menu under the end of the reply", |pane| {
        menu(pane) && pane.contains("line-30.")
    });
    rig.send("\x7f");
    rig.pane_shows("the chat", |pane| ready(pane) && !menu(pane));
    assert_eq!(rig.pane(), before);
    assert_one_copy_in_tmux(&rig, "the menu closed");
    for typed in ["/", "/m", "/mo", "/mod", "/mode", "/model"] {
        rig.send(&typed[typed.len() - 1..]);
        let draft = format!("› {typed}\n");
        rig.pane_shows(typed, |pane| pane.contains(&draft));
    }
    rig.send("\r");
    rig.pane_shows("the picker", |pane| pane.contains("❯✓ Opus 5.5"));
    let open = rig.pane();
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Choose models")
    });
    assert_eq!(rig.pane(), closed_over(&before, &open));
    assert_one_copy_in_tmux(&rig, "the picker closed");
    rig.quit();
}

// `/extensions` is taller than a menu of three names, so the rows the menu covers scroll up
// when it opens: each one once, and in order.
#[test]
fn a_taller_screen_chosen_from_the_slash_menu_keeps_one_copy_of_every_row_in_tmux() {
    if !Rig::has_tmux() {
        return;
    }
    let home = Rig::home(false, vec![reply(&long_reply())]);
    let commands = home.path().join(".claude/commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(commands.join("every.md"), "Check it all.").unwrap();
    let mut rig = Rig::spawn_in(open_size(120, 25), true, home, &[]);
    assert_eq!(rig.pane_size(), "120x24");
    rig.send("start\r");
    rig.pane_shows("the reply", |pane| pane.contains("line-30.") && ready(pane));
    rig.send("/e");
    rig.pane_shows("the menu", |pane| {
        pane.contains("/every") && pane.contains("/effort") && pane.contains("› /e\n")
    });
    for _ in 0..3 {
        if rig.pane().contains("❯ /extensions") {
            break;
        }
        let before = rig.pane();
        rig.send("\x1b[B");
        rig.pane_shows("the mark moved", |pane| pane != before);
    }
    rig.send("\r");
    rig.pane_shows("the screen", |pane| pane.contains("Skills and commands"));
    let in_order = |history: &str| {
        let lines = history.lines().filter_map(|row| {
            let at = row.find("line-")?;
            Some(row[at..].to_owned())
        });
        assert!(lines.eq(long_reply().lines()), "{history}");
    };
    in_order(&rig.pane_history());
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Skills and commands")
    });
    assert_one_copy_in_tmux(&rig, "the screen closed");
    in_order(&rig.pane_history());
    rig.quit();
}

/// Nothing of the closed picker, and one copy of everything else, in the pane and its history.
fn assert_one_copy_in_tmux(rig: &Rig, case: &str) {
    let history = rig.pane_history();
    for text in ["Choose models", "Sonnet 5.5", "Esc cancel"] {
        assert!(!history.contains(text), "{case}: {text}\n{history}");
    }
    for line in long_reply().lines().chain(["› start", READY]) {
        assert_eq!(
            history.matches(line).count(),
            1,
            "{case}: {line}\n{history}"
        );
    }
    assert_eq!(history.matches('─').count(), 240, "{case}:\n{history}");
}

#[test]
fn a_picker_shrunk_then_grown_then_closed_leaves_one_transcript_in_tmux() {
    let Some((mut rig, before, open)) = picker_over_a_long_reply_in_tmux() else {
        return;
    };
    // A key after each resize: the frame that shows it was drawn at the new size.
    rig.resize_pane(120, 10);
    rig.send("\x1b[B");
    rig.pane_shows("the picker at 10 rows", |pane| {
        pane.contains("❯  GPT-6.2 Sol")
    });
    rig.resize_pane(120, 24);
    rig.send("\x1b[A");
    rig.pane_shows("the picker at 24 rows", |pane| pane.contains("❯✓ Opus 5.5"));
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Choose models")
    });
    assert_one_copy_in_tmux(&rig, "shrink, grow, close");
    // The live area is under the end of the reply again, where closing the picker leaves
    // it with no resize at all: the picker's extra rows are blank below it.
    assert_eq!(rig.pane(), closed_over(&before, &open));
    rig.quit();
}

#[test]
fn a_picker_shrunk_then_closed_then_grown_leaves_one_transcript_in_tmux() {
    let Some((mut rig, before, _)) = picker_over_a_long_reply_in_tmux() else {
        return;
    };
    rig.resize_pane(120, 10);
    rig.send("\x1b[B");
    rig.pane_shows("the picker at 10 rows", |pane| {
        pane.contains("❯  GPT-6.2 Sol")
    });
    rig.send("\x1b");
    rig.pane_shows("the chat", |pane| {
        ready(pane) && !pane.contains("Choose models")
    });
    assert_one_copy_in_tmux(&rig, "shrink, close");
    rig.resize_pane(120, 24);
    rig.send("z");
    rig.pane_shows("the draft at 24 rows", |pane| pane.contains("› z"));
    assert_one_copy_in_tmux(&rig, "shrink, close, grow");
    rig.send("\x7f");
    rig.pane_shows("an empty draft", |pane| !pane.contains("› z"));
    // The live area is at the bottom again, under the end of the reply.
    assert_eq!(rig.pane(), before);
    rig.quit();
}

#[test]
fn status_and_cost_keep_their_command_in_scrollback() {
    let mut rig = Rig::spawn(open_size(100, 14), false, vec![], false);
    rig.status_report();
    rig.send("/cost\r");
    rig.wait_for("the cost report", |r| {
        r.screen_with_history().contains("/stats has the tokens.")
    });
    rig.assert_command("› /status", "  Models");
    rig.assert_command("› /cost", "  $0.00 so far in this session");
    rig.quit();
}

#[test]
fn narrow_status_keeps_delegation_and_drops_the_sandbox() {
    let mut rig = Rig::start(40, true, held());
    let screen = rig.screen();
    let mode = format!("{:<29}No sidekick", "Default mode");
    assert!(screen.contains(&mode), "{screen}");
    assert!(screen.contains("Opus 5.5 · 0% context · $0.00"), "{screen}");
    assert!(!screen.contains("Sandbox:"), "{screen}");
    rig.send("start\r");
    rig.see("first stream");
    let working = rig.screen();
    let state = format!("{} Working · Esc stops · Enter queues", rig.working_spark());
    assert!(
        working.lines().any(|line| line.trim_end() == state),
        "{working}"
    );
    assert!(working.contains(&mode), "{working}");
    assert!(!working.contains("Sandbox:"), "{working}");
    rig.interrupt_and_quit();
}

#[test]
fn a_narrow_terminal_keeps_the_approval_command_in_view() {
    let mut rig = Rig::start(30, false, ask());
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    let screen = rig.screen();
    // The command could also be in the card above the live prompt.
    let (_, prompt) = screen
        .rsplit_once("▌ The lead wants to run a")
        .unwrap_or_else(|| panic!("{screen}"));
    for part in [
        "▌ command",
        "▌   touch made.txt",
        "▌ y    Yes, once",
        "Waiting for your answer  $0.00",
        "Default mode       No sidekick",
    ] {
        assert!(prompt.contains(part), "{part} missing in {screen}");
    }
    rig.send("n");
    rig.see("finished the tool");
    rig.quit();
}

#[test]
fn a_narrow_terminal_keeps_the_file_list_in_view() {
    let mut rig = Rig::start(30, false, vec![]);
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        fs::write(rig.project.join(name), "").unwrap();
    }
    rig.send("@");
    rig.see("› a.rs");
    let screen = rig.screen();
    for part in [
        "b.rs",
        "c.rs",
        "d.rs",
        "› @",
        "↑↓ pick Tab/Enter add Esc back",
        "Default mode       No sidekick",
    ] {
        assert!(screen.contains(part), "{part} missing in {screen}");
    }
    rig.send("\t");
    rig.see("› @a.rs");
    rig.send("\x15");
    rig.quit();
}

#[test]
fn a_narrow_terminal_keeps_the_slash_popup_in_view() {
    let mut rig = Rig::start(30, false, vec![]);
    rig.send("/");
    rig.see("› /");
    let screen = rig.screen();
    for part in [
        "/model",
        "/permissions",
        "/quit",
        "Default mode       No sidekick",
    ] {
        assert!(screen.contains(part), "{part} missing in {screen}");
    }
    rig.send("\x7f");
    rig.quit();
}

#[test]
fn bare_slash_lists_all_commands_in_a_short_live_region() {
    let mut rig = Rig::start(80, false, vec![]);
    rig.send("/");
    rig.see("/quit");
    let screen = rig.screen();
    let (popup, _) = screen.split_once("› /").unwrap();
    for name in [
        "/help",
        "/model",
        "/permissions",
        "/cost",
        "/stats",
        "/status",
        "/land",
        "/clear",
        "/resume",
        "/extensions",
        "/effort",
        "/quit",
    ] {
        assert!(popup.contains(name), "{name} missing in {screen}");
    }
    assert!(
        popup.contains("  Fusor") && popup.contains("❯ /model"),
        "{screen}"
    );
    assert!(
        !popup.contains("/compact") && !popup.contains("/sandbox"),
        "{screen}"
    );
    rig.send("\x7f");
    rig.quit();
}

#[test]
fn the_rig_runs_the_binary_from_its_own_build() {
    let binary = fusor().canonicalize().unwrap();
    assert!(
        binary.ends_with("debug/fusor"),
        "the scripted provider needs the dev build, got {}",
        binary.display()
    );
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let target = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(dir);
        assert!(
            binary.starts_with(target.canonicalize().unwrap()),
            "{binary:?}"
        );
    }
}

// The binary is in a different package, so Cargo doesn't provide CARGO_BIN_EXE_fusor.
fn fusor() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut cargo = Command::new(env!("CARGO"));
        // Don't pass this test's package metadata to build scripts in the nested
        // build. Otherwise ring rebuilds every time we switch between the two.
        for (key, _) in std::env::vars_os() {
            if key == "CARGO_MANIFEST_DIR" || key.as_encoded_bytes().starts_with(b"CARGO_PKG_") {
                cargo.env_remove(key);
            }
        }
        // Only the dev build has the scripted provider, even when testing in release.
        let output = cargo
            .current_dir(&root)
            .args([
                "build",
                "--locked",
                "--profile",
                "dev",
                "--message-format=json",
                "-p",
                "fusor-code",
                "--features",
                "test-rig,fusor-tui/test-rig",
                "--bin",
                "fusor",
            ])
            .output()
            .expect("run cargo build for the test-rig binary");
        assert!(
            output.status.success(),
            "could not build the test-rig binary: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
            .stdout
            .split(|&b| b == b'\n')
            .find_map(|line| {
                let msg: Value = serde_json::from_slice(line).ok()?;
                let target = &msg["target"];
                if msg["reason"] == "compiler-artifact"
                    && target["name"] == "fusor"
                    && target["kind"] == json!(["bin"])
                {
                    return msg["executable"].as_str().map(PathBuf::from);
                }
                None
            })
            .expect("cargo build succeeded but reported no executable for the fusor bin")
    })
}

fn open(cols: u16) -> PtyPair {
    open_size(cols, 24)
}

fn open_size(cols: u16, rows: u16) -> PtyPair {
    open_with(|| {
        native_pty_system().openpty(PtySize {
            rows,
            cols,
            ..PtySize::default()
        })
    })
}

fn open_with<E: std::fmt::Debug>(mut allocate: impl FnMut() -> Result<PtyPair, E>) -> PtyPair {
    // Parallel openpty calls sometimes fail with -6 on macOS. Other processes
    // can be allocating too, so retry until a PTY becomes available.
    static OPEN: Mutex<()> = Mutex::new(());
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        let result = {
            let _guard = OPEN.lock().unwrap_or_else(|e| e.into_inner());
            allocate()
        };
        match result {
            Ok(pair) => return pair,
            Err(e) if Instant::now() >= deadline => panic!("openpty failed after retries: {e:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

#[test]
fn openpty_retries_transient_failures() {
    let mut attempts = 0;
    let _pair = open_with(|| {
        attempts += 1;
        if attempts < 5 {
            return Err(std::io::Error::from_raw_os_error(-6).into());
        }
        native_pty_system().openpty(PtySize::default())
    });
    assert!(attempts >= 5);
}

// Ratatui asks for the cursor position when it places an inline viewport. Let vt100
// handle split escape sequences, and only assert against complete synchronized frames.
struct Terminal {
    input: Box<dyn Write + Send>,
    answer_cursor: bool,
    drawing: bool,
    first_frame: Option<String>,
    saw_chat: bool,
}

impl vt100::Callbacks for Terminal {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        prefix: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        match (prefix, params, action) {
            (None, [[6]], 'n') if self.answer_cursor => {
                let (y, x) = screen.cursor_position();
                write!(self.input, "\x1b[{};{}R", y + 1, x + 1).unwrap();
            }
            (Some(b'?'), [[2026]], 'h') => self.drawing = true,
            (Some(b'?'), [[2026]], 'l') => {
                self.drawing = false;
                // A single PTY read can contain several synchronized frames.
                self.first_frame.get_or_insert_with(|| screen.contents());
                if !self.saw_chat {
                    self.saw_chat = ready(&screen.contents());
                }
            }
            _ => {}
        }
    }
}

struct Rig {
    process: Process,
    home: Arc<TempDir>,
    project: PathBuf,
    master: Box<dyn MasterPty + Send>,
    parser: vt100::Parser<Terminal>,
    bytes: mpsc::Receiver<Vec<u8>>,
    output: String,
}

struct Process {
    socket: Option<String>,
    child: Box<dyn Child + Send + Sync>,
}

impl Rig {
    fn start(cols: u16, hold: bool, script: Vec<Value>) -> Self {
        Self::spawn(open(cols), hold, script, false)
    }

    fn tmux(hold: bool, script: Vec<Value>) -> Option<Self> {
        Self::has_tmux().then(|| Self::spawn(open(100), hold, script, true))
    }

    fn has_tmux() -> bool {
        let Err(e) = Command::new("tmux").arg("-V").output() else {
            return true;
        };
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        // Write directly so the reason is visible even with libtest capture on.
        writeln!(
            std::io::stderr().lock(),
            "skipping {} because tmux is not installed",
            std::thread::current().name().unwrap_or("tmux test")
        )
        .unwrap();
        false
    }

    /// A pane of exactly this size: the client's terminal is one row taller, for tmux's
    /// status line.
    fn tmux_sized(cols: u16, rows: u16, script: Vec<Value>) -> Option<Self> {
        if !Self::has_tmux() {
            return None;
        }
        let rig = Self::spawn(open_size(cols, rows + 1), false, script, true);
        assert_eq!(rig.pane_size(), format!("{cols}x{rows}"));
        Some(rig)
    }

    fn spawn(pair: PtyPair, hold: bool, script: Vec<Value>, tmux: bool) -> Self {
        Self::spawn_in(pair, tmux, Self::home(hold, script), &[])
    }

    fn shell(command: &str, script: Vec<Value>) -> Self {
        Self::launch(
            open(100),
            false,
            Self::home(false, script),
            &[],
            Some(command),
            &[],
        )
    }

    fn home(hold: bool, script: Vec<Value>) -> Arc<TempDir> {
        let home = tempfile::tempdir().unwrap();
        // Keep --trust scoped below the rig's HOME even when TMPDIR is in a repo.
        assert!(
            Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", home.path())
                .args(["init", "--quiet"])
                .arg(home.path().join("project"))
                .status()
                .unwrap()
                .success()
        );
        let path = home.path().join("script.json");
        fs::write(&path, serde_json::to_vec(&(hold, script)).unwrap()).unwrap();
        // Mode 0700 whatever the caller's umask: a Fusor home that its group can write is
        // refused by the trust file's check.
        use std::os::unix::fs::PermissionsExt as _;
        let fusor = home.path().join(".fusor");
        fs::create_dir(&fusor).unwrap();
        fs::set_permissions(&fusor, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            home.path().join(".fusor/settings.json"),
            r#"{"launchBanner":"off"}"#,
        )
        .unwrap();
        Arc::new(home)
    }

    fn spawn_in(pair: PtyPair, tmux: bool, home: Arc<TempDir>, args: &[&str]) -> Self {
        Self::launch(pair, tmux, home, args, None, &[])
    }

    /// Saves both default models in this home, keeping what its settings already hold,
    /// so a launch with no model flag asks nothing about them. A test that is not about
    /// a first run uses this; one that is leaves the home as `Rig::home` made it.
    fn seed(home: &TempDir) {
        let file = home.path().join(".fusor/settings.json");
        let mut doc: Value = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(e) => panic!("reading rig settings: {e}"),
        };
        let mut changed = false;
        for (role, model) in [
            ("lead", "anthropic:claude-opus-5-5"),
            ("sidekick", "anthropic:claude-haiku-5-5"),
        ] {
            if doc[role].get("model").is_none() {
                doc[role]["model"] = json!(model);
                changed = true;
            }
        }
        if changed {
            fs::write(file, doc.to_string()).unwrap();
        }
    }

    /// A launch with only the supplied flags, which can stop before the chat. Its home
    /// has saved defaults (`Rig::seed`), so the model screen is not part of it.
    fn bare(
        home: Arc<TempDir>,
        cwd: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        first: &str,
    ) -> Self {
        Self::seed(&home);
        Self::bare_fresh(home, cwd, args, env, first)
    }

    /// The same launch with the home's settings exactly as supplied: a first run when
    /// they hold no default model.
    fn bare_fresh(
        home: Arc<TempDir>,
        cwd: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        first: &str,
    ) -> Self {
        let mut cmd = CommandBuilder::new(fusor());
        cmd.args(args);
        Self::start_command(open(100), None, home, cwd.to_owned(), cmd, env, first)
    }

    fn launch(
        pair: PtyPair,
        tmux: bool,
        home: Arc<TempDir>,
        args: &[&str],
        shell: Option<&str>,
        env: &[(&str, &str)],
    ) -> Self {
        let bin = fusor();
        let project = home.path().join("project");
        // Keep the socket in tmux's own short directory, even with a long TMPDIR.
        let socket = tmux.then(|| {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            format!("fusor-rig-{}-{n}", std::process::id())
        });
        let mut cmd = if let Some(socket) = &socket {
            let mut cmd = CommandBuilder::new("tmux");
            cmd.args(["-u", "-f", "/dev/null", "-L"]);
            cmd.arg(socket);
            cmd.arg("new-session");
            cmd.arg(bin);
            cmd
        } else if let Some(command) = shell {
            let mut cmd = CommandBuilder::new("sh");
            cmd.args(["-c", command, "sh"]);
            cmd.arg(bin);
            cmd
        } else {
            CommandBuilder::new(bin)
        };
        cmd.args(CHAT);
        cmd.args(args);
        let first = if args == ["--resume"] {
            "Resume a session"
        } else {
            READY
        };
        let env = &[env, &[("FUSOR_RIG_SKIP_KEYS", "1")]].concat();
        Self::start_command(pair, socket, home, project, cmd, env, first)
    }

    fn start_command(
        pair: PtyPair,
        socket: Option<String>,
        home: Arc<TempDir>,
        project: PathBuf,
        cmd: CommandBuilder,
        env: &[(&str, &str)],
        first: &str,
    ) -> Self {
        let mut rig = Self::spawn_command(pair, socket, home, project, cmd, env);
        rig.see(first);
        rig
    }

    // Let a test choose how to answer the very first cursor query.
    fn spawn_command(
        pair: PtyPair,
        socket: Option<String>,
        home: Arc<TempDir>,
        project: PathBuf,
        mut cmd: CommandBuilder,
        env: &[(&str, &str)],
    ) -> Self {
        cmd.cwd(&project);
        cmd.env_clear();
        cmd.env("PATH", std::env::var_os("PATH").unwrap());
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "TrUeCoLoR");
        // Short scripted replies never displace two rows of history.
        cmd.env("FUSOR_RIG_TURN_SECS", "0");
        for &(name, value) in env {
            cmd.env(name, value);
        }
        cmd.env("HOME", home.path());
        cmd.env("FUSOR_HOME", home.path().join(".fusor"));
        cmd.env("CLAUDE_CONFIG_DIR", home.path().join(".claude"));
        cmd.env("FUSOR_FAKE_PROVIDER", home.path().join("script.json"));
        let size = pair.master.get_size().unwrap();
        let terminal = Terminal {
            input: pair.master.take_writer().unwrap(),
            answer_cursor: true,
            drawing: false,
            first_frame: None,
            saw_chat: false,
        };
        let mut reader = pair.master.try_clone_reader().unwrap();
        // A blocking PTY read must never prevent a test from timing out.
        let (tx, bytes) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        Self {
            home,
            project,
            master: pair.master,
            process: Process { socket, child },
            bytes,
            parser: vt100::Parser::new_with_callbacks(
                size.rows.try_into().unwrap(),
                size.cols.try_into().unwrap(),
                256,
                terminal,
            ),
            output: String::new(),
        }
    }

    fn screen(&self) -> String {
        self.parser.screen().contents()
    }

    fn trimmed_screen(&self) -> String {
        self.screen()
            .lines()
            .map(|row| row.trim_end_matches(' '))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Column widths depend on all three roles and their sources. Check each
    /// choice on its own row of the opening chat, after the terminal clear.
    fn assert_launch_row(&self, expected: &str) {
        let screen = self.screen();
        assert_eq!(
            screen
                .lines()
                .filter(|line| line.split_whitespace().eq(expected.split_whitespace()))
                .count(),
            1,
            "expected one row matching {expected:?} in\n{screen}"
        );
    }

    fn working_spark(&self) -> char {
        let screen = self.screen();
        screen
            .lines()
            .find_map(|row| {
                let mut chars = row.chars();
                let glyph = chars.next()?;
                (matches!(glyph, '⋅' | '✧' | '✦') && chars.as_str().starts_with(" Working · Esc"))
                    .then_some(glyph)
            })
            .unwrap_or_else(|| panic!("missing spark before working:\n{screen}"))
    }

    fn assert_no_banner(&self) {
        for text in ["█", TAGLINE, "Fusor Code", "~/project"] {
            assert!(!self.output.contains(text), "unexpected {text:?} in output");
        }
    }

    fn assert_animated_first_frame(&self) {
        let first = self.parser.callbacks().first_frame.as_deref().unwrap();
        assert!(first.contains('█') && !first.contains(LAST_LINE), "{first}");
        assert!(!first.contains(TAGLINE), "{first}");
    }

    fn wait_for_resting_banner(&mut self) {
        // The tagline appears before the animation ends. Wait for its resting colour.
        self.wait_for("the resting banner", |r| {
            r.foreground(TAGLINE) == Some(TAG_COLOUR)
        });
    }

    fn screen_with_history(&self) -> String {
        use vt100::capture::{BasicFormattedCaptureRange, basic_formatted_to_plain};

        let mut capture = String::new();
        self.parser
            .screen()
            .write_contents_formatted_basic(
                &mut capture,
                BasicFormattedCaptureRange::Full(&mut Default::default()),
            )
            .unwrap();
        basic_formatted_to_plain(&capture).collect()
    }

    /// Asks the rig's own tmux server, which is not the one the person running the tests uses.
    fn tmux_says(&self, args: &[&str]) -> String {
        let socket = self.process.socket.as_deref().expect("a rig in tmux");
        let out = Command::new("tmux")
            .env_remove("TMUX_TMPDIR")
            .args(["-u", "-L", socket])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn pane_size(&self) -> String {
        let size = self.tmux_says(&["display-message", "-p", "#{pane_width}x#{pane_height}"]);
        size.trim_end().to_owned()
    }

    /// The pane's rows as tmux holds them, without the client's status line.
    fn pane(&self) -> String {
        self.tmux_says(&["capture-pane", "-p"])
    }

    fn pane_history(&self) -> String {
        self.tmux_says(&["capture-pane", "-p", "-S", "-", "-E", "-"])
    }

    /// tmux and the chat inside it each act on a change in their own time.
    fn pane_waits(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT_LIMIT;
        while !ready(self) {
            assert!(
                Instant::now() < deadline,
                "expected {what} in a {} pane:\n{}",
                self.pane_size(),
                self.pane_history()
            );
            // Keep the client's output drained while waiting.
            let step = Instant::now() + Duration::from_millis(20);
            if self.read(step) == Err(mpsc::RecvTimeoutError::Disconnected) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    fn pane_shows(&mut self, what: &str, ready: impl Fn(&str) -> bool) {
        self.pane_waits(what, |rig| ready(&rig.pane()));
    }

    /// tmux moves the pane's rows at once and tells the program inside a moment later.
    /// A key sent in between is drawn at the old size, so this returns once the chat's
    /// own terminal has the new one.
    fn resize_pane(&mut self, cols: u16, rows: u16) {
        let (x, y) = (cols.to_string(), rows.to_string());
        self.tmux_says(&["resize-window", "-x", &x, "-y", &y]);
        let size = format!("{cols}x{rows}");
        self.pane_waits(&size, |rig| rig.pane_size() == size);
        let tty = self.tmux_says(&["display-message", "-p", "#{pane_tty}"]);
        let tty = fs::File::open(tty.trim_end()).unwrap();
        let told = format!("{rows} {cols}");
        self.pane_waits(&format!("the chat's terminal at {told}"), |_| {
            let out = Command::new("stty")
                .arg("size")
                .stdin(tty.try_clone().unwrap())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim_end() == told
        });
    }

    fn foreground(&self, text: &str) -> Option<vt100::Color> {
        let screen = self.parser.screen();
        screen
            .rows(0, screen.size().1.get())
            .enumerate()
            .find_map(|(row, line)| {
                let (prefix, _) = line.split_once(text)?;
                let cell = screen.cell(
                    row.try_into().unwrap(),
                    prefix.chars().count().try_into().unwrap(),
                )?;
                Some(cell.fgcolor())
            })
    }

    fn foreground_with_history(&mut self, text: &str) -> Option<vt100::Color> {
        let screen = self.parser.screen();
        let original = screen.scrollback();
        let page = usize::from(screen.size().0.get());
        // vt100 clamps the last page to the start of the scrollback.
        let pages = screen.scrollback_len().div_ceil(page);
        let colour = (0..=pages).find_map(|n| {
            self.parser.screen_mut().set_scrollback(n * page);
            self.foreground(text)
        });
        self.parser.screen_mut().set_scrollback(original);
        colour
    }

    fn assert_mode(&self, mode: &str) {
        let screen = self.screen();
        let mut lines = screen.lines().rev();
        let (_, name) = MODES.iter().find(|(key, _)| *key == mode).unwrap();
        let prefix = format!("{} ", mode_title(name));
        let status = lines.find(|line| line.starts_with(&prefix)).unwrap();
        assert!(
            status.contains("sidekick") || status.contains("Sidekick"),
            "{screen}"
        );
        assert!(lines.next().unwrap().starts_with(READY), "{screen}");
    }

    fn assert_restored(&self, mode: &str) {
        self.assert_mode(mode);
        let screen = self.screen();
        assert!(
            !screen.contains("cannot read this session's landings"),
            "{screen}"
        );
        assert!(
            screen.contains(&format!("permission mode {mode} · restored")),
            "{screen}"
        );
    }

    fn send(&mut self, keys: &str) {
        self.parser
            .callbacks_mut()
            .input
            .write_all(keys.as_bytes())
            .unwrap();
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let mut size = self.master.get_size().unwrap();
        size.cols = cols;
        size.rows = rows;
        let start = self.output.len();
        self.parser
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
        self.master.resize(size).unwrap();
        self.wait_for("viewport resize", |r| {
            // After a timeout there are no more queries. Wait for the chat
            // to clear its live rows, or the picker/question to clear the
            // screen and hide the cursor in its new frame.
            let out = &r.output[start..];
            out.contains("\x1b[6n")
                || out.contains("\x1b[J")
                || out.contains("\x1b[2K")
                || (out.contains("\x1b[2J") && out.contains("\x1b[?25l"))
        });
    }

    fn read(&mut self, deadline: Instant) -> Result<(), mpsc::RecvTimeoutError> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(mpsc::RecvTimeoutError::Timeout)?;
        let buf = self.bytes.recv_timeout(remaining)?;
        self.output.push_str(&String::from_utf8_lossy(&buf));
        self.parser.process(&buf);
        Ok(())
    }

    fn wait_for(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT_LIMIT;
        while self.parser.callbacks().drawing || !ready(self) {
            assert!(
                self.read(deadline).is_ok(),
                "expected {what}:\n{}",
                self.screen()
            );
        }
    }

    /// Observe a negative assertion from a known frame or input event. An early
    /// exit must not count as a quiet window. Finish any frame already in flight.
    fn settle(&mut self, window: Duration) {
        let deadline = Instant::now() + window;
        loop {
            match self.read(deadline) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("terminal closed:\n{}", self.screen())
                }
            }
        }
        self.wait_for("the end of the frame", |_| true);
    }

    fn see(&mut self, text: &str) {
        if text == READY {
            self.wait_for(text, |rig| ready(&rig.screen()));
        } else {
            self.wait_for(text, |rig| rig.screen().contains(text));
        }
    }

    fn ready_with(&mut self, lead: &str) {
        self.wait_for(lead, |r| {
            let screen = r.screen();
            ready(&screen)
                && screen.lines().any(|row| {
                    row.strip_prefix(READY)
                        .is_some_and(|facts| facts.trim_start().starts_with(lead))
                })
        });
    }

    fn assert_command(&self, command: &str, first: &str) {
        let history = self.screen_with_history();
        assert_eq!(history.matches(command).count(), 1, "{history}");
        let rows: Vec<_> = history.lines().map(str::trim_end).collect();
        assert!(
            rows.windows(5)
                .any(|w| !w[0].is_empty() && w[1..] == ["", command, "", first]),
            "{history}"
        );
    }

    /// Read only the new report. Its first group can be in scrollback by
    /// the time the bug report identifiers arrive.
    fn status_report(&mut self) -> String {
        // The slash menu covers earlier rows while the name is typed and gives them back, so an
        // earlier report can be drawn again before the new one.
        const END: &str = "For a bug report";
        let before = self.screen_with_history().matches(END).count();
        self.send("/status\r");
        self.wait_for("the new status report", |r| {
            let history = r.screen_with_history();
            let new = history.rsplit_once(END).map(|(_, end)| end);
            history.matches(END).count() == before + 1
                && new.is_some_and(|end| end.contains("Profile"))
        });
        let history = self.screen_with_history();
        let (_, body) = history
            .rsplit_once("  Models")
            .unwrap_or_else(|| panic!("{history}"));
        let (facts, bug) = body
            .split_once("For a bug report")
            .unwrap_or_else(|| panic!("{body}"));
        let (_, profile) = bug.split_once("Profile").unwrap_or_else(|| panic!("{bug}"));
        let profile = profile.lines().next().unwrap();
        let report = format!("{facts} For a bug report Profile {profile}");
        report.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn check_status(&mut self, expected: &[&str]) {
        let report = self.status_report();
        for part in expected {
            assert!(report.contains(part), "{part} missing in {report}");
        }
    }

    fn assert_no_chat(&self) {
        assert!(!self.parser.callbacks().saw_chat, "{}", self.output);
    }

    /// How often the model screen was drawn, by its whole title. The slash menu says "Choose"
    /// too, and a slow machine draws it while a command is typed.
    fn model_screens(&self) -> usize {
        let mut text = String::new();
        for (i, part) in self.output.split("\x1b[").enumerate() {
            let end = part.find(|c: char| ('@'..='~').contains(&c));
            let shown = if i == 0 {
                0
            } else {
                end.map_or(part.len(), |end| end + 1)
            };
            text.extend(part[shown..].split_whitespace());
        }
        text.matches("Choosemodels").count()
    }

    fn clear_chat(&mut self) {
        let width = usize::from(self.parser.screen().size().1.get());
        let rule = format!("{:─<width$}", "── New chat ");
        let before = self.screen_with_history().matches(&rule).count();
        self.send("/clear\r");
        self.wait_for("the next chat", |rig| {
            ready(&rig.screen()) && rig.screen_with_history().matches(&rule).count() == before + 1
        });
    }

    fn interrupt_and_quit(&mut self) {
        self.send("\x1b");
        self.see(READY);
        self.quit();
    }

    fn quit(&mut self) {
        self.send("\x04");
        self.wait_for_exit(0);
    }

    fn terminate(&self) {
        self.process.signal("-TERM");
    }

    fn stall_reader(&mut self) {
        let tty = fs::File::open(self.master.tty_name().unwrap()).unwrap();
        // Keep the reader from racing the initial readiness check.
        self.process.signal("-STOP");
        self.send("\x1b[999z");
        assert!(fusor_tools::poll_input(&tty, WAIT_LIMIT).unwrap());
        self.process.signal("-CONT");
        // Only the reader can consume the bytes. This sequence produces no
        // event, so once the tty is empty crossterm is waiting for more.
        self.wait_for_input_consumed();
    }

    /// In raw mode a key with no visible effect can still be seen leaving the tty.
    fn wait_for_input_consumed(&self) {
        let tty = fs::File::open(self.master.tty_name().unwrap()).unwrap();
        let deadline = Instant::now() + WAIT_LIMIT;
        while fusor_tools::poll_input(&tty, Duration::ZERO).unwrap() {
            assert!(
                Instant::now() < deadline,
                "input still queued:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_exit(&mut self, code: u32) {
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            match self.read(deadline) {
                Ok(()) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("still running:\n{}", self.screen()),
            }
        }
        assert_eq!(
            self.process.wait_until(deadline).exit_code(),
            code,
            "{}",
            self.screen()
        );
    }
}

impl Process {
    fn wait_until(&mut self, deadline: Instant) -> portable_pty::ExitStatus {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "child still running after terminal closed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn signal(&self, signal: &str) {
        let pid = self.child.process_id().unwrap().to_string();
        assert!(
            Command::new("kill")
                .args([signal, &pid])
                .status()
                .unwrap()
                .success()
        );
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = Command::new("tmux")
                .env_remove("TMUX_TMPDIR")
                .arg("-L")
                .arg(socket)
                .arg("kill-server")
                .output();
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
