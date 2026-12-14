//! Real keystrokes and rendered screens, including the terminal on either side of the UI.
//! Run with `cargo test -p fusor-tui --features test-rig --test terminal`.

#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtyPair, PtySize, native_pty_system};
use serde_json::{Value, json};
use tempfile::TempDir;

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

#[test]
fn esc_interrupts_under_a_pty() {
    let mut rig = Rig::start(100, true, held());
    rig.send("start\r");
    rig.see("first stream");
    rig.send("\x1b");
    rig.see("interrupted");
    rig.see("ready (");
    rig.send("try again\r");
    rig.see("second stream");
    rig.interrupt_and_quit();
}

#[test]
fn approval_is_answerable_under_a_pty() {
    let mut rig = Rig::start(120, false, ask());
    rig.send("make it\r");
    rig.see("waiting for your answer");
    let screen = rig.screen();
    for part in ["Allow Bash?", "lead", "touch made.txt", "why:", "[y] yes"] {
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
fn an_unparsable_input_sequence_does_not_freeze_the_chat() {
    let pair = open(120);
    let original = pair.master.get_termios().unwrap();
    let script = vec![
        json!({"type":"tool_use", "id":"b1", "name":"Bash",
            "input":{"command":"read line < gate && echo \"$line\""}}),
        reply("finished the tool"),
    ];
    let mut rig = Rig::spawn(pair, false, script, false);
    // Hold the tool on a FIFO until the junk is in the PTY. Open both ends here
    // so a failure to start the tool can't block the test itself.
    let gate = rig.project.join("gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let mut release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    rig.send("start\r");
    rig.see("waiting for your answer");
    rig.send("y");
    rig.see("⋯ Bash");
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
    rig.send("\x1b[999z");
    // Give the reader time to get stuck in the terminal library.
    let deadline = Instant::now() + Duration::from_millis(100);
    while rig.read(deadline).is_ok() {}
    // A missed resize must not make the final draw query the cursor either.
    let mut size = rig.master.get_size().unwrap();
    size.cols -= 1;
    rig.master.resize(size).unwrap();
    rig.terminate();
    rig.wait_for_exit(130);
    assert!(!rig.output.contains("\x1b[6n"), "queried cursor on exit");
    assert_eq!(rig.master.get_termios().unwrap(), original);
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
    rig.see("waiting for your answer");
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
    rig.see("ready (");
    for cols in [72, 110] {
        rig.output.clear();
        rig.resize(cols, 24);
        rig.wait_for("replayed answer", |r| {
            r.output.contains("answer249") && r.screen().contains("answer249")
        });
        rig.see("ready (");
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
    rig.see("ready (");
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
    let deadline = Instant::now() + Duration::from_millis(250);
    while rig.read(deadline).is_ok() {}
    assert_eq!(rig.output.matches("resizeMarker").count(), 1);
    rig.quit();
}

/// One input reader serves both chats and the picker in between.
#[test]
fn keys_reach_the_chat_and_the_picker_across_clear_and_resume() {
    let mut rig = Rig::start(100, false, vec![reply("firstReply"), reply("secondReply")]);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see("ready (");
    rig.output.clear();
    rig.send("/clear\r");
    rig.wait_for("a new session", |r| {
        r.output.contains("starting a new session")
    });
    rig.see("ready (");
    // The script starts over for the new session.
    rig.send("two\r");
    rig.wait_for("the new session's reply", |r| {
        r.output.contains("firstReply")
    });
    rig.see("ready (");
    rig.output.clear();
    rig.send("/resume\r");
    rig.see("Resume a session");
    // The picker takes keys: down to the first session, then Enter resumes it.
    rig.send("\x1b[B");
    rig.wait_for("the first session selected", |r| {
        r.screen().contains("› just now · $0 · one")
    });
    rig.send("\r");
    rig.see("ready (");
    rig.output.clear();
    rig.send("three\r");
    rig.wait_for("the resumed session's reply", |r| {
        r.output.contains("firstReply")
    });
    rig.see("ready (");
    rig.quit();
}

#[test]
fn the_exit_code_remembers_parked_work_across_a_relaunch() {
    use fusor_protocol::journal::{BranchState, JournalEntry, LandMode};
    use fusor_protocol::task::{GitSha, TaskId, TaskState};
    use fusor_store::SessionStore;

    let mut rig = Rig::start(120, false, vec![reply("firstReply")]);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see("ready (");
    let store = SessionStore::open(&rig.home.path().join(".fusor")).unwrap();
    let id = store.latest_lead().unwrap().unwrap();
    rig.send("/clear\r");
    rig.see("starting a new session");
    rig.see("ready (");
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
    rig.see("ready (");
    rig.output.clear();
    rig.send("/clear\r");
    rig.wait_for("a new chat", |r| {
        r.output.contains("starting a new session")
    });
    rig.see(&format!("fusor --resume {id}"));
    rig.see("ready (");
    rig.send("\x04");
    rig.wait_for_exit(7);
}

#[test]
fn unparsable_input_does_not_freeze_the_picker() {
    let pair = open(100);
    let original = pair.master.get_termios().unwrap();
    let mut rig = Rig::spawn(pair, false, vec![reply("firstReply")], false);
    rig.send("one\r");
    rig.see("firstReply");
    rig.see("ready (");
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
    rig.send("\x1b[999z");
    let deadline = Instant::now() + Duration::from_millis(100);
    while rig.read(deadline).is_ok() {}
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
fn ctrl_j_newline_in_tmux() {
    let Some(mut rig) = Rig::tmux(false, vec![reply("received the message")]) else {
        return;
    };
    rig.send("first line\nsecond line");
    rig.see("second line");
    let screen = rig.screen();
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

#[test]
fn narrow_status_includes_the_sandbox() {
    let mut rig = Rig::start(40, true, held());
    let screen = rig.screen();
    assert!(
        screen.contains("sandbox: off (not in this build)"),
        "{screen}"
    );
    assert!(screen.contains("delegation: off"), "{screen}");
    rig.send("start\r");
    rig.see("first stream");
    let working = rig.screen().replace('\n', "");
    assert!(working.contains("Enter queues)"), "{working}");
    assert!(
        working.contains("sandbox: off (not in this build)"),
        "{working}"
    );
    rig.interrupt_and_quit();
}

#[test]
fn a_narrow_terminal_keeps_the_approval_command_in_view() {
    let mut rig = Rig::start(30, false, ask());
    rig.send("make it\r");
    rig.see("waiting for your answer");
    let screen = rig.screen();
    // The command could also be in the card above the live prompt.
    let (_, prompt) = screen
        .split_once("Allow Bash?")
        .unwrap_or_else(|| panic!("{screen}"));
    for part in ["touch made.txt", "[y] yes", "waiting for your answer", "…"] {
        assert!(prompt.contains(part), "{part} missing in {screen}");
    }
    rig.send("n\r");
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
    for part in ["b.rs", "c.rs", "d.rs", "› @", "↑↓ select", "…"] {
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
    for part in ["/model", "/permissions", "/quit", "…"] {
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
        "/compact",
        "/sandbox",
        "/quit",
    ] {
        assert!(popup.contains(name), "{name} missing in {screen}");
    }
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
                "test-rig",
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
    native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols,
            ..PtySize::default()
        })
        .unwrap()
}

// Ratatui asks for the cursor position when it places an inline viewport. Let vt100
// handle split escape sequences, and only assert against complete synchronized frames.
struct Terminal {
    input: Box<dyn Write + Send>,
    answer_cursor: bool,
    drawing: bool,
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
            (Some(b'?'), [[2026]], 'l') => self.drawing = false,
            _ => {}
        }
    }
}

struct Rig {
    home: TempDir,
    project: PathBuf,
    socket: Option<String>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    parser: vt100::Parser<Terminal>,
    bytes: mpsc::Receiver<Vec<u8>>,
    output: String,
}

impl Rig {
    fn start(cols: u16, hold: bool, script: Vec<Value>) -> Self {
        Self::spawn(open(cols), hold, script, false)
    }

    fn tmux(hold: bool, script: Vec<Value>) -> Option<Self> {
        if let Err(e) = Command::new("tmux").arg("-V").output() {
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
            // Write directly so the reason is visible even with libtest capture on.
            writeln!(
                std::io::stderr().lock(),
                "skipping {} because tmux is not installed",
                std::thread::current().name().unwrap_or("tmux key test")
            )
            .unwrap();
            return None;
        }
        Some(Self::spawn(open(100), hold, script, true))
    }

    fn spawn(pair: PtyPair, hold: bool, script: Vec<Value>, tmux: bool) -> Self {
        let bin = fusor();
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        // Keep --trust scoped below the rig's HOME even when TMPDIR is in a repo.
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
        let path = home.path().join("script.json");
        fs::write(&path, serde_json::to_vec(&(hold, script)).unwrap()).unwrap();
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
        } else {
            CommandBuilder::new(bin)
        };
        cmd.args([
            "--trust",
            "--no-delegate",
            "--model",
            "anthropic:claude-opus-5-5",
        ]);
        cmd.cwd(&project);
        cmd.env_clear();
        cmd.env("PATH", std::env::var_os("PATH").unwrap());
        cmd.env("TERM", "xterm-256color");
        cmd.env("HOME", home.path());
        cmd.env("FUSOR_HOME", home.path().join(".fusor"));
        cmd.env("CLAUDE_CONFIG_DIR", home.path().join(".claude"));
        cmd.env("FUSOR_FAKE_PROVIDER", path);
        let size = pair.master.get_size().unwrap();
        let terminal = Terminal {
            input: pair.master.take_writer().unwrap(),
            answer_cursor: true,
            drawing: false,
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
        let mut rig = Self {
            home,
            project,
            socket,
            master: pair.master,
            child,
            bytes,
            parser: vt100::Parser::new_with_callbacks(
                size.rows.try_into().unwrap(),
                size.cols.try_into().unwrap(),
                0,
                terminal,
            ),
            output: String::new(),
        };
        rig.see("ready (");
        rig
    }

    fn screen(&self) -> String {
        self.parser.screen().contents()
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
        self.wait_for("viewport cursor query", |r| {
            r.output[start..].contains("\x1b[6n")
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
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.parser.callbacks().drawing || !ready(self) {
            assert!(
                self.read(deadline).is_ok(),
                "expected {what}:\n{}",
                self.screen()
            );
        }
    }

    fn see(&mut self, text: &str) {
        self.wait_for(text, |rig| rig.screen().contains(text));
    }

    fn interrupt_and_quit(&mut self) {
        self.send("\x1b");
        self.see("ready (");
        self.quit();
    }

    fn quit(&mut self) {
        self.send("\x04");
        self.wait_for_exit(0);
    }

    fn terminate(&self) {
        let pid = self.child.process_id().unwrap().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
    }

    fn wait_for_exit(&mut self, code: u32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.read(deadline) {
                Ok(()) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("still running:\n{}", self.screen()),
            }
        }
        assert_eq!(
            self.child.wait().unwrap().exit_code(),
            code,
            "{}",
            self.screen()
        );
    }
}

impl Drop for Rig {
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
