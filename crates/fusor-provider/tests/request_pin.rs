//! Request bytes captured at bd0dc0e8, before the builders gained a view of the history.

use fusor_protocol::{CacheIntent, ContentBlock, Effort, ErrorClass, Message, Role, ToolSpec};
use fusor_provider::anthropic::{self, AnthropicProvider, INVALID_JSON_KEY};
use fusor_provider::openai;
use fusor_provider::openrouter::{self, OpenRouterProvider};
use fusor_provider::{ModelRequest, Provider, SystemBlock};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use url::Url;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const OPUS: &str = "claude-opus-5-5";
const ROUTED_OPUS: &str = "anthropic/claude-opus-5.5";

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.into(),
        extra: Map::new(),
    }
}

fn result(id: &str, content: &str, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error,
        extra: Map::new(),
    }
}

fn pin_history() -> Vec<Message> {
    let long_id = "x".repeat(70);
    vec![
        Message {
            role: Role::User,
            content: vec![text("Update hello.txt."), text("")],
        },
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "Check the greeting.".into(),
                    signature: "fake-signature".into(),
                    extra: Map::new(),
                },
                ContentBlock::RedactedThinking {
                    data: "fake-redacted-data".into(),
                    extra: Map::new(),
                },
                ContentBlock::Raw(json!({
                    "type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"
                })),
                ContentBlock::Raw(json!({"type":"reasoning.text","text":"Read the file."})),
                ContentBlock::Raw(json!({"type":"reasoning.encrypted","data":"fake-encrypted"})),
                ContentBlock::Raw(json!({"type":"unknown","data":"keep me"})),
                ContentBlock::Text {
                    text: "I'll update the greeting.".into(),
                    extra: Map::from_iter([
                        ("openai_item_id".into(), json!("msg_1")),
                        ("other".into(), json!("extra")),
                    ]),
                },
                text(""),
                text(" \n"),
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "read".into(),
                    input: json!({"path":"hello.txt"}),
                    extra: Map::from_iter([("openai_item_id".into(), json!("fc_1"))]),
                },
                ContentBlock::ToolUse {
                    id: "call_2".into(),
                    name: "apply_patch".into(),
                    input: json!({"type":"update_file","path":"hello.txt","diff":"@@\n-Hi\n+Hello\n"}),
                    extra: Map::from_iter([("openai_item_id".into(), json!("apc_1"))]),
                },
                ContentBlock::ToolUse {
                    id: "call_3".into(),
                    name: "read".into(),
                    input: json!({INVALID_JSON_KEY: "{\"path\": "}),
                    extra: Map::new(),
                },
                ContentBlock::ToolUse {
                    id: "tool:0/read+1".into(),
                    name: "read".into(),
                    input: json!({"path":"hello.txt"}),
                    extra: Map::new(),
                },
                ContentBlock::ToolUse {
                    id: long_id.clone(),
                    name: "read".into(),
                    input: json!({"path":"bye.txt"}),
                    extra: Map::new(),
                },
                ContentBlock::ToolUse {
                    id: "call_4".into(),
                    name: "apply_patch".into(),
                    input: json!({"type":"delete_file","path":"missing.txt","diff":""}),
                    extra: Map::from_iter([("openai_item_id".into(), json!("apc_2"))]),
                },
            ],
        },
        Message {
            role: Role::User,
            content: vec![
                result("call_1", "Hi", false),
                result("call_2", "Updated hello.txt", false),
                result("call_3", "Invalid JSON", true),
                result("tool:0/read+1", "Hello", false),
                result(&long_id, "Goodbye", false),
                ContentBlock::ToolResult {
                    tool_use_id: "call_4".into(),
                    content: "No such file: missing.txt".into(),
                    is_error: true,
                    extra: Map::from_iter([("other".into(), json!("result extra"))]),
                },
                text("What changed?"),
                text("Keep it short."),
            ],
        },
        Message {
            role: Role::System,
            content: vec![text("Answer briefly.")],
        },
        // A reasoning item with an empty message, as an OpenAI turn can end.
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Raw(json!({
                    "type":"reasoning","id":"rs_2","summary":[],"encrypted_content":"opaque-2"
                })),
                text(""),
            ],
        },
        Message {
            role: Role::User,
            content: vec![text("Go on.")],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Thinking {
                thinking: "Read bye.txt too.".into(),
                signature: "fake-signature-2".into(),
                extra: Map::from_iter([("other".into(), json!("thinking extra"))]),
            }],
        },
        Message {
            role: Role::User,
            content: vec![text("Then read it.")],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_5".into(),
                name: "read".into(),
                input: json!({"path":"bye.txt"}),
                extra: Map::new(),
            }],
        },
        Message {
            role: Role::User,
            content: vec![result("call_5", "Goodbye", false)],
        },
        Message {
            role: Role::Assistant,
            content: vec![text("Changed Hi to Hello.")],
        },
        Message {
            role: Role::User,
            content: vec![text("Show the diff.")],
        },
    ]
}

fn pin_request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.into(),
        system: vec![
            SystemBlock {
                text: "You are Fusor.".into(),
                cache: true,
            },
            SystemBlock {
                text: "Work in the repository.".into(),
                cache: false,
            },
        ],
        messages: pin_history(),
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

fn pin_bodies() -> [Value; 6] {
    let luna = pin_request("gpt-6-luna");
    [
        anthropic::build_body(&pin_request(OPUS)),
        openai::build_body(&luna),
        openai::build_plan_body(&luna),
        openrouter::build_body(&pin_request(ROUTED_OPUS), false),
        openrouter::build_body(&pin_request("openai/gpt-6-luna"), false),
        openrouter::build_body(&pin_request("~anthropic/claude-opus-5.5"), true),
    ]
}

#[tokio::test]
async fn request_bytes_are_unchanged_without_a_switch() {
    let lines: Vec<_> = include_str!("fixtures/request_pin.jsonl").lines().collect();
    assert_eq!(lines.len(), 6);
    for (i, body) in pin_bodies().iter().enumerate() {
        assert_eq!(
            serde_json::to_vec(body).unwrap(),
            lines[i].as_bytes(),
            "fixture line {}",
            i + 1
        );
    }

    // The OpenAI key wire is covered by api_key_request_bytes_are_unchanged.
    let server = MockServer::start().await;
    let refusal = r#"{"error":{"message":"fake key refused"}}"#;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_raw(refusal, "application/json"))
        .mount(&server)
        .await;
    let base = Url::parse(&server.uri()).unwrap();
    let anthropic = AnthropicProvider::new(base.clone(), SecretString::from("test-anthropic-key"));
    let router = OpenRouterProvider::new(base, SecretString::from("test-openrouter-key"), false);
    for error in [
        anthropic.stream(&pin_request(OPUS)).await.err().unwrap(),
        router
            .stream(&pin_request(ROUTED_OPUS))
            .await
            .err()
            .unwrap(),
    ] {
        assert_eq!(error.class, ErrorClass::Auth);
        assert_eq!(error.status, Some(401));
        assert_eq!(&*error.message, refusal);
    }

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let messages = &requests[0];
    assert_eq!(messages.url.path(), "/v1/messages");
    assert_eq!(messages.body, lines[0].as_bytes());
    assert_eq!(messages.headers["x-api-key"], "test-anthropic-key");
    assert_eq!(messages.headers["anthropic-version"], "2026-10-21");
    let chat = &requests[1];
    assert_eq!(chat.url.path(), "/v1/chat/completions");
    assert_eq!(chat.body, lines[3].as_bytes());
    assert_eq!(chat.headers["authorization"], "Bearer test-openrouter-key");
    for (sent, extra) in [
        (messages, &["anthropic-version", "x-api-key"][..]),
        (chat, &["authorization"][..]),
    ] {
        assert_eq!(sent.url.query(), None);
        assert_eq!(sent.headers["content-type"], "application/json");
        assert_eq!(sent.headers["accept"], "*/*");
        let mut names: Vec<_> = sent.headers.keys().map(|name| name.as_str()).collect();
        names.sort_unstable();
        let mut expected = vec!["accept", "content-length", "content-type", "host"];
        expected.extend_from_slice(extra);
        expected.sort_unstable();
        assert_eq!(names, expected);
    }
}

#[test]
fn request_bytes_are_unchanged_within_a_destination() {
    use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
    use fusor_provider::Destination;

    let lines: Vec<_> = include_str!("fixtures/request_pin.jsonl").lines().collect();
    assert_eq!(lines.len(), 6);
    for all_messages in [false, true] {
        let own = |provider, model: &str| {
            let mut req = pin_request(model);
            let destination = Destination::at(provider, model);
            req.origins = req
                .messages
                .iter()
                .map(|m| (all_messages || m.role == Role::Assistant).then(|| destination.clone()))
                .collect();
            req
        };
        let luna = own(OpenAi, "gpt-6-luna");
        let bodies = [
            anthropic::build_body(&own(Anthropic, OPUS)),
            openai::build_body(&luna),
            openai::build_plan_body(&luna),
            openrouter::build_body(&own(OpenRouter, ROUTED_OPUS), false),
            openrouter::build_body(&own(OpenRouter, "openai/gpt-6-luna"), false),
            openrouter::build_body(&own(OpenRouter, "~anthropic/claude-opus-5.5"), true),
        ];
        for (i, body) in bodies.iter().enumerate() {
            assert_eq!(serde_json::to_vec(body).unwrap(), lines[i].as_bytes());
        }
    }
}
