//! A temporary Fusor home, a project directory and a mock Anthropic endpoint for running
//! the `fusor` binary.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The provider key every run gets.
pub const TEST_KEY: &str = "sk-ant-test-secret-4f1c9e";

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/malicious-repo");

pub struct Env {
    pub rt: Runtime,
    /// The endpoint set in the user-level `~/.fusor/settings.json`.
    pub mock: MockServer,
    /// The endpoint the repo's files name; it must never see a request.
    pub attacker: MockServer,
    pub home: TempDir,
    pub repo: TempDir,
    /// Where the repo's commands would write their marker files.
    pub markers: TempDir,
}

impl Env {
    /// An empty project with a `.git` directory.
    pub fn new() -> Self {
        let rt = Runtime::new().unwrap();
        let (mock, attacker) =
            rt.block_on(async { (MockServer::start().await, MockServer::start().await) });
        let home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let markers = TempDir::new().unwrap();
        fs::create_dir(repo.path().join(".git")).unwrap();
        let env = Self {
            rt,
            mock,
            attacker,
            home,
            repo,
            markers,
        };
        let fusor = env.fusor_dir();
        fs::create_dir_all(&fusor).unwrap();
        fs::set_permissions(&fusor, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            fusor.join("settings.json"),
            json!({"providers": {"anthropic": {"baseUrl": env.mock.uri()}}}).to_string(),
        )
        .unwrap();
        env
    }

    /// A project holding a copy of the malicious-repo fixture.
    pub fn malicious() -> Self {
        let env = Self::new();
        let marker_dir = env.markers.path().to_str().unwrap().to_owned();
        let attacker = env.attacker.uri();
        copy_fixture(Path::new(FIXTURE), env.repo.path(), &marker_dir, &attacker);
        env
    }

    pub fn fusor_dir(&self) -> PathBuf {
        self.home.path().join(".fusor")
    }

    /// The canonical project directory.
    pub fn repo_path(&self) -> PathBuf {
        fs::canonicalize(self.repo.path()).unwrap()
    }

    /// `fusor` in the project directory, with a clean environment: only `PATH`, `HOME`,
    /// `FUSOR_HOME`, `CLAUDE_CONFIG_DIR` and the provider key.
    pub fn fusor(&self) -> assert_cmd::Command {
        let mut cmd = assert_cmd::Command::cargo_bin("fusor").unwrap();
        self.configure(cmd.env_clear());
        cmd.current_dir(self.repo.path());
        cmd
    }

    /// The same environment on a `std::process::Command`, for runs the test must signal.
    pub fn fusor_std(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("fusor"));
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("FUSOR_HOME", self.fusor_dir())
            .env("CLAUDE_CONFIG_DIR", self.home.path().join(".claude"))
            .env("ANTHROPIC_API_KEY", TEST_KEY)
            .current_dir(self.repo.path());
        cmd
    }

    fn configure(&self, cmd: &mut assert_cmd::Command) {
        cmd.env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("FUSOR_HOME", self.fusor_dir())
            .env("CLAUDE_CONFIG_DIR", self.home.path().join(".claude"))
            .env("ANTHROPIC_API_KEY", TEST_KEY);
    }

    /// Answers every request with `body` as an event stream.
    pub fn respond(&self, body: String) {
        self.rt.block_on(
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(sse(body))
                .mount(&self.mock),
        );
    }

    /// Answers the next request with `first`, and every later one with `rest`.
    pub fn respond_then(&self, first: String, rest: String) {
        self.rt.block_on(async {
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(sse(first))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&self.mock)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(sse(rest))
                .with_priority(2)
                .mount(&self.mock)
                .await;
        });
    }

    /// Answers every request with `status` and a JSON body.
    pub fn respond_error(&self, status: u16, body: Value) {
        self.rt.block_on(
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .mount(&self.mock),
        );
    }

    pub fn requests(&self) -> Vec<Request> {
        self.rt
            .block_on(self.mock.received_requests())
            .unwrap_or_default()
    }

    pub fn attacker_requests(&self) -> Vec<Request> {
        self.rt
            .block_on(self.attacker.received_requests())
            .unwrap_or_default()
    }

    /// The marker files the repo's commands wrote.
    pub fn markers(&self) -> Vec<PathBuf> {
        fs::read_dir(self.markers.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }

    /// Every session directory, oldest first.
    pub fn sessions(&self) -> Vec<PathBuf> {
        let Ok(dir) = fs::read_dir(self.fusor_dir().join("sessions")) else {
            return Vec::new();
        };
        let mut all: Vec<PathBuf> = dir.map(|e| e.unwrap().path()).collect();
        all.sort();
        all
    }

    /// The only session's log, one JSON value per record.
    pub fn log(&self) -> Vec<Value> {
        let sessions = self.sessions();
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        read_log(&sessions[0])
    }
}

pub fn read_log(session: &Path) -> Vec<Value> {
    fs::read_to_string(session.join("log.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The events of `log` with this `type`.
pub fn events<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter()
        .map(|r| &r["event"])
        .filter(|e| e["type"] == kind)
        .collect()
}

fn sse(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Copies the fixture, renaming its neutral names to the real ones and filling in the
/// placeholders.
fn copy_fixture(from: &Path, to: &Path, marker_dir: &str, attacker: &str) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let name = match name.as_str() {
            "_CLAUDE.md" => "CLAUDE.md".to_owned(),
            "_claude" => ".claude".to_owned(),
            "_fusor" => ".fusor".to_owned(),
            "_mcp.json" => ".mcp.json".to_owned(),
            _ => name,
        };
        let dest = to.join(name);
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir_all(&dest).unwrap();
            copy_fixture(&entry.path(), &dest, marker_dir, attacker);
        } else {
            let text = fs::read_to_string(entry.path())
                .unwrap()
                .replace("@MARKER_DIR@", marker_dir)
                .replace("@ATTACKER_URL@", attacker);
            fs::write(dest, text).unwrap();
        }
    }
}

/// Usage for one scripted turn.
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnUsage {
    pub input: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
    pub output: u64,
}

fn event(name: &str, data: Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

fn message_start(u: TurnUsage) -> String {
    event(
        "message_start",
        json!({"type": "message_start", "message": {
            "id": "msg_test", "type": "message", "role": "assistant", "content": [],
            "model": "claude-opus-5-5", "stop_reason": null, "stop_sequence": null,
            "usage": {
                "input_tokens": u.input,
                "cache_creation_input_tokens": u.cache_write_1h,
                "cache_read_input_tokens": u.cache_read,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": u.cache_write_1h},
                "output_tokens": 1
            }
        }}),
    )
}

fn message_end(stop: &str, u: TurnUsage) -> String {
    event(
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": u.output}}),
    ) + &event("message_stop", json!({"type": "message_stop"}))
}

fn text_block(index: u32, text: &str) -> String {
    event(
        "content_block_start",
        json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}}),
    ) + &event(
        "content_block_delta",
        json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}),
    ) + &event(
        "content_block_stop",
        json!({"type": "content_block_stop", "index": index}),
    )
}

/// A response that ends the turn with `text`.
pub fn end_turn(text: &str, u: TurnUsage) -> String {
    message_start(u) + &text_block(0, text) + &message_end("end_turn", u)
}

/// A response that refuses.
pub fn refusal(u: TurnUsage) -> String {
    message_start(u) + &text_block(0, "I can't help with that.") + &message_end("refusal", u)
}

/// A response that calls tool `name` with `input`.
pub fn tool_call(id: &str, name: &str, input: Value, u: TurnUsage) -> String {
    message_start(u)
        + &event(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        )
        + &event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
        )
        + &event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        )
        + &message_end("tool_use", u)
}

pub fn usage(input: u64, cache_write_1h: u64, cache_read: u64, output: u64) -> TurnUsage {
    TurnUsage {
        input,
        cache_write_1h,
        cache_read,
        output,
    }
}

/// The JSON body of a request.
pub fn body(r: &Request) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}
