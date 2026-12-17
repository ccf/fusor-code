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
