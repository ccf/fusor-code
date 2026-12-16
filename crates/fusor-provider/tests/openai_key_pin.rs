//! Captured with the API-key builder before adding the plan wire format.

use fusor_protocol::{CacheIntent, ContentBlock, Effort, ErrorClass, Message, Role, ToolSpec};
use fusor_provider::openai::{OpenAiProvider, build_body};
use fusor_provider::{ModelRequest, Provider, SystemBlock};
use secrecy::SecretString;
use serde_json::{Map, json};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

/// A model outside the reasoning families, on the short cache tier, with no session key
/// and no tools.
fn pin_plain() -> ModelRequest {
    let mut r = pin_request();
    r.model = "gpt-4.1".into();
    r.tools.clear();
    r.cache_intent = CacheIntent::Short;
    r.session_key = None;
    r
}

/// A replay of a raw reasoning item and the plain function call it led to.
fn pin_function_replay() -> ModelRequest {
    let mut r = pin_request();
    r.messages.push(Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Raw(json!({
                "type":"reasoning",
                "id":"rs_1",
                "summary":[],
                "encrypted_content":"opaque-reasoning"
            })),
            ContentBlock::ToolUse {
                id: "call_2".into(),
                name: "read".into(),
                input: json!({"path":"hello.txt"}),
                extra: Map::from_iter([("openai_item_id".into(), json!("fc_2"))]),
            },
        ],
    });
    r.messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "call_2".into(),
            content: "Hi".into(),
            is_error: false,
            extra: Map::new(),
        }],
    });
    r
}

#[tokio::test]
async fn api_key_request_bytes_are_unchanged() {
    let first = pin_request();
    let replay = pin_replay();
    let lines: Vec<_> = include_str!("fixtures/openai/key_requests.jsonl")
        .lines()
        .collect();
    assert_eq!(lines.len(), 4);
    for (request, line) in [&first, &replay, &pin_plain(), &pin_function_replay()]
        .into_iter()
        .zip(&lines)
    {
        assert_eq!(
            serde_json::to_vec(&build_body(request)).unwrap(),
            line.as_bytes()
        );
    }

    let server = MockServer::start().await;
    let body = r#"{"error":{"code":"invalid_api_key","message":"fake key refused"}}"#;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(401).set_body_raw(body, "application/json"))
        .mount(&server)
        .await;
    let provider = OpenAiProvider::new(
        Url::parse(&server.uri()).unwrap(),
        SecretString::from("test-openai-key"),
    );
    let error = provider.stream(&first).await.err().unwrap();
    assert_eq!(error.class, ErrorClass::Auth);
    assert_eq!(error.status, Some(401));
    assert_eq!(&*error.message, body);

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(sent.body, lines[0].as_bytes());
    assert_eq!(sent.headers["authorization"], "Bearer test-openai-key");
    assert_eq!(sent.headers["content-type"], "application/json");
    let mut names: Vec<_> = sent.headers.keys().map(|name| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "accept",
            "authorization",
            "content-length",
            "content-type",
            "host"
        ]
    );
}
