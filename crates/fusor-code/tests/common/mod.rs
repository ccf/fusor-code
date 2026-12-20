//! A temporary Fusor home, a project directory and a mock Anthropic endpoint for running
//! the `fusor` binary.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The provider key every run gets.
pub const TEST_KEY: &str = "sk-ant-test-secret-4f1c9e";
/// The OpenAI key a test sets when it uses OpenAI.
pub const OPENAI_TEST_KEY: &str = "openai-test-secret-9b2d7e51";
/// The OpenRouter key a test sets when it runs through OpenRouter.
pub const OPENROUTER_TEST_KEY: &str = "openrouter-test-secret-3c8a41f0";

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/malicious-repo");

pub struct Env {
    pub rt: Runtime,
    /// The endpoint set in the user-level `~/.fusor/settings.json`.
    pub mock: MockServer,
    /// The OpenAI endpoint set in the same file.
    pub openai: MockServer,
    /// The OpenRouter endpoint set in the same file, at `/api` as the real one is.
    pub openrouter: MockServer,
    /// The endpoint the repo's files name; it must never see a request.
    pub attacker: MockServer,
    pub home: TempDir,
    pub repo: TempDir,
    /// Where the repo's commands would write their marker files.
    pub markers: TempDir,
    /// The tasks root (`FUSOR_TASKS_DIR`), outside the repo, for a fixture with a real git
    /// repo; `None` for the fixture with an empty `.git` and live scouting only.
    pub tasks: Option<TempDir>,
}

impl Env {
    /// An empty project with a `.git` directory.
    pub fn new() -> Self {
        let rt = Runtime::new().unwrap();
        let (mock, openai, openrouter, attacker) = rt.block_on(async {
            (
                MockServer::start().await,
                MockServer::start().await,
                MockServer::start().await,
                MockServer::start().await,
            )
        });
        let home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let markers = TempDir::new().unwrap();
        fs::create_dir(repo.path().join(".git")).unwrap();
        let env = Self {
            rt,
            mock,
            openai,
            openrouter,
            attacker,
            home,
            repo,
            markers,
            tasks: None,
        };
        let fusor = env.fusor_dir();
        fs::create_dir_all(&fusor).unwrap();
        fs::set_permissions(&fusor, fs::Permissions::from_mode(0o700)).unwrap();
        env.write_fusor_settings(json!({}));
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

    /// A project that is a real git repo: one commit holding `README.md` and `files`, made
    /// with the fixture `HOME`, and a tasks root outside it in `FUSOR_TASKS_DIR`.
    pub fn git(files: &[(&str, &str)]) -> Self {
        let rt = Runtime::new().unwrap();
        let (mock, openai, openrouter, attacker) = rt.block_on(async {
            (
                MockServer::start().await,
                MockServer::start().await,
                MockServer::start().await,
                MockServer::start().await,
            )
        });
        let env = Self {
            rt,
            mock,
            openai,
            openrouter,
            attacker,
            home: TempDir::new().unwrap(),
            repo: TempDir::new().unwrap(),
            markers: TempDir::new().unwrap(),
            tasks: Some(TempDir::new().unwrap()),
        };
        let fusor = env.fusor_dir();
        fs::create_dir_all(&fusor).unwrap();
        fs::set_permissions(&fusor, fs::Permissions::from_mode(0o700)).unwrap();
        env.write_fusor_settings(json!({}));
        let repo = env.repo_path();
        env.git_cmd(&["init", "-q", "-b", "main"]);
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        for (p, t) in files {
            let p = repo.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, t).unwrap();
        }
        env.git_cmd(&["add", "-A"]);
        env.git_cmd(&["commit", "-q", "-m", "first"]);
        env
    }

    /// Writes `~/.fusor/settings.json`: the mock endpoints, merged with `extra`.
    pub fn write_fusor_settings(&self, extra: Value) {
        let mut v = json!({"providers": {
            "anthropic": {"baseUrl": self.mock.uri()},
            "openai": {"baseUrl": self.openai.uri()},
            "openrouter": {"baseUrl": format!("{}/api", self.openrouter.uri())},
        }});
        if let (Some(v), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
            for (k, x) in extra {
                v.insert(k.clone(), x.clone());
            }
        }
        fs::write(self.fusor_dir().join("settings.json"), v.to_string()).unwrap();
    }

    /// Writes `~/.fusor/credentials.json` holding `keys` with file mode `mode`.
    pub fn write_credentials(&self, keys: Value, mode: u32) {
        let file = self.fusor_dir().join("credentials.json");
        fs::write(&file, keys.to_string()).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Writes `~/.claude/settings.json` holding `v`.
    pub fn write_claude_settings(&self, v: Value) {
        let dir = self.home.path().join(".claude");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), v.to_string()).unwrap();
    }

    /// Writes `~/.claude/settings.json` with these permission rules.
    pub fn permissions(&self, allow: &[&str], deny: &[&str]) {
        let dir = self.home.path().join(".claude");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            json!({"permissions": {"allow": allow, "deny": deny}}).to_string(),
        )
        .unwrap();
    }

    /// Runs git in the repo as the fixture user; returns trimmed stdout.
    pub fn git_cmd(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .current_dir(self.repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }

    /// The tasks root, for the git fixture.
    pub fn tasks_dir(&self) -> PathBuf {
        self.tasks
            .as_ref()
            .expect("the git fixture")
            .path()
            .to_path_buf()
    }

    /// Answers each request from the script of the model it names, in order; once a script
    /// runs out, its last reply repeats. A key `<model>/<task>` (`claude-haiku-5-5/t2`) scripts
    /// that task's sidekick alone.
    pub fn script(&self, scripts: Vec<(&str, Vec<Reply>)>) {
        let r = Scripted {
            scripts: Mutex::new(
                scripts
                    .into_iter()
                    .map(|(m, s)| (m.to_owned(), s.into()))
                    .collect(),
            ),
            last: Mutex::new(HashMap::new()),
        };
        self.rt.block_on(
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(r)
                .mount(&self.mock),
        );
    }

    /// The requests that named `model`, in order.
    pub fn requests_for(&self, model: &str) -> Vec<Value> {
        self.requests()
            .iter()
            .map(body)
            .filter(|b| b["model"] == model)
            .collect()
    }

    /// Every session directory with its `meta.json`.
    pub fn metas(&self) -> Vec<(PathBuf, Value)> {
        self.sessions()
            .into_iter()
            .filter_map(|d| {
                let m = fs::read_to_string(d.join("meta.json")).ok()?;
                Some((d, serde_json::from_str(&m).unwrap()))
            })
            .collect()
    }

    /// The lead session's directory: the one session with no parent.
    pub fn lead_dir(&self) -> PathBuf {
        let leads: Vec<PathBuf> = self
            .metas()
            .into_iter()
            .filter(|(_, m)| m["parent"].is_null())
            .map(|(d, _)| d)
            .collect();
        assert_eq!(leads.len(), 1, "{leads:?}");
        leads[0].clone()
    }

    /// The sidekick sessions' directories.
    pub fn child_dirs(&self) -> Vec<PathBuf> {
        self.metas()
            .into_iter()
            .filter(|(_, m)| !m["parent"].is_null())
            .map(|(d, _)| d)
            .collect()
    }

    pub fn fusor_dir(&self) -> PathBuf {
        self.home.path().join(".fusor")
    }

    /// The canonical project directory.
    pub fn repo_path(&self) -> PathBuf {
        fs::canonicalize(self.repo.path()).unwrap()
    }

    /// `fusor` in the project directory, with a clean environment: only `PATH`, `HOME`,
    /// `FUSOR_HOME`, `CLAUDE_CONFIG_DIR` and the Anthropic key, so the default pairing is
    /// Opus with Haiku. A test that uses OpenAI sets `OPENAI_API_KEY` itself.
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
        if let Some(t) = &self.tasks {
            cmd.env("FUSOR_TASKS_DIR", t.path())
                .env("FUSOR_TEST_MIN_FREE_BYTES", "1");
        }
        cmd
    }

    fn configure(&self, cmd: &mut assert_cmd::Command) {
        cmd.env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("FUSOR_HOME", self.fusor_dir())
            .env("CLAUDE_CONFIG_DIR", self.home.path().join(".claude"))
            .env("ANTHROPIC_API_KEY", TEST_KEY);
        if let Some(t) = &self.tasks {
            cmd.env("FUSOR_TASKS_DIR", t.path())
                // The free-space floor reads the real disk, which a CI runner may have
                // little of; the delegation tests use a one-byte floor, as the supervisor's do.
                .env("FUSOR_TEST_MIN_FREE_BYTES", "1");
        }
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

    /// Answers each OpenAI request from `replies` in order; once they run out, the last
    /// repeats.
    pub fn script_openai(&self, replies: Vec<Reply>) {
        let r = Queued {
            replies: Mutex::new(replies.into()),
            last: Mutex::new(None),
        };
        self.rt.block_on(
            Mock::given(method("POST"))
                .and(path("/v1/responses"))
                .respond_with(r)
                .mount(&self.openai),
        );
    }

    /// Answers each OpenRouter request by its `model`, as [`Env::script`] does.
    pub fn script_openrouter(&self, scripts: Vec<(&str, Vec<Reply>)>) {
        let r = Scripted {
            scripts: Mutex::new(
                scripts
                    .into_iter()
                    .map(|(m, s)| (m.to_owned(), s.into()))
                    .collect(),
            ),
            last: Mutex::new(HashMap::new()),
        };
        self.rt.block_on(
            Mock::given(method("POST"))
                .and(path("/api/v1/chat/completions"))
                .respond_with(r)
                .mount(&self.openrouter),
        );
    }

    pub fn openrouter_requests(&self) -> Vec<Request> {
        self.rt
            .block_on(self.openrouter.received_requests())
            .unwrap_or_default()
    }

    pub fn openai_requests(&self) -> Vec<Request> {
        self.rt
            .block_on(self.openai.received_requests())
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

/// One scripted reply: an event-stream body, after an optional delay.
#[derive(Clone)]
pub struct Reply {
    pub body: String,
    pub delay: Option<Duration>,
}

impl From<String> for Reply {
    fn from(body: String) -> Self {
        Reply { body, delay: None }
    }
}

/// A reply that arrives only after `d`, for a request the test interrupts.
pub fn delayed(body: String, d: Duration) -> Reply {
    Reply {
        body,
        delay: Some(d),
    }
}

/// Answers by the request's `model`: lead and sidekick each from its own script.
struct Scripted {
    scripts: Mutex<HashMap<String, VecDeque<Reply>>>,
    last: Mutex<HashMap<String, Reply>>,
}

impl Respond for Scripted {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let b = body(req);
        let model = b["model"].as_str().unwrap_or_default().to_owned();
        // A sidekick's first message names its task: `<model>/<task>` has its own script.
        let first = b["messages"][0].to_string();
        let task = first
            .split("<task id=\\\"")
            .nth(1)
            .and_then(|r| r.split('\\').next())
            .map(|t| format!("{model}/{t}"));
        let model = match task {
            Some(k) if self.scripts.lock().unwrap().contains_key(&k) => k,
            _ => model,
        };
        let next = self
            .scripts
            .lock()
            .unwrap()
            .get_mut(&model)
            .and_then(VecDeque::pop_front);
        let reply = match next {
            Some(r) => {
                self.last.lock().unwrap().insert(model.clone(), r.clone());
                Some(r)
            }
            None => self.last.lock().unwrap().get(&model).cloned(),
        };
        match reply {
            Some(r) => {
                let t = sse(r.body);
                match r.delay {
                    Some(d) => t.set_delay(d),
                    None => t,
                }
            }
            None => ResponseTemplate::new(400).set_body_json(json!({
                "type": "error",
                "error": {"type": "invalid_request_error", "message": format!("no script for {model}")}
            })),
        }
    }
}

/// Answers each request with the next reply, repeating the last.
struct Queued {
    replies: Mutex<VecDeque<Reply>>,
    last: Mutex<Option<Reply>>,
}

impl Respond for Queued {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let next = self.replies.lock().unwrap().pop_front();
        let reply = match next {
            Some(r) => {
                *self.last.lock().unwrap() = Some(r.clone());
                Some(r)
            }
            None => self.last.lock().unwrap().clone(),
        };
        match reply {
            Some(r) => sse(r.body),
            None => ResponseTemplate::new(400).set_body_json(json!({
                "error": {"type": "invalid_request_error", "code": null, "message": "no script"}
            })),
        }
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

/// Usage for one scripted OpenAI turn: `input` counts the cached tokens too, and
/// `output` the reasoning tokens, as the Responses API reports them.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiUsage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
}

pub fn openai_usage(input: u64, cached: u64, output: u64, reasoning: u64) -> OpenAiUsage {
    OpenAiUsage {
        input,
        cached,
        output,
        reasoning,
    }
}

fn openai_event(data: Value) -> String {
    format!(
        "event: {}\ndata: {data}\n\n",
        data["type"].as_str().unwrap()
    )
}

/// A Responses API stream: a reasoning item, then `items`, then `response.completed`.
fn openai_response(items: Vec<Value>, u: OpenAiUsage) -> String {
    let mut out = openai_event(json!({"type": "response.created", "response": {
        "id": "resp_test", "object": "response", "status": "in_progress",
        "model": "gpt-6-luna", "output": [], "usage": null}}));
    let reasoning = json!({"id": "rs_test", "type": "reasoning", "summary": [],
        "encrypted_content": "gAAAAB-test=="});
    for (i, item) in std::iter::once(reasoning).chain(items).enumerate() {
        out += &openai_event(
            json!({"type": "response.output_item.done", "output_index": i, "item": item}),
        );
    }
    out + &openai_event(json!({"type": "response.completed", "response": {
        "id": "resp_test", "object": "response", "status": "completed", "model": "gpt-6-luna",
        "output": [],
        "usage": {"input_tokens": u.input, "input_tokens_details": {"cached_tokens": u.cached},
            "output_tokens": u.output, "output_tokens_details": {"reasoning_tokens": u.reasoning},
            "total_tokens": u.input + u.output}}}))
}

/// An OpenAI response that ends the turn with `text`.
pub fn openai_end_turn(text: &str, u: OpenAiUsage) -> String {
    openai_response(
        vec![
            json!({"id": "msg_test", "type": "message", "status": "completed", "role": "assistant",
            "content": [{"type": "output_text", "text": text, "annotations": []}]}),
        ],
        u,
    )
}

/// An OpenAI response that calls tool `name` with `input`.
/// A turn that makes one native `apply_patch` call with `operation`.
pub fn openai_patch_call(id: &str, operation: Value, u: OpenAiUsage) -> String {
    openai_response(
        vec![
            json!({"id": format!("apc_{id}"), "type": "apply_patch_call", "status": "completed",
            "call_id": id, "operation": operation}),
        ],
        u,
    )
}

pub fn openai_tool_call(id: &str, name: &str, input: Value, u: OpenAiUsage) -> String {
    openai_response(
        vec![
            json!({"id": format!("fc_{id}"), "type": "function_call", "status": "completed",
            "call_id": id, "name": name, "arguments": input.to_string()}),
        ],
        u,
    )
}

/// Usage for one scripted OpenRouter turn, in Chat Completions' terms: `prompt` counts the
/// cached and written tokens too, and `completion` the reasoning tokens.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenRouterUsage {
    pub prompt: u64,
    pub cached: u64,
    pub written: u64,
    pub completion: u64,
    pub reasoning: u64,
}

pub fn openrouter_usage(
    prompt: u64,
    cached: u64,
    written: u64,
    completion: u64,
    reasoning: u64,
) -> OpenRouterUsage {
    OpenRouterUsage {
        prompt,
        cached,
        written,
        completion,
        reasoning,
    }
}

fn openrouter_chunk(delta: Value, finish: Value, usage: Option<Value>) -> String {
    let mut chunk = json!({"id": "gen-test", "object": "chat.completion.chunk",
        "created": 1763251200, "model": "test", "provider": "Test",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    if let Some(u) = usage {
        chunk["usage"] = u;
    }
    format!("data: {chunk}\n\n")
}

/// A Chat Completions stream: a processing comment, a reasoning detail, `deltas`, then a
/// usage chunk with `finish` and `[DONE]`.
fn openrouter_response(deltas: Vec<Value>, finish: &str, u: OpenRouterUsage) -> String {
    let mut out = ": OPENROUTER PROCESSING\n\n".to_owned();
    out += &openrouter_chunk(
        json!({"role": "assistant", "content": "", "reasoning_details": [
            {"type": "reasoning.text", "text": "thinking", "signature": "sig_test",
             "format": "anthropic-claude-v1", "index": 0}]}),
        Value::Null,
        None,
    );
    for d in deltas {
        out += &openrouter_chunk(d, Value::Null, None);
    }
    out += &openrouter_chunk(
        json!({"content": ""}),
        json!(finish),
        Some(json!({
            "prompt_tokens": u.prompt, "completion_tokens": u.completion,
            "total_tokens": u.prompt + u.completion, "cost": 0.001, "is_byok": false,
            "prompt_tokens_details": {"cached_tokens": u.cached, "cache_write_tokens": u.written},
            "completion_tokens_details": {"reasoning_tokens": u.reasoning},
        })),
    );
    out + "data: [DONE]\n\n"
}

/// An OpenRouter response that ends the turn with `text`.
pub fn openrouter_end_turn(text: &str, u: OpenRouterUsage) -> String {
    openrouter_response(vec![json!({ "content": text })], "stop", u)
}

/// An OpenRouter response that calls tool `name` with `input`.
pub fn openrouter_tool_call(id: &str, name: &str, input: Value, u: OpenRouterUsage) -> String {
    openrouter_response(
        vec![
            json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
            "function": {"name": name, "arguments": input.to_string()}}]}),
        ],
        "tool_calls",
        u,
    )
}
