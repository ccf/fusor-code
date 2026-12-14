use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::Duration;

use fusor_protocol::{CacheIntent, ContentBlock, Effort, ErrorClass, Message, Role, Usage};
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::errors::{RetryAction, classify_anthropic, retry_action};
use fusor_provider::retry::{Clock, FakeClock, RetryPolicy, with_retries};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use secrecy::SecretString;
use serde_json::{Map, json};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn envelope(kind: &str, message: &str) -> String {
    json!({"type": "error", "error": {"type": kind, "message": message}}).to_string()
}

fn fixture(name: &str) -> String {
    let p: std::path::PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests/fixtures/anthropic", name]
        .iter()
        .collect();
    std::fs::read_to_string(p).unwrap()
}

/// The fixture's body: every line after its leading `//` header comment.
fn fixture_body(name: &str) -> String {
    fixture(name)
        .lines()
        .filter(|l| !l.starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn classification_table() {
    let none = HeaderMap::new();
    let mut retry_30 = HeaderMap::new();
    retry_30.insert("retry-after", HeaderValue::from_static("30"));
    let spend_429 = fixture_body("spend_cap_429.json");
    let spend_400 = fixture_body("spend_limit_400.json");
    let credit_400 = fixture_body("credit_balance_400.json");

    let rows: Vec<(Option<u16>, String, &HeaderMap, ErrorClass)> = vec![
        (
            Some(429),
            envelope(
                "rate_limit_error",
                "Number of request tokens has exceeded your per-minute rate limit",
            ),
            &retry_30,
            ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            },
        ),
        (Some(429), spend_429, &none, ErrorClass::SpendCap),
        (Some(400), spend_400, &none, ErrorClass::SpendCap),
        (Some(400), credit_400, &none, ErrorClass::CreditsExhausted),
        (
            Some(400),
            envelope(
                "invalid_request_error",
                "metadata: note that your credit balance is too low to access the Anthropic API",
            ),
            &none,
            ErrorClass::Invalid,
        ),
        (
            Some(400),
            envelope(
                "invalid_request_error",
                "You have reached your specified workspace API usage limits. You will regain access on 2026-12-01 at 00:00 UTC.",
            ),
            &none,
            ErrorClass::SpendCap,
        ),
        (
            Some(402),
            envelope(
                "billing_error",
                "Your credit balance is too low to access the Anthropic API.",
            ),
            &none,
            ErrorClass::CreditsExhausted,
        ),
        (
            Some(401),
            envelope("authentication_error", "invalid x-api-key"),
            &none,
            ErrorClass::Auth,
        ),
        (
            Some(403),
            envelope(
                "permission_error",
                "Your API key does not have permission to use the specified resource.",
            ),
            &none,
            ErrorClass::Auth,
        ),
        (
            Some(404),
            envelope("not_found_error", "model: claude-3-opus-20240229"),
            &none,
            ErrorClass::RetiredModel,
        ),
        (
            Some(529),
            envelope("overloaded_error", "Overloaded"),
            &none,
            ErrorClass::Overloaded,
        ),
        (
            Some(500),
            envelope("api_error", "Internal server error"),
            &none,
            ErrorClass::Overloaded,
        ),
        (
            Some(400),
            envelope(
                "invalid_request_error",
                "prompt is too long: 1000123 tokens > 1000000 maximum",
            ),
            &none,
            ErrorClass::ContextOverflow,
        ),
        (
            Some(400),
            envelope(
                "invalid_request_error",
                "messages: at least one message is required",
            ),
            &none,
            ErrorClass::Invalid,
        ),
        (
            None,
            "connection reset".to_owned(),
            &none,
            ErrorClass::Dropped,
        ),
        (
            None,
            "stream ended before message_stop".to_owned(),
            &none,
            ErrorClass::Dropped,
        ),
    ];
    for (status, body, headers, expected) in rows {
        assert_eq!(
            classify_anthropic(status, headers, &body),
            expected,
            "status {status:?}, body {body}"
        );
    }
}

#[test]
fn not_found_other_than_a_model_is_invalid() {
    let body = envelope("not_found_error", "file: file_abc not found");
    assert_eq!(
        classify_anthropic(Some(404), &HeaderMap::new(), &body),
        ErrorClass::Invalid
    );
}

#[test]
fn spend_cap_code_in_a_message_is_not_a_spend_cap() {
    let body = envelope(
        "invalid_request_error",
        "unknown field `enforced_spend_limit_reached` in metadata",
    );
    assert_eq!(
        classify_anthropic(Some(400), &HeaderMap::new(), &body),
        ErrorClass::Invalid
    );
}

#[test]
fn rate_limit_without_retry_after_has_none() {
    let body = envelope("rate_limit_error", "rate limited");
    assert_eq!(
        classify_anthropic(Some(429), &HeaderMap::new(), &body),
        ErrorClass::RateLimited { retry_after: None }
    );
}

#[test]
fn in_stream_error_envelopes_classify_by_type() {
    let none = HeaderMap::new();
    let cases = [
        ("overloaded_error", ErrorClass::Overloaded),
        ("api_error", ErrorClass::Overloaded),
        (
            "rate_limit_error",
            ErrorClass::RateLimited { retry_after: None },
        ),
        ("invalid_request_error", ErrorClass::Invalid),
    ];
    for (kind, expected) in cases {
        assert_eq!(
            classify_anthropic(None, &none, &envelope(kind, "x")),
            expected,
            "{kind}"
        );
    }
}

#[test]
fn retry_actions_follow_the_class() {
    let wait = Duration::from_secs(7);
    let cases = [
        (ErrorClass::Overloaded, RetryAction::Backoff),
        (ErrorClass::Dropped, RetryAction::Backoff),
        (
            ErrorClass::RateLimited {
                retry_after: Some(wait),
            },
            RetryAction::WaitFor(Some(wait)),
        ),
        (
            ErrorClass::RateLimited { retry_after: None },
            RetryAction::WaitFor(None),
        ),
        (ErrorClass::SpendCap, RetryAction::Pause),
        (ErrorClass::CreditsExhausted, RetryAction::Pause),
        (ErrorClass::Auth, RetryAction::Pause),
        (ErrorClass::RetiredModel, RetryAction::Pause),
        (ErrorClass::ContextOverflow, RetryAction::Fail),
        (ErrorClass::Invalid, RetryAction::Fail),
    ];
    for (class, expected) in cases {
        assert_eq!(retry_action(&class), expected, "{class:?}");
    }
}

#[test]
fn default_policy_values() {
    let p = RetryPolicy::default();
    assert_eq!(p.max_backoff_attempts, 8);
    assert_eq!(p.base, Duration::from_secs(1));
    assert_eq!(p.cap, Duration::from_secs(60));
    assert_eq!(p.max_wait, Duration::from_secs(15 * 60));
}

fn err(class: ErrorClass) -> ProviderError {
    ProviderError {
        class,
        status: None,
        message: "test".into(),
        usage: None,
    }
}

/// Runs `with_retries` over `script`, one result per call, and returns the outcome, the
/// number of calls made and the `on_attempt` log.
async fn run_script(
    clock: &FakeClock,
    script: Vec<Result<u32, ProviderError>>,
) -> (Result<u32, ProviderError>, usize, Vec<(ErrorClass, u32)>) {
    let calls = Mutex::new(0usize);
    let mut seen = Vec::new();
    let out = with_retries(
        &RetryPolicy::default(),
        clock,
        |e, n| {
            seen.push((e.class.clone(), n));
            ControlFlow::Continue(())
        },
        || {
            let i = {
                let mut c = calls.lock().unwrap();
                *c += 1;
                *c - 1
            };
            let r = script
                .get(i)
                .cloned()
                .unwrap_or_else(|| panic!("unexpected call {}", i + 1));
            async move { r }
        },
    )
    .await;
    let n = *calls.lock().unwrap();
    (out, n, seen)
}

#[tokio::test]
async fn pause_classes_are_never_retried() {
    for class in [
        ErrorClass::SpendCap,
        ErrorClass::CreditsExhausted,
        ErrorClass::Auth,
        ErrorClass::RetiredModel,
    ] {
        let clock = FakeClock::new();
        let (out, calls, seen) = run_script(&clock, vec![Err(err(class.clone())), Ok(1)]).await;
        assert_eq!(out.unwrap_err().class, class);
        assert_eq!(calls, 1, "{class:?}");
        assert_eq!(seen, vec![(class.clone(), 1)]);
        assert!(clock.sleeps().is_empty(), "{class:?}");
    }
}

#[tokio::test]
async fn fail_classes_are_never_retried() {
    for class in [ErrorClass::ContextOverflow, ErrorClass::Invalid] {
        let clock = FakeClock::new();
        let (out, calls, _) = run_script(&clock, vec![Err(err(class.clone())), Ok(1)]).await;
        assert_eq!(out.unwrap_err().class, class);
        assert_eq!(calls, 1);
        assert!(clock.sleeps().is_empty());
    }
}

#[tokio::test]
async fn backoff_is_bounded() {
    let clock = FakeClock::new();
    let start = clock.now();
    let script = (0..9).map(|_| Err(err(ErrorClass::Overloaded))).collect();
    let (out, calls, seen) = run_script(&clock, script).await;
    assert_eq!(out.unwrap_err().class, ErrorClass::Overloaded);
    assert_eq!(calls, 1 + 8);
    assert_eq!(seen.len(), 9);
    let sleeps = clock.sleeps();
    assert_eq!(sleeps.len(), 8);
    // Full jitter: attempt n sleeps somewhere in [0, min(cap, base * 2^(n-1))].
    for (i, d) in sleeps.iter().enumerate() {
        let ceiling = Duration::from_secs(1 << i).min(Duration::from_secs(60));
        assert!(*d <= ceiling, "sleep {i}: {d:?} > {ceiling:?}");
    }
    // The ceilings are 1, 2, 4, 8, 16, 32, 60 and 60 s.
    let total: Duration = sleeps.iter().sum();
    assert!(total <= Duration::from_secs(183), "{total:?}");
    assert_eq!(clock.now() - start, total);
}

#[tokio::test]
async fn rate_limit_waits_for_retry_after() {
    let clock = FakeClock::new();
    let limited = err(ErrorClass::RateLimited {
        retry_after: Some(Duration::from_secs(30)),
    });
    let (out, calls, _) = run_script(&clock, vec![Err(limited), Ok(7)]).await;
    assert_eq!(out.unwrap(), 7);
    assert_eq!(calls, 2);
    assert_eq!(clock.sleeps(), vec![Duration::from_secs(30)]);
}

#[tokio::test]
async fn wait_beyond_max_wait_returns_for_pause() {
    let clock = FakeClock::new();
    let two_hours = Duration::from_secs(2 * 3600);
    let limited = err(ErrorClass::RateLimited {
        retry_after: Some(two_hours),
    });
    let (out, calls, seen) = run_script(&clock, vec![Err(limited), Ok(7)]).await;
    assert_eq!(
        out.unwrap_err().class,
        ErrorClass::RateLimited {
            retry_after: Some(two_hours)
        }
    );
    assert_eq!(calls, 1);
    assert_eq!(seen.len(), 1);
    assert!(clock.sleeps().is_empty());
}

#[tokio::test]
async fn rate_limit_waits_share_one_max_wait_budget() {
    let clock = FakeClock::new();
    let limited = err(ErrorClass::RateLimited {
        retry_after: Some(Duration::from_secs(60)),
    });
    let script = (0..20).map(|_| Err(limited.clone())).collect();
    let (out, calls, seen) = run_script(&clock, script).await;
    assert_eq!(out.unwrap_err().class, limited.class);
    let total: Duration = clock.sleeps().iter().sum();
    assert!(total <= Duration::from_secs(15 * 60), "{total:?}");
    // 15 waits of 60 s fill the budget exactly; the 16th attempt returns.
    assert_eq!(clock.sleeps().len(), 15);
    assert_eq!(calls, 16);
    let attempts: Vec<u32> = seen.iter().map(|(_, n)| *n).collect();
    assert_eq!(attempts, (1..=16).collect::<Vec<u32>>());
}

#[tokio::test]
async fn rate_limit_without_reset_waits_from_a_minute_doubling_within_max_wait() {
    let clock = FakeClock::new();
    let limited = err(ErrorClass::RateLimited { retry_after: None });
    let script = (0..20).map(|_| Err(limited.clone())).collect();
    let (out, calls, _) = run_script(&clock, script).await;
    assert_eq!(out.unwrap_err().class, limited.class);
    // 60 + 120 + 240 + 480 s fill the 15-minute budget; the fifth attempt returns.
    let secs: Vec<u64> = clock.sleeps().iter().map(Duration::as_secs).collect();
    assert_eq!(secs, vec![60, 120, 240, 480]);
    assert_eq!(calls, 5);
}

#[tokio::test]
async fn zero_retry_after_waits_at_least_base_and_is_bounded() {
    let clock = FakeClock::new();
    let limited = err(ErrorClass::RateLimited {
        retry_after: Some(Duration::ZERO),
    });
    let script = (0..2000).map(|_| Err(limited.clone())).collect();
    let (out, calls, seen) = run_script(&clock, script).await;
    assert_eq!(out.unwrap_err().class, limited.class);
    let sleeps = clock.sleeps();
    let base = RetryPolicy::default().base;
    assert!(sleeps.iter().all(|d| *d >= base), "{sleeps:?}");
    let total: Duration = sleeps.iter().sum();
    assert!(total <= Duration::from_secs(15 * 60), "{total:?}");
    assert_eq!(calls, sleeps.len() + 1);
    assert_eq!(seen.len(), calls);
    assert!(calls < 2000);
}

#[tokio::test]
async fn on_attempt_sees_every_failed_attempt() {
    let clock = FakeClock::new();
    let billed = Usage {
        input: 5,
        output: 2,
        ..Usage::default()
    };
    let mut first = err(ErrorClass::Overloaded);
    first.usage = Some(billed);
    let script = [Err(first), Err(err(ErrorClass::Overloaded)), Ok(3)];
    let calls = Mutex::new(0usize);
    let mut seen: Vec<(Option<Usage>, u32, usize)> = Vec::new();
    let out = with_retries(
        &RetryPolicy::default(),
        &clock,
        // Records how many sleeps had happened when it was called: it runs before the wait.
        |e, n| {
            seen.push((e.usage, n, clock.sleeps().len()));
            ControlFlow::Continue(())
        },
        || {
            let i = {
                let mut c = calls.lock().unwrap();
                *c += 1;
                *c - 1
            };
            let r = script[i].clone();
            async move { r }
        },
    )
    .await;
    assert_eq!(out.unwrap(), 3);
    assert_eq!(seen, vec![(Some(billed), 1, 0), (None, 2, 1)]);
}

#[tokio::test]
async fn on_attempt_sees_the_last_failed_attempt_too() {
    let clock = FakeClock::new();
    let script = (0..9).map(|_| Err(err(ErrorClass::Dropped))).collect();
    let (_, _, seen) = run_script(&clock, script).await;
    let attempts: Vec<u32> = seen.iter().map(|(_, n)| *n).collect();
    assert_eq!(attempts, (1..=9).collect::<Vec<u32>>());
}

#[tokio::test]
async fn on_attempt_break_stops_retries() {
    let clock = FakeClock::new();
    let calls = Mutex::new(0usize);
    let mut seen = Vec::new();
    let out = with_retries(
        &RetryPolicy::default(),
        &clock,
        // Stops after the second failed attempt, as a caller over its budget would.
        |e, n| {
            seen.push((e.class.clone(), n));
            if n == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
        || {
            *calls.lock().unwrap() += 1;
            async { Err::<u32, _>(err(ErrorClass::Overloaded)) }
        },
    )
    .await;
    assert_eq!(out.unwrap_err().class, ErrorClass::Overloaded);
    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(
        seen,
        [(ErrorClass::Overloaded, 1), (ErrorClass::Overloaded, 2)]
    );
    // No wait follows the attempt that broke.
    assert_eq!(clock.sleeps().len(), 1);
}

#[test]
fn fake_clock_utc_advances_with_sleep() {
    let clock = FakeClock::new();
    let t0 = clock.utc_now();
    futures::executor::block_on(clock.sleep(Duration::from_secs(90)));
    assert_eq!((clock.utc_now() - t0).whole_seconds(), 90);
}

// --- Through the Anthropic client ---

fn request() -> ModelRequest {
    ModelRequest {
        model: "claude-opus-5-5".to_owned(),
        system: vec![],
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Read src/main.rs".to_owned(),
                extra: Map::new(),
            }],
        }],
        tools: vec![],
        max_tokens: 1024,
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        session_key: None,
    }
}

fn provider(server: &MockServer) -> AnthropicProvider {
    AnthropicProvider::new(
        Url::parse(&server.uri()).unwrap(),
        SecretString::from("sk-ant-test-key"),
    )
}

fn sse(body: impl Into<String>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into(), "text/event-stream")
}

/// Streams one attempt to the end. Every `ToolUse` it yields is counted in `tool_uses`,
/// as the caller would run it.
async fn attempt(
    p: &AnthropicProvider,
    tool_uses: &Mutex<usize>,
) -> Result<Vec<StreamEvent>, ProviderError> {
    let mut stream = p.stream(&request()).await?;
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        let ev = ev?;
        if matches!(ev, StreamEvent::BlockDone(ContentBlock::ToolUse { .. })) {
            *tool_uses.lock().unwrap() += 1;
        }
        events.push(ev);
    }
    Ok(events)
}

#[tokio::test]
async fn dropped_stream_retries_whole_request() {
    let server = MockServer::start().await;
    // Mounted first, so it answers first; then the complete turn takes over.
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse(fixture("truncated_tool_input.sse")))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse(fixture("tool_turn.sse")))
        .expect(1)
        .mount(&server)
        .await;
    let p = provider(&server);
    let clock = FakeClock::new();
    let tool_uses = Mutex::new(0usize);
    let mut seen = Vec::new();
    let events = with_retries(
        &RetryPolicy::default(),
        &clock,
        |e, n| {
            seen.push((e.class.clone(), e.usage, n));
            ControlFlow::Continue(())
        },
        || attempt(&p, &tool_uses),
    )
    .await
    .unwrap();
    assert_eq!(*tool_uses.lock().unwrap(), 1);
    assert!(matches!(events.last(), Some(StreamEvent::Done { .. })));
    // The failed attempt was classified Dropped and carried its billed usage.
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, ErrorClass::Dropped);
    assert!(seen[0].1.is_some());
    assert_eq!(seen[0].2, 1);
    assert_eq!(clock.sleeps().len(), 1);
}

#[tokio::test]
async fn http_529_surfaces_as_overloaded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(529).set_body_raw(
            envelope("overloaded_error", "Overloaded"),
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let err = provider(&server).stream(&request()).await.err().unwrap();
    assert_eq!(err.class, ErrorClass::Overloaded);
    assert_eq!(err.status, Some(529));
}

#[tokio::test]
async fn http_429_reads_retry_after_from_the_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "12")
                .set_body_raw(
                    envelope("rate_limit_error", "slow down"),
                    "application/json",
                ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let err = provider(&server).stream(&request()).await.err().unwrap();
    assert_eq!(
        err.class,
        ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(12))
        }
    );
}

#[tokio::test]
async fn http_400_credit_balance_is_credits_exhausted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_raw(fixture_body("credit_balance_400.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let err = provider(&server).stream(&request()).await.err().unwrap();
    assert_eq!(err.class, ErrorClass::CreditsExhausted);
    assert_eq!(err.status, Some(400));
}

#[tokio::test]
async fn mid_stream_credit_balance_is_credits_exhausted() {
    let server = MockServer::start().await;
    let start =
        r#"{"type":"message_start","message":{"usage":{"input_tokens":4,"output_tokens":1}}}"#;
    // The fixture's envelope on one line, as an SSE `data:` field carries it.
    let data: serde_json::Value =
        serde_json::from_str(&fixture_body("credit_balance_400.json")).unwrap();
    let body = format!("event: message_start\ndata: {start}\n\nevent: error\ndata: {data}\n\n");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse(body))
        .expect(1)
        .mount(&server)
        .await;
    let events: Vec<_> = provider(&server)
        .stream(&request())
        .await
        .unwrap()
        .collect()
        .await;
    let err = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::CreditsExhausted);
    assert_eq!(err.status, None);
}

#[tokio::test]
async fn mid_stream_overloaded_is_overloaded() {
    let server = MockServer::start().await;
    let start =
        r#"{"type":"message_start","message":{"usage":{"input_tokens":4,"output_tokens":1}}}"#;
    let body = format!(
        "event: message_start\ndata: {start}\n\nevent: error\ndata: {}\n\n",
        envelope("overloaded_error", "Overloaded")
    );
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse(body))
        .expect(1)
        .mount(&server)
        .await;
    let events: Vec<_> = provider(&server)
        .stream(&request())
        .await
        .unwrap()
        .collect()
        .await;
    let err = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(err.class, ErrorClass::Overloaded);
    assert_eq!(err.status, None);
    assert_eq!(
        err.usage,
        Some(Usage {
            input: 4,
            output: 1,
            ..Usage::default()
        })
    );
}
