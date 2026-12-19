//! The OpenRouter provider, against hand-written SSE fixtures in the documented Chat
//! Completions shapes served by a mock server. No test calls the live API.

use std::path::PathBuf;

use fusor_protocol::{
    CacheIntent, CacheTier, ContentBlock, Effort, ErrorClass, Message, ProviderId, Role,
    StopReason, ToolSpec, Usage,
};
use fusor_provider::errors::classify_openrouter;
use fusor_provider::openrouter::{OpenRouterProvider, build_body};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table, turn_cost};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent, SystemBlock};
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use rust_decimal::Decimal;
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use url::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_KEY: &str = "test-openrouter-key";
const OPUS: &str = "anthropic/claude-opus-5.5";
const LUNA: &str = "openai/gpt-6-luna";

fn fixture(name: &str) -> String {
    let p: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests/fixtures/openrouter",
        name,
    ]
    .iter()
    .collect();
    std::fs::read_to_string(p).unwrap()
}

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.to_owned(),
        extra: Map::new(),
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("The {name} tool."),
        input_schema: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    }
}

fn req(model: &str, intent: CacheIntent, messages: Vec<Message>) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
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
        messages,
        origins: Vec::new(),
        tools: vec![tool("read"), tool("write")],
        max_tokens: 64000,
        effort: Effort::High,
        cache_intent: intent,
        session_key: Some("sess-1".to_owned()),
    }
}

fn first_user() -> Message {
    Message {
        role: Role::User,
        content: vec![text("Read src/main.rs")],
    }
}

async fn server_with(sse: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .and(header(
            "authorization",
            format!("Bearer {TEST_KEY}").as_str(),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(sse.as_bytes().to_vec(), "text/event-stream"),
        )
        .mount(&server)
        .await;
    server
}

fn provider(server: &MockServer, zdr: bool) -> OpenRouterProvider {
    OpenRouterProvider::new(
        Url::parse(&format!("{}/api", server.uri())).unwrap(),
        SecretString::from(TEST_KEY),
        zdr,
    )
}

async fn run(p: &OpenRouterProvider, r: &ModelRequest) -> Vec<Result<StreamEvent, ProviderError>> {
    p.stream(r).await.unwrap().collect().await
}

fn done(events: &[Result<StreamEvent, ProviderError>]) -> (StopReason, Usage, Message) {
    match events.last() {
        Some(Ok(StreamEvent::Done {
            stop,
            usage,
            message,
        })) => (stop.clone(), *usage, message.clone()),
        other => panic!("expected Done, got {other:?}"),
    }
}

/// The one request body the server received.
async fn sent(server: &MockServer) -> Value {
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    serde_json::from_slice(&reqs[0].body).unwrap()
}

#[tokio::test]
async fn openrouter_body_sends_session_id_and_never_order() {
    let server = server_with(&fixture("text_turn.sse")).await;
    let p = provider(&server, false);
    assert_eq!(p.id(), ProviderId::OpenRouter);
    let events = run(&p, &req(OPUS, CacheIntent::Long, vec![first_user()])).await;
    let (stop, _, message) = done(&events);
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(message.content, vec![text("Done.")]);
    let body = sent(&server).await;
    assert_eq!(body["session_id"], "sess-1");
    assert_eq!(body["model"], OPUS);
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], 64000);
    assert_eq!(body["reasoning"], json!({"effort": "high"}));
    assert!(body["provider"].get("order").is_none(), "{body:#}");
    assert!(!body.to_string().contains("\"order\""), "{body:#}");
    // The system prompt leads, then the conversation; tools are function tools.
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(
        body["messages"][1],
        json!({"role": "user", "content": "Read src/main.rs"})
    );
    assert_eq!(
        body["tools"][0],
        json!({"type": "function", "function": {
            "name": "read", "description": "The read tool.",
            "parameters": tool("read").input_schema}})
    );
    // Without a session key, no `session_id` is sent.
    let mut r = req(OPUS, CacheIntent::Long, vec![first_user()]);
    r.session_key = None;
    assert!(build_body(&r, false).get("session_id").is_none());
}

#[tokio::test]
async fn openrouter_body_denies_data_collection_and_sets_zdr_when_set() {
    for zdr in [false, true] {
        let server = server_with(&fixture("text_turn.sse")).await;
        run(
            &provider(&server, zdr),
            &req(LUNA, CacheIntent::Short, vec![first_user()]),
        )
        .await;
        let body = sent(&server).await;
        assert_eq!(
            body["provider"],
            json!({"data_collection": "deny", "zdr": zdr}),
            "zdr {zdr}"
        );
    }
}

#[tokio::test]
async fn claude_upstream_gets_cache_control_with_ttl() {
    let r = |model: &str, intent| build_body(&req(model, intent, vec![first_user()]), false);
    // The long tier writes `ttl: "1h"`; the short one is the documented default.
    for (intent, marker) in [
        (CacheIntent::Long, json!({"type": "ephemeral", "ttl": "1h"})),
        (CacheIntent::Short, json!({"type": "ephemeral"})),
    ] {
        let body = r(OPUS, intent);
        assert_eq!(body["cache_control"], marker, "{body:#}");
        let system = &body["messages"][0]["content"];
        assert_eq!(
            *system,
            json!([
                {"type": "text", "text": "You are Fusor."},
                {"type": "text", "text": "Project instructions.", "cache_control": marker},
            ])
        );
    }
    // A non-Claude upstream caches by itself: no marker anywhere, the system text joined.
    let body = r(LUNA, CacheIntent::Long);
    assert!(!body.to_string().contains("cache_control"), "{body:#}");
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "You are Fusor.\n\nProject instructions."})
    );
}

#[tokio::test]
async fn an_unsplit_openrouter_write_goes_to_the_resolved_tier() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let p = provider(&server, false);
    for (model, intent, tier) in [
        (LUNA, CacheIntent::Long, "12h"),
        ("~openai/gpt-6-luna", CacheIntent::Short, "30m"),
        ("~anthropic/claude-opus-5.5", CacheIntent::Long, "1h"),
        ("openai/gpt-5.5", CacheIntent::Long, "auto"),
        ("google/gemini", CacheIntent::Long, "auto"),
    ] {
        let (_, usage, _) = done(&run(&p, &req(model, intent, vec![first_user()])).await);
        assert_eq!(
            serde_json::to_value(usage).unwrap()["cache_writes"],
            json!({(tier): 3000}),
            "{model}"
        );
    }
}

#[tokio::test]
async fn an_openrouter_upstream_switch_files_and_prices_the_new_tier() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let p = provider(&server, false);
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    // Each turn has 1000 input, 8000 reads, 3000 unsplit writes and 300 output.
    for (model, tier, micro_usd) in [
        (OPUS, CacheTier::H1, 35_600), // 4000 + 1600 + 3000 × 8 + 6000
        (LUNA, CacheTier::H12, 1_080), // 100 + 80 + 3000 × 0.25 + 150
    ] {
        let events = run(&p, &req(model, CacheIntent::Long, vec![first_user()])).await;
        let (_, usage, _) = done(&events);
        assert_eq!(
            usage.cache_writes,
            Usage::with_write(tier, 3000).cache_writes,
            "{model}"
        );
        let price = prices.require(&format!("openrouter:{model}")).unwrap();
        assert_eq!(
            turn_cost(price, &usage),
            Decimal::new(micro_usd, 6),
            "{model}"
        );
    }
}

#[tokio::test]
async fn openrouter_usage_maps_cached_and_writes() {
    for (intent, tier) in [
        (CacheIntent::Long, CacheTier::H1),
        (CacheIntent::Short, CacheTier::M5),
    ] {
        let server = server_with(&fixture("tool_turn.sse")).await;
        let events = run(
            &provider(&server, false),
            &req(OPUS, intent, vec![first_user()]),
        )
        .await;
        let (stop, usage, _) = done(&events);
        assert_eq!(stop, StopReason::ToolUse);
        assert_eq!(
            usage,
            Usage {
                input: 1000,
                cache_read: 8000,
                output: 300,
                thinking: Some(120),
                ..Usage::with_write(tier, 3000)
            },
            "{intent:?}"
        );
    }
}

#[tokio::test]
async fn streams_tool_calls_and_replays_reasoning_details() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let events = run(
        &provider(&server, false),
        &req(OPUS, CacheIntent::Long, vec![first_user()]),
    )
    .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "Reading it."))
    );
    let (_, _, assistant) = done(&events);
    let detail = json!({"type": "reasoning.text", "text": "I should read the file.",
        "signature": "sig_abc", "format": "anthropic-claude-v1", "index": 0});
    assert_eq!(
        assistant.content,
        vec![
            ContentBlock::Raw(detail.clone()),
            text("Reading it."),
            ContentBlock::ToolUse {
                id: "call_1".to_owned(),
                name: "read".to_owned(),
                input: json!({"path": "src/main.rs"}),
                extra: Map::new(),
            },
        ]
    );
    // The next request carries the reasoning back, unchanged, on the assistant turn.
    let result = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "call_1".to_owned(),
            content: "fn main() {}".to_owned(),
            is_error: false,
            extra: Map::new(),
        }],
    };
    let body = build_body(
        &req(
            OPUS,
            CacheIntent::Long,
            vec![first_user(), assistant, result],
        ),
        false,
    );
    assert_eq!(
        body["messages"][2],
        json!({
            "role": "assistant",
            "content": "Reading it.",
            "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"src/main.rs\"}"}}],
            "reasoning_details": [detail],
        })
    );
    assert_eq!(
        body["messages"][3],
        json!({"role": "tool", "tool_call_id": "call_1", "content": "fn main() {}"})
    );
}

#[tokio::test]
async fn mid_stream_error_is_classified() {
    let sse = "data: {\"id\":\"gen-3\",\"object\":\"chat.completion.chunk\",\"error\":{\"code\":502,\"message\":\"Provider returned error\",\"metadata\":{\"error_type\":\"provider_error\"}},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\n";
    let server = server_with(sse).await;
    let events = run(
        &provider(&server, false),
        &req(OPUS, CacheIntent::Long, vec![first_user()]),
    )
    .await;
    let err = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::Overloaded);
}

/// A stream that reports its usage and then stops before `[DONE]` was paid for: the
/// error carries that usage, so the session charges the attempt.
#[tokio::test]
async fn a_stream_cut_after_its_usage_keeps_the_usage() {
    let sse = "data: {\"id\":\"gen-4\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"gen-4\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":7,\"total_tokens\":107}}\n\n";
    let server = server_with(sse).await;
    let events = run(
        &provider(&server, false),
        &req(OPUS, CacheIntent::Long, vec![first_user()]),
    )
    .await;
    let err = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::Dropped);
    let usage = err.usage.expect("the reported usage");
    assert_eq!((usage.input, usage.output), (100, 7));
}

#[tokio::test]
async fn http_error_is_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(402)
                .set_body_json(json!({"error": {"code": 402, "message": "Insufficient credits"}})),
        )
        .mount(&server)
        .await;
    let p = provider(&server, false);
    let Err(e) = p
        .stream(&req(OPUS, CacheIntent::Long, vec![first_user()]))
        .await
    else {
        panic!("expected an error");
    };
    assert_eq!(e.class, ErrorClass::CreditsExhausted);
    assert_eq!(e.status, Some(402));
}

#[test]
fn classify_openrouter_402_is_credits() {
    let none = HeaderMap::new();
    let body =
        |code: u16, message: &str| json!({"error": {"code": code, "message": message}}).to_string();
    let c = |status: Option<u16>, b: &str| classify_openrouter(status, &none, b);
    assert_eq!(
        c(Some(402), &body(402, "Insufficient credits")),
        ErrorClass::CreditsExhausted
    );
    assert_eq!(
        c(Some(429), &body(429, "Rate limited")),
        ErrorClass::RateLimited { retry_after: None }
    );
    let mut wait = HeaderMap::new();
    wait.insert("retry-after", HeaderValue::from_static("7"));
    assert_eq!(
        classify_openrouter(Some(429), &wait, &body(429, "Rate limited")),
        ErrorClass::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(7))
        }
    );
    assert_eq!(c(Some(401), &body(401, "No auth")), ErrorClass::Auth);
    assert_eq!(
        c(
            Some(400),
            &json!({"error": {"code": 400, "message": "This endpoint's maximum context length is 200000 tokens",
                "metadata": {"error_type": "context_length_exceeded"}}})
            .to_string()
        ),
        ErrorClass::ContextOverflow
    );
    assert_eq!(c(Some(400), &body(400, "bad field")), ErrorClass::Invalid);
    assert_eq!(
        c(Some(502), &body(502, "upstream down")),
        ErrorClass::Overloaded
    );
    assert_eq!(
        c(Some(503), &body(503, "No provider available")),
        ErrorClass::Overloaded
    );
    assert_eq!(c(Some(408), &body(408, "timed out")), ErrorClass::Dropped);
    // A mid-stream error carries its HTTP-style code in the body only.
    assert_eq!(
        c(None, &body(402, "Insufficient credits")),
        ErrorClass::CreditsExhausted
    );
    assert_eq!(c(None, ""), ErrorClass::Dropped);
}

#[test]
fn openrouter_effort_is_clamped_to_the_upstream() {
    let effort = |model: &str, e: Effort| {
        let mut r = req(model, CacheIntent::Long, vec![first_user()]);
        r.effort = e;
        build_body(&r, false)["reasoning"]["effort"].clone()
    };
    // An OpenAI upstream clamps as the OpenAI provider does.
    assert_eq!(effort("openai/gpt-5.5", Effort::Max), "xhigh");
    assert_eq!(effort(LUNA, Effort::Max), "max");
    // A personal price can enable an upstream without a bundled route.
    for id in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-sol"] {
        assert_eq!(effort(&format!("openai/{id}"), Effort::Max), "max", "{id}");
    }
    assert_eq!(effort("openai/gpt-5.5", Effort::Low), "low");
    // A Claude upstream takes what Anthropic's own API takes.
    assert_eq!(effort(OPUS, Effort::Max), "max");
    assert_eq!(effort(OPUS, Effort::XHigh), "xhigh");
    // Any other upstream gets at most `high`.
    assert_eq!(effort("meta/llama-5", Effort::Max), "high");
    assert_eq!(effort("meta/llama-5", Effort::Medium), "medium");
    assert_eq!(effort("other/claude-opus-5-5", Effort::Max), "high");
    assert_eq!(effort("claude-opus-5-5", Effort::Max), "high");
}
