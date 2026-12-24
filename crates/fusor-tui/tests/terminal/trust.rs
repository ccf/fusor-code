use super::*;

#[test]
fn an_interrupt_before_the_chat_restores_the_terminal_and_exits_130() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_HOLD_BEFORE_CHAT_MS", "30000"),
        ],
        "[rig before chat]",
    );

    // Simulate a hidden prompt without leaving cooked mode. The tty still turns
    // byte 3 into SIGINT, and only the saved settings can restore echo.
    let original = rig.master.get_termios().unwrap();
    let tty = fs::File::open(rig.master.tty_name().unwrap()).unwrap();
    assert!(
        Command::new("stty")
            .arg("-echo")
            .stdin(tty)
            .status()
            .unwrap()
            .success()
    );
    assert_ne!(
        rig.master.get_termios().unwrap().local_flags,
        original.local_flags
    );
    rig.send("\x03");
    rig.wait_for_exit(130);
    assert_eq!(rig.master.get_termios().unwrap(), original);
}

// After a chat ends its own handler still has the signals: the first one only cancels,
// so the work after the chat (the summary, the plan's end) runs and the chat's exit
// code stands. The listener for the time before a chat must not be armed there.
#[test]
fn one_interrupt_after_the_last_chat_ends_leaves_its_exit_alone() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &CHAT,
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_HOLD_AFTER_CHAT_MS", "1500"),
        ],
        READY,
    );
    rig.send("\x04");
    rig.see("[rig after chat]");
    // The terminal is cooked again, so byte 3 is SIGINT.
    rig.send("\x03");
    rig.wait_for_exit(0);
}

#[test]
fn an_interrupt_before_the_next_chat_exits_130() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &CHAT,
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_HOLD_BEFORE_CHAT_MS", "2000"),
        ],
        READY,
    );
    rig.send("/clear\r");
    rig.wait_for("the second launch", |rig| {
        rig.output.matches("[rig before chat]").count() == 2
    });
    rig.send("\x03");
    rig.wait_for_exit(130);
}

// A picker that is cancelled after `/resume` ends the program. No launch follows, so the
// listener that was armed for one must not turn a signal during the exit into 130.
#[test]
fn one_interrupt_after_the_resume_picker_is_cancelled_leaves_the_exit_alone() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home,
        &project,
        &CHAT,
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_HOLD_AT_EXIT_MS", "1500"),
        ],
        READY,
    );
    rig.send("/resume\r");
    rig.wait_for(
        "the picker, or the exit when it has nothing to offer",
        |rig| rig.screen().contains("Resume a session") || rig.output.contains("[rig at exit]"),
    );
    if !rig.output.contains("[rig at exit]") {
        rig.send("\x1b");
        rig.wait_for("the exit", |rig| rig.output.contains("[rig at exit]"));
    }
    rig.send("\x03");
    rig.wait_for_exit(0);
}

const QUESTION: &str = "Do you trust the files in this folder?";
const YES: &str = "❯ 1. Yes, trust this folder (remembered)";
const FOOTER: &str = "Enter chooses the marked row. ↑ ↓ or 1 to 4 move.";

fn question(pause: &str, burst: &str) -> Rig {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", pause),
            ("FUSOR_RIG_ASK_BURST_MS", burst),
        ],
        FOOTER,
    );
    rig.see(QUESTION);
    rig.see(YES);
    rig
}

fn opened_chat() -> Rig {
    let mut rig = question("0", "50");
    rig.send("2");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\r");
    rig.see(READY);
    let line = format!("Trusted {} for this session.", rig.project.display());
    assert!(rig.output.contains(&line), "{}", rig.output);
    rig
}

fn assert_quit(rig: &mut Rig) {
    rig.wait_for_exit(3);
    let root = rig.project.canonicalize().unwrap();
    let line = format!("Not started: {} is not trusted.", root.display());
    assert!(rig.output.contains(&line), "{}", rig.output);
    assert!(!rig.output.contains("Trusted"));
    assert!(!rig.home.path().join(".fusor/sessions").exists());
    assert!(!rig.parser.screen().hide_cursor());
    let flags = rig.master.get_termios().unwrap().local_flags;
    assert!(flags.iter_names().any(|(name, _)| name == "ECHO"));
}

#[test]
fn a_bare_fusor_in_a_fresh_repository_asks_then_opens_the_chat_on_a_real_terminal() {
    let mut rig = opened_chat();
    rig.send("/status\r");
    rig.see("trust: this session");
    rig.quit();
}

// Watch for an unexpected redraw beyond the reader's 50 ms key hold. Ctrl+C
// works even during a pause or a burst.
fn still_on_first_row(mut rig: Rig) {
    rig.wait_for_input_consumed();
    let deadline = Instant::now() + Duration::from_millis(250);
    while rig.read(deadline).is_ok() {
        assert!(!rig.screen().contains("❯ 2."), "{}", rig.screen());
    }
    assert!(rig.screen().contains(YES), "{}", rig.screen());
    rig.send("\x03");
    assert_quit(&mut rig);
}

#[test]
fn keys_typed_before_the_question_answer_nothing() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let mut cmd = CommandBuilder::new("sh");
    cmd.args(["-c", r#"echo '[rig shell]'; read -r line; exec "$0""#]);
    cmd.arg(fusor());
    let mut rig = Rig::start_command(
        open(100),
        None,
        home,
        project,
        cmd,
        &[KEY, ACTIVE],
        "[rig shell]",
    );
    // A single write releases the shell's line read and queues Down for Fusor.
    rig.send("\r\x1b[B");
    rig.see(FOOTER);
    still_on_first_row(rig);
}

#[test]
fn a_key_in_the_first_second_answers_nothing() {
    let mut rig = question("30000", "50");
    rig.see("keys active in a moment");
    rig.send("\r");
    still_on_first_row(rig);
}

#[test]
fn a_burst_of_keys_answers_nothing() {
    let mut rig = question("0", "30000");
    rig.send("2\r");
    still_on_first_row(rig);
}

#[test]
fn escape_in_the_same_burst_cancels_enter_at_the_trust_question() {
    let mut rig = question("0", "100");
    // The terminal answered the cursor query but not OSC 11. Holding
    // Escape for a possible reply would let Enter accept the folder.
    assert_eq!(rig.output.matches(BACKGROUND_QUERY).count(), 1);
    rig.send("\r\x1b");
    still_on_first_row(rig);
}

#[test]
fn a_paste_answers_nothing() {
    let mut rig = question("0", "50");
    rig.send("\x1b[200~1\r\x1b[201~");
    still_on_first_row(rig);
}

#[test]
fn quit_exits_3_and_calls_no_model() {
    let mut rig = question("0", "50");
    rig.send("4");
    rig.see("❯ 4. Quit");
    rig.send("\r");
    assert_quit(&mut rig);
}

#[test]
fn session_trust_writes_no_trust_file() {
    let mut rig = opened_chat();
    rig.send("/exit\r");
    rig.wait_for_exit(0);
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
}

#[test]
fn clear_does_not_ask_again() {
    let mut rig = opened_chat();
    rig.clear_chat();
    // The reader draws the question a cell at a time, so its words reach the terminal
    // apart. Each drawing has two Yes rows.
    assert_eq!(rig.output.matches("Yes,").count(), 2);
    assert!(!rig.screen().contains(QUESTION), "{}", rig.screen());
    rig.quit();
}

// Every rule with a wildcard is drawn, however many, and so is every path rule, since a
// path can name a directory. Thirty and one make the question taller than 24 rows: it asks for a taller window, cuts nothing and takes no answer; in a
// window tall enough it is whole and can be answered.
#[test]
fn thirty_wildcard_rules_are_all_drawn_once_the_window_is_tall_enough() {
    let home = Rig::home(false, vec![]);
    Rig::seed(&home);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    let mut rules: Vec<String> = (0..30).map(|i| format!("Bash(tool{i:02} *)")).collect();
    rules.insert(0, "Edit(src)".into());
    fs::write(
        project.join(".claude/settings.json"),
        json!({"permissions":{"allow":rules}}).to_string(),
    )
    .unwrap();
    let mut rig = Rig::start_command(
        open_size(80, 24),
        None,
        home,
        project,
        CommandBuilder::new(fusor()),
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        "Make the window taller to answer.",
    );
    assert!(!rig.screen().contains("1. Yes"), "{}", rig.screen());
    // Neither Enter nor a row's number answers a question that is not all on screen.
    rig.send("\r");
    rig.send("1\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("Trusted"), "{}", rig.output);
    assert!(!rig.home.path().join(".fusor/sessions").exists());
    rig.resize(80, 60);
    rig.wait_for("the whole question at 80x60", |r| {
        let screen = r.screen();
        screen.contains(QUESTION)
            && screen.contains(NO_MARK)
            && screen.contains("allow rule        Edit(src) ")
            && (0..30).all(|i| screen.contains(&format!("Bash(tool{i:02} *)")))
    });
    assert!(
        !rig.screen().contains(" more exact command"),
        "{}",
        rig.screen()
    );
    assert!(!rig.screen().contains('❯'), "{}", rig.screen());
    rig.wait_for("active keys", |r| {
        !r.screen().contains("keys active in a moment")
    });
    rig.send("1");
    rig.see(YES);
    rig.send("\r");
    rig.see(READY);
    rig.quit();
}

#[test]
fn a_folder_with_an_allow_rule_is_asked_and_enter_alone_does_nothing() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
    )
    .unwrap();
    let mut rig = rule_question(home, &project);
    enter_alone_does_nothing(&mut rig);
    rig.send("1");
    rig.see(YES);
    rig.send("\r");
    rig.see(READY);
    rig.quit();
}

pub(super) const NO_MARK: &str = "No row is marked. Press ↑ ↓ or 1 to 4, then Enter.";
const SKIPPED: &str = "Fusor skips it, and will not apply a rule from it if it can be read later.";

/// The question with no row marked, and keys that count at once.
fn unmarked_question(home: Arc<TempDir>, project: &Path) -> Rig {
    Rig::bare(
        home,
        project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        NO_MARK,
    )
}

fn rule_question(home: Arc<TempDir>, project: &Path) -> Rig {
    let mut rig = unmarked_question(home, project);
    rig.see("allow rule        Bash(touch *)                .claude/settings.json");
    rig
}

/// Enter with no row marked answers nothing: the question stays and no session is made.
pub(super) fn enter_alone_does_nothing(rig: &mut Rig) {
    assert!(!rig.screen().contains('❯'), "{}", rig.screen());
    rig.send("\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(300));
    assert!(rig.screen().contains(NO_MARK), "{}", rig.screen());
    assert!(!rig.screen().contains('❯'), "{}", rig.screen());
    assert!(!rig.home.path().join(".fusor/sessions").exists());
}

// Ruling M2, the review's case. A folder orders its own file: seven harmless rules
// first, then a broad Bash rule, a bare `Write` and a mode. One Yes accepts them all. The
// mode and the two broad rules are always on screen, outside the five rows of exact
// commands, and the exact commands past five are counted with their file.
#[test]
fn five_harmless_rules_do_not_hide_a_mode_or_a_broad_rule_on_a_real_terminal() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(git status)","Bash(git diff)","Bash(ls)","Bash(pwd)",
            "Bash(date)","Bash(whoami)","Bash(uname)","Bash(touch *)","Write"],
            "defaultMode":"acceptEdits"}}"#,
    )
    .unwrap();
    let mut rig = unmarked_question(home, &project);
    let screen = rig.trimmed_screen();
    let rows: Vec<_> = screen
        .lines()
        .skip_while(|l| !l.starts_with("This folder's settings would let Fusor act"))
        .skip(1)
        .take(9)
        .collect();
    assert_eq!(
        rows,
        [
            "  permission mode   acceptEdits                  .claude/settings.json",
            "  allow rule        Write                        .claude/settings.json",
            "  allow rule        Bash(touch *)                .claude/settings.json",
            "  allow rule        Bash(git status)             .claude/settings.json",
            "  allow rule        Bash(git diff)               .claude/settings.json",
            "  allow rule        Bash(ls)                     .claude/settings.json",
            "  allow rule        Bash(pwd)                    .claude/settings.json",
            "  allow rule        Bash(date)                   .claude/settings.json",
            "  and 2 more exact commands, in .claude/settings.json. Read it first.",
        ],
        "{screen}"
    );
    enter_alone_does_nothing(&mut rig);
    rig.send("\x03");
    assert_quit(&mut rig);
}

const GAINED: &str = "fusor: this folder's settings gained a rule you have not accepted. Run fusor again to review it.";

#[test]
fn clear_after_the_folder_gained_a_rule_says_to_run_fusor_again() {
    let mut rig = opened_chat();
    fs::create_dir(rig.project.join(".claude")).unwrap();
    fs::write(
        rig.project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash"]}}"#,
    )
    .unwrap();
    rig.send("/clear\r");
    rig.wait_for_exit(2);
    assert_eq!(rig.output.matches(GAINED).count(), 1, "{}", rig.output);
    assert_eq!(rig.output.matches("Yes,").count(), 2);
}

// Ruling M1. The local settings file is under the guard, so the model gains nothing by
// writing it. The person approves the write; the next command still asks; and `/clear`,
// which loads the folder's settings again, stops with the guard's line and runs nothing.
#[test]
fn a_local_settings_file_the_model_wrote_approves_nothing_after_clear() {
    let allow_all = r#"{"permissions":{"allow":["Bash(*)"]}}"#;
    let home = Rig::home(
        false,
        vec![
            json!({"type":"tool_use", "id":"w1", "name":"Write", "input":{
                "file_path":".claude/settings.local.json", "content":allow_all}}),
            reply("wrote the file"),
            json!({"type":"tool_use", "id":"b1", "name":"Bash", "input":{"command":"touch made.txt"}}),
            reply("finished the tool"),
        ],
    );
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        FOOTER,
    );
    rig.send("\r");
    rig.see(READY);
    rig.send("write it\r");
    rig.see("Waiting for your answer");
    rig.see("The lead wants to create .claude/settings.local.json");
    rig.see("▌ Why     It changes a protected path.");
    rig.send("y");
    rig.see("wrote the file");
    let local = project.join(".claude/settings.local.json");
    assert_eq!(fs::read_to_string(&local).unwrap(), allow_all);
    // In the same session the rule is not in force.
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    rig.see("The lead wants to run a command");
    rig.see("touch made.txt");
    rig.see("▌ n    No");
    rig.send("n");
    rig.see("finished the tool");
    assert!(!project.join("made.txt").exists());
    // And a new session in this process does not take it either.
    rig.send("/clear\r");
    rig.wait_for_exit(2);
    assert_eq!(rig.output.matches(GAINED).count(), 1, "{}", rig.output);
    // The trust question came up once, before the approvals and not after them.
    for answer in [
        "Yes, trust this folder (remembered)",
        "Yes, for this session only",
    ] {
        assert_eq!(rig.output.matches(answer).count(), 1, "{}", rig.output);
    }
    assert!(!project.join("made.txt").exists());
}

#[test]
fn a_rule_added_while_the_question_is_up_stops_the_launch() {
    use std::os::unix::fs::PermissionsExt;
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let git = home.path().join("git");
    fs::write(&git, "#!/bin/sh\n: > git-ran\nexit 128\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", home.path().display());
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("PATH", &path),
        ],
        FOOTER,
    );
    assert!(!project.join("git-ran").exists());
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
    )
    .unwrap();
    rig.send("\r");
    rig.wait_for_exit(2);
    // No git command decides what is accepted, before the answer or after it.
    assert!(!project.join("git-ran").exists());
    assert_eq!(rig.output.matches(GAINED).count(), 1, "{}", rig.output);
    assert!(!rig.home.path().join(".fusor/sessions").exists());
}

#[test]
fn resizing_the_trust_question_wraps_then_restores_the_whole_list() {
    let mut rig = question("1000", "50");
    let whole = |r: &Rig, footer: &str| {
        let screen = r.trimmed_screen();
        let no = if footer.contains('\n') {
            "No, start without this folder's\n     files"
        } else {
            "No, start without this folder's files"
        };
        screen.contains(QUESTION)
            && screen.contains(&format!(
                "{YES}\n  2. Yes, for this session only\n  3. {no}\n  4. Quit\n\n{footer}"
            ))
    };
    rig.wait_for("wide question", |r| whole(r, FOOTER));
    rig.resize(40, 24);
    rig.wait_for("wrapped footer", |r| {
        whole(r, "Enter chooses the marked row. ↑ ↓ or 1\nto 4 move.")
    });
    rig.resize(100, 24);
    rig.wait_for("wide again", |r| whole(r, FOOTER));
    // Restart the real quiet second and let the footer tell us when to answer.
    rig.send("\x1b[200~x\x1b[201~");
    rig.see("keys active in a moment");
    rig.wait_for("active keys", |r| whole(r, FOOTER));
    rig.send("\x1b[B");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\x1b[B");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\x1b[B");
    rig.see("❯ 4. Quit");
    rig.send("\r");
    assert_quit(&mut rig);
}

/// The folder's path as the question draws it in a window `cols` wide: two spaces, then
/// the path, broken where the room ends and indented the same on every line it takes. A
/// temporary directory can be long, and its path has no space to break at.
fn path_lines(path: &Path, cols: u16) -> String {
    let path: Vec<char> = path.display().to_string().chars().collect();
    assert!(!path.contains(&' '), "the rig's path wraps at a space");
    let lines: Vec<String> = path
        .chunks(usize::from(cols) - 2)
        .map(|line| format!("  {}", line.iter().collect::<String>()))
        .collect();
    lines.join("\n")
}

/// The whole question, intro included, once each, in the rig's window.
fn whole_question(r: &Rig) -> bool {
    let screen = r.trimmed_screen();
    let (_, cols) = r.parser.screen().size();
    let path = format!("\n\n{}\n\n", path_lines(&r.project, cols.get()));
    let once = |text: &str| screen.matches(text).count() == 1;
    once(QUESTION)
        && once(&path)
        && once("command and set no permission mode today.")
        && once("1. Yes, trust this folder (remembered)")
        && once("2. Yes, for this session only")
        && once("3. No, start without this folder's files")
        && once("4. Quit")
        && once("Enter chooses the marked row.")
}

#[test]
fn narrowing_the_window_keeps_the_question_and_the_path_on_screen() {
    // No burst window: a key straight after the resize event still counts.
    let mut rig = question("0", "0");
    rig.wait_for("the question at 100 columns", whole_question);
    rig.resize(80, 24);
    // The mark moves only in a draw made after the resize was acted on.
    rig.send("\x1b[B");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\x1b[B");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\x1b[B");
    rig.see("❯ 4. Quit");
    assert!(whole_question(&rig), "{}", rig.screen());
    rig.send("\r");
    assert_quit(&mut rig);
}

#[test]
fn enter_during_a_slow_cursor_query_cannot_answer_the_trust_question() {
    for answer_retry in [true, false] {
        // Test the quiet second independently of the burst guard. The
        // original pause must be over before the question disappears.
        let mut rig = question("1000", "0");
        let active = |r: &Rig| whole_question(r) && !r.screen().contains("keys active in a moment");
        rig.wait_for("the original question ready for Enter", active);
        rig.parser.callbacks_mut().answer_cursor = false;
        rig.output.clear();
        rig.resize(80, 24);
        rig.wait_for("the cursor query retry", |r| {
            r.output.matches("\x1b[6n").count() == 2
        });
        // Both layouts fit. Enter arrives while the screen is blank, ahead
        // of the cursor reply if there is one.
        rig.send(if answer_retry { "\r\x1b[1;1R" } else { "\r" });
        rig.see("keys active in a moment");
        rig.wait_for("the question after another quiet second", active);
        rig.send("4");
        rig.see("❯ 4. Quit");
        rig.send("\r");
        assert_quit(&mut rig);
    }
}

#[test]
fn the_trust_question_resizes_without_cursor_replies() {
    let mut rig = question("0", "0");
    rig.parser.callbacks_mut().answer_cursor = false;
    rig.output.clear();
    rig.resize(80, 24);
    rig.wait_for("the redrawn question", |r| {
        r.output.contains("Enter") && whole_question(r)
    });
    // A report arriving after fallback must neither cancel nor mark a row.
    rig.send(&format!("{SPLIT_REPORT}\x1b[B"));
    rig.see("❯ 2. Yes, for this session only");
    rig.send("4");
    rig.see("❯ 4. Quit");
    rig.send("\r");
    assert_quit(&mut rig);
}

#[test]
fn narrowing_then_widening_the_window_leaves_one_copy_of_the_question() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::start_command(
        open_size(80, 24),
        None,
        home,
        project,
        CommandBuilder::new(fusor()),
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        FOOTER,
    );
    rig.wait_for("the question at 80 columns", whole_question);
    rig.resize(70, 24);
    rig.wait_for("the question at 70 columns", |r| {
        // The paragraph's lines are longer than 70 columns, so they wrap.
        r.trimmed_screen().contains(
            "Fusor will load this folder's instruction files, including ones added\nor\nchanged later,",
        ) && r.trimmed_screen().matches(QUESTION).count() == 1
    });
    rig.resize(80, 24);
    rig.wait_for("the paragraph unwrapped", |r| {
        !r.trimmed_screen().contains("added\nor")
    });
    rig.send("\x1b[B");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\x1b[B");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\x1b[B");
    rig.see("❯ 4. Quit");
    assert!(whole_question(&rig), "{}", rig.screen());
    rig.send("\r");
    assert_quit(&mut rig);
}

#[test]
fn a_question_started_in_a_tiny_window_is_answered_only_once_it_is_whole() {
    let home = Rig::home(false, vec![]);
    // The chat follows the answer here, and this test is not about choosing defaults.
    Rig::seed(&home);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::start_command(
        open_size(30, 5),
        None,
        home,
        project,
        CommandBuilder::new(fusor()),
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        "wider",
    );
    // The floor's own words wrap in a window narrower than they are.
    rig.wait_for("the wrapped floor", |r| {
        r.trimmed_screen()
            .contains("Make the window wider to\nanswer.")
    });
    assert!(!rig.screen().contains("1. Yes"), "{}", rig.screen());
    // Let the first draw's quiet second pass. Even then Enter must do nothing.
    rig.settle(Duration::from_millis(1200));
    rig.send("\r");
    rig.wait_for_input_consumed();
    rig.settle(Duration::from_millis(300));
    assert!(!rig.output.contains("Trusted"), "{}", rig.output);
    rig.resize(80, 24);
    rig.wait_for("the whole question at 80x24", whole_question);
    // The rows are new to the person: their own quiet second runs first.
    rig.see("keys active in a moment");
    rig.wait_for("active keys", |r| {
        whole_question(r) && !r.screen().contains("keys active in a moment")
    });
    rig.send("2");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\r");
    rig.see(READY);
    let line = format!("Trusted {} for this session.", rig.project.display());
    assert!(rig.output.contains(&line), "{}", rig.output);
    rig.quit();
    assert!(!rig.parser.screen().hide_cursor());
    let flags = rig.master.get_termios().unwrap().local_flags;
    assert!(flags.iter_names().any(|(name, _)| name == "ECHO"));
}

// A folder's name is the folder's own text. Nothing a launch prints on the way to the
// chat, the banner included, may carry its controls or its marks that draw nothing.
#[test]
fn a_hostile_folder_name_reaches_the_terminal_only_as_question_marks() {
    let home = Rig::home(false, vec![]);
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"static"}"#,
    )
    .unwrap();
    // 360 characters over two directories: one name cannot be that long.
    let name = format!(
        "a\x1b[31mRED\r\nb\u{9b}c\u{202e}d\u{200b}e{}",
        "x".repeat(162)
    );
    assert_eq!(name.chars().count(), 180);
    let project = home.path().canonicalize().unwrap().join(&name).join(&name);
    fs::create_dir_all(&project).unwrap();
    assert!(
        Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home.path())
            .args(["init", "--quiet"])
            .arg(&project)
            .status()
            .unwrap()
            .success()
    );
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ],
        FOOTER,
    );
    let shown = "a?[31mRED??b?c?d?e";
    // The path takes several lines, each indented like the first, wherever it breaks.
    let flat = rig.trimmed_screen().replace("\n  ", "");
    assert_eq!(flat.matches(shown).count(), 2, "{}", rig.screen());
    rig.send("2");
    rig.see("❯ 2. Yes, for this session only");
    rig.send("\r");
    rig.see(READY);
    rig.send("/status\r");
    rig.see("trust: this session");
    assert!(rig.output.contains("Trusted "), "{}", rig.output);
    for hostile in ["\u{9b}", "\u{202e}", "\u{200b}", "\x1b[31mRED", "RED\r\nb"] {
        assert!(!rig.output.contains(hostile), "{hostile:?} in the output");
    }
    rig.quit();
}

/// Give the rig's project enough history for delegated edits and private queries.
pub(super) fn commit(home: &TempDir) {
    let made = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home.path())
        .arg("-C")
        .arg(home.path().join("project"))
        .args([
            "-c",
            "user.name=rig",
            "-c",
            "user.email=rig@example.invalid",
        ])
        .args(["commit", "--quiet", "--allow-empty", "-m", "first"])
        .status();
    assert!(made.unwrap().success());
}

fn mkfifo(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

// A pipe as a settings file would hold the supervisor's read of it for ever. The launch
// reaches the chat with the lead alone, and says why.
#[test]
fn a_pipe_as_a_folder_settings_file_opens_the_chat_with_the_lead_alone() {
    let home = Rig::home(false, vec![]);
    commit(&home);
    let project = home.path().join("project").canonicalize().unwrap();
    mkfifo(&project.join(".claude/settings.json"));
    let mut rig = Rig::bare(
        home,
        &project,
        &["--trust"],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        READY,
    );
    let note = "fusor: .claude/settings.json in this folder is not a regular file, so the lead \
                works alone (no sidekick).";
    assert!(
        rig.output.replace("\r\n", " ").contains(note),
        "{}",
        rig.output
    );
    rig.send("/status\r");
    rig.see("delegation: off (.claude/settings.json is not a regular file)");
    rig.quit();
}

fn refusal(project: &Path) -> String {
    format!(
        "fusor: {root} is not trusted, so Fusor will not load its config or run in it. Run \
         `fusor trust {root}` to trust it, pass --trust to trust it for this run only, or pass \
             --no-trust to start without its files.",
        root = project.display()
    )
}

fn never_asked(rig: &Rig) {
    assert!(!rig.screen().contains(QUESTION), "{}", rig.screen());
    assert!(!rig.output.contains("Yes,"), "{}", rig.output);
    assert!(!rig.home.path().join(".fusor/sessions").exists());
}

#[test]
fn a_pipe_as_a_folder_settings_file_is_named_in_the_question() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    mkfifo(&project.join(".claude/settings.json"));
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ],
        NO_MARK,
    );
    rig.see("fusor: .claude/settings.json in this folder could not be read (not a regular file).");
    assert!(
        rig.trimmed_screen().replace('\n', " ").contains(SKIPPED),
        "{}",
        rig.screen()
    );
    // Finding m2: its settings were not seen, so Enter alone does not trust the folder.
    enter_alone_does_nothing(&mut rig);
    rig.send("\x03");
    assert_quit(&mut rig);
}

// A flag that is wrong whatever the folder holds is said before anything is asked.
#[test]
fn a_usage_error_exits_2_before_the_trust_question() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &["--permission-mode", "bogus"],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        "unknown permission mode",
    );
    rig.wait_for_exit(2);
    never_asked(&rig);
    assert_eq!(
        rig.output.lines().collect::<Vec<_>>(),
        [
            "fusor: unknown permission mode \"bogus\": use default, acceptEdits, plan, dontAsk or \
             bypassPermissions"
        ]
    );
}

// TERM unset, empty or `dumb`: the question cannot be drawn, so it is never asked.
#[test]
fn a_dumb_terminal_is_never_asked_and_exits_3() {
    for term in ["TERM=dumb", "TERM=", "unset TERM"] {
        let home = Rig::home(false, vec![]);
        let project = home.path().join("project").canonicalize().unwrap();
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", &format!("{term}; export TERM; exec \"$0\"")]);
        cmd.arg(fusor());
        let mut rig = Rig::start_command(
            open(100),
            None,
            home,
            project.clone(),
            cmd,
            &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
            "is not trusted",
        );
        rig.wait_for_exit(3);
        never_asked(&rig);
        assert_eq!(
            rig.output.lines().collect::<Vec<_>>(),
            [refusal(&project)],
            "{term}"
        );
    }
}

// One file was not read and another approves a command. Both appear in the question.
#[test]
fn an_unread_settings_file_and_a_rule_in_another_are_both_said() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(project.join(".claude/settings.local.json"), "[]").unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
    )
    .unwrap();
    let mut rig = rule_question(home, &project);
    rig.see(
        "fusor: .claude/settings.local.json in this folder could not be read (not a JSON object).",
    );
    assert!(
        rig.trimmed_screen().replace('\n', " ").contains(SKIPPED),
        "{}",
        rig.screen()
    );
    rig.send("\x03");
    assert_quit(&mut rig);
}

// The chat's first screen clears what the launch printed, so a mode the folder set is
// among the chat's first notes.
#[test]
fn a_mode_from_the_folder_is_on_the_chats_first_screen() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"defaultMode":"acceptEdits"},"model":"claude-sonnet-5-5"}"#,
    )
    .unwrap();
    // This new checkout contributes only permission settings from Claude Code.
    let mut rig = Rig::bare_fresh(
        home,
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ],
        "Enter save · s just once · Esc start",
    );
    rig.send("\x1b");
    rig.see(READY);
    let screen = rig.trimmed_screen();
    let line = "permission mode acceptEdits comes from .claude/settings.json in this folder.";
    assert_eq!(screen.matches(line).count(), 1, "{screen}");
    rig.assert_launch_row("Lead Opus 5.5 built-in default Anthropic API key");
    assert!(!screen.contains("Sonnet"), "{screen}");
    rig.assert_mode("acceptEdits");
    rig.quit();
}

// Main said this before it looked at trust. It still comes before the question.
#[test]
fn a_resume_with_an_unknown_provider_exits_2_before_the_trust_question() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &["--resume", "--model", "bogus:x"],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        "unknown provider",
    );
    rig.wait_for_exit(2);
    never_asked(&rig);
    assert_eq!(rig.output.lines().count(), 1, "{}", rig.output);
}

pub(super) const WITHOUT: &str =
    "The lead works alone because this session started without the folder's files.";
const NO_TRUST: &str = "trust: none (this folder's files are not loaded)";

#[test]
fn no_starts_with_no_folder_setting_or_instruction_and_no_sidekick() {
    use std::os::unix::fs::PermissionsExt;
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::write(project.join("CLAUDE.md"), "INJECTION-CANARY").unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"model":"sonnet","effortLevel":"high"}"#,
    )
    .unwrap();
    fs::create_dir(project.join(".fusor")).unwrap();
    for file in ["settings.json", "settings.local.json"] {
        fs::write(
            project.join(".fusor").join(file),
            r#"{"lead":{"model":"haiku"},"pairEffort":"low","profile":{"level":"max"}}"#,
        )
        .unwrap();
    }
    let git = home.path().join("git");
    fs::write(&git, "#!/bin/sh\n: > \"$0-ran\"\nexit 1\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", home.path().display());
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
            ("PATH", &path),
        ],
        FOOTER,
    );
    rig.send("3");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\r");
    rig.see(READY);
    assert!(rig.screen().contains(WITHOUT), "{}", rig.screen());
    rig.assert_launch_row("Lead Opus 5.5 ~/.fusor/settings.json Anthropic API key");
    rig.see("Ready · Lead: Opus 5.5 · Effort: Medium");
    assert!(rig.output.contains(WITHOUT));
    rig.send("/status\r");
    rig.see(NO_TRUST);
    rig.see("delegation: off (this folder's files are not loaded)");
    // /clear must carry the choice even when the folder has since gained a rule.
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
    )
    .unwrap();
    rig.clear_chat();
    rig.assert_mode("default");
    rig.quit();
    assert_eq!(rig.output.matches("Yes,").count(), 2);
    assert!(!rig.output.contains("comes from"));
    assert!(!rig.home.path().join("git-ran").exists());
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
}

#[test]
fn a_folder_allow_rule_does_not_apply_after_no() {
    check_no(false);
    check_no(true);
}

fn check_no(flag: bool) {
    let home = Rig::home(false, ask());
    let project = home.path().join("project").canonicalize().unwrap();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
    )
    .unwrap();
    let mut rig = if flag {
        let rig = Rig::bare(
            home,
            &project,
            &["--no-trust"],
            &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
            READY,
        );
        assert!(!rig.output.contains("Yes,"));
        rig
    } else {
        let mut rig = rule_question(home, &project);
        rig.send("3");
        rig.see("❯ 3. No, start without this folder's files");
        rig.send("\r");
        rig.see(READY);
        rig
    };
    assert!(rig.screen().contains(WITHOUT), "{}", rig.screen());
    rig.send("make it\r");
    rig.see("Waiting for your answer");
    rig.see("The lead wants to run a command");
    rig.see("touch made.txt");
    rig.see("▌ n    No");
    assert!(!project.join("made.txt").exists());
    rig.send("n");
    rig.see("finished the tool");
    rig.quit();
    assert!(!project.join("made.txt").exists());
}

#[test]
fn the_home_directory_starts_without_a_question_and_says_why() {
    let home = Rig::home(false, vec![]);
    let cwd = home.path().canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &cwd,
        &[],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        READY,
    );
    assert!(!rig.output.contains("Yes,"));
    let line = format!(
        "Fusor never trusts {} itself, since that would cover everything below it. Your own settings and instructions still apply.",
        cwd.display()
    );
    assert!(rig.output.contains(&line), "{}", rig.output);
    assert!(rig.screen().contains(WITHOUT), "{}", rig.screen());
    // The chat's first screen clears what was printed before it, so the reason is one of
    // its first notes too, above the line that says how the session started.
    let screen = rig.screen();
    let why = screen.find("Fusor never trusts ");
    assert!(why.is_some() && why < screen.find(WITHOUT), "{screen}");
    rig.send("/status\r");
    rig.see(NO_TRUST);
    rig.quit();
}

// Whether the flag or the answer chose it, a launch that is then refused never started,
// and does not say it did.
#[test]
fn a_refused_continue_does_not_say_it_started_without_the_folders_files() {
    let home = Rig::home(false, vec![reply("earlier reply")]);
    let project = home.path().join("project").canonicalize().unwrap();
    let env = [
        ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
    ];
    let mut rig = Rig::bare(home.clone(), &project, &CHAT, &env, READY);
    rig.send("hello\r");
    rig.see("earlier reply");
    rig.quit();
    let refused = "was started with this folder's files, and this launch is without them.";
    let mut rig = Rig::bare(
        home.clone(),
        &project,
        &["--no-trust", "--continue"],
        &env,
        refused,
    );
    rig.wait_for_exit(2);
    assert!(!rig.output.contains(WITHOUT), "{}", rig.output);
    let mut rig = Rig::bare(home, &project, &["--continue"], &env, FOOTER);
    rig.send("3");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\r");
    rig.see(refused);
    rig.wait_for_exit(2);
    assert!(!rig.output.contains(WITHOUT), "{}", rig.output);
}

#[test]
fn redirected_stderr_never_asks() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut cmd = CommandBuilder::new("sh");
    cmd.args([
        "-c",
        r#""$0" 2>"$HOME/error"; code=$?; cat "$HOME/error"; exit "$code""#,
    ]);
    cmd.arg(fusor());
    let mut rig = Rig::start_command(
        open(100),
        None,
        home,
        project,
        cmd,
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        "is not trusted",
    );
    rig.wait_for_exit(3);
    never_asked(&rig);
}

// The picker's height is counted again at each width, so a refusal that wraps into more
// lines pushes no row off the bottom; and a window too short for it takes no answer.
#[test]
fn narrowing_the_resume_picker_keeps_every_row_and_the_refusal_on_screen() {
    let home = Rig::home(false, vec![reply("earlier reply")]);
    let project = home.path().join("project").canonicalize().unwrap();
    let env = [("ANTHROPIC_API_KEY", "sk-ant-test-key")];
    for n in 0..3 {
        let mut rig = Rig::bare(home.clone(), &project, &CHAT, &env, READY);
        rig.send(&format!("prompt-{n}\r"));
        rig.see("earlier reply");
        rig.quit();
    }
    let args = ["--no-trust", "--resume"];
    let mut rig = Rig::bare(home, &project, &args, &env, "Resume a session");
    // Wrapping breaks at spaces, so compare with every space and line break taken out.
    let squashed = |text: &str| text.split_whitespace().collect::<String>();
    let refusal = squashed(
        "was started with this folder's files, and this launch is without them. Trust the \
         folder to resume it, or start a new session.",
    );
    let whole = move |r: &Rig| {
        let screen = squashed(&r.screen());
        (0..3).all(|n| screen.contains(&format!("prompt-{n}"))) && screen.contains(&refusal)
    };
    rig.wait_for("the picker at 100 columns", &whole);
    rig.resize(40, 24);
    rig.wait_for("the whole picker at 40 columns", |r| {
        whole(r)
            && r.screen()
                .lines()
                .all(|l| l.trim_end().chars().count() <= 40)
    });
    // Too short for the selected row's refusal: nothing is cut off, and Enter is not taken.
    let start = rig.output.len();
    rig.resize(40, 6);
    rig.wait_for("the words that ask for a larger window", |r| {
        r.output[start..].contains("\x1b[?25l")
            && r.screen()
                .contains("Enlarge the window to choose a session.")
    });
    assert!(!rig.screen().contains("prompt-"), "{}", rig.screen());
    // Each key ends in a draw that hides the cursor, even when nothing
    // changed. Wait for both draws before letting the window grow.
    let start = rig.output.len();
    rig.send("\r\x1b[B");
    rig.wait_for("both keys processed in the short picker", |r| {
        r.output[start..].matches("\x1b[?25l").count() >= 2
    });
    rig.resize(100, 24);
    rig.wait_for("the picker at 100 columns again", &whole);
    // The keys sent while it was short moved nothing: the first row is still the marked one.
    let screen = rig.screen();
    let marked = screen.lines().find(|l| l.starts_with('›')).unwrap();
    let first = screen.lines().find(|l| l.contains("prompt-")).unwrap();
    assert_eq!(marked, first, "{screen}");
    rig.send("\x1b");
    rig.wait_for_exit(0);
}

const KEY: (&str, &str) = ("ANTHROPIC_API_KEY", "sk-ant-test-key");
const ACTIVE: (&str, &str) = ("FUSOR_RIG_ASK_PAUSE_MS", "0");

fn remembered() -> (Arc<TempDir>, PathBuf) {
    let mut rig = question("0", "50");
    rig.send("\r");
    rig.see(READY);
    assert!(rig.output.contains(&format!(
        "Trusted {}. Fusor asks again only if its settings change. fusor trust --forget undoes it.",
        rig.project.display()
    )));
    rig.quit();
    (rig.home.clone(), rig.project.clone())
}

#[test]
fn a_new_allow_rule_in_a_remembered_folder_asks_before_it_applies() {
    let (home, project) = remembered();
    fs::create_dir(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
    )
    .unwrap();
    let mut rig = unmarked_question(home.clone(), &project);
    let title = format!(
        "The settings in {} gained rules since you trusted it.",
        project.display()
    );
    assert!(rig.trimmed_screen().replace('\n', " ").starts_with(&title));
    rig.see("new allow rule   Bash(touch *)");
    assert!(!rig.screen().contains('❯'));
    rig.assert_no_chat();
    rig.send("\x03");
    rig.wait_for_exit(3);
    assert!(rig.output.contains("Not started:"));
    let mut dumb = Rig::bare(
        home,
        &project,
        &[],
        &[KEY, ("TERM", "dumb")],
        "gained rules",
    );
    dumb.wait_for_exit(3);
    assert!(dumb.output.contains("in a terminal to review them"));
    assert!(!dumb.output.contains("fusor trust"));

    // A stricter mode alongside the new rule needs no approval, but the launch
    // must still announce it when it takes effect.
    fs::write(
        project.join(".claude/settings.local.json"),
        r#"{"permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    let mut again = unmarked_question(dumb.home.clone(), &project);
    assert!(!again.screen().contains("new mode"));
    again.send("2");
    again.see("❯ 2. Use them for this session only");
    again.send("\r");
    again.see(READY);
    again.assert_mode("plan");
    assert!(
        again
            .screen()
            .contains("This folder now sets permission mode plan.")
    );
    again.quit();
}

#[test]
fn one_enter_remembers_an_ordinary_folder_and_the_next_launch_asks_nothing_on_a_real_terminal() {
    let (home, project) = remembered();
    let mut again = Rig::bare(home, &project, &[], &[KEY], READY);
    assert!(!again.output.contains("Yes,"));
    again.send("/status\r");
    again.see("trust: remembered");
    again.quit();
}

#[test]
fn both_fusor_files_ask_again_for_a_new_rule_but_not_for_a_model_change() {
    for file in [".fusor/settings.json", ".fusor/settings.local.json"] {
        let home = Rig::home(false, vec![]);
        let project = home.path().join("project");
        fs::create_dir(project.join(".fusor")).unwrap();
        let write = |model: &str, allow: &[&str]| {
            let settings = json!({"lead":{"model":model},"permissions":{"allow":allow}});
            fs::write(project.join(file), settings.to_string()).unwrap();
        };
        write("opus", &["Bash(ls)"]);
        let mut first = unmarked_question(home.clone(), &project);
        first.see(&format!(
            "allow rule        Bash(ls)                     {file}"
        ));
        first.send("1");
        first.see(YES);
        first.send("\r");
        first.see(READY);
        first.quit();

        write("sonnet", &["Bash(ls)"]);
        let mut again = Rig::bare(home.clone(), &project, &[], &[KEY], READY);
        again.assert_launch_row(&format!("Lead Sonnet 5.5 {file} Anthropic API key"));
        again.see("Ready · Lead: Sonnet 5.5");
        again.quit();

        write("sonnet", &["Bash(ls)", "Bash(touch *)"]);
        let mut review = unmarked_question(home, &project);
        review.see(&format!(
            "new allow rule   Bash(touch *)                {file}"
        ));
        review.assert_no_chat();
        review.send("\x03");
        review.wait_for_exit(3);
    }
}

#[test]
fn git_is_not_run_to_draw_the_first_question() {
    use std::os::unix::fs::PermissionsExt;
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project");
    let git = home.path().join("git");
    fs::write(&git, "#!/bin/sh\n: > git-ran\nexit 128\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", home.path().display());
    let mut rig = Rig::bare(home, &project, &[], &[KEY, ("PATH", &path)], FOOTER);
    assert!(!project.join("git-ran").exists());
    rig.send("\x03");
    assert_quit(&mut rig);
}

#[test]
fn two_enters_start_a_fresh_repository_and_neither_is_asked_again() {
    // bare_fresh opens the pty internally. Repeat the same launches under a shell
    // so stty can inspect that very terminal before and after each process.
    for shell in [false, true] {
        let home = Rig::home(false, vec![]);
        commit(&home);
        let project = home.path().join("project").canonicalize().unwrap();
        let launch = |first: &str| {
            let env = [KEY, ACTIVE];
            if !shell {
                return Rig::bare_fresh(home.clone(), &project, &[], &env, first);
            }
            let mut cmd = CommandBuilder::new("sh");
            cmd.args([
                "-c",
                r#"before=$(stty -a) && "$0" && after=$(stty -a) && test "$before" = "$after""#,
            ]);
            cmd.arg(fusor());
            Rig::start_command(
                open(100),
                None,
                home.clone(),
                project.clone(),
                cmd,
                &env,
                first,
            )
        };
        let mut rig = launch(FOOTER);
        rig.see(YES);
        rig.send("\r");
        rig.see("Enter save · s just once · Esc start");
        rig.see("lead Opus 5.5, sidekick Haiku 5.5");
        rig.send("\r");
        rig.see(READY);
        assert!(rig.output.contains("Saved to ~/.fusor/settings.json: lead"));
        rig.quit();
        let mut again = launch(READY);
        for run in [&rig, &again] {
            assert!(!run.output.contains("ChatGPT"), "{}", run.output);
            assert!(!run.output.contains("start?"), "{}", run.output);
        }
        for word in ["Yes,", "Choose", "Enter saves", "gained rules"] {
            assert!(!again.output.contains(word), "{}", again.output);
        }
        again.quit();
    }
}

// The row that remembers is not offered for a folder anyone can write, on the path the
// binary takes: the reason is drawn, the mark starts on row 2 and no key moves it to
// row 1, and Enter trusts for the session and writes no trust file.
#[test]
fn a_folder_anyone_can_write_is_not_offered_the_remembered_row_on_a_real_terminal() {
    use std::os::unix::fs::PermissionsExt;
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    fs::set_permissions(&project, fs::Permissions::from_mode(0o777)).unwrap();
    let env = [KEY, ACTIVE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
    let mut rig = Rig::bare(home, &project, &[], &env, FOOTER);
    rig.see("not offered: anyone can write to this folder");
    rig.see("❯ 2. Yes, for this session only");
    let rows = |r: &Rig| {
        let screen = r.trimmed_screen();
        assert!(
            screen.contains(
                "  1. Yes, trust this folder (remembered)\n     not offered: anyone can write to this folder\n❯ 2. Yes, for this session only\n"
            ),
            "{screen}"
        );
        assert_eq!(screen.matches('❯').count(), 1, "{screen}");
    };
    rows(&rig);
    // Down and back, so the next keys are known to have been read: `1` and Up then
    // leave the mark where it is.
    rig.send("1\x1b[A\x1b[B");
    rig.see("❯ 3. No, start without this folder's files");
    rig.send("\x1b[A");
    rig.see("❯ 2. Yes, for this session only");
    rows(&rig);
    for key in ["\x1b[A", "1"] {
        rig.send(key);
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(150));
        rows(&rig);
    }
    rig.send("\r");
    rig.see(READY);
    let line = format!("Trusted {} for this session.", project.display());
    assert!(rig.output.contains(&line), "{}", rig.output);
    for never in ["Not remembered", "Fusor asks again only", "Saving"] {
        assert!(!rig.output.contains(never), "{}", rig.output);
    }
    rig.send("/status\r");
    rig.see("trust: this session");
    rig.quit();
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
    assert!(!rig.home.path().join(".fusor/trust.lock").exists());
}

const MOVED: &str = "Not started: this folder changed while the question was up. Run fusor again.";

/// A launch whose folder changed under the question: one line, exit 3, the terminal as
/// it was, and nothing granted, recorded or started.
fn assert_stopped_as_moved(rig: &mut Rig, session_only: bool) {
    if session_only {
        rig.send("2");
        rig.see("❯ 2. Yes, for this session only");
    }
    rig.send("\r");
    rig.wait_for_exit(3);
    assert_eq!(rig.output.matches(MOVED).count(), 1, "{}", rig.output);
    rig.assert_no_chat();
    for never in [
        "Trusted",
        "Not remembered",
        "is not trusted",
        "Saving",
        "CANARY",
    ] {
        assert!(!rig.output.contains(never), "{never}: {}", rig.output);
    }
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
    assert!(!rig.home.path().join(".fusor/trust.lock").exists());
    assert!(!rig.home.path().join(".fusor/sessions").exists());
    assert!(!rig.parser.screen().hide_cursor());
    let flags = rig.master.get_termios().unwrap().local_flags;
    assert!(flags.iter_names().any(|(name, _)| name == "ECHO"));
}

// The project is swapped for a link to another folder while the question is up. Either
// trusting answer stops the launch: nothing is recorded, for the path on screen or for
// the folder it leads to now, and no session starts in a folder nobody was asked about.
#[test]
fn a_project_swapped_for_a_link_while_the_question_is_up_is_not_remembered() {
    for session_only in [false, true] {
        let home = Rig::home(false, vec![]);
        let project = home.path().join("project").canonicalize().unwrap();
        let other = project.with_file_name("other");
        fs::create_dir(&other).unwrap();
        let env = [KEY, ACTIVE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
        let mut rig = Rig::bare(home, &project, &[], &env, FOOTER);
        rig.see(YES);
        fs::rename(&project, project.with_file_name("moved")).unwrap();
        std::os::unix::fs::symlink(&other, &project).unwrap();
        assert_stopped_as_moved(&mut rig, session_only);
    }
}

// The variant: the project is not a repository. It is moved inside another repository,
// and a link to that repository takes its path. A grant that followed the path would
// cover the other repository, and its instruction files would reach the model beside the
// project's. The launch stops before any session, so neither file is sent anywhere.
#[test]
fn a_project_moved_inside_another_repository_while_the_question_is_up_starts_nothing() {
    for session_only in [false, true] {
        let home = Rig::home(false, vec![]);
        let base = home.path().canonicalize().unwrap();
        let (project, other) = (base.join("plain"), base.join("other"));
        fs::create_dir(&project).unwrap();
        fs::write(project.join("CLAUDE.md"), "CANARY-PROJECT").unwrap();
        // `Rig::home` made a repository at `project`; it serves as the other one.
        fs::rename(base.join("project"), &other).unwrap();
        fs::write(other.join("CLAUDE.md"), "CANARY-OTHER").unwrap();
        let env = [KEY, ACTIVE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
        let mut rig = Rig::bare(home, &project, &[], &env, FOOTER);
        rig.see(YES);
        fs::rename(&project, other.join("x")).unwrap();
        std::os::unix::fs::symlink(&other, &project).unwrap();
        assert_stopped_as_moved(&mut rig, session_only);
    }
}

// The uid the launch reads for itself decides the row, on the path the binary takes:
// `/usr` belongs to root, and nobody else can write to it.
#[test]
fn another_users_folder_is_not_offered_the_remembered_row_on_a_real_terminal() {
    use std::os::unix::fs::MetadataExt;
    let home = Rig::home(false, vec![]);
    // The rig's own directory is owned by whoever runs the tests.
    let me = fs::metadata(home.path()).unwrap().uid();
    let usr = fs::metadata("/usr").unwrap();
    if me == 0 || usr.uid() != 0 || usr.mode() & 0o002 != 0 || Path::new("/.git").exists() {
        writeln!(
            std::io::stderr().lock(),
            "skipping {}: it needs a user other than root, and a /usr that root owns, that \
             not everyone can write and that is its own folder (uid {me}, /usr owned by {})",
            std::thread::current().name().unwrap_or("the /usr test"),
            usr.uid()
        )
        .unwrap();
        return;
    }
    let before: Vec<_> = fs::read_dir("/usr")
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let mut cmd = CommandBuilder::new("sh");
    cmd.args([
        "-c",
        r#"before=$(stty -a); "$0"; code=$?; test "$before" = "$(stty -a)" || exit 99; exit "$code""#,
    ]);
    cmd.arg(fusor());
    Rig::seed(&home);
    let env = [KEY, ACTIVE, ("FUSOR_RIG_ASK_BURST_MS", "0")];
    let mut rig = Rig::start_command(open(100), None, home, "/usr".into(), cmd, &env, FOOTER);
    rig.see("not offered: this folder belongs to another user");
    let rows = |r: &Rig| {
        let screen = r.trimmed_screen();
        assert!(
            screen.contains(
                "  /usr\n"
            ) && screen.contains(
                "  1. Yes, trust this folder (remembered)\n     not offered: this folder belongs to another user\n❯ 2. Yes, for this session only\n"
            ),
            "{screen}"
        );
        assert_eq!(screen.matches('❯').count(), 1, "{screen}");
    };
    rig.see("❯ 2. Yes, for this session only");
    rows(&rig);
    for key in ["1", "\x1b[A"] {
        rig.send(key);
        rig.wait_for_input_consumed();
        rig.settle(Duration::from_millis(150));
        rows(&rig);
    }
    rig.send("\x03");
    rig.wait_for_exit(3);
    assert!(
        rig.output.contains("Not started: /usr is not trusted."),
        "{}",
        rig.output
    );
    assert!(!rig.output.contains("Trusted"), "{}", rig.output);
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
    assert!(!rig.home.path().join(".fusor/sessions").exists());
    let after: Vec<_> = fs::read_dir("/usr")
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(before, after);
}

// The write waits for the trust lock, up to five seconds. The screen says so while it
// waits, and the line is gone when the result is said.
#[test]
fn a_remembered_answer_that_waits_for_the_lock_says_saving() {
    use std::os::unix::fs::OpenOptionsExt;
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let lock = fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(home.path().join(".fusor/trust.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut rig = Rig::bare(home, &project, &[], &[KEY, ACTIVE], FOOTER);
    rig.see(YES);
    rig.send("\r");
    rig.see("Saving…");
    rig.settle(Duration::from_millis(400));
    assert!(rig.screen().contains("Saving…"), "{}", rig.screen());
    assert!(!rig.output.contains("Trusted"), "{}", rig.output);
    assert!(!rig.home.path().join(".fusor/trust.json").exists());
    lock.unlock().unwrap();
    rig.see(READY);
    // The line is erased before the result is printed.
    let trusted = format!(
        "Saving…\r\x1b[2KTrusted {}. Fusor asks again",
        project.display()
    );
    assert!(rig.output.contains(&trusted), "{:?}", rig.output);
    assert!(!rig.screen().contains("Saving"), "{}", rig.screen());
    rig.quit();
    assert!(rig.home.path().join(".fusor/trust.json").exists());
}

// A launch that cannot ask, with a trust file that cannot be loaded: `fusor trust`
// cannot write while the file is broken, so it is not what the launch says to run.
#[test]
fn a_launch_that_cannot_ask_with_a_broken_trust_file_says_how_to_run_once() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    use std::os::unix::fs::PermissionsExt;
    let file = home.path().join(".fusor/trust.json");
    fs::write(&file, "{bad").unwrap();
    // Whatever the umask: a file others can write is refused before it is parsed.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let mut rig = Rig::bare(home, &project, &[], &[KEY, ("TERM", "dumb")], "To run once");
    rig.wait_for_exit(3);
    never_asked(&rig);
    let lines: Vec<_> = rig.output.lines().collect();
    assert_eq!(lines.len(), 3, "{}", rig.output);
    assert!(
        lines[0].starts_with(&format!(
            "fusor: {} is corrupt, so nothing is trusted",
            file.display()
        )),
        "{}",
        rig.output
    );
    assert!(lines[1].starts_with("Fix the JSON in "), "{}", rig.output);
    assert_eq!(
        lines[2],
        "To run once without it, pass --trust, or pass --no-trust to start without this folder's files."
    );
    assert!(!rig.output.contains("is not trusted, so"), "{}", rig.output);
    assert_eq!(fs::read_to_string(file).unwrap(), "{bad");
}
