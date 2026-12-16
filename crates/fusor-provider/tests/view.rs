//! The messages each destination gets, including a switch just after a tool round.

use fusor_protocol::{CacheIntent, ContentBlock, Effort, Message, ProviderId, Role};
use fusor_provider::anthropic::{self, AnthropicProvider};
use fusor_provider::{Destination, ModelRequest, Provider, openai, openrouter};
use secrecy::SecretString;
use serde_json::{Value, json};
use url::Url;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const OPUS: &str = "claude-opus-5-5";
const LUNA: &str = "gpt-6-luna";
const ROUTED: &str = "openai/gpt-6-luna";
const ODD: &str = "tool:0/read+1";
const REPLACED: &str = "call_1ae535f5beac06d2";

fn anthropic() -> Destination {
    Destination::at(ProviderId::Anthropic, OPUS)
}

fn openai() -> Destination {
    Destination::at(ProviderId::OpenAi, LUNA)
}

fn routed(vendor: &str) -> Destination {
    Destination::at(ProviderId::OpenRouter, &format!("{vendor}/model"))
}

fn request(model: &str, messages: Vec<Message>, origins: Vec<Option<Destination>>) -> ModelRequest {
    ModelRequest {
        model: model.into(),
        system: vec![],
        messages,
        origins,
        tools: vec![],
        max_tokens: 4096,
        effort: Effort::High,
        cache_intent: CacheIntent::Long,
        session_key: None,
    }
}

fn bodies(messages: &[Message], origins: &[Option<Destination>]) -> [Value; 4] {
    let req = |model| request(model, messages.to_vec(), origins.to_vec());
    let luna = req(LUNA);
    [
        anthropic::build_body(&req(OPUS)),
        openai::build_body(&luna),
        openai::build_plan_body(&luna),
        openrouter::build_body(&req(ROUTED), false),
    ]
}

fn assistant(content: Value) -> Message {
    Message {
        role: Role::Assistant,
        content: serde_json::from_value(content).unwrap(),
    }
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.into(),
            extra: Default::default(),
        }],
    }
}

fn thinking() -> Value {
    json!({"type":"thinking","thinking":"private thought","signature":"fake-signature"})
}

fn reasoning() -> Value {
    json!({"type":"reasoning","id":"rs_private","summary":[],"encrypted_content":"fake-secret"})
}

fn details() -> [Value; 2] {
    [
        json!({"type":"reasoning.text","text":"private detail"}),
        json!({"type":"reasoning.encrypted","data":"fake-encrypted"}),
    ]
}

fn text() -> Value {
    json!({"type":"text","text":"visible","openai_item_id":"msg_private","other":"text-extra"})
}

fn call(id: &str) -> Value {
    json!({"type":"tool_use","id":id,"name":"read","input":{"path":"a.txt"},
        "openai_item_id":"fc_private","other":"call-extra"})
}

fn reply() -> Message {
    assistant(json!([reasoning(), text(), call("read_1")]))
}

// The builders can request reasoning at the top level. The history must carry none.
fn check_visible_only(body: &Value) {
    let history = body.get("input").unwrap_or(&body["messages"]).to_string();
    for forbidden in ["thinking", "reasoning", "encrypted_content"] {
        assert!(
            !history.contains(forbidden),
            "{forbidden} leaked in {history}"
        );
    }
    let wire = body.to_string();
    for forbidden in [
        "signature",
        "redacted_thinking",
        "reasoning_details",
        "\"encrypted_content\"",
        "openai_item_id",
        "msg_private",
        "fc_private",
        "rs_private",
        "text-extra",
        "call-extra",
        "private thought",
        "fake-signature",
        "fake-redacted",
        "fake-secret",
        "private detail",
        "fake-encrypted",
        "unknown-raw",
    ] {
        assert!(!wire.contains(forbidden), "{forbidden} leaked in {wire}");
    }
    for kept in ["visible", "read_1", "a.txt"] {
        assert!(history.contains(kept), "{kept} missing in {history}");
    }
}

#[test]
fn openai_reasoning_items_are_not_sent_to_anthropic() {
    let req = request(OPUS, vec![reply()], vec![Some(openai())]);
    let body = anthropic::build_body(&req);
    check_visible_only(&body);
    assert_eq!(
        body["messages"][0]["content"],
        json!([
            {"type":"text","text":"visible"},
            {"type":"tool_use","id":"read_1","name":"read","input":{"path":"a.txt"}}
        ])
    );
}

#[test]
fn anthropic_thinking_is_not_sent_to_openai_or_openrouter() {
    let m = assistant(json!([
        thinking(), {"type":"redacted_thinking","data":"fake-redacted"}, text(), call("read_1")
    ]));
    for body in &bodies(&[m], &[Some(anthropic())])[1..] {
        check_visible_only(body);
    }
}

#[test]
fn openrouter_reasoning_details_are_not_sent_to_anthropic_or_openai() {
    let [plain, encrypted] = details();
    let m = assistant(json!([plain, encrypted, text(), call("read_1")]));
    for body in &bodies(&[m], &[Some(routed("anthropic"))])[..3] {
        check_visible_only(body);
    }
}

#[test]
fn no_builder_receives_foreign_opaque_blocks_or_extra_fields() {
    let [plain, encrypted] = details();
    let m = assistant(json!([
        thinking(), {"type":"redacted_thinking","data":"fake-redacted"},
        reasoning(), plain, encrypted, {"type":"unknown-raw"}, text(), call("read_1")
    ]));
    for body in bodies(&[m], &[Some(routed("anthropic"))]) {
        check_visible_only(&body);
    }
}

#[test]
fn another_openrouter_vendor_is_another_destination() {
    let [plain, encrypted] = details();
    let m = assistant(json!([plain, encrypted, text(), call("read_1")]));
    let mut req = request(ROUTED, vec![m], vec![Some(routed("anthropic"))]);
    check_visible_only(&openrouter::build_body(&req, false));
    req.model = "anthropic/claude-haiku-5.5".into();
    let body = openrouter::build_body(&req, false);
    assert_eq!(body["messages"][0]["reasoning_details"], json!(details()));
}

#[test]
fn openai_item_ids_are_not_sent_to_another_destination() {
    let req = request(LUNA, vec![reply()], vec![Some(routed("openai"))]);
    for body in [openai::build_body(&req), openai::build_plan_body(&req)] {
        check_visible_only(&body);
        let input = &body["input"];
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[1]["type"], "function_call");
        assert!(input[0].get("id").is_none());
        assert!(input[0].get("status").is_none());
        assert!(input[1].get("id").is_none());
    }
}

fn result(id: &str, content: &str, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error,
        extra: serde_json::Map::from_iter([("other".into(), json!("result-extra"))]),
    }
}

#[test]
fn a_tool_call_and_its_result_keep_one_id_across_providers() {
    let long = "x".repeat(70);
    let ids = [ODD, &long, "toolu_01A"];
    let messages = [
        assistant(json!(ids.map(call))),
        Message {
            role: Role::User,
            content: ids.map(|id| result(id, "ok", false)).to_vec(),
        },
    ];
    let [claude, key, plan, router] = bodies(&messages, &[Some(routed("anthropic"))]);
    for (i, id) in [REPLACED, "call_513a36f59147a8dd", "toolu_01A"]
        .iter()
        .enumerate()
    {
        assert_eq!(claude["messages"][0]["content"][i]["id"], *id);
        assert_eq!(claude["messages"][1]["content"][i]["tool_use_id"], *id);
        for body in [&key, &plan] {
            assert_eq!(body["input"][i]["call_id"], *id);
            assert_eq!(body["input"][3 + i]["call_id"], *id);
        }
        assert_eq!(router["messages"][0]["tool_calls"][i]["id"], *id);
        assert_eq!(router["messages"][1 + i]["tool_call_id"], *id);
    }
    for body in [claude, key, plan, router] {
        let wire = body.to_string();
        assert!(!wire.contains(ODD) && !wire.contains(&long));
    }
    let own = request(
        "anthropic/claude-opus-5.5",
        messages.to_vec(),
        vec![Some(routed("anthropic"))],
    );
    let wire = openrouter::build_body(&own, false);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(wire["messages"][0]["tool_calls"][i]["id"], *id);
        assert_eq!(wire["messages"][1 + i]["tool_call_id"], *id);
    }
}

#[test]
fn a_foreign_patch_call_and_its_result_stay_paired_on_the_key_wire() {
    let operation = json!({"type":"delete_file","path":"a.txt"});
    let patch = assistant(json!([{"type":"tool_use","name":"apply_patch","id":ODD,
        "input":operation,"openai_item_id":"apc_private"}]));
    let answer = Message {
        role: Role::User,
        content: vec![result(ODD, "failed", true)],
    };
    let req = request(LUNA, vec![patch, answer], vec![Some(anthropic())]);
    assert_eq!(
        openai::build_body(&req)["input"],
        json!([
            {"type":"apply_patch_call","call_id":REPLACED,"operation":operation,"status":"completed"},
            {"type":"apply_patch_call_output","call_id":REPLACED,"output":"failed","status":"failed"}
        ])
    );
}

#[test]
fn switching_back_sends_the_original_blocks_again() {
    let first = assistant(json!([thinking(), {"type":"text","text":"first"}]));
    let answer = Message {
        role: Role::User,
        content: vec![result("read_1", "ok", false)],
    };
    let req = request(
        OPUS,
        vec![user("start"), first.clone(), user("next"), reply(), answer],
        vec![None, Some(anthropic()), None, Some(openai()), None],
    );
    let before = req.clone();
    let claude = anthropic::build_body(&req);
    assert_eq!(claude["messages"][1], json!(first));
    check_visible_only(&json!({"messages":[claude["messages"][3]]}));
    assert_eq!(req, before);
    let mut back = req.clone();
    back.model = LUNA.into();
    let original = back.clone();
    let body = openai::build_body(&back);
    assert!(!body.to_string().contains("fake-signature"));
    assert!(!body.to_string().contains("private thought"));
    assert_eq!(body["input"][3], reasoning());
    assert_eq!(body["input"][4]["id"], "msg_private");
    assert_eq!(body["input"][5]["id"], "fc_private");
    assert_eq!(back, original);
    assert_eq!(anthropic::build_body(&req), claude);
    assert_eq!(req, before);
}

#[test]
fn a_turn_left_empty_by_the_view_is_left_out() {
    for m in [
        assistant(json!([thinking()])),
        assistant(json!([reasoning(), {"type":"text","text":""}])),
    ] {
        let req = request(
            OPUS,
            vec![user("start"), m, user("again")],
            vec![None, Some(openai())],
        );
        assert_eq!(
            anthropic::build_body(&req)["messages"],
            json!([user("start"), user("again")])
        );
    }
}

#[test]
fn empty_foreign_text_is_not_sent() {
    let m = assistant(json!([
        {"type":"text","text":""},{"type":"text","text":" \n"},{"type":"text","text":"ok"},call("a")
    ]));
    let [claude, key, plan, router] =
        bodies(std::slice::from_ref(&m), &[Some(routed("anthropic"))]);
    let content = &claude["messages"][0]["content"];
    assert_eq!(content.as_array().unwrap().len(), 2);
    assert_eq!(content[0]["text"], "ok");
    assert_eq!(content[1]["id"], "a");
    for body in [key, plan] {
        assert_eq!(body["input"].as_array().unwrap().len(), 2);
        assert_eq!(body["input"][0]["content"][0]["text"], "ok");
        assert_eq!(body["input"][1]["call_id"], "a");
    }
    assert_eq!(router["messages"][0]["content"], "ok");
    assert_eq!(router["messages"][0]["tool_calls"][0]["id"], "a");
    let original = bodies(std::slice::from_ref(&m), &[]);
    for (i, own) in [anthropic(), openai(), openai(), routed("openai")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            bodies(std::slice::from_ref(&m), &[Some(own)])[i],
            original[i]
        );
    }
}

#[test]
fn a_message_with_no_origin_is_sent_as_it_is() {
    // The first pinned body is Anthropic's, with the history exactly as stored.
    let line = include_str!("fixtures/request_pin.jsonl")
        .lines()
        .next()
        .unwrap();
    let mut pinned: Value = serde_json::from_str(line).unwrap();
    let messages: Vec<Message> = serde_json::from_value(pinned["messages"].take()).unwrap();
    let original = bodies(&messages, &[]);
    assert_eq!(bodies(&messages, &vec![None; messages.len()]), original);
    assert_eq!(bodies(&messages, &[None]), original);
}

#[tokio::test]
async fn the_view_is_what_reaches_the_wire() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let provider = AnthropicProvider::new(
        Url::parse(&server.uri()).unwrap(),
        SecretString::from("fake-key"),
    );
    let req = request(OPUS, vec![reply()], vec![Some(openai())]);
    assert_eq!(provider.stream(&req).await.err().unwrap().status, Some(401));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    check_visible_only(&serde_json::from_slice(&requests[0].body).unwrap());
}

#[test]
fn a_trailing_foreign_tool_round_keeps_its_result_and_the_persons_text() {
    for (output, error) in [
        ("file contents", false),
        ("file not found", true),
        ("interrupted by the user; the call was stopped", true),
        ("interrupted by the user before this call ran", true),
        (
            "interrupted: the session stopped before this call finished",
            true,
        ),
    ] {
        for separate in [false, true] {
            let [plain, encrypted] = details();
            let last = assistant(json!([
                thinking(),
                reasoning(),
                plain,
                encrypted,
                call(ODD)
            ]));
            let mut messages = vec![
                user("read it"),
                last,
                Message {
                    role: Role::User,
                    content: vec![result(ODD, output, error)],
                },
            ];
            if separate {
                messages.push(user("go on"));
            } else {
                messages[2].content.extend(user("go on").content);
            }
            let origins = [None, Some(routed("anthropic")), None];
            let sent = bodies(&messages, &origins);
            assert_eq!(sent, bodies(&messages, &origins), "resend");
            let [claude, key, plan, router] = sent;
            assert_eq!(claude["thinking"]["type"], "adaptive");
            let history = &claude["messages"];
            assert_eq!(
                history[1]["content"],
                json!([
                    {"type":"tool_use","id":REPLACED,"name":"read","input":{"path":"a.txt"}}
                ])
            );
            assert_eq!(
                history[2]["content"][0],
                json!(result(REPLACED, output, error))
            );
            assert_eq!(history.as_array().unwrap().len(), messages.len());
            if separate {
                assert_eq!(history[3], json!(user("go on")));
            } else {
                assert_eq!(history[2]["content"][1]["text"], "go on");
            }
            for body in [key, plan] {
                let input = &body["input"];
                assert_eq!(input.as_array().unwrap().len(), 4);
                assert_eq!(input[1]["type"], "function_call");
                assert_eq!(input[1]["call_id"], REPLACED);
                assert_eq!(
                    input[2],
                    json!({
                        "type":"function_call_output","call_id":REPLACED,"output":output
                    })
                );
                assert_eq!(input[3]["content"][0]["text"], "go on");
            }
            let chat = &router["messages"];
            assert_eq!(chat.as_array().unwrap().len(), 4);
            assert!(chat[1].get("reasoning_details").is_none());
            assert_eq!(chat[1]["tool_calls"].as_array().unwrap().len(), 1);
            assert_eq!(chat[1]["tool_calls"][0]["id"], REPLACED);
            assert_eq!(
                chat[2],
                json!({"role":"tool","tool_call_id":REPLACED,"content":output})
            );
            assert_eq!(chat[3], json!({"role":"user","content":"go on"}));
        }
    }
}

#[test]
fn a_foreign_paused_reply_keeps_its_text_last_and_when_continued() {
    let mut messages = vec![
        user("start"),
        assistant(json!([thinking(), reasoning(), details()[0], text()])),
    ];
    let mut visible = vec![
        user("start"),
        assistant(json!([{"type":"text","text":"visible"}])),
    ];
    for continued in [false, true] {
        if continued {
            let next = assistant(json!([{"type":"text","text":"continued"}]));
            messages.push(next.clone());
            visible.push(next);
        }
        assert_eq!(
            bodies(&messages, &[None, Some(routed("anthropic"))]),
            bodies(&visible, &[])
        );
    }
}

#[test]
fn own_and_unattributed_messages_stay_intact_in_a_mixed_history() {
    let mut messages = vec![
        assistant(json!([reasoning(), call(ODD)])),
        Message {
            role: Role::User,
            content: vec![result(ODD, "one", false)],
        },
    ];
    let own = assistant(json!([thinking(), {"type":"text","text":" "}, call(ODD)]));
    let answer = Message {
        role: Role::User,
        content: vec![result(ODD, "two", false)],
    };
    let empty = assistant(json!([]));
    messages.extend([own.clone(), answer.clone(), empty.clone()]);
    for origins in [
        vec![
            Some(openai()),
            None,
            Some(anthropic()),
            None,
            Some(anthropic()),
        ],
        vec![Some(openai())],
    ] {
        let req = request(OPUS, messages.clone(), origins);
        let body = anthropic::build_body(&req);
        let sent = body["messages"].as_array().unwrap();
        assert_eq!(sent[0]["content"][0]["id"], REPLACED);
        assert_eq!(sent[1]["content"][0]["tool_use_id"], REPLACED);
        assert_eq!(sent[2..], [json!(own), json!(answer), json!(empty)]);
    }
}

#[test]
fn every_result_of_a_repeated_empty_call_id_gets_the_same_replacement() {
    let round = |id| {
        [
            assistant(json!([call(id), call(id)])),
            Message {
                role: Role::User,
                content: vec![result(id, "one", false), result(id, "two", true)],
            },
        ]
    };
    let origins = [Some(routed("anthropic"))];
    assert_eq!(
        bodies(&round(""), &origins),
        bodies(&round("call_cbf29ce484222325"), &origins)
    );
}
