//! Classifying provider errors, and what the retry driver does with each class.

use std::time::Duration;

use fusor_protocol::ErrorClass;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

/// What to do after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAction {
    /// Retry after an exponential backoff with full jitter.
    Backoff,
    /// A rate limit: retry after the server's wait, or, when it sent no reset time
    /// (`None`), after a wait from one minute doubling to 15 minutes. Either counts
    /// against `RetryPolicy::max_wait`.
    WaitFor(Option<Duration>),
    /// Stop and pause the session: only the user can fix it (spend, credits, key, model).
    Pause,
    /// Stop and fail the turn: retrying the same request cannot succeed.
    Fail,
}

/// The retry decision for an error class.
pub fn retry_action(c: &ErrorClass) -> RetryAction {
    match c {
        ErrorClass::Overloaded | ErrorClass::Dropped => RetryAction::Backoff,
        ErrorClass::RateLimited { retry_after } => RetryAction::WaitFor(*retry_after),
        ErrorClass::SpendCap
        | ErrorClass::CreditsExhausted
        | ErrorClass::Auth
        | ErrorClass::RetiredModel
        | ErrorClass::SignInEnded
        | ErrorClass::PlanLimit => RetryAction::Pause,
        ErrorClass::ContextOverflow | ErrorClass::Invalid => RetryAction::Fail,
    }
}

/// The `error.details.error_code` of the 429 sent once the usage tier's monthly spend
/// cap is reached. It has no `retry-after` and keeps failing until the month turns.
/// Pinned by `tests/fixtures/anthropic/spend_cap_429.json`.
const SPEND_CAP_CODE: &str = "enforced_spend_limit_reached";

/// The documented starts of the 400 message sent once a spend limit the user set, on the
/// organisation or on a workspace, is reached, lowercased. Pinned by
/// `tests/fixtures/anthropic/spend_limit_400.json`.
/// Source: https://platform.claude.com/docs/en/api/rate-limits#setting-your-own-spend-limit
const SPEND_LIMIT_TEXTS: [&str; 2] = [
    "you have reached your specified api usage limits",
    "you have reached your specified workspace api usage limits",
];

/// The start of the 400 `invalid_request_error` message sent when prepaid credits run
/// out, lowercased. This is the commonly observed text; the docs document only 402
/// `billing_error`. Pinned by `tests/fixtures/anthropic/credit_balance_400.json`.
const CREDIT_BALANCE_TEXT: &str = "your credit balance is too low";

/// Classifies an Anthropic error. `status` is the HTTP status, or `None` for an error
/// with no HTTP response (a transport failure) or one that arrived mid-stream. `body` is
/// the `{"type":"error","error":{"type":..,"message":..}}` envelope when there is one,
/// otherwise any text describing the failure.
///
/// The envelope's `error.type` decides first; the status decides when the type is
/// missing or unknown. With neither, the request was cut off: `Dropped`.
pub fn classify_anthropic(status: Option<u16>, headers: &HeaderMap, body: &str) -> ErrorClass {
    let Envelope {
        kind,
        message,
        error_code,
    } = envelope(body);
    if error_code.as_deref() == Some(SPEND_CAP_CODE) {
        return ErrorClass::SpendCap;
    }
    let lower = message.to_ascii_lowercase();
    let by_type = match kind.as_deref() {
        Some("rate_limit_error") => Some(429),
        Some("billing_error") => Some(402),
        Some("authentication_error") => Some(401),
        Some("permission_error") => Some(403),
        Some("not_found_error") => Some(404),
        Some("request_too_large") => Some(413),
        Some("invalid_request_error") => Some(400),
        Some("api_error") => Some(500),
        Some("timeout_error") => Some(504),
        Some("overloaded_error") => Some(529),
        _ => None,
    };
    let Some(code) = by_type.or(status) else {
        return ErrorClass::Dropped;
    };
    match code {
        429 => ErrorClass::RateLimited {
            retry_after: retry_after(headers),
        },
        402 => ErrorClass::CreditsExhausted,
        401 | 403 => ErrorClass::Auth,
        404 if message.starts_with("model:") => ErrorClass::RetiredModel,
        400 if SPEND_LIMIT_TEXTS.iter().any(|t| lower.starts_with(t)) => ErrorClass::SpendCap,
        400 if lower.starts_with(CREDIT_BALANCE_TEXT) => ErrorClass::CreditsExhausted,
        400 if lower.contains("prompt is too long") => ErrorClass::ContextOverflow,
        500..=599 => ErrorClass::Overloaded,
        _ => ErrorClass::Invalid,
    }
}

/// The parts of an error envelope the classifier reads.
struct Envelope {
    /// `error.type`.
    kind: Option<String>,
    /// `error.message`, or the whole body when there is none.
    message: String,
    /// `error.details.error_code`.
    error_code: Option<String>,
}

fn envelope(body: &str) -> Envelope {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Envelope {
            kind: None,
            message: body.to_owned(),
            error_code: None,
        };
    };
    let error = &v["error"];
    let text = |v: &Value| v.as_str().map(str::to_owned);
    Envelope {
        kind: text(&error["type"]),
        message: text(&error["message"]).unwrap_or_else(|| body.to_owned()),
        error_code: text(&error["details"]["error_code"]),
    }
}

/// `retry-after` in whole seconds. Anthropic sends delta-seconds; an HTTP date is
/// ignored and the caller backs off instead.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let v = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    v.parse::<u64>().ok().map(Duration::from_secs)
}

/// The 429 codes the error-codes guide lists for billing limits a retry cannot fix.
/// Source: https://developers.openai.com/api/docs/guides/error-codes (checked 2026-11-15).
const OPENAI_SPEND_CODES: [&str; 3] = [
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
];

/// Classifies an OpenAI error. `status` is the HTTP status, or `None` for an error that
/// arrived mid-stream (an `error` event or a `response.failed` response) or had no HTTP
/// response at all. `body` is the `{"error":{"message","type","param","code"}}` envelope,
/// the stream event's data, or any text describing the failure.
///
/// `error.code` decides first, then `error.type` (the guide says billing errors may
/// carry only `type: insufficient_quota`), then the status. With none of them, the
/// request was cut off: `Dropped`. `model_not_found` and `context_length_exceeded` are
/// the codes the API sends for an unknown model and an over-long input; the guide does
/// not list them.
/// Source: https://developers.openai.com/api/docs/guides/error-codes (checked 2026-11-15).
pub fn classify_openai(status: Option<u16>, headers: &HeaderMap, body: &str) -> ErrorClass {
    let (code, kind) = openai_code(body);
    let rate_limited = || ErrorClass::RateLimited {
        retry_after: openai_retry_after(headers),
    };
    match code.as_deref() {
        Some("insufficient_quota" | "credit_balance_exhausted") => {
            return ErrorClass::CreditsExhausted;
        }
        Some(c) if OPENAI_SPEND_CODES.contains(&c) => return ErrorClass::SpendCap,
        Some("context_length_exceeded") => return ErrorClass::ContextOverflow,
        Some("model_not_found") => return ErrorClass::RetiredModel,
        Some("invalid_api_key") => return ErrorClass::Auth,
        Some("rate_limit_exceeded" | "slow_down") => return rate_limited(),
        Some("server_error" | "server_is_overloaded") => return ErrorClass::Overloaded,
        _ => {}
    }
    if kind.as_deref() == Some("insufficient_quota") {
        return ErrorClass::CreditsExhausted;
    }
    match status {
        Some(429) => rate_limited(),
        Some(401 | 403) => ErrorClass::Auth,
        Some(404) => ErrorClass::RetiredModel,
        // A request timeout or a conflict with no known code is transient: send it again.
        Some(408 | 409) => ErrorClass::Dropped,
        Some(500..=599) => ErrorClass::Overloaded,
        Some(_) => ErrorClass::Invalid,
        None if code.is_some() || kind.is_some() => ErrorClass::Invalid,
        None => ErrorClass::Dropped,
    }
}

/// The error's `code` and `type`, from an HTTP error envelope (`error`), a failed
/// response (`response.error`) or a stream `error` event (top level, where `type` names
/// the event and is not returned).
fn openai_code(body: &str) -> (Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return (None, None);
    };
    let text = |v: &Value| v.as_str().map(str::to_owned);
    for error in [&v["error"], &v["response"]["error"]] {
        if error.is_object() {
            return (text(&error["code"]), text(&error["type"]));
        }
    }
    (text(&v["code"]), None)
}

/// A plan failure retains only the class and a cleaned code, never the response text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanFailure {
    pub class: ErrorClass,
    pub code: Option<String>,
}

// OpenAI's pages for the sign-in programme, read 2026-12-15; confirm on the first live run.
const USAGE_LIMIT_EXCEEDED: &str = "subscription_sharing_usage_limit_exceeded";
const USAGE_UNAVAILABLE: &str = "subscription_sharing_usage_unavailable";
const USER_UNAVAILABLE: &str = "subscription_sharing_user_unavailable";
const USER_NOT_ELIGIBLE: &str = "subscription_sharing_user_not_eligible";
const UNSUPPORTED_CAPABILITY: &str = "subscription_sharing_unsupported_capability";
const ROUTE_NOT_SUPPORTED: &str = "subscription_sharing_route_not_supported";
const INVALID_USER: &str = "subscription_sharing_invalid_user";
const SCOPE_NOT_AUTHORIZED: &str = "chatpass_v2_scope_not_authorized";
const INVALID_AUTHORIZATION_CONTEXT: &str = "chatpass_v2_invalid_authorization_context";

fn is_plan_code(code: &str) -> bool {
    code.starts_with("subscription_sharing_") || code.starts_with("chatpass_v2_")
}

/// Whether the key path's table names `code`. With no status, `classify_openai` answers
/// `Invalid` for every code its table does not name, and something else for each it does.
fn key_table_names(code: &str) -> bool {
    let body = serde_json::json!({ "error": { "code": code } }).to_string();
    classify_openai(None, &HeaderMap::new(), &body) != ErrorClass::Invalid
}

/// The code to classify by: a plan code from any code location or either type location,
/// else the first string code, even if an earlier envelope has no code. It is kept only if
/// it is clean and is a plan code or one the key table names; otherwise it is `unknown`.
fn plan_code(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let codes = [
        &v["error"]["code"],
        &v["response"]["error"]["code"],
        &v["code"],
    ];
    let types = [&v["error"]["type"], &v["response"]["error"]["type"]];
    let code = codes
        .iter()
        .chain(&types)
        .filter_map(|c| c.as_str())
        .find(|c| is_plan_code(c))
        .or_else(|| codes.iter().find_map(|c| c.as_str()))?;
    let clean = (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let kept = clean && (is_plan_code(code) || key_table_names(code));
    Some(if kept { code } else { "unknown" }.to_owned())
}

/// Classify a plan response or a mid-stream failure (`status` is `None`).
/// A 401 takes precedence over every code. No plan failure should suggest fixing a key.
pub fn classify_openai_plan(status: Option<u16>, headers: &HeaderMap, body: &str) -> PlanFailure {
    let code = plan_code(body);
    let class = match code.as_deref() {
        _ if status == Some(401) => ErrorClass::SignInEnded,
        Some(USAGE_LIMIT_EXCEEDED) => ErrorClass::PlanLimit,
        Some(USAGE_UNAVAILABLE | USER_UNAVAILABLE) => ErrorClass::Overloaded,
        Some(USER_NOT_ELIGIBLE | UNSUPPORTED_CAPABILITY | ROUTE_NOT_SUPPORTED) => {
            ErrorClass::Invalid
        }
        Some(INVALID_USER | SCOPE_NOT_AUTHORIZED | INVALID_AUTHORIZATION_CONTEXT) => {
            ErrorClass::SignInEnded
        }
        Some(c) if c.starts_with("chatpass_v2_") => ErrorClass::SignInEnded,
        Some(c) if c.starts_with("subscription_sharing_") => match status {
            Some(500..=599) => ErrorClass::Overloaded,
            _ => ErrorClass::Invalid,
        },
        _ if status == Some(403) => ErrorClass::SignInEnded,
        _ => match classify_openai(status, headers, body) {
            ErrorClass::Auth => ErrorClass::SignInEnded,
            other => other,
        },
    };
    PlanFailure { class, code }
}

/// How long a 429 asks to wait: `retry-after` in seconds when sent, else the longer of
/// the `x-ratelimit-reset-requests` and `x-ratelimit-reset-tokens` durations (`1s`,
/// `6m0s`, `20ms`).
fn openai_retry_after(headers: &HeaderMap) -> Option<Duration> {
    retry_after(headers).or_else(|| {
        ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"]
            .into_iter()
            .filter_map(|h| headers.get(h)?.to_str().ok().and_then(go_duration))
            .max()
    })
}

/// Parses a duration written as number-and-unit pairs (`h`, `m`, `s`, `ms`), such as
/// `1h2m3.5s` or `20ms`.
fn go_duration(s: &str) -> Option<Duration> {
    let mut rest = s.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = 0f64;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let n: f64 = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let (scale, len) = if rest.starts_with("ms") {
            (0.001, 2)
        } else if rest.starts_with('h') {
            (3600.0, 1)
        } else if rest.starts_with('m') {
            (60.0, 1)
        } else if rest.starts_with('s') {
            (1.0, 1)
        } else {
            return None;
        };
        total += n * scale;
        rest = &rest[len..];
    }
    Duration::try_from_secs_f64(total).ok()
}

/// Classifies an OpenRouter error. `status` is the HTTP status, or `None` for an error
/// that arrived mid-stream (a chunk with a top-level `error`) or had no HTTP response at
/// all. `body` is the `{"error":{"code","message","metadata"}}` envelope, the stream
/// chunk, or any text describing the failure.
///
/// The status decides, else the envelope's numeric `error.code`, which is HTTP-style. An
/// over-long input is a 400 whose `metadata.error_type`, or whose message, names the
/// context length. With neither status nor code, the request was cut off: `Dropped`.
/// Source: https://openrouter.ai/docs/api/reference/errors-and-debugging (checked
/// 2026-11-16).
pub fn classify_openrouter(status: Option<u16>, headers: &HeaderMap, body: &str) -> ErrorClass {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let error = &v["error"];
    let code = error["code"].as_u64().and_then(|c| u16::try_from(c).ok());
    let Some(code) = status.or(code) else {
        return ErrorClass::Dropped;
    };
    let message = error["message"]
        .as_str()
        .unwrap_or(body)
        .to_ascii_lowercase();
    let overflow = error["metadata"]["error_type"] == "context_length_exceeded"
        || message.contains("context_length_exceeded")
        || message.contains("context length")
        || message.contains("prompt is too long");
    match code {
        402 => ErrorClass::CreditsExhausted,
        429 => ErrorClass::RateLimited {
            retry_after: retry_after(headers),
        },
        401 | 403 => ErrorClass::Auth,
        404 => ErrorClass::RetiredModel,
        408 => ErrorClass::Dropped,
        400 | 413 if overflow => ErrorClass::ContextOverflow,
        500..=599 => ErrorClass::Overloaded,
        _ => ErrorClass::Invalid,
    }
}
