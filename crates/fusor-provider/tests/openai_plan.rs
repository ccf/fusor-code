//! Plan requests go to loopback servers with scripted, fake tokens only.

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use fusor_protocol::{CacheIntent, CacheTier, ContentBlock, Effort, ErrorClass};
use fusor_provider::openai::{OpenAiProvider, PlanStop, PlanTokenSource, build_plan_body};
use fusor_provider::retry::{FakeClock, RetryPolicy, with_retries};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use futures::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use url::Url;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const FIRST: &str = "fake-plan-token-1";
const NEXT: &str = "fake-plan-token-2";
const ENDED: &str = "ChatGPT sign-in ended";
const INVALID_USER: &str = "subscription_sharing_invalid_user";
const LIMIT: &str = "subscription_sharing_usage_limit_exceeded";
const TEXT_TURN: &str = include_str!("fixtures/openai/text_turn.sse");

type Answer = Result<&'static str, PlanStop>;

struct Script {
    current: Mutex<VecDeque<Answer>>,
    replace: Mutex<VecDeque<Answer>>,
    // None for current, the rejected token for replace.
    calls: Mutex<Vec<Option<SecretString>>>,
}

impl Script {
    fn new(current: &[Answer], replace: &[Answer]) -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(current.iter().copied().collect()),
            replace: Mutex::new(replace.iter().copied().collect()),
            calls: Mutex::default(),
        })
    }

    fn check_calls(&self, replaced: bool) {
        let calls = self.calls.lock().unwrap();
        if replaced {
            assert!(matches!(&calls[..], [None, Some(t)] if t.expose_secret() == FIRST));
        } else {
            assert!(matches!(&calls[..], [None]));
        }
    }
}

#[async_trait]
impl PlanTokenSource for Script {
    async fn current(&self) -> Result<SecretString, PlanStop> {
        self.calls.lock().unwrap().push(None);
        self.current
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected current")
            .map(Into::into)
    }

    async fn replace(&self, rejected: &SecretString) -> Result<SecretString, PlanStop> {
        self.calls.lock().unwrap().push(Some(rejected.clone()));
        self.replace
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected replace")
            .map(Into::into)
    }
}

fn request() -> ModelRequest {
    ModelRequest {
        model: "gpt-6-luna".into(),
        system: vec![],
        messages: vec![],
        origins: Vec::new(),
        tools: vec![],
        max_tokens: 4096,
        effort: Effort::High,
        cache_intent: CacheIntent::Long,
        session_key: Some("test-session".into()),
    }
}

async fn serve(answers: impl IntoIterator<Item = ResponseTemplate>) -> MockServer {
    let server = MockServer::start().await;
    for answer in answers {
        Mock::given(any())
            .respond_with(answer)
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    server
}

fn provider(server: &MockServer, source: &Arc<Script>) -> OpenAiProvider {
    OpenAiProvider::plan_at_loopback(Url::parse(&server.uri()).unwrap(), source.clone())
}

#[test]
fn only_a_plan_provider_reports_plan_access() {
    use fusor_provider::Access;
    use fusor_provider::anthropic::AnthropicProvider;
    use fusor_provider::openrouter::OpenRouterProvider;

    let url = Url::parse("http://127.0.0.1:12345").unwrap();
    let source = Script::new(&[], &[]);
    let provider = OpenAiProvider::plan_at_loopback(url.clone(), source.clone());
    assert_eq!(provider.access(), Access::Plan);
    assert!(source.calls.lock().unwrap().is_empty());

    let key = SecretString::from("fake-key");
    let openai = OpenAiProvider::new(url.clone(), key.clone());
    let anthropic = AnthropicProvider::new(url.clone(), key.clone());
    let router = OpenRouterProvider::new(url, key, false);
    assert_eq!(openai.access(), Access::Metered);
    assert_eq!(anthropic.access(), Access::Metered);
    assert_eq!(router.access(), Access::Metered);
}

fn completed() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{}}}\n\n",
        "text/event-stream",
    )
}

fn refusal(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({"error":{"code":code,"message":"m"}}))
}

async fn done(p: &OpenAiProvider) {
    assert!(matches!(finish(p).await.unwrap(), StreamEvent::Done { .. }));
}

async fn finish(p: &OpenAiProvider) -> Result<StreamEvent, ProviderError> {
    p.stream(&request())
        .await?
        .collect::<Vec<_>>()
        .await
        .pop()
        .unwrap()
}

async fn refused(p: &OpenAiProvider) -> ProviderError {
    p.stream(&request())
        .await
        .err()
        .expect("expected a refusal before streaming")
}

fn assert_request(sent: &Request, models: bool, token: &str) {
    assert!(sent.headers["authorization"] == format!("Bearer {token}"));
    assert!(sent.url.query().is_none());
    assert!(!sent.headers.contains_key("cookie"));
    if models {
        assert_eq!(sent.method, "GET");
        assert_eq!(sent.url.path(), "/v1/models");
        assert_eq!(sent.headers["accept"], "*/*");
        assert!(!sent.headers.contains_key("content-type"));
        assert!(sent.body.is_empty());
    } else {
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.url.path(), "/v1/responses");
        assert_eq!(sent.headers["accept"], "text/event-stream");
        assert_eq!(sent.headers["content-type"], "application/json");
        assert_eq!(
            sent.body,
            serde_json::to_vec(&build_plan_body(&request())).unwrap()
        );
        let mut names: Vec<_> = sent.headers.keys().map(|h| h.as_str()).collect();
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
}

async fn check_sent(server: &MockServer, source: &Script, models: bool, replaced: bool) {
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), if replaced { 2 } else { 1 });
    assert_request(&sent[0], models, FIRST);
    if replaced {
        assert_request(&sent[1], models, NEXT);
    }
    source.check_calls(replaced);
}

#[tokio::test]
async fn only_the_plan_post_asks_for_an_event_stream() {
    let list = ResponseTemplate::new(200).set_body_json(json!({"data":[]}));
    let server = serve([list, completed(), completed()]).await;
    let plan = provider(&server, &Script::new(&[Ok(FIRST); 2], &[]));
    plan.check().await.unwrap();
    done(&plan).await;
    let key = OpenAiProvider::new(Url::parse(&server.uri()).unwrap(), "test-openai-key".into());
    done(&key).await;

    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 3);
    assert_request(&sent[0], true, FIRST);
    assert_request(&sent[1], false, FIRST);
    assert_eq!(sent[2].method, "POST");
    assert_eq!(sent[2].headers["accept"], "*/*");
}

#[tokio::test]
async fn only_the_plan_accepts_an_event_stream_without_a_content_type() {
    let answer = ResponseTemplate::new(200).set_body_bytes(TEXT_TURN);
    let server = serve([answer.clone(), answer]).await;
    let plan = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
    let StreamEvent::Done { message, usage, .. } = finish(&plan).await.unwrap() else {
        panic!("expected Done");
    };
    assert!(matches!(&message.content[..], [ContentBlock::Text { text, .. }] if text == "Done."));
    assert_eq!((usage.input, usage.output), (50, 3));

    let key = OpenAiProvider::new(Url::parse(&server.uri()).unwrap(), "test-openai-key".into());
    let e = refused(&key).await;
    assert_eq!(e.class, ErrorClass::Invalid);
    assert_eq!(e.status, Some(200));
}

#[tokio::test]
async fn a_present_but_wrong_content_type_still_refuses_a_plan_stream() {
    for value in [b"application/json".as_slice(), b"", b"\xff"] {
        let answer = ResponseTemplate::new(200)
            .insert_header("content-type", value)
            .set_body_bytes(TEXT_TURN);
        let server = serve([answer]).await;
        let plan = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
        let e = refused(&plan).await;
        assert_eq!(e.class, ErrorClass::Invalid);
        assert_eq!(e.status, Some(200));
        assert_eq!(&*e.message, "expected an event stream");
    }
}

#[tokio::test]
async fn a_plan_body_without_a_content_type_or_events_is_dropped_at_eof() {
    for body in [
        r#"{"object":"response","status":"completed"}"#,
        "<html>Not a stream</html>",
        "",
    ] {
        let server = serve([ResponseTemplate::new(200).set_body_bytes(body)]).await;
        let plan = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
        let stream = plan.stream(&request()).await.unwrap();
        let events = tokio::time::timeout(Duration::from_secs(5), stream.collect::<Vec<_>>())
            .await
            .expect("the stream must end at EOF");
        let [Err(e)] = &events[..] else {
            panic!("unexpected events for {body:?}: {events:?}");
        };
        assert_eq!(e.class, ErrorClass::Dropped, "{body:?}");
        assert_eq!(&*e.message, "stream ended before the response completed");
    }
}

#[tokio::test]
async fn a_plan_request_carries_the_sources_token_and_the_plan_body() {
    let server = serve([completed()]).await;
    let source = Script::new(&[Ok(FIRST)], &[]);
    done(&provider(&server, &source)).await;
    check_sent(&server, &source, false, false).await;
}

#[tokio::test]
async fn a_401_asks_the_source_once_and_retries_once() {
    let server = serve([refusal(401, INVALID_USER), completed()]).await;
    let source = Script::new(&[Ok(FIRST)], &[Ok(NEXT)]);
    done(&provider(&server, &source)).await;
    check_sent(&server, &source, false, true).await;
}

#[tokio::test]
async fn a_second_401_is_sign_in_ended_and_the_source_is_not_asked_again() {
    for (second, expected) in [
        (
            refusal(401, INVALID_USER),
            "ChatGPT sign-in ended: subscription_sharing_invalid_user",
        ),
        (
            refusal(401, "invalid_api_key"),
            "ChatGPT sign-in ended: invalid_api_key",
        ),
        (
            ResponseTemplate::new(401).set_body_json(json!({
                "error":{"code":"server_error"}, "response":{"error":{"type":INVALID_USER}}
            })),
            "ChatGPT sign-in ended: subscription_sharing_invalid_user",
        ),
        (
            ResponseTemplate::new(401).set_body_json(json!({"detail":FIRST})),
            ENDED,
        ),
        (ResponseTemplate::new(401), ENDED),
        (refusal(401, "bad code"), ENDED),
        (refusal(401, "arbitrary_clean_text"), ENDED),
    ] {
        let server = serve([refusal(401, LIMIT), second]).await;
        let source = Script::new(&[Ok(FIRST)], &[Ok(NEXT)]);
        let e = refused(&provider(&server, &source)).await;
        assert_eq!(e.class, ErrorClass::SignInEnded);
        assert_eq!(e.status, Some(401));
        assert_eq!(&*e.message, expected);
        check_sent(&server, &source, false, true).await;
    }

    // Even parsable JSON cannot supply a code if the HTTP body was cut short.
    let p = hang_up(&[
        "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 1000\r\n\r\n{\"code\":\"invalid_api_key\"}",
    ]);
    let e = refused(&p).await;
    assert_eq!(e.class, ErrorClass::SignInEnded);
    assert_eq!(e.status, Some(401));
    assert_eq!(&*e.message, ENDED);
}

#[tokio::test]
async fn a_source_that_stops_sends_nothing() {
    for (stop, class, message) in [
        (PlanStop::SignInEnded, ErrorClass::SignInEnded, ENDED),
        (
            PlanStop::Unavailable,
            ErrorClass::Dropped,
            "could not refresh the ChatGPT sign-in",
        ),
    ] {
        for replace in [false, true] {
            let source = if replace {
                Script::new(&[Ok(FIRST)], &[Err(stop)])
            } else {
                Script::new(&[Err(stop)], &[])
            };
            let server = serve([ResponseTemplate::new(401)]).await;
            let e = refused(&provider(&server, &source)).await;
            assert_eq!(e.class, class);
            assert_eq!(e.status, None);
            assert_eq!(&*e.message, message);
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                usize::from(replace)
            );
            source.check_calls(replace);
        }
    }
}

#[tokio::test]
async fn the_plan_client_follows_no_redirect() {
    let other = serve([completed()]).await;
    for models in [false, true] {
        for status in [302, 307, 308] {
            for location in [format!("{}/other", other.uri()), "/other".to_owned()] {
                let redirect =
                    ResponseTemplate::new(status).insert_header("location", location.as_str());
                let server = serve([redirect]).await;
                let source = Script::new(&[Ok(FIRST)], &[]);
                let p = provider(&server, &source);
                let e = if models {
                    p.check().await.unwrap_err()
                } else {
                    refused(&p).await
                };
                assert_eq!(e.class, ErrorClass::Dropped);
                assert_eq!(e.status, Some(status));
                assert_eq!(&*e.message, "OpenAI answered with a redirect");
                check_sent(&server, &source, models, false).await;
                assert!(other.received_requests().await.unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn every_documented_plan_error_reaches_its_class_over_the_wire() {
    use ErrorClass::{Invalid, Overloaded, PlanLimit, SignInEnded};
    for (status, code, class) in [
        (403, "subscription_sharing_user_not_eligible", Invalid),
        (429, LIMIT, PlanLimit),
        (503, "subscription_sharing_usage_unavailable", Overloaded),
        (400, "subscription_sharing_unsupported_capability", Invalid),
        (403, "subscription_sharing_route_not_supported", Invalid),
        (403, "chatpass_v2_scope_not_authorized", SignInEnded),
        (
            403,
            "chatpass_v2_invalid_authorization_context",
            SignInEnded,
        ),
        (503, "subscription_sharing_user_unavailable", Overloaded),
        (403, "", SignInEnded),
        (503, "", Overloaded),
    ] {
        let (answer, message) = if code.is_empty() {
            (
                ResponseTemplate::new(status).set_body_json(json!({"detail":"d"})),
                "ChatGPT plan request failed".to_owned(),
            )
        } else {
            (
                refusal(status, code),
                format!("ChatGPT plan request failed: {code}"),
            )
        };
        let server = serve([answer]).await;
        let source = Script::new(&[Ok(FIRST)], &[]);
        let e = refused(&provider(&server, &source)).await;
        assert_eq!(e.class, class, "{code}");
        assert_eq!(e.status, Some(status));
        assert_eq!(&*e.message, message);
        check_sent(&server, &source, false, false).await;
    }
}

const SECRET: &str = "fake-plan-token-1 secret words here";

fn assert_clean(e: &ProviderError) {
    for text in [e.message.to_string(), e.to_string(), format!("{e:?}")] {
        assert!(!text.contains(FIRST));
        assert!(!text.contains("secret words here"));
    }
}

// Read the whole request before hanging up, so the response bytes reach the client.
fn hang_up(responses: &'static [&'static str]) -> OpenAiProvider {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut length = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    OpenAiProvider::plan_at_loopback(url, Script::new(&[Ok(FIRST)], &[Ok(NEXT)]))
}

#[tokio::test]
async fn no_plan_error_keeps_response_text() {
    let body = json!({"error":{"message":SECRET,"code":"unrecognised_words"},"detail":SECRET,"other":SECRET});
    let server = serve([
        ResponseTemplate::new(400).set_body_json(body),
        ResponseTemplate::new(200).set_body_raw(SECRET, "text/html; fake-plan-token-1"),
        ResponseTemplate::new(200).set_body_string(SECRET),
    ])
    .await;
    let p = provider(&server, &Script::new(&[Ok(FIRST); 3], &[]));
    let e = refused(&p).await;
    assert_clean(&e);
    assert_eq!(&*e.message, "ChatGPT plan request failed: unknown");
    let e = refused(&p).await;
    assert_clean(&e);
    assert_eq!(e.class, ErrorClass::Invalid);
    assert_eq!(&*e.message, "expected an event stream");
    let e = p.check().await.unwrap_err();
    assert_clean(&e);
    assert_eq!(e.class, ErrorClass::Invalid);
    assert_eq!(&*e.message, "the model list is not JSON");
    let e = refused(&hang_up(&[""])).await;
    assert_clean(&e);
    assert_eq!(e.class, ErrorClass::Dropped);
    assert_eq!(&*e.message, "the request to OpenAI failed");

    let cut = hang_up(&[concat!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 1000\r\n\r\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n"
    )]);
    let interrupted = after_delta(&cut).await;
    let server = serve([stream_ending_in(SECRET)]).await;
    let malformed = after_delta(&provider(&server, &Script::new(&[Ok(FIRST)], &[]))).await;
    assert_clean(&interrupted);
    assert_clean(&malformed);
    assert_eq!(interrupted.class, ErrorClass::Dropped);
    assert_eq!(malformed.class, ErrorClass::Invalid);
    assert_eq!(
        [&*interrupted.message, &*malformed.message],
        [
            "the stream from OpenAI was cut",
            "OpenAI sent a stream event that could not be read"
        ]
    );
}

#[tokio::test]
async fn a_plan_model_list_uses_the_sources_token_and_keeps_listed_slugs() {
    let list = ResponseTemplate::new(200).set_body_json(json!({"models":[
        {"slug":"gpt-6-luna","display_name":"Luna","visibility":"list"},
        {"slug":"hidden","visibility":"hide"}, {"slug":"no-visibility"}
    ]}));
    for (answers, replaced, ended) in [
        (vec![list.clone()], false, false),
        (vec![ResponseTemplate::new(401), list], true, false),
        (vec![ResponseTemplate::new(401); 2], true, true),
    ] {
        let server = serve(answers).await;
        let source = Script::new(&[Ok(FIRST)], &[Ok(NEXT)]);
        let result = provider(&server, &source).check().await;
        if ended {
            let e = result.unwrap_err();
            assert_eq!(e.class, ErrorClass::SignInEnded);
            assert_eq!(e.status, Some(401));
            assert_eq!(&*e.message, ENDED);
        } else {
            assert_eq!(result.unwrap().unwrap(), ["gpt-6-luna"]);
        }
        check_sent(&server, &source, true, replaced).await;
    }
}

#[tokio::test]
async fn an_api_key_provider_is_untouched_by_plan_mode() {
    let other = serve([completed()]).await;
    let server =
        serve([ResponseTemplate::new(302).insert_header("location", other.uri().as_str())]).await;
    let p = OpenAiProvider::new(Url::parse(&server.uri()).unwrap(), "test-openai-key".into());
    done(&p).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(other.received_requests().await.unwrap().len(), 1);

    // A key's mid-stream failure keeps the key path's class and the event as its message.
    let event = json!({"type":"response.failed","response":{
        "error":{"code":"invalid_api_key","message":"Incorrect API key provided."},
        "usage":{"input_tokens":7,"output_tokens":2}
    }})
    .to_string();
    let server = serve([stream_ending_in(&event)]).await;
    let p = OpenAiProvider::new(Url::parse(&server.uri()).unwrap(), "test-openai-key".into());
    let e = after_delta(&p).await;
    assert_eq!(e.class, ErrorClass::Auth);
    assert_eq!(e.status, None);
    assert_eq!(&*e.message, event);
    assert_eq!(e.usage.map(|u| (u.input, u.output)), Some((7, 2)));
}

fn stream_ending_in(data: &str) -> ResponseTemplate {
    let delta = r#"{"type":"response.output_text.delta","delta":"Hi"}"#;
    ResponseTemplate::new(200).set_body_raw(
        format!("data: {delta}\n\ndata: {data}\n\n"),
        "text/event-stream",
    )
}

fn failed(code: &str) -> ResponseTemplate {
    let event = json!({"type":"response.failed","response":{
        "error":{"code":code,"message":SECRET},
        "usage":{"input_tokens":7,"output_tokens":2}
    }});
    stream_ending_in(&event.to_string())
}

async fn after_delta(p: &OpenAiProvider) -> ProviderError {
    let mut stream = p.stream(&request()).await.unwrap();
    assert_eq!(
        stream.next().await,
        Some(Ok(StreamEvent::TextDelta("Hi".into())))
    );
    let e = stream.next().await.unwrap().unwrap_err();
    assert!(stream.next().await.is_none());
    e
}

async fn retry(
    p: &OpenAiProvider,
    clock: &FakeClock,
    seen: &mut Vec<ErrorClass>,
) -> Result<StreamEvent, ProviderError> {
    with_retries(
        &RetryPolicy::default(),
        clock,
        |e, _| {
            seen.push(e.class.clone());
            ControlFlow::Continue(())
        },
        || finish(p),
    )
    .await
}

#[tokio::test]
async fn a_plan_limit_even_mid_stream_is_a_plan_limit_and_is_not_retried() {
    let http = refusal(429, LIMIT).insert_header("retry-after", "5");
    for (answer, status) in [(http, Some(429)), (failed(LIMIT), None)] {
        let server = serve([answer.clone()]).await;
        let p = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
        let e = if status.is_some() {
            refused(&p).await
        } else {
            let e = after_delta(&p).await;
            assert_eq!(e.usage.map(|u| (u.input, u.output)), Some((7, 2)));
            e
        };
        assert_eq!(e.class, ErrorClass::PlanLimit);
        assert_eq!(e.status, status);
        assert_eq!(&*e.message, format!("ChatGPT plan request failed: {LIMIT}"));

        let server = serve([answer, completed()]).await;
        let p = provider(&server, &Script::new(&[Ok(FIRST); 2], &[]));
        let clock = FakeClock::new();
        let mut seen = Vec::new();
        assert_eq!(retry(&p, &clock, &mut seen).await.unwrap_err(), e);
        assert_eq!(seen, [ErrorClass::PlanLimit]);
        assert!(clock.sleeps().is_empty());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn usage_unavailable_mid_stream_is_retried_as_overloaded() {
    let server = serve([
        failed("subscription_sharing_usage_unavailable"),
        completed(),
    ])
    .await;
    let p = provider(&server, &Script::new(&[Ok(FIRST), Ok(NEXT)], &[]));
    let clock = FakeClock::new();
    let mut seen = Vec::new();
    let outcome = retry(&p, &clock, &mut seen).await;
    assert_eq!(seen, [ErrorClass::Overloaded]);
    assert!(matches!(outcome, Ok(StreamEvent::Done { .. })));
    assert_eq!(clock.sleeps().len(), 1);
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert_request(&sent[0], false, FIRST);
    assert_request(&sent[1], false, NEXT);
}

#[tokio::test]
async fn a_mid_stream_plan_failure_keeps_no_event_text() {
    let event = json!({"type":"error","code":"server_error","error":{"type":INVALID_USER,"message":SECRET}});
    let server = serve([failed(INVALID_USER), stream_ending_in(&event.to_string())]).await;
    let p = provider(&server, &Script::new(&[Ok(FIRST); 2], &[]));
    for _ in 0..2 {
        let e = after_delta(&p).await;
        assert_clean(&e);
        assert_eq!(e.class, ErrorClass::SignInEnded);
        assert_eq!(
            &*e.message,
            format!("ChatGPT plan request failed: {INVALID_USER}")
        );
    }
}

#[tokio::test]
async fn plan_usage_writes_are_filed_under_auto() {
    let body = include_str!("fixtures/openai/tool_turn.sse");
    let server = serve([ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")]).await;
    let p = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
    let StreamEvent::Done { usage, .. } = finish(&p).await.unwrap() else {
        panic!("expected Done");
    };
    assert_eq!(usage.cache_writes.get(CacheTier::Auto), 7000);
    assert_eq!(usage.cache_writes.get(CacheTier::M30), 0);
    assert_eq!(usage.cache_writes.get(CacheTier::H12), 0);
}

#[tokio::test]
async fn a_function_call_named_apply_patch_parses_as_the_tool_call() {
    let input = json!({"type":"update_file","path":"hello.txt","diff":"@@\n-Hi\n+Hello\n"});
    let call = json!({"type":"response.output_item.done","output_index":0,"item":{
        "type":"function_call","name":"apply_patch","call_id":"call_1","arguments":input.to_string()
    }});
    let end = json!({"type":"response.completed","response":{}});
    let body = format!("data: {call}\n\ndata: {end}\n\n");
    let server = serve([ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")]).await;
    let p = provider(&server, &Script::new(&[Ok(FIRST)], &[]));
    let StreamEvent::Done { message, .. } = finish(&p).await.unwrap() else {
        panic!("expected Done");
    };
    assert!(
        matches!(&message.content[..], [ContentBlock::ToolUse {name, input: args, ..}]
        if name == "apply_patch" && args == &input)
    );
}
