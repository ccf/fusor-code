//! Real keystrokes and rendered screens, including the terminal on either side of the UI.
//! Run with `cargo test -p fusor-tui --features test-rig --test terminal`.

#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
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
        rig.resize(cols);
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
        let status = cargo
            .current_dir(&root)
            .args([
                "build",
                "--offline",
                "-p",
                "fusor-code",
                "--features",
                "test-rig",
                "--bin",
                "fusor",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "could not build the test-rig binary");
        root.join("target/debug/fusor")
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
            (None, [[6]], 'n') => {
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
    _home: TempDir,
    project: PathBuf,
    socket: Option<PathBuf>,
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
        fs::create_dir(&project).unwrap();
        let path = home.path().join("script.json");
        fs::write(&path, serde_json::to_vec(&(hold, script)).unwrap()).unwrap();
        let socket = tmux.then(|| home.path().join("tmux.sock"));
        let mut cmd = if let Some(socket) = &socket {
            let mut cmd = CommandBuilder::new("tmux");
            cmd.args(["-u", "-f", "/dev/null", "-S"]);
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
            drawing: false,
        };
        let mut reader = pair.master.try_clone_reader().unwrap();
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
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
        let mut rig = Self {
            _home: home,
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

    fn resize(&mut self, cols: u16) {
        let mut size = self.master.get_size().unwrap();
        size.cols = cols;
        self.output.clear();
        self.parser
            .set_size(size.rows.try_into().unwrap(), cols.try_into().unwrap());
        self.master.resize(size).unwrap();
    }

    fn read(&mut self, deadline: Instant) -> bool {
        match self
            .bytes
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(buf) => {
                self.output.push_str(&String::from_utf8_lossy(&buf));
                self.parser.process(&buf);
                true
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => false,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("PTY timeout:\n{}", self.screen()),
        }
    }

    fn wait_for(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.parser.callbacks().drawing || !ready(self) {
            assert!(
                Instant::now() < deadline && self.read(deadline),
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
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.read(deadline) {
            assert!(
                Instant::now() < deadline,
                "still running:\n{}",
                self.screen()
            );
        }
        assert!(self.child.wait().unwrap().success(), "{}", self.screen());
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = Command::new("tmux")
                .arg("-S")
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
