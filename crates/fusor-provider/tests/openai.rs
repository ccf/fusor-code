//! The OpenAI Responses provider, against hand-written SSE fixtures in the documented
//! shapes served by a mock server. No test calls the live API.

use std::path::PathBuf;
use std::time::Duration;

use fusor_protocol::{
    CacheIntent, CacheTier, ContentBlock, Effort, ErrorClass, Message, ModelRef, ProviderId, Role,
    StopReason, ToolSpec, Usage,
};
use fusor_provider::errors::classify_openai;
use fusor_provider::openai::{OpenAiProvider, build_body, build_plan_body, effort_for};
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

const TEST_KEY: &str = "test-openai-key";

fn fixture(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests/fixtures/openai", name]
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

fn msg(role: Role, content: Vec<ContentBlock>) -> Message {
    Message { role, content }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("The {name} tool."),
        input_schema: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    }
}

fn req(messages: Vec<Message>) -> ModelRequest {
    ModelRequest {
        model: "gpt-6-luna".to_owned(),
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
        effort: Effort::Max,
        cache_intent: CacheIntent::Long,
        session_key: Some("sess-1".to_owned()),
    }
}

fn first_user() -> Message {
    msg(Role::User, vec![text("Read src/main.rs")])
}

fn tool_result() -> Message {
    msg(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "call_1".to_owned(),
            content: "fn main() {}".to_owned(),
            is_error: false,
            extra: Map::new(),
        }],
    )
}

async fn server_with(sse: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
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

fn provider(server: &MockServer) -> OpenAiProvider {
    OpenAiProvider::new(
        Url::parse(&server.uri()).unwrap(),
        SecretString::from(TEST_KEY),
    )
}

async fn run(p: &OpenAiProvider, r: &ModelRequest) -> Vec<Result<StreamEvent, ProviderError>> {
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

/// The assistant message `tool_turn.sse` produces.
async fn tool_turn_message() -> Message {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let events = run(&provider(&server), &req(vec![first_user()])).await;
    done(&events).2
}

#[tokio::test]
async fn request_body_matches_fixture() {
    let server = server_with(&fixture("text_turn.sse")).await;
    let assistant = tool_turn_message().await;
    let mut r = req(vec![first_user(), assistant, tool_result()]);
    r.messages
        .push(msg(Role::System, vec![text("Rules for src/ now apply.")]));
    run(&provider(&server), &r).await;

    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 1);
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    let want: Value = serde_json::from_str(&fixture("request_body.json")).unwrap();
    assert_eq!(body, want);
    assert_eq!(
        sent[0]
            .headers
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "application/json"
    );
}

#[tokio::test]
async fn streams_text_and_tool_calls() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let events = run(&provider(&server), &req(vec![first_user()])).await;

    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Ok(StreamEvent::TextDelta(t)) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["Reading ", "the file."]);
    let blocks = events
        .iter()
        .filter(|e| matches!(e, Ok(StreamEvent::BlockDone(_))))
        .count();
    assert_eq!(blocks, 3);

    let (stop, _, message) = done(&events);
    assert_eq!(stop, StopReason::ToolUse);
    assert_eq!(message.role, Role::Assistant);
    assert_eq!(message.content.len(), 3);
    assert!(
        matches!(&message.content[0], ContentBlock::Raw(v) if v["type"] == "reasoning"),
        "{:?}",
        message.content[0]
    );
    match &message.content[1] {
        ContentBlock::Text { text, .. } => assert_eq!(text, "Reading the file."),
        other => panic!("{other:?}"),
    }
    match &message.content[2] {
        ContentBlock::ToolUse {
            id, name, input, ..
        } => {
            assert_eq!(id, "call_1");
            assert_eq!(name, "read");
            assert_eq!(input, &json!({"path":"src/main.rs"}));
        }
        other => panic!("{other:?}"),
    }

    // A text-only turn ends the turn.
    let server = server_with(&fixture("text_turn.sse")).await;
    let (stop, _, message) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(message.content.len(), 1);
}

#[tokio::test]
async fn openai_writes_are_filed_under_30m_and_12h() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let (_, usage, _) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(
        serde_json::to_value(usage).unwrap()["cache_writes"],
        json!({"30m": 3000, "12h": 4000})
    );
}

#[tokio::test]
async fn an_uncovered_openai_write_goes_to_30m() {
    // The request asks for the long tier, but the split covers only 5000 of 7000 writes.
    let sse =
        fixture("tool_turn.sse").replace(r#""ttl_12h_tokens":4000"#, r#""ttl_12h_tokens":2000"#);
    let server = server_with(&sse).await;
    let (_, usage, _) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(
        serde_json::to_value(usage).unwrap()["cache_writes"],
        json!({"30m": 5000, "12h": 2000})
    );
    assert_eq!(usage.input, 1000);
}

#[tokio::test]
async fn an_earlier_openai_model_cannot_report_a_timed_write() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let mut request = req(vec![first_user()]);
    request.model = "gpt-5.5".into();
    let (_, usage, _) = done(&run(&provider(&server), &request).await);
    assert_eq!(
        serde_json::to_value(usage).unwrap()["cache_writes"],
        json!({"auto": 7000})
    );
    assert_eq!(usage.input, 1000);
}

fn tool_turn_usage() -> Usage {
    // 12000 input tokens, of which 4000 were read from the cache and 7000 written to it
    // (3000 at the 30-minute tier, 4000 at the 12-hour tier): 1000 are ordinary input.
    let mut usage = Usage {
        input: 1000,
        cache_read: 4000,
        output: 2000,
        thinking: Some(1500),
        ..Usage::with_write(CacheTier::M30, 3000)
    };
    usage.cache_writes.add(CacheTier::H12, 4000);
    usage
}

#[tokio::test]
async fn usage_counts_reasoning_in_output_and_cached_as_read() {
    let server = server_with(&fixture("tool_turn.sse")).await;
    let (_, usage, _) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(usage, tool_turn_usage());
    assert_eq!(usage.prompt_tokens(), 12000);

    // The older usage shape, with no cache-write fields: nothing is written.
    let server = server_with(&fixture("text_turn.sse")).await;
    let (_, usage, _) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(
        usage,
        Usage {
            input: 50,
            output: 3,
            thinking: Some(0),
            ..Usage::default()
        }
    );
}

#[tokio::test]
async fn reasoning_items_replay_verbatim() {
    let assistant = tool_turn_message().await;
    let server = server_with(&fixture("text_turn.sse")).await;
    run(
        &provider(&server),
        &req(vec![first_user(), assistant, tool_result()]),
    )
    .await;

    let sent = server.received_requests().await.unwrap();
    let body = String::from_utf8(sent[0].body.clone()).unwrap();
    let original = fixture("tool_turn.sse");
    let item = original
        .lines()
        .find(|l| l.contains("response.output_item.done") && l.contains("\"reasoning\""))
        .and_then(|l| l.split_once(",\"item\":"))
        .map(|(_, rest)| rest.strip_suffix('}').unwrap())
        .unwrap();
    assert!(item.contains("encrypted_content"), "{item}");
    assert!(
        body.contains(item),
        "second request lacks the reasoning item byte for byte:\n{item}\n{body}"
    );
}

#[test]
fn gpt_six_efforts_reach_both_responses_bodies() {
    for id in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-sol"] {
        let mut r = req(vec![first_user()]);
        r.model = id.into();
        for (effort, wire) in [
            (Effort::Low, "low"),
            (Effort::Medium, "medium"),
            (Effort::High, "high"),
            (Effort::XHigh, "xhigh"),
            (Effort::Max, "max"),
        ] {
            r.effort = effort;
            for body in [build_body(&r), build_plan_body(&r)] {
                assert_eq!(body["model"], id);
                assert_eq!(body["reasoning"]["effort"], wire, "{id} {effort:?}");
            }
        }
    }
}

#[test]
fn effort_max_clamps_to_the_models_highest() {
    // GPT-6 models accept `max`.
    assert_eq!(effort_for("gpt-6-luna", Effort::Max), "max");
    assert_eq!(effort_for("gpt-6-luna", Effort::XHigh), "xhigh");
    // GPT-5.5 tops out at `xhigh`.
    assert_eq!(effort_for("gpt-5.5", Effort::Max), "xhigh");
    assert_eq!(effort_for("gpt-5.5", Effort::XHigh), "xhigh");
    // A model the table does not know gets no more than `high`, which every reasoning
    // model accepts.
    assert_eq!(effort_for("gpt-unknown", Effort::Max), "high");
    assert_eq!(effort_for("gpt-unknown", Effort::XHigh), "high");
    for model in ["gpt-6-luna", "gpt-5.5", "gpt-unknown"] {
        assert_eq!(effort_for(model, Effort::Low), "low");
        assert_eq!(effort_for(model, Effort::Medium), "medium");
        assert_eq!(effort_for(model, Effort::High), "high");
    }
}

fn error_body(kind: &str, code: &str, message: &str) -> String {
    json!({"error": {"message": message, "type": kind, "param": null, "code": code}}).to_string()
}

#[test]
fn classify_openai_maps_limits_quota_auth_and_context() {
    let none = HeaderMap::new();
    let mut reset = HeaderMap::new();
    reset.insert("x-ratelimit-reset-requests", HeaderValue::from_static("1s"));
    reset.insert("x-ratelimit-reset-tokens", HeaderValue::from_static("6m0s"));
    let mut retry_after = HeaderMap::new();
    retry_after.insert("retry-after", HeaderValue::from_static("7"));
    let limit = error_body(
        "requests",
        "rate_limit_exceeded",
        "Rate limit reached for gpt-6-luna",
    );

    let rows: Vec<(Option<u16>, &HeaderMap, String, ErrorClass)> = vec![
        (
            Some(429),
            &reset,
            limit.clone(),
            ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(360)),
            },
        ),
        (
            Some(429),
            &retry_after,
            limit.clone(),
            ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(7)),
            },
        ),
        (
            Some(429),
            &none,
            limit,
            ErrorClass::RateLimited { retry_after: None },
        ),
        (
            Some(429),
            &reset,
            error_body(
                "insufficient_quota",
                "insufficient_quota",
                "You exceeded your current quota",
            ),
            ErrorClass::CreditsExhausted,
        ),
        (
            Some(401),
            &none,
            error_body(
                "invalid_request_error",
                "invalid_api_key",
                "Incorrect API key",
            ),
            ErrorClass::Auth,
        ),
        (
            Some(403),
            &none,
            error_body(
                "invalid_request_error",
                "unsupported_country_region_territory",
                "Country not supported",
            ),
            ErrorClass::Auth,
        ),
        (
            Some(404),
            &none,
            error_body(
                "invalid_request_error",
                "model_not_found",
                "The model `gpt-4-retired` does not exist or you do not have access to it.",
            ),
            ErrorClass::RetiredModel,
        ),
        (
            Some(400),
            &none,
            error_body(
                "invalid_request_error",
                "context_length_exceeded",
                "Your input exceeds the context window of this model.",
            ),
            ErrorClass::ContextOverflow,
        ),
        (
            Some(400),
            &none,
            error_body("invalid_request_error", "invalid_value", "Bad value"),
            ErrorClass::Invalid,
        ),
        (
            Some(500),
            &none,
            error_body("server_error", "server_error", "oops"),
            ErrorClass::Overloaded,
        ),
        (Some(503), &none, "upstream down".to_owned(), ErrorClass::Overloaded),
        // The billing and pacing codes the error-codes guide lists.
        (
            Some(429),
            &reset,
            error_body("rate_limit_error", "slow_down", "Slow down"),
            ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(360)),
            },
        ),
        (
            Some(429),
            &none,
            error_body("insufficient_quota", "credit_balance_exhausted", "No credits"),
            ErrorClass::CreditsExhausted,
        ),
        (
            Some(429),
            &none,
            json!({"error": {"message": "Quota", "type": "insufficient_quota", "code": null}})
                .to_string(),
            ErrorClass::CreditsExhausted,
        ),
        (
            Some(429),
            &none,
            error_body(
                "insufficient_quota",
                "project_spend_limit_exceeded",
                "Spend limit",
            ),
            ErrorClass::SpendCap,
        ),
        (
            Some(429),
            &none,
            error_body(
                "insufficient_quota",
                "organization_spend_limit_exceeded",
                "Spend limit",
            ),
            ErrorClass::SpendCap,
        ),
        (
            Some(503),
            &none,
            error_body(
                "service_unavailable_error",
                "server_is_overloaded",
                "Overloaded",
            ),
            ErrorClass::Overloaded,
        ),
        // Mid-stream: the `error` event and a failed response carry no status.
        (
            None,
            &none,
            json!({"type":"error","code":"server_error","message":"oops","param":null})
                .to_string(),
            ErrorClass::Overloaded,
        ),
        (
            None,
            &none,
            json!({"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded","message":"slow down"}}})
                .to_string(),
            ErrorClass::RateLimited { retry_after: None },
        ),
        (None, &none, String::new(), ErrorClass::Dropped),
    ];
    for (status, headers, body, want) in rows {
        assert_eq!(
            classify_openai(status, headers, &body),
            want,
            "{status:?} {body}"
        );
    }
}

#[tokio::test]
async fn http_errors_are_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).set_body_string(error_body(
            "insufficient_quota",
            "insufficient_quota",
            "You exceeded your current quota",
        )))
        .mount(&server)
        .await;
    let err = match provider(&server).stream(&req(vec![first_user()])).await {
        Err(e) => e,
        Ok(_) => panic!("expected an error"),
    };
    assert_eq!(err.class, ErrorClass::CreditsExhausted);
    assert_eq!(err.status, Some(429));
}

#[test]
fn turn_cost_prices_luna_from_the_table() {
    let table = load_price_table(BUILTIN_PRICES, None).unwrap();
    let luna = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".to_owned(),
    };
    let price = table.require_ref(&luna).unwrap();
    // The usage `tool_turn.sse` yields.
    let usage = tool_turn_usage();
    // 1000 × 0.10 + 3000 × 0.125 + 4000 × 0.25 + 4000 × 0.01 + 2000 × 0.50, per million.
    assert_eq!(turn_cost(price, &usage), Decimal::new(2515, 6));
    // The 1500 reasoning tokens are inside `output` and priced once, at the output rate:
    // without them the turn would cost 1500 × 0.50 / 1e6 less.
    let visible_only = Usage {
        output: 500,
        ..usage
    };
    assert_eq!(
        turn_cost(price, &usage) - turn_cost(price, &visible_only),
        Decimal::new(75, 5)
    );
    // Over 272K input tokens, the long-context rates apply.
    let long = Usage {
        input: 300_000,
        ..Usage::default()
    };
    assert_eq!(turn_cost(price, &long), Decimal::new(6, 2));
}

#[test]
fn non_reasoning_models_get_no_reasoning_fields() {
    // A model outside the known reasoning families rejects `reasoning` with a 400.
    for model in ["gpt-4.1", "gpt-4o-mini"] {
        let mut r = req(vec![first_user()]);
        r.model = model.to_owned();
        let body = build_body(&r);
        assert!(body.get("reasoning").is_none(), "{model}: {body:#}");
        assert!(body.get("include").is_none(), "{model}: {body:#}");
        assert_eq!(body["store"], false);
    }
    for model in ["gpt-6-luna", "gpt-5.5", "o3", "o4-mini"] {
        let mut r = req(vec![first_user()]);
        r.model = model.to_owned();
        let body = build_body(&r);
        assert!(body["reasoning"]["effort"].is_string(), "{model}: {body:#}");
        assert_eq!(
            body["include"],
            json!(["reasoning.encrypted_content"]),
            "{model}"
        );
    }
}

#[test]
fn http_408_and_409_without_a_code_are_dropped_and_retried() {
    let none = HeaderMap::new();
    for status in [408, 409] {
        assert_eq!(
            classify_openai(Some(status), &none, ""),
            ErrorClass::Dropped,
            "{status}"
        );
        assert_eq!(
            classify_openai(
                Some(status),
                &none,
                &error_body("server_error", "", "try again")
            ),
            ErrorClass::Dropped,
            "{status}"
        );
    }
}

#[tokio::test]
async fn openai_request_offers_native_apply_patch() {
    let mut r = req(vec![first_user()]);
    r.tools = vec![tool("read"), tool("apply_patch")];
    let body = build_body(&r);
    assert_eq!(body["tools"][0]["type"], "function");
    // The native tool carries no schema: the model knows the operation's shape.
    assert_eq!(body["tools"][1], json!({"type": "apply_patch"}));
}

#[tokio::test]
async fn apply_patch_call_round_trips_as_tool_use() {
    let server = server_with(&fixture("apply_patch_turn.sse")).await;
    let (stop, _, message) = done(&run(&provider(&server), &req(vec![first_user()])).await);
    assert_eq!(stop, StopReason::ToolUse);
    let op = json!({
        "type": "update_file",
        "path": "lib/fib.py",
        "diff": "@@\n-def fib(n):\n+def fibonacci(n):\n     if n <= 1:\n",
    });
    match &message.content[1] {
        ContentBlock::ToolUse {
            id, name, input, ..
        } => {
            assert_eq!((id.as_str(), name.as_str()), ("call_p1", "apply_patch"));
            assert_eq!(input, &op);
        }
        other => panic!("{other:?}"),
    }

    // The call goes back as the item it came from, and its result as the call's output.
    let result = |is_error| {
        msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_p1".to_owned(),
                content: "Updated lib/fib.py".to_owned(),
                is_error,
                extra: Map::new(),
            }],
        )
    };
    let body = build_body(&req(vec![first_user(), message.clone(), result(false)]));
    let input = body["input"].as_array().unwrap();
    assert_eq!(
        input[2],
        json!({"type": "apply_patch_call", "id": "apc_1", "call_id": "call_p1",
               "status": "completed", "operation": op})
    );
    assert_eq!(
        input[3],
        json!({"type": "apply_patch_call_output", "call_id": "call_p1",
               "status": "completed", "output": "Updated lib/fib.py"})
    );
    let body = build_body(&req(vec![first_user(), message, result(true)]));
    assert_eq!(body["input"][3]["status"], "failed");
}

// The same two requests as openai_key_pin.rs, which runs against the key-only source.
fn pin_request() -> ModelRequest {
    ModelRequest {
        model: "gpt-6-luna".into(),
        system: vec![SystemBlock {
            text: "You are Fusor.".into(),
            cache: true,
        }],
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Update hello.txt.".into(),
                extra: Map::new(),
            }],
        }],
        origins: Vec::new(),
        tools: vec![
            ToolSpec {
                name: "read".into(),
                description: "Read a file.".into(),
                input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            },
            ToolSpec {
                name: "apply_patch".into(),
                description: "Patch a file.".into(),
                input_schema: json!({
                    "type":"object",
                    "properties":{"type":{"type":"string"},"path":{"type":"string"},"diff":{"type":"string"}},
                    "required":["type","path","diff"]
                }),
            },
        ],
        max_tokens: 4096,
        effort: Effort::High,
        cache_intent: CacheIntent::Long,
        session_key: Some("pin-session".into()),
    }
}

fn pin_replay() -> ModelRequest {
    let mut r = pin_request();
    r.messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: "call_1".into(),
            name: "apply_patch".into(),
            input: json!({"type":"update_file","path":"hello.txt","diff":"@@\n-Hi\n+Hello\n"}),
            extra: Map::from_iter([("openai_item_id".into(), json!("apc_1"))]),
        }],
    });
    r.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "call_1".into(),
            content: "Updated hello.txt".into(),
            is_error: false,
            extra: Map::new(),
        }],
    });
    r
}

/// Start from the key request, keeping the insertion order of every field left in place.
fn expected_plan_body(r: &ModelRequest) -> Value {
    let key = build_body(r);
    let mut expected = json!({});
    for (name, value) in key.as_object().unwrap() {
        match name.as_str() {
            "max_output_tokens" | "prompt_cache_key" | "prompt_cache_options" => continue,
            _ => expected[name] = value.clone(),
        }
    }
    let patch = &r.tools[1];
    expected["tools"][1] = json!({
        "type": "function",
        "name": "apply_patch",
        "description": patch.description,
        "parameters": patch.input_schema,
        "strict": false,
    });
    for item in expected["input"].as_array_mut().unwrap() {
        *item = match item["type"].as_str().unwrap() {
            "apply_patch_call" => json!({
                "type": "function_call",
                "call_id": item["call_id"],
                "name": "apply_patch",
                "arguments": item["operation"].to_string(),
                "id": item["id"],
            }),
            "apply_patch_call_output" => json!({
                "type": "function_call_output",
                "call_id": item["call_id"],
                "output": item["output"],
            }),
            _ => continue,
        };
    }
    expected
}

#[test]
fn a_plan_body_differs_from_the_key_body_only_as_listed() {
    for r in [pin_request(), pin_replay()] {
        let body = build_plan_body(&r);
        let expected = expected_plan_body(&r);
        assert_eq!(body, expected);
        assert_eq!(
            serde_json::to_vec(&body).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );

        for key in [
            "max_output_tokens",
            "prompt_cache_key",
            "prompt_cache_options",
            "previous_response_id",
        ] {
            assert!(body.get(key).is_none(), "{key}");
        }
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        for tool in body["tools"].as_array().unwrap() {
            assert_ne!(tool["type"], "apply_patch");
        }
        let patch = &body["tools"][1];
        assert_eq!(patch["type"], "function");
        assert_eq!(patch["name"], "apply_patch");
        assert_eq!(patch["description"], r.tools[1].description);
        assert_eq!(patch["parameters"], r.tools[1].input_schema);
        for item in body["input"].as_array().unwrap() {
            assert_ne!(item["type"], "apply_patch_call");
            assert_ne!(item["type"], "apply_patch_call_output");
        }
    }

    let replay = pin_replay();
    let ContentBlock::ToolUse { input, .. } = &replay.messages[1].content[0] else {
        panic!("expected the saved patch call");
    };
    let body = build_plan_body(&replay);
    let arguments = body["input"][1]["arguments"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(arguments).unwrap(), *input);
}

#[test]
fn plan_request_bytes_match_the_golden_file() {
    let golden = fixture("plan_requests.jsonl");
    let lines: Vec<_> = golden.lines().collect();
    assert_eq!(lines.len(), 2);
    for (r, line) in [pin_request(), pin_replay()].iter().zip(lines) {
        assert_eq!(
            serde_json::to_vec(&build_plan_body(r)).unwrap(),
            line.as_bytes()
        );
    }
}

#[test]
fn a_model_outside_the_reasoning_families_gets_no_reasoning_under_plan_either() {
    let mut r = pin_request();
    r.model = "gpt-4.1".into();
    let body = build_plan_body(&r);
    assert!(body.get("reasoning").is_none());
    assert!(body.get("include").is_none());
    assert_eq!(body["store"], false);
}
