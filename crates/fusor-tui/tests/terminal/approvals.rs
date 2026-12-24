//! Approval cards as drawn by a real chat, including the transition between
//! the question, its subviews and the next waiting question.

use super::*;

const COMMAND: &str = "The lead wants to run a command";
const WAITING: &str = "Waiting for your answer";
const PUSH: &str = "git push origin retry-backoff";
const DEPLOY: &str = "./deploy.sh --env staging --region eu-west-1 --wait";

fn bash(id: &str, command: &str) -> Value {
    json!({"type":"tool_use", "id":id, "name":"Bash", "input":{"command":command}})
}

fn push_question(cols: u16, rows: u16) -> Rig {
    let mut rig = Rig::spawn(
        open_size(cols, rows),
        false,
        vec![
            bash("push", &format!("{PUSH} && {DEPLOY}")),
            reply("did not push"),
        ],
        false,
    );
    rig.send("deploy to staging\r");
    rig.see(WAITING);
    rig
}

// Compare visible cells as well as text. A wrap in an answer is allowed
// on the tall card, while the packed card breaks only between answers.
fn check_command(rig: &Rig, short: bool) {
    let screen = rig.parser.screen();
    let rows: Vec<_> = screen.rows(0, screen.size().1.get()).collect();
    let title = format!("▌ {COMMAND}");
    let start = rows
        .iter()
        .rposition(|s| s.trim_end() == title)
        .unwrap_or_else(|| panic!("missing title in {rows:#?}"));
    let card: Vec<_> = rows[start..]
        .iter()
        .map_while(|s| s.strip_prefix('▌'))
        .map(str::trim_end)
        .collect();
    let at = |row: usize, col: u16| screen.cell((start + row) as u16, col).unwrap();
    for i in 0..card.len() {
        assert_eq!(at(i, 0).fgcolor(), vt100::Color::Rgb(255, 154, 60));
    }
    assert!(at(0, 2).bold());
    assert_eq!(at(0, 2).fgcolor(), at(0, 0).fgcolor());
    let push = if short { 1 } else { 2 };
    assert_eq!(card[push], format!("   {PUSH} &&"));
    assert_eq!(card[push + 1], format!("   {DEPLOY}"));
    assert!(at(push, 4).bold() && at(push, 4).underline());
    assert!(at(push, 34).bold() && !at(push, 34).underline());
    assert!(at(push + 1, 4).bold() && !at(push + 1, 4).underline());
    let why = if short { 3 } else { 5 };
    assert!(at(why, 2).dim());
    assert!(at(why, 10).bold() && at(why, 10).underline());
    let wide = screen.size().1.get() == 100;
    let folder = if wide {
        assert_eq!(
            card[why],
            " Why     git push always asks first. It sends your commits to a remote."
        );
        why + 1
    } else {
        assert_eq!(
            card[why],
            " Why     git push always asks first. It sends your commits"
        );
        assert_eq!(card[why + 1], "         to a remote.");
        why + 2
    };
    assert_eq!(card[folder], " Folder  ~/project");
    let y = if short { folder + 1 } else { folder + 2 };
    assert!(at(y, 2).bold());
    assert_eq!(at(y, 2).fgcolor(), ON_DARK);
    if short {
        if wide {
            assert_eq!(
                card[y..],
                [
                    " y yes, once · a yes, and allow this ./deploy.sh all session · n no · Tab no, and why"
                ]
            );
        } else {
            assert_eq!(
                card[y..],
                [
                    " y yes, once",
                    " a yes, and allow this ./deploy.sh all session · n no",
                    " Tab no, and why",
                ]
            );
        }
    } else {
        assert!(rows[start - 1].trim().is_empty());
        assert!(rows[start + card.len()].trim().is_empty());
        for i in [1, 4, folder + 1] {
            assert_eq!(card[i], "");
        }
        assert_eq!(card[y], " y    Yes, run the whole line once");
        let a = if wide {
            assert_eq!(
                card[y + 1],
                " a    Yes, and stop asking about this ./deploy.sh command this session. git push still asks."
            );
            y + 1
        } else {
            assert_eq!(
                card[y + 1],
                " a    Yes, and stop asking about this ./deploy.sh command"
            );
            assert_eq!(card[y + 2], "      this session. git push still asks.");
            y + 2
        };
        assert_eq!(card[a + 1..], [" n    No", " Tab  No, and say why"]);
    }
}

#[test]
fn a_command_card_at_100_and_60_columns_in_tall_and_short_windows() {
    for cols in [100, 60] {
        for rows in [30, 14] {
            let mut rig = push_question(cols, rows);
            check_command(&rig, rows == 14);
            rig.send("n");
            rig.see("did not push");
            rig.quit();
        }
    }
}

#[test]
fn resizing_a_question_reflows_the_card_and_keeps_its_answer() {
    let mut rig = push_question(100, 30);
    check_command(&rig, false);
    rig.resize(60, 14);
    rig.see("▌ y yes, once");
    check_command(&rig, true);
    rig.resize(100, 30);
    rig.see("▌ y    Yes, run the whole line once");
    check_command(&rig, false);
    rig.send("\x1b");
    rig.see("did not push");
    rig.quit();
}

#[test]
fn typing_during_the_card_cursor_query_cannot_grant_permission() {
    let mut rig = Rig::spawn(open_size(100, 30), false, ask(), false);
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.output.clear();
    rig.send("make it\r");
    // The cursor query is inside a synchronized frame. Wait for the
    // query itself, then for its retry, longer than the typing pause.
    let deadline = Instant::now() + WAIT_LIMIT;
    while !rig.output.contains("\x1b[6n") {
        rig.read(deadline).unwrap();
    }
    rig.send("a");
    rig.wait_for_input_consumed();
    while rig.output.matches("\x1b[6n").count() < 2 {
        rig.read(deadline).unwrap();
    }
    answer_first_cursor(&mut rig);
    rig.see("keys active in a moment");
    rig.see(WAITING);
    rig.send("n");
    rig.see("finished the tool");
    rig.see("› a");
    assert!(!rig.project.join("made.txt").exists());
    rig.send("\x15");
    rig.quit();
}

#[test]
fn n_and_escape_each_refuse_without_enter() {
    for key in ["n", "\x1b"] {
        let mut rig = Rig::start(100, false, ask());
        rig.send("make it\r");
        rig.see(WAITING);
        rig.see("▌ n    No");
        rig.send(key);
        rig.see("finished the tool");
        assert!(!rig.project.join("made.txt").exists());
        rig.quit();
    }
}

#[test]
fn tab_then_enter_sends_the_reason_and_tab_then_escape_discards_it() {
    for send in [true, false] {
        let mut rig = Rig::start(100, false, ask());
        rig.send("make it\r");
        rig.see(WAITING);
        rig.send("\t");
        rig.see("▌ Enter sends it · Esc goes back");
        rig.send("use a scratch file");
        rig.see("▌ No, because: use a scratch file");
        let screen = rig.screen();
        for text in ["▌ Why", "▌ Folder", "▌ y    Yes"] {
            assert!(!screen.contains(text), "{screen}");
        }
        if send {
            rig.send("\r");
        } else {
            rig.send("\x1b");
            rig.see("▌ y    Yes, once");
            rig.send("y");
        }
        rig.see("finished the tool");
        rig.see(READY);
        assert_eq!(rig.project.join("made.txt").exists(), !send);
        rig.quit();
        let store = fusor_store::SessionStore::open(&rig.home.path().join(".fusor")).unwrap();
        let id = store.latest_lead().unwrap().unwrap();
        let requests = fusor_agent::rebuild_requests(&store, &id).unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            format!("{:?}", requests[1].messages).contains("use a scratch file"),
            send
        );
    }
}

#[test]
fn a_file_card_keeps_only_the_summary_and_diff_above() {
    let path = "src/retry.rs";
    let script = vec![
        json!({"type":"tool_use", "id":"r", "name":"Read", "input":{"file_path":path}}),
        json!({"type":"tool_use", "id":"e", "name":"Edit", "input":{
            "file_path":path, "old_string":"old", "new_string":"first\nsecond"
        }}),
        reply("edit complete"),
    ];
    let mut rig = Rig::spawn(open_size(100, 30), false, script, false);
    fs::create_dir(rig.project.join("src")).unwrap();
    let file = rig.project.join(path);
    fs::write(&file, "old\n").unwrap();
    rig.send("edit the file\r");
    rig.see(WAITING);
    let screen = rig.trimmed_screen();
    let title = "▌ The lead wants to change src/retry.rs";
    let (above, card) = screen
        .split_once(title)
        .unwrap_or_else(|| panic!("{screen}"));
    assert!(
        above.contains("  src/retry.rs  +2 -1\n  1 -old\n  1 +first\n  2 +second"),
        "{above}"
    );
    assert!(
        card.contains("▌ Why     It edits a file in your folder. The change is above."),
        "{card}"
    );
    assert!(card.contains("▌ y    Yes, make this change"), "{card}");
    assert!(!card.contains("▌ a    "));
    let history = rig.screen_with_history();
    assert_eq!(history.matches(title).count(), 1, "{history}");
    assert!(!history.contains("asks to run Edit"));
    assert!(!history.contains("the change is shown above"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "old\n");
    rig.send("y");
    rig.see("edit complete");
    assert_eq!(fs::read_to_string(&file).unwrap(), "first\nsecond\n");
    rig.quit();
}

const TYPED: &str = "› /changelog v1.4.0";
const SKILL: &str = "▌ The changelog skill wants to run a command";

fn skill_question(cols: u16, rows: u16) -> Rig {
    let home = Rig::home(false, vec![reply("changes listed")]);
    let project = home.path().join("project");
    let dir = project.join(".claude/skills/changelog");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), "List the changes.\n!`cat $0`").unwrap();
    fs::write(project.join("v1.4.0"), "release notes").unwrap();
    let mut rig = Rig::spawn_in(open_size(cols, rows), false, home, &[]);
    rig.send("/changelog v1.4.0\r");
    rig.see(WAITING);
    rig
}

#[test]
fn the_typed_skill_moves_from_the_question_to_chat_when_sent_at_100_and_60_columns() {
    for cols in [100, 60] {
        let mut rig = skill_question(cols, 30);
        rig.assert_command(TYPED, SKILL);
        let screen = rig.parser.screen();
        let y = screen
            .rows(0, cols)
            .position(|s| s.trim_end() == TYPED)
            .unwrap() as u16;
        assert_eq!(screen.cell(y, 0).unwrap().fgcolor(), ON_DARK);
        assert!(screen.cell(y, 0).unwrap().bold());
        assert!(screen.cell(y, 2).unwrap().bold());
        rig.send("y");
        rig.see("changes listed");
        rig.see(READY);
        let history = rig.screen_with_history();
        assert_eq!(history.matches(TYPED).count(), 1, "{history}");
        assert!(!history.contains(SKILL), "{history}");
        rig.quit();
    }
}

#[test]
fn at_14_rows_the_skill_line_gives_way_to_the_card_and_returns_only_as_a_draft_on_refusal() {
    for cols in [100, 60] {
        let mut rig = skill_question(cols, 14);
        let screen = rig.screen();
        for text in [
            SKILL,
            "▌   cat 'v1.4.0'",
            "▌ Why",
            "▌ From",
            "▌ As",
            "▌ Folder",
            "Other values of $0 may still ask.",
            "Tab no, and why",
        ] {
            assert!(screen.contains(text), "{text} missing in {screen}");
        }
        assert!(!rig.screen_with_history().contains(TYPED), "{screen}");
        rig.send("n");
        rig.see("not sent:");
        rig.see(TYPED);
        rig.send("\x15");
        rig.wait_for("the cleared draft", |r| !r.screen().contains(TYPED));
        let history = rig.screen_with_history();
        assert!(!history.contains(TYPED), "{history}");
        rig.quit();
    }
}

#[test]
fn a_queued_message_precedes_the_skill_only_when_both_are_sent() {
    let (mut rig, mut release) = gated_tool_in(open_size(100, 30), |home| {
        let dir = home.path().join("project/.claude/commands");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ship.md"), "Ship it.\n!`echo ready`").unwrap();
    });
    rig.send("first\r/ship\r");
    rig.see("queued: /ship");
    writeln!(release, "tool done").unwrap();
    rig.see(WAITING);
    let history = rig.screen_with_history();
    assert!(!history.contains("› first"), "{history}");
    rig.assert_command("› /ship", "▌ The ship command wants to run a command");
    rig.send("y");
    rig.see("finished the tool");
    rig.see(READY);
    rig.assert_command("› first", "› /ship");
    let history = rig.screen_with_history();
    assert_eq!(history.matches("› /ship").count(), 1, "{history}");
    rig.quit();
}

#[test]
fn the_project_skill_card_names_its_source_and_warns_other_values_may_still_ask() {
    let home = Rig::home(false, vec![reply("first list"), reply("second list")]);
    let project = home.path().join("project");
    let dir = project.join(".claude/skills/changelog");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), "List the changes.\n!`cat $0`").unwrap();
    fs::write(project.join("one"), "before").unwrap();
    fs::write(project.join("two"), "after").unwrap();
    let mut rig = Rig::spawn_in(open_size(100, 30), false, home, &[]);
    rig.send("/changelog one\r");
    rig.see(WAITING);
    let screen = rig.screen();
    for text in [
        "▌ The changelog skill wants to run a command",
        "▌   cat 'one'",
        "▌ Why     This command comes from this project, and it is new or changed. Its output becomes part of",
        "▌         the skill.",
        "▌ From    .claude/skills/changelog/SKILL.md",
        "▌ As      cat $0",
        "▌ y    Yes, and don't ask again until that file changes. Other values of $0 may still ask.",
    ] {
        assert!(screen.contains(text), "{text:?} in {screen}");
    }
    assert!(!screen.contains("▌ a    "));
    rig.send("y");
    rig.see("first list");
    rig.see(READY);
    rig.send("/changelog two\r");
    rig.see("second list");
    rig.see(READY);
    rig.quit();
}

#[test]
fn the_lead_asks_again_after_once_and_stops_after_a() {
    let mut rig = Rig::start(
        100,
        false,
        vec![
            bash("one", "touch marker"),
            reply("first done"),
            bash("two", "touch marker"),
            reply("second done"),
            bash("three", "touch marker"),
            reply("third done"),
        ],
    );
    let path = rig.project.join("marker");
    for (prompt, key, done) in [
        ("first", "y", "first done"),
        ("second", "a", "second done"),
        ("third", "", "third done"),
    ] {
        rig.send(&format!("{prompt}\r"));
        if !key.is_empty() {
            rig.see(WAITING);
            rig.see("▌ a    Yes, and stop asking about this command this session");
            rig.send(key);
        }
        rig.see(done);
        rig.see(READY);
        fs::remove_file(&path).unwrap();
    }
    rig.quit();
}

#[test]
fn a_sidekick_can_choose_a_scope_with_two_questions_waiting() {
    // Separate scripts so either request can reach the queue first.
    let lead = vec![
        json!({"type":"tool_use", "id":"p", "name":"Plan", "input":{"action":"add","text":"check"}}),
        json!({"type":"tool_use", "id":"d", "name":"Delegate", "input":{
            "action":"start", "step":"s1", "private":true, "brief":{
                "kind":"query", "goal":"check make", "files":[], "constraints":[],
                "acceptance":[], "may_edit_tests":false, "capabilities":{},
                "budget":{"usd_cents":100, "wall_clock_s":600}
            }
        }}),
        bash("lead", "touch lead-marker"),
        reply("lead finished"),
        reply("task delivered"),
    ];
    let home = Rig::home(false, lead);
    trust::commit(&home);
    let side = vec![
        bash("one", "make --version"),
        bash("two", "make --version"),
        json!({"type":"tool_use", "id":"report", "name":"Report", "input":{
            "claimed_status":"done", "findings":[], "open_questions":[], "notes":"checked"
        }}),
    ];
    let script = home.path().join("side.json");
    fs::write(&script, serde_json::to_vec(&(false, side)).unwrap()).unwrap();
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"off","sidekick":{"model":"openai:gpt-6-luna"}}"#,
    )
    .unwrap();
    Rig::seed(&home);
    let mut cmd = CommandBuilder::new(fusor());
    cmd.arg("--trust");
    let mut rig = Rig::start_command(
        open_size(100, 30),
        None,
        home.clone(),
        home.path().join("project"),
        cmd,
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", script.to_str().unwrap()),
        ],
        READY,
    );
    rig.send("check the environment\r");
    rig.see("1 of 2");
    rig.see(WAITING);
    let screen = rig.parser.screen();
    let row = screen
        .rows(0, 100)
        .position(|s| s.ends_with("1 of 2"))
        .unwrap() as u16;
    assert!(screen.cell(row, 94).unwrap().dim());
    let side_title = "The sidekick on t1 wants to run a command";
    let side_first = rig.screen().contains(side_title);
    for side in [side_first, !side_first] {
        let title = if side { side_title } else { COMMAND };
        rig.see(title);
        rig.see(WAITING);
        if side != side_first {
            // It is the last question. There is no counter on its title.
            let expected = format!("▌ {title}");
            let screen = rig.screen();
            assert!(screen.lines().any(|l| l.trim_end() == expected), "{screen}");
        }
        if side {
            rig.see("▌   make --version");
            rig.see("▌ Task    t1 · GPT-6 Luna · check make");
            rig.see("▌ Folder  Fusor's private copy for t1");
            rig.see("▌ a    Yes, and stop asking about this command. You choose where.");
            rig.send("a");
            rig.see("▌ Stop asking about this command");
            rig.see("▌ ❯ in t1 only");
            rig.see("▌ Tab switches · Enter says yes · Esc goes back");
            rig.send("\t");
            rig.see("▌ ❯ everywhere in this session");
            rig.send("\r");
        } else {
            rig.see("▌   touch lead-marker");
            rig.send("n");
        }
    }
    // The sidekick must reach Report without a third question for make.
    rig.see("✓ t1  check make");
    rig.see("delivered");
    rig.see("Sidekick GPT-6 Luna");
    assert!(
        rig.screen()
            .lines()
            .any(|r| r.starts_with("✓ t1  check make") && r.contains("delivered")),
        "{}",
        rig.screen()
    );
    rig.see(READY);
    assert!(!rig.project.join("lead-marker").exists());
    rig.quit();
}
