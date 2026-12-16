use std::path::PathBuf;
use std::time::Duration;

use fusor_protocol::{
    CacheIntent, CacheTier, ContentBlock, Effort, ErrorClass, Message, Role, StopReason, ToolSpec,
    Usage,
};
use fusor_provider::anthropic::{
    AnthropicProvider, DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT, build_body, parse_prefix,
    prefix_bytes,
};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent, SystemBlock};
use futures::StreamExt;
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use url::Url;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_KEY: &str = "sk-ant-test-key";

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.to_owned(),
        extra: Map::new(),
    }
}

fn user(s: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![text(s)],
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("The {name} tool."),
        input_schema: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    }
}

fn req(effort: Effort, intent: CacheIntent) -> ModelRequest {
    ModelRequest {
        model: "claude-opus-5-5".to_owned(),
        system: vec![
            SystemBlock {
                text: "You are Fusor.".to_owned(),
                cache: false,
            },
            SystemBlock {
                text: "Project instructions.".to_owned(),
                cache: true,
            },
        ],
        messages: vec![user("Read src/main.rs")],
        origins: Vec::new(),
        tools: vec![tool("read"), tool("write")],
        max_tokens: 64000,
        effort,
        cache_intent: intent,
        session_key: None,
    }
}

fn req_with(effort: Effort) -> ModelRequest {
    req(effort, CacheIntent::Long)
}

#[test]
fn body_has_adaptive_thinking_explicit_effort_and_no_banned_fields() {
    let b = build_body(&req_with(Effort::High));
    assert_eq!(b["thinking"], json!({"type":"adaptive"}));
    assert_eq!(b["output_config"]["effort"], "high");
    for k in ["temperature", "top_p", "top_k", "tool_choice", "fallbacks"] {
        assert!(b.get(k).is_none(), "{k}");
    }
    assert!(b["thinking"].get("budget_tokens").is_none());
    assert_eq!(b["model"], "claude-opus-5-5");
    assert_eq!(b["max_tokens"], 64000);
    assert_eq!(b["stream"], true);
    assert_eq!(
        b["messages"],
        json!([{"role":"user","content":[{"type":"text","text":"Read src/main.rs"}]}])
    );
}

#[test]
fn effort_is_sent_for_every_level() {
    for (effort, wire) in [
        (Effort::Low, "low"),
        (Effort::Medium, "medium"),
        (Effort::High, "high"),
        (Effort::XHigh, "xhigh"),
        (Effort::Max, "max"),
    ] {
        assert_eq!(
            build_body(&req_with(effort))["output_config"]["effort"],
            wire
        );
    }
}

#[test]
fn cached_system_blocks_and_tail_carry_the_ttl() {
    for (intent, wire) in [(CacheIntent::Long, "1h"), (CacheIntent::Short, "5m")] {
        let b = build_body(&req(Effort::Medium, intent));
        let marker = json!({"type":"ephemeral","ttl":wire});
        assert_eq!(b["cache_control"], marker);
        let system = b["system"].as_array().unwrap();
        assert_eq!(system.len(), 2);
        assert_eq!(
            system[0],
            json!({"type":"text","text":"You are Fusor."}),
            "uncached block has no cache_control"
        );
        assert_eq!(
            system[1],
            json!({"type":"text","text":"Project instructions.","cache_control":marker})
        );
    }
}

#[test]
fn tools_stream_eagerly() {
    let b = build_body(&req_with(Effort::Medium));
    let tools = b["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    for t in tools {
        assert_eq!(t["eager_input_streaming"], true, "{t}");
    }
    assert_eq!(tools[0]["name"], "read");
    assert_eq!(tools[1]["name"], "write");
    assert_eq!(tools[0]["input_schema"]["required"], json!(["path"]));
}

#[test]
fn prefix_bytes_ignore_messages_and_effort() {
    let a = req(Effort::High, CacheIntent::Long);
    let mut b = req(Effort::Low, CacheIntent::Long);
    b.messages.push(Message {
        role: Role::Assistant,
        content: vec![text("Done.")],
    });
    b.messages.push(user("Thanks"));
    assert_eq!(prefix_bytes(&a), prefix_bytes(&b));
}

#[test]
fn prefix_bytes_are_the_tools_and_system_as_sent() {
    let r = req_with(Effort::Medium);
    let body = build_body(&r);
    let prefix: Value = serde_json::from_slice(&prefix_bytes(&r)).unwrap();
    assert_eq!(
        prefix,
        json!({"tools": body["tools"], "system": body["system"]})
    );
    // Byte-exact: the compact serialization of each field as it appears in the body.
    let sent = serde_json::to_string(&body).unwrap();
    let prefix_text = String::from_utf8(prefix_bytes(&r)).unwrap();
    let tools = serde_json::to_string(&body["tools"]).unwrap();
    let system = serde_json::to_string(&body["system"]).unwrap();
    assert!(sent.contains(&tools) && prefix_text.contains(&tools));
    assert!(sent.contains(&system) && prefix_text.contains(&system));
}

#[test]
fn parse_prefix_inverts_prefix_bytes() {
    for intent in [CacheIntent::Long, CacheIntent::Short] {
        let r = req(Effort::Medium, intent);
        assert_eq!(
            parse_prefix(&prefix_bytes(&r)).unwrap(),
            (r.system.clone(), r.tools.clone())
        );
    }
}

#[test]
fn parse_prefix_rejects_garbage() {
    assert!(parse_prefix(b"not json").is_err());
}

#[test]
fn mid_conversation_system_message_uses_documented_shape() {
    // The Messages API reference documents `SystemMessageParam` as a message with
    // `role: "system"` and `content: string or array of TextBlockParam`:
    // https://platform.claude.com/docs/en/api/messages (section "System Message Param").
    let mut r = req_with(Effort::Medium);
    r.messages.push(Message {
        role: Role::System,
        content: vec![text("Rules for src/ now apply.")],
    });
    let b = build_body(&r);
    assert_eq!(
        b["messages"][1],
        json!({"role":"system","content":[{"type":"text","text":"Rules for src/ now apply."}]})
    );
}

fn fixture(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests/fixtures/anthropic", name]
        .iter()
        .collect();
    std::fs::read_to_string(p).unwrap()
}

/// Where the mock server is reached and what the request must look like.
struct Endpoint {
    /// Appended to the mock server's URI to form the provider's base URL.
    base_suffix: &'static str,
    /// The path the request must arrive at.
    path: &'static str,
    /// A query parameter the request must carry.
    query: Option<(&'static str, &'static str)>,
    /// A read timeout in place of the default.
    read_timeout: Option<Duration>,
}

const PLAIN: Endpoint = Endpoint {
    base_suffix: "",
    path: "/v1/messages",
    query: None,
    read_timeout: None,
};

/// Serves `response` from a mock Messages endpoint that requires the documented headers,
/// and collects everything the provider's stream yields.
async fn run_at(
    at: Endpoint,
    response: ResponseTemplate,
) -> Result<Vec<Result<StreamEvent, ProviderError>>, ProviderError> {
    let server = MockServer::start().await;
    let mut mock = Mock::given(method("POST"))
        .and(path(at.path))
        .and(header("x-api-key", TEST_KEY))
        .and(header("anthropic-version", "2026-10-21"))
        .and(header("content-type", "application/json"));
    if let Some((k, v)) = at.query {
        mock = mock.and(query_param(k, v));
    }
    mock.respond_with(response).expect(1).mount(&server).await;
    let base = Url::parse(&format!("{}{}", server.uri(), at.base_suffix)).unwrap();
    let key = SecretString::from(TEST_KEY);
    let provider = match at.read_timeout {
        Some(read) => AnthropicProvider::with_timeouts(base, key, DEFAULT_CONNECT_TIMEOUT, read),
        None => AnthropicProvider::new(base, key),
    };
    let stream = provider.stream(&req_with(Effort::Medium)).await?;
    Ok(stream.collect().await)
}

async fn run_with(
    response: ResponseTemplate,
) -> Result<Vec<Result<StreamEvent, ProviderError>>, ProviderError> {
    run_at(PLAIN, response).await
}

/// A 200 event-stream response. `set_body_raw` sets the content type; `set_body_string`
/// would overwrite it with `text/plain`.
fn sse(body: impl Into<String>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into(), "text/event-stream")
}

async fn run_fixture(name: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    run_with(sse(fixture(name))).await.unwrap()
}

#[tokio::test]
async fn sse_fixture_yields_blocks_and_merged_usage() {
    let events = run_fixture("tool_turn.sse").await;
    let events: Vec<StreamEvent> = events.into_iter().map(Result::unwrap).collect();

    let thinking = ContentBlock::Thinking {
        thinking: String::new(),
        signature: "EqQBCgIYAhIM1gbcDa9GJwZA2b3hGgxBdjrkzLoky3dl1pkiMOYds+/==".to_owned(),
        extra: Map::new(),
    };
    let mut tool_extra = Map::new();
    tool_extra.insert("caller".to_owned(), json!({"type":"direct"}));
    let tool_use = ContentBlock::ToolUse {
        id: "toolu_fixture_01".to_owned(),
        name: "read".to_owned(),
        input: json!({"path":"src/main.rs"}),
        extra: tool_extra,
    };
    let expected_usage = Usage {
        input: 12,
        cache_read: 40000,
        output: 310,
        ..Usage::with_write(CacheTier::H1, 1800)
    };

    assert_eq!(
        events,
        vec![
            StreamEvent::BlockDone(thinking.clone()),
            StreamEvent::TextDelta("Reading the ".to_owned()),
            StreamEvent::TextDelta("file.".to_owned()),
            StreamEvent::BlockDone(text("Reading the file.")),
            StreamEvent::BlockDone(tool_use.clone()),
            StreamEvent::Done {
                stop: StopReason::ToolUse,
                usage: expected_usage,
                message: Message {
                    role: Role::Assistant,
                    content: vec![thinking, text("Reading the file."), tool_use],
                },
            },
        ]
    );
}

#[tokio::test]
async fn truncated_tool_input_json_is_an_error_not_a_call() {
    let events = run_fixture("truncated_tool_input.sse").await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::BlockDone(ContentBlock::ToolUse { .. })))),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::Done { .. })))
    );
    let last = events.last().expect("stream yields an error");
    let err = last.as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::Dropped);
    assert_eq!(err.status, None);
}

#[tokio::test]
async fn invalid_tool_input_json_becomes_error_tool_input() {
    let events = run_fixture("invalid_tool_input.sse").await;
    let events: Vec<StreamEvent> = events.into_iter().map(Result::unwrap).collect();
    let tool_use = ContentBlock::ToolUse {
        id: "toolu_fixture_03".to_owned(),
        name: "read".to_owned(),
        input: json!({"__invalid_json__": "{\"path\": \"src/main.rs\""}),
        extra: Map::new(),
    };
    assert_eq!(events[0], StreamEvent::BlockDone(tool_use.clone()));
    let StreamEvent::Done { stop, message, .. } = &events[1] else {
        panic!("{events:?}");
    };
    assert_eq!(*stop, StopReason::ToolUse);
    assert_eq!(message.content, vec![tool_use]);
    assert_eq!(events.len(), 2);
}

#[tokio::test]
async fn refusal_stop_reason_is_surfaced() {
    let events = run_fixture("refusal.sse").await;
    let Some(Ok(StreamEvent::Done { stop, usage, .. })) = events.last() else {
        panic!("{events:?}");
    };
    assert_eq!(*stop, StopReason::Refusal);
    assert_eq!(usage.input, 30);
    assert_eq!(usage.output, 4);
}

const START_USAGE_LINE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";

#[tokio::test]
async fn stream_error_event_keeps_the_raw_envelope_and_the_usage() {
    let error_data =
        r#"{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}"#;
    let body = format!("{START_USAGE_LINE}event: error\ndata: {error_data}\n\n");
    let events = run_with(sse(body)).await.unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    let err = events[0].as_ref().unwrap_err();
    // The same envelope as an HTTP error body, so Task 6 classifies both alike.
    assert_eq!(err.message.as_ref(), error_data);
    assert_eq!(err.status, None);
    assert_eq!(
        err.usage,
        Some(Usage {
            input: 1,
            output: 1,
            ..Usage::default()
        })
    );
}

#[tokio::test]
async fn drop_after_message_start_carries_the_billed_usage() {
    let events = run_fixture("truncated_tool_input.sse").await;
    let err = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::Dropped);
    assert_eq!(
        err.usage,
        Some(Usage {
            input: 12,
            output: 1,
            ..Usage::default()
        })
    );
}

#[tokio::test]
async fn cache_writes_without_a_ttl_breakdown_go_to_the_request_ttl() {
    // req_with uses CacheIntent::Long.
    let start = r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"cache_creation_input_tokens":1800,"cache_read_input_tokens":0,"cache_creation":null,"output_tokens":1}}}"#;
    let body = format!(
        "event: message_start\ndata: {start}\n\n\
event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":2}}}}\n\n\
event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let events = run_with(sse(body)).await.unwrap();
    let Some(Ok(StreamEvent::Done { usage, .. })) = events.last() else {
        panic!("{events:?}");
    };
    assert_eq!(
        *usage,
        Usage {
            input: 3,
            output: 2,
            ..Usage::with_write(CacheTier::H1, 1800)
        }
    );
}

#[tokio::test]
async fn non_event_stream_success_is_invalid() {
    let resp = ResponseTemplate::new(200)
        .insert_header("content-type", "application/json")
        .set_body_string(r#"{"type":"message"}"#);
    let err = run_with(resp).await.unwrap_err();
    assert_eq!(err.class, ErrorClass::Invalid);
    assert_eq!(err.status, Some(200));
    assert_eq!(err.usage, None);
}

#[tokio::test]
async fn read_timeout_is_a_dropped_transport_error() {
    let at = Endpoint {
        read_timeout: Some(Duration::from_millis(200)),
        ..PLAIN
    };
    let resp = sse(fixture("tool_turn.sse")).set_delay(Duration::from_secs(3));
    let err = match run_at(at, resp).await {
        Err(e) => e,
        Ok(events) => events
            .into_iter()
            .find_map(Result::err)
            .expect("the stalled response must time out"),
    };
    assert_eq!(err.class, ErrorClass::Dropped, "{err:?}");
}

#[test]
fn default_timeouts() {
    assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(30));
    assert_eq!(DEFAULT_READ_TIMEOUT, Duration::from_secs(300));
}

#[tokio::test]
async fn base_url_path_prefix_is_kept() {
    for suffix in ["/proxy", "/proxy/"] {
        let at = Endpoint {
            base_suffix: suffix,
            path: "/proxy/v1/messages",
            ..PLAIN
        };
        let events = run_at(at, sse(fixture("refusal.sse"))).await.unwrap();
        assert!(
            matches!(events.last(), Some(Ok(StreamEvent::Done { .. }))),
            "{suffix}"
        );
    }
}

#[tokio::test]
async fn base_url_query_is_kept() {
    let at = Endpoint {
        base_suffix: "/proxy?team=fusor",
        path: "/proxy/v1/messages",
        query: Some(("team", "fusor")),
        ..PLAIN
    };
    let events = run_at(at, sse(fixture("refusal.sse"))).await.unwrap();
    assert!(matches!(events.last(), Some(Ok(StreamEvent::Done { .. }))));
}

#[tokio::test]
async fn http_error_is_provisionally_invalid_with_status() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#;
    let err = match run_with(ResponseTemplate::new(400).set_body_string(body)).await {
        Err(e) => e,
        Ok(events) => panic!("expected an error, got {events:?}"),
    };
    assert_eq!(err.class, ErrorClass::Invalid);
    assert_eq!(err.status, Some(400));
    assert!(err.message.contains("invalid_request_error"), "{err:?}");
    assert!(!err.message.contains(TEST_KEY));
    assert_eq!(err.usage, None);
}

#[test]
fn provider_debug_does_not_print_the_key() {
    let p = AnthropicProvider::new(
        Url::parse("https://api.anthropic.com").unwrap(),
        SecretString::from(TEST_KEY),
    );
    assert!(!format!("{p:?}").contains(TEST_KEY));
}

// Live tests. They run only with `cargo test -p fusor-provider --test anthropic -- --ignored`
// and `ANTHROPIC_API_KEY` set, and cost a few cents together.

const LIVE_MODEL: &str = "claude-opus-5-5";

fn live_key() -> SecretString {
    SecretString::from(
        std::env::var("ANTHROPIC_API_KEY").expect("live tests need ANTHROPIC_API_KEY set"),
    )
}

fn live_provider() -> AnthropicProvider {
    AnthropicProvider::new(Url::parse("https://api.anthropic.com").unwrap(), live_key())
}

fn live_request(effort: Effort, messages: Vec<Message>) -> ModelRequest {
    // Long enough to pass the minimum cacheable prefix.
    let filler = "Fusor is a terminal coding agent. It edits files and runs commands. ".repeat(400);
    ModelRequest {
        model: LIVE_MODEL.to_owned(),
        system: vec![SystemBlock {
            text: format!("You are a test assistant.\n\n{filler}"),
            cache: true,
        }],
        messages,
        origins: Vec::new(),
        tools: vec![tool("read")],
        max_tokens: 2048,
        effort,
        cache_intent: CacheIntent::Long,
        session_key: None,
    }
}

/// Replaces values that identify the account or the request with placeholders.
fn scrub(sse: &str) -> String {
    let mut out = String::new();
    for line in sse.lines() {
        if let Some(data) = line.strip_prefix("data: ")
            && let Ok(mut v) = serde_json::from_str::<Value>(data)
        {
            scrub_value(&mut v);
            out.push_str("data: ");
            out.push_str(&serde_json::to_string(&v).unwrap());
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn scrub_value(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, val) in m.iter_mut() {
                match (k.as_str(), &*val) {
                    ("id", Value::String(s)) if s.starts_with("msg_") => {
                        *val = json!("msg_scrubbed")
                    }
                    ("signature", Value::String(_)) => *val = json!("scrubbed-signature"),
                    _ => scrub_value(val),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(scrub_value),
        _ => {}
    }
}

#[tokio::test]
#[ignore = "calls the live Anthropic API; needs ANTHROPIC_API_KEY"]
async fn live_call_records_fixture() {
    let r = live_request(
        Effort::Low,
        vec![user(
            "Call the read tool on src/main.rs. Do not answer in text first.",
        )],
    );
    let resp = reqwest::Client::new()
        .post("https://api.anthropic.com/v1/messages")
        .header(
            "x-api-key",
            secrecy::ExposeSecret::expose_secret(&live_key()),
        )
        .header("anthropic-version", "2026-10-21")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&build_body(&r)).unwrap())
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let raw = scrub(&resp.text().await.unwrap());
    let out: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests/fixtures/anthropic",
        "live_recorded.sse",
    ]
    .iter()
    .collect();
    std::fs::write(&out, &raw).unwrap();

    // The recorded stream must parse through the same path as the hand-built fixtures.
    let events = run_with(sse(raw)).await.unwrap();
    let Some(Ok(StreamEvent::Done { usage, message, .. })) = events.last() else {
        panic!("{events:?}");
    };
    eprintln!("recorded {} ; usage {usage:?}", out.display());
    assert!(!message.content.is_empty());
}

/// The conversation the agent sends after a tool call loads nested instructions: the
/// tool-result user turn, then a system-role message carrying them, ending the request.
fn mid_conversation_system_request() -> ModelRequest {
    ModelRequest {
        model: "claude-haiku-5-5".to_owned(),
        system: vec![SystemBlock {
            text: "You are a test assistant.".to_owned(),
            cache: false,
        }],
        messages: vec![
            user("Read notes.txt, then tell me what it says."),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "toolu_01".to_owned(),
                    name: "read".to_owned(),
                    input: json!({"path": "notes.txt"}),
                    extra: Map::new(),
                }],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "toolu_01".to_owned(),
                    content: "The meeting is at noon.".to_owned(),
                    is_error: false,
                    extra: Map::new(),
                }],
            },
            Message {
                role: Role::System,
                content: vec![text("Answer in exactly three words.")],
            },
        ],
        origins: Vec::new(),
        tools: vec![tool("read")],
        max_tokens: 256,
        effort: Effort::Low,
        cache_intent: CacheIntent::Short,
        session_key: None,
    }
}

#[test]
fn system_message_follows_the_tool_result_turn() {
    // The live API accepts `role: "system"` only after a user message (or an assistant
    // message ending in a server tool result); this is the position the agent uses.
    let b = build_body(&mid_conversation_system_request());
    assert_eq!(b["messages"][2]["role"], "user");
    assert_eq!(b["messages"][2]["content"][0]["type"], "tool_result");
    assert_eq!(
        b["messages"][3],
        json!({"role": "system", "content": [
            {"type": "text", "text": "Answer in exactly three words."}
        ]})
    );
    assert_eq!(b["messages"].as_array().unwrap().len(), 4);
}

/// The follow-up request: the first one's history, the assistant's reply to it and a new
/// user turn, so the system-role message sits in the middle of the history.
fn mid_conversation_follow_up(reply: Message) -> ModelRequest {
    let mut r = mid_conversation_system_request();
    r.messages.push(reply);
    r.messages.push(user("And when is the meeting?"));
    r
}

/// The final message of a recorded stream.
async fn recorded_reply(name: &str) -> (StopReason, Message) {
    let events = run_with(sse(fixture(name))).await.unwrap();
    let Some(Ok(StreamEvent::Done { message, stop, .. })) = events.last() else {
        panic!("{events:?}");
    };
    (stop.clone(), message.clone())
}

fn has_text(m: &Message) -> bool {
    m.content
        .iter()
        .any(|b| matches!(b, ContentBlock::Text { .. }))
}

#[tokio::test]
async fn recorded_mid_conversation_system_replies_parse() {
    let (stop, first) = recorded_reply("live_mid_conversation_system.sse").await;
    assert_eq!(stop, StopReason::EndTurn);
    assert!(has_text(&first), "{first:?}");
    let (stop, second) = recorded_reply("live_mid_conversation_system_follow_up.sse").await;
    assert_eq!(stop, StopReason::EndTurn);
    assert!(has_text(&second), "{second:?}");

    // The follow-up replays the system message between the tool-result turn and the
    // assistant's reply, as the agent's history holds it.
    let b = build_body(&mid_conversation_follow_up(first));
    let roles: Vec<&str> = b["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["user", "assistant", "user", "system", "assistant", "user"]
    );
}

/// Posts `r` to the live API and returns the raw stream; fails on an error status.
async fn post_live(r: &ModelRequest) -> String {
    let resp = reqwest::Client::new()
        .post("https://api.anthropic.com/v1/messages")
        .header(
            "x-api-key",
            secrecy::ExposeSecret::expose_secret(&live_key()),
        )
        .header("anthropic-version", "2026-10-21")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&build_body(r)).unwrap())
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let raw = resp.text().await.unwrap();
    assert!(status.is_success(), "{status}: {raw}");
    raw
}

/// Writes `raw`, scrubbed, as fixture `name` and returns the reply it holds, from the
/// unscrubbed stream so a thinking signature stays valid for a follow-up.
async fn record_live(raw: String, name: &str) -> Message {
    let out: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests/fixtures/anthropic", name]
        .iter()
        .collect();
    std::fs::write(&out, scrub(&raw)).unwrap();
    let events = run_with(sse(raw)).await.unwrap();
    let Some(Ok(StreamEvent::Done { usage, message, .. })) = events.last() else {
        panic!("{events:?}");
    };
    eprintln!("recorded {} ; usage {usage:?}", out.display());
    message.clone()
}

#[tokio::test]
#[ignore = "calls the live Anthropic API; needs ANTHROPIC_API_KEY"]
async fn live_mid_conversation_system_message() {
    let r = mid_conversation_system_request();
    let reply = record_live(post_live(&r).await, "live_mid_conversation_system.sse").await;
    let r = mid_conversation_follow_up(reply);
    record_live(
        post_live(&r).await,
        "live_mid_conversation_system_follow_up.sse",
    )
    .await;
}

#[tokio::test]
#[ignore = "calls the live Anthropic API; needs ANTHROPIC_API_KEY"]
async fn live_effort_change_keeps_cache() {
    let p = live_provider();
    let padding =
        "This line pads the conversation so its cached share is easy to see. ".repeat(300);
    let messages = vec![
        user(&format!("Remember this text.\n\n{padding}")),
        Message {
            role: Role::Assistant,
            content: vec![text("Noted.")],
        },
        user("Reply with the single word: ok."),
    ];

    async fn usage_of(p: &AnthropicProvider, r: &ModelRequest) -> Usage {
        let events: Vec<_> = p.stream(r).await.unwrap().collect().await;
        match events.last() {
            Some(Ok(StreamEvent::Done { usage, .. })) => *usage,
            other => panic!("{other:?}"),
        }
    }

    let high = usage_of(&p, &live_request(Effort::High, messages.clone())).await;
    let low = usage_of(&p, &live_request(Effort::Low, messages)).await;
    let cached_at_high = high.cache_read + high.cache_writes.total();
    let covers_messages = low.cache_read >= cached_at_high;
    eprintln!("EFFORT_CHANGE_CACHE high={high:?} low={low:?} covers_messages={covers_messages}");
    assert!(low.cache_read > 0, "the prefix at least is cached: {low:?}");
}
