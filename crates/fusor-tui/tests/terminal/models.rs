use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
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
    // The reader draws the question a cell at a time, so its words reach the terminal
    // apart. One word of its text is the mark of one drawing.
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
    assert!(!rig.output.contains("ready ("));
}

/// A local stand-in for a provider's model list. It reports each request it gets and,
/// when `hold` is set, answers only once the test releases it.
struct Mock {
    url: String,
    requests: mpsc::Receiver<String>,
    release: mpsc::Sender<()>,
}

fn mock(hold: bool) -> Mock {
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
            let body = r#"{"data":[{"id":"a-model"}]}"#;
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
            .recv_timeout(Duration::from_secs(10))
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

/// A launch on a terminal the test also holds open, so its settings can be read after
/// fusor exits. The closure says whether they are again as they were before the launch.
fn held_open(
    home: Arc<TempDir>,
    mut cmd: CommandBuilder,
    args: &[&str],
    env: &[(&str, &str)],
    first: &str,
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let tty = fs::File::open(pair.master.tty_name().unwrap()).unwrap();
    let project = home.path().join("project");
    cmd.args(args);
    let rig = Rig::start_command(pair, None, home, project, cmd, env, first);
    let restored = move |rig: &Rig| rig.master.get_termios().unwrap() == original;
    (rig, restored, tty)
}

/// Waits for the launch itself to end. `Rig::wait_for_exit` waits for the terminal to
/// close, and on Linux a terminal the test also holds open never does.
fn exits(rig: &mut Rig, code: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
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
        let _ = rig.read(Instant::now() + Duration::from_millis(20));
    };
    // What it printed last may still be on its way.
    rig.settle(Duration::from_millis(100));
    assert_eq!(status.exit_code(), code, "{}\n{}", rig.screen(), stty(rig));
}

/// The terminal's settings as `stty` reads them, for a failure's message.
fn stty(rig: &Rig) -> String {
    let Ok(tty) = fs::File::open(rig.master.tty_name().unwrap()) else {
        return "stty: the terminal is closed".into();
    };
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
    held_open(home, cmd, &["--trust"], env, FIRST_KEY)
}

fn stored(rig: &Rig) -> Option<Value> {
    let file = rig.home.path().join(".fusor/credentials.json");
    fs::read(file)
        .ok()
        .map(|text| serde_json::from_slice(&text).unwrap())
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
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &[]);
    rig.send("sk-ant-test-key\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see("ready (");
    leave_chat(&mut rig);
    assert!(restored(&rig));
}

#[test]
fn suspend_and_quit_keys_at_the_key_prompt_do_nothing_and_a_paste_leaves_only_the_key() {
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &[]);
    // A bracketed paste, with Ctrl+Z, Ctrl+Y and Ctrl+\ pressed part of the way through.
    rig.send("\x1b[200~sk-ant-test-");
    rig.send("\x1a\x19\x1c");
    rig.send("key\x1b[201~\r");
    rig.see("OpenAI API key (Enter to skip):");
    // A line longer than a terminal hands over in one piece.
    let long = format!("sk-ant-test-{}", "x".repeat(1_100));
    for part in long.as_bytes().chunks(200) {
        rig.send(std::str::from_utf8(part).unwrap());
    }
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see("ready (");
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
    for (args, line) in [
        (
            &["--trust"][..],
            "fusor: no provider key found, and this launch cannot ask because its error \
             output is not a terminal. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run \
             fusor setup.",
        ),
        (
            &["--trust", "--model", "openai:gpt-6-luna"],
            "OPENAI_API_KEY",
        ),
    ] {
        let (anthropic, others) = (mock(false), mock(false));
        let home = home_with_mocks(json!({}), &anthropic, &others);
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
        assert!(anthropic.got_nothing() && others.got_nothing());
        assert_eq!(stored(&rig), None);
    }
}

#[test]
fn typing_during_a_keys_check_answers_no_later_prompt() {
    let (anthropic, others) = (mock(true), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let (mut rig, restored, _tty) = no_key(home, &[]);
    rig.send("sk-ant-FAKE-first\r");
    assert!(anthropic.request().contains("x-api-key: sk-ant-FAKE-first"));
    // While the check waits on its provider: Ctrl+Z, then the key again, by habit.
    rig.send("\x1ask-ant-FAKE-again\r");
    rig.settle(Duration::from_millis(200));
    anthropic.release.send(()).unwrap();
    rig.see("OpenAI API key (Enter to skip):");
    rig.settle(Duration::from_millis(300));
    assert!(others.got_nothing());
    assert!(!rig.screen().contains("OpenRouter API key"));
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see("ready (");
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
    let (mut rig, restored, _tty) = no_key(Rig::home(false, vec![]), &[]);
    rig.send("sk-ant-test-half");
    rig.settle(Duration::from_millis(100));
    rig.process.signal("-STOP");
    rig.process.signal("-CONT");
    rig.settle(Duration::from_millis(300));
    // Where continuing cuts the read short the prompt is shown again and the half is
    // gone; elsewhere it is still there. Ctrl+U empties the line either way.
    rig.send("\x15sk-ant-test-key\r");
    rig.see("OpenAI API key (Enter to skip):");
    rig.send("\r");
    rig.see("OpenRouter API key (Enter to skip):");
    rig.send("\r");
    rig.see("ready (");
    leave_chat(&mut rig);
    assert!(restored(&rig));
    assert_eq!(stored(&rig), Some(json!({"anthropic": "sk-ant-test-key"})));
    assert!(!rig.output.contains("sk-ant-test"), "{}", rig.output);
}

#[test]
fn typing_after_the_trust_answer_answers_no_key_prompt() {
    let (anthropic, others) = (mock(false), mock(false));
    let home = home_with_mocks(json!({}), &anthropic, &others);
    let env = [
        ("FUSOR_RIG_ASK_PAUSE_MS", "0"),
        ("FUSOR_RIG_ASK_BURST_MS", "0"),
        ("FUSOR_RIG_HOLD_BEFORE_KEYS_MS", "600"),
    ];
    let cmd = CommandBuilder::new(fusor());
    let (mut rig, restored, _tty) = held_open(
        home,
        cmd,
        &[],
        &env,
        "Enter chooses the marked row. ↑ ↓ or 1 to 2 move.",
    );
    rig.see("❯ 1. Yes, for this session only");
    rig.send("\r");
    // The trust question is answered and the key step has not asked yet.
    rig.see("[rig before keys]");
    rig.send("\rsk-ant-FAKE-early\r");
    rig.see(FIRST_KEY);
    rig.settle(Duration::from_millis(300));
    assert!(!rig.screen().contains("OpenAI API key"));
    assert!(anthropic.got_nothing() && others.got_nothing());
    rig.send("\x03");
    exits(&mut rig, 130);
    assert!(restored(&rig));
    assert_eq!(stored(&rig), None);
}

fn missing_lead_with(
    anthropic: &Mock,
    others: &Mock,
    env: &[(&str, &str)],
) -> (Rig, impl Fn(&Rig) -> bool + use<>, fs::File) {
    let home = home_with_mocks(
        json!({"lead":{"model":"openai:gpt-6-luna"}}),
        anthropic,
        others,
    );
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
fn a_key_typed_before_the_key_rows_prompt_is_never_shown() {
    let (anthropic, others) = (mock(false), mock(false));
    let env = [("FUSOR_RIG_HOLD_BEFORE_KEYS_MS", "600")];
    let (mut rig, restored, _tty) = missing_lead_with(&anthropic, &others, &env);
    rig.send("2");
    rig.see("❯ 2. Enter an OpenAI key");
    rig.send("\r");
    // The question's raw mode has ended and the prompt is not up yet.
    rig.see("[rig before keys]");
    rig.send("sk-FAKE-in-the-window\r");
    rig.see("OpenAI API key (Enter to skip):");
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
    rig.see("ready (");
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
