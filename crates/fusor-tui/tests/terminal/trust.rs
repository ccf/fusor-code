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

/// The flags `Rig::launch` passes, so a bare launch reaches the chat.
const CHAT: [&str; 4] = [
    "--trust",
    "--no-delegate",
    "--model",
    "anthropic:claude-opus-5-5",
];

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
        "ready (",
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
        "ready (",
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
        "ready (",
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

#[test]
fn a_bare_fusor_in_an_untrusted_folder_exits_3_on_a_real_terminal() {
    let home = Rig::home(false, vec![]);
    let project = home.path().join("project").canonicalize().unwrap();
    let mut rig = Rig::bare(
        home,
        &project,
        &[],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
        "is not trusted",
    );
    rig.wait_for_exit(3);
    assert_eq!(
        rig.output.trim_end(),
        format!(
            "fusor: {root} is not trusted, so Fusor will not load its config or run in it. Run \
             `fusor trust {root}` to trust it, or pass --trust to trust it for this run only.",
            root = project.display(),
        )
    );
}
