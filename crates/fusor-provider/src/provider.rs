//! The provider-neutral request, stream and error types, and the `Provider` trait.

use std::fmt;

use async_trait::async_trait;
use fusor_protocol::{
    CacheIntent, ContentBlock, Effort, ErrorClass, Message, ProviderId, StopReason, ToolSpec, Usage,
};
use futures::stream::BoxStream;
use reqwest::header::HeaderMap;
use url::Url;

use crate::Destination;

/// One block of the system prompt. `cache: true` puts a cache breakpoint after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemBlock {
    pub text: String,
    pub cache: bool,
}

/// Everything one model request needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub model: String,
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    /// The destination that produced each message, index for index with `messages`. `None`,
    /// or no entry, for a message no model produced. Such a message is sent as it is.
    pub origins: Vec<Option<Destination>>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    /// A stable key for the conversation, set by the session to its id. OpenAI sends it
    /// as `prompt_cache_key`; Anthropic ignores it.
    pub session_key: Option<String>,
}

/// One item of a streamed response.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A piece of visible text, as it arrives.
    TextDelta(String),
    /// A finished content block.
    BlockDone(ContentBlock),
    /// The response finished: why it stopped, its merged usage and the whole assistant
    /// message, every block in index order.
    Done {
        stop: StopReason,
        usage: Usage,
        message: Message,
    },
}

/// A failed request or stream. `status` is the HTTP status when there was one.
///
/// `usage` is set when the response started (`message_start` arrived) before it failed:
/// the provider bills those tokens, so the caller adds them to the session's spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub class: ErrorClass,
    pub status: Option<u16>,
    /// Boxed text saves a capacity word so the error can keep billed usage inline.
    pub message: Box<str>,
    pub usage: Option<Usage>,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "provider error ({:?}", self.class)?;
        if let Some(status) = self.status {
            write!(f, ", HTTP {status}")?;
        }
        write!(f, "): {}", self.message)
    }
}

impl std::error::Error for ProviderError {}

/// Who pays for a request this provider serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// An API key billed per token. Dollar budgets count these requests.
    Metered,
    /// The person's ChatGPT plan. Fusor cannot price these requests.
    Plan,
}

/// A model provider that streams responses.
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;

    fn access(&self) -> Access {
        Access::Metered
    }

    /// Sends `req` and returns its event stream. An error before the response starts
    /// returns `Err`; an error mid-stream is the stream's last item.
    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError>;

    /// Tests the key: the model ids it can use, from the provider's free model-list or key
    /// endpoint. `None` means the provider cannot say, so callers skip the presence check.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        Ok(None)
    }
}

/// Consume the JSON tree before waiting for the response.
pub(crate) fn wire_bytes(body: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&body).expect("a JSON value always serializes")
}

/// `base` with `segments` appended, keeping any path prefix and query on it.
pub(crate) fn join(base: &Url, segments: &[&str]) -> Result<Url, ProviderError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| ProviderError {
            class: ErrorClass::Invalid,
            status: None,
            message: format!("base URL {base} cannot take a path").into(),
            usage: None,
        })?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

/// GETs `url` with `headers` and reads model ids with the provider's list reader.
/// A failed request or status is classified by `classify`, as a request's would be.
pub(crate) async fn list_ids(
    client: &reqwest::Client,
    url: Url,
    headers: HeaderMap,
    classify: fn(Option<u16>, &HeaderMap, &str) -> ErrorClass,
    read: fn(&serde_json::Value) -> Vec<String>,
) -> Result<Vec<String>, ProviderError> {
    let error = |class, status, message: String| ProviderError {
        class,
        status,
        message: message.into(),
        usage: None,
    };
    let resp = client
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| error(ErrorClass::Dropped, None, format!("request failed: {e}")))?;
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    // A body cut off is a dropped request, like a failed send; a refusal is still
    // classified by its status alone.
    let text = match resp.text().await {
        Ok(text) => text,
        Err(e) if status.is_success() => {
            return Err(error(
                ErrorClass::Dropped,
                None,
                format!("reading the model list failed: {e}"),
            ));
        }
        Err(_) => String::new(),
    };
    if !status.is_success() {
        let status = Some(status.as_u16());
        return Err(error(classify(status, &resp_headers, &text), status, text));
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        error(
            ErrorClass::Invalid,
            Some(status.as_u16()),
            format!("the model list is not JSON: {e}"),
        )
    })?;
    Ok(read(&v))
}

pub(crate) fn data_ids(v: &serde_json::Value) -> Vec<String> {
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect()
}

// Keep observation (including evaluation of its arguments) out of ordinary
// builds. The plan transport has just one gated constructor, for loopback.
macro_rules! observe {
    (non_stream($response:expr).await) => {
        #[cfg(feature = "test-util")]
        $crate::provider::probe::non_stream($response).await;
    };
    ($method:ident($($arg:expr),*)) => {
        #[cfg(feature = "test-util")]
        $crate::provider::probe::record(|facts| facts.$method($($arg),*));
    };
}
pub(crate) use observe;

/// Facts lost in normal plan decoding. Service strings are untrusted, even
/// identifiers. Only the owner check can scrub them with its sign-in scanner.
#[cfg(feature = "test-util")]
pub(crate) mod probe {
    use std::cell::Cell;
    use std::error::Error;

    use reqwest::{Body, Request, Response, StatusCode};
    use serde_json::Value;

    use crate::anthropic::sse::Decoder;

    #[derive(Default)]
    pub struct PlanFacts {
        pub shape: Option<&'static str>,
        /// None until a response.completed event, even if an incomplete event had usage.
        pub completed_usage: Option<bool>,
        pub sent_to: Option<String>,
        pub request_accept: Option<String>,
        pub request_model: Option<String>,
        pub fields: Vec<String>,
        pub http: Option<Result<u16, &'static str>>,
        pub request_id: Option<String>,
        pub content_type: Option<String>,
        pub content_encoding: Option<String>,
        pub transfer_encoding: Option<String>,
        pub invalid: Option<PlanInvalid>,
        pub response_model: Option<String>,
        pub error: Option<PlanError>,
        pub events: Vec<String>,
        pub stream_error: Option<PlanError>,
    }

    pub enum PlanInvalid {
        ContentType {
            bytes: usize,
            limited: bool,
            body: PlanBody,
        },
        EventData {
            name: Option<String>,
            bytes: usize,
            starts_object: bool,
        },
        StreamUtf8,
    }

    pub enum PlanBody {
        Object {
            keys: Vec<String>,
            object: Option<String>,
            status: Option<String>,
        },
        OtherJson,
        Text {
            html: bool,
            sse: bool,
            event: Option<String>,
            data_type: Option<String>,
        },
    }

    #[derive(Default)]
    pub struct PlanError {
        pub kind: Option<String>,
        pub code: Option<String>,
        pub param: Option<String>,
        pub message: Option<String>,
    }

    fn text(value: &Value) -> Option<String> {
        value.as_str().map(str::to_owned)
    }

    impl PlanError {
        fn read(value: &Value) -> Option<Self> {
            let nested = [&value["error"], &value["response"]["error"]]
                .into_iter()
                .find(|v| v.is_object());
            // A bare error event (or plan code) can also carry a message.
            // Never treat arbitrary top-level message text as an error.
            let flat = value["type"] == "error" || value["code"].is_string();
            let error = nested.or_else(|| flat.then_some(value))?;
            Some(Self {
                // At the top level of an SSE event, type names the event.
                kind: nested.and_then(|e| text(&e["type"])),
                code: text(&error["code"]),
                param: text(&error["param"]),
                message: text(&error["message"]),
            })
        }
    }

    fn transport(error: &reqwest::Error) -> &'static str {
        if error.is_timeout() {
            return "timeout";
        }
        // reqwest includes TLS failures in is_connect(). Look only for
        // indications in the underlying causes, never retain their text.
        let mut cause = error.source();
        while let Some(e) = cause {
            let reason = e.to_string().to_ascii_lowercase();
            if ["tls", "ssl", "certificate", "handshake"]
                .iter()
                .any(|s| reason.contains(s))
            {
                return "tls";
            }
            cause = e.source();
        }
        if error.is_connect() {
            "connect"
        } else {
            "other"
        }
    }

    impl PlanFacts {
        pub(crate) fn request(&mut self, request: &Request) {
            // The model list has no body. Only observe the actual buffered
            // inference request, before its bearer header is attached.
            let Some(bytes) = request.body().and_then(Body::as_bytes) else {
                return;
            };
            self.sent_to = Some(format!("{} {}", request.method(), request.url().path()));
            self.request_accept = request
                .headers()
                .get(reqwest::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            if let Ok(Value::Object(fields)) = serde_json::from_slice(bytes) {
                self.request_model = fields.get("model").and_then(text);
                self.fields = fields.keys().cloned().collect();
                self.fields.sort_unstable();
            }
        }

        pub(crate) fn response(&mut self, response: &Result<Response, reqwest::Error>) {
            if self.sent_to.is_none() {
                return;
            }
            // A second attempt after a 401 supersedes the first.
            let headers = response.as_ref().ok().map(Response::headers);
            let header = |name: &str| headers?.get(name)?.to_str().ok().map(str::to_owned);
            self.request_id = header("x-request-id");
            self.content_type = header("content-type").filter(|s| !s.trim().is_empty());
            self.content_encoding = header("content-encoding");
            self.transfer_encoding = header("transfer-encoding");
            self.http = Some(
                response
                    .as_ref()
                    .map(|r| r.status().as_u16())
                    .map_err(transport),
            );
        }

        pub(crate) fn invalid_utf8(&mut self) {
            self.invalid = Some(PlanInvalid::StreamUtf8);
        }

        pub(crate) fn invalid_event(&mut self, name: Option<String>, data: &str) {
            self.invalid = Some(PlanInvalid::EventData {
                name,
                bytes: data.len(),
                starts_object: data.starts_with('{'),
            });
        }

        fn body(&mut self, bytes: &[u8]) -> PlanBody {
            match serde_json::from_slice::<Value>(bytes) {
                Ok(value) => {
                    let Some(fields) = value.as_object() else {
                        return PlanBody::OtherJson;
                    };
                    let mut keys: Vec<_> = fields.keys().cloned().collect();
                    keys.sort_unstable();
                    self.response_model = text(&value["model"]);
                    if value["error"].is_object() {
                        self.error = PlanError::read(&value);
                    }
                    PlanBody::Object {
                        keys,
                        object: text(&value["object"]),
                        status: text(&value["status"]),
                    }
                }
                Err(_) => {
                    let bytes = bytes.trim_ascii_start();
                    let html = [b"<!doctype html".as_slice(), b"<html"].iter().any(|p| {
                        bytes
                            .get(..p.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(p))
                    });
                    let sse = bytes.starts_with(b"event:") || bytes.starts_with(b"data:");
                    let (event, data_type) = if sse {
                        first_event(bytes)
                    } else {
                        (None, None)
                    };
                    PlanBody::Text {
                        html,
                        sse,
                        event,
                        data_type,
                    }
                }
            }
        }

        fn model(&mut self, value: &Value) {
            if let Some(model) = text(&value["response"]["model"]).or_else(|| text(&value["model"]))
            {
                self.response_model = Some(model);
            }
        }

        pub(crate) fn http_error(&mut self, body: &str) {
            if self.sent_to.is_some()
                && let Ok(value) = serde_json::from_str(body)
            {
                self.model(&value);
                self.error = PlanError::read(&value).or_else(|| {
                    // Some plan refusals return just {"detail": "..."}.
                    if value.as_object()?.len() != 1 {
                        return None;
                    }
                    Some(PlanError {
                        message: Some(text(&value["detail"])?),
                        ..Default::default()
                    })
                });
            }
        }

        pub(crate) fn event(&mut self, event: &Value) {
            self.model(event);
            let Some(name) = event["type"].as_str() else {
                return;
            };
            if !self.events.iter().any(|seen| seen == name) {
                self.events.push(name.to_owned());
            }
            match name {
                "response.completed" => {
                    self.completed_usage = Some(event["response"]["usage"].is_object());
                }
                "response.failed" | "error" => self.stream_error = PlanError::read(event),
                _ => {}
            }
        }
    }

    tokio::task_local! {
        static FACTS: Cell<PlanFacts>;
    }

    fn first_event(bytes: &[u8]) -> (Option<String>, Option<String>) {
        let mut decoder = Decoder::default();
        // The sample can end after the data line, without the blank line
        // required to dispatch a real event. This is only a shape check.
        let lines = bytes.split_inclusive(|b| *b == b'\n');
        for line in lines.chain([b"\n\n".as_slice()]) {
            let Ok(events) = decoder.push(line) else {
                break;
            };
            if let Some(data) = events.first() {
                let kind = serde_json::from_str::<Value>(data)
                    .ok()
                    .and_then(|v| text(&v["type"]));
                return (decoder.names.pop_front().flatten(), kind);
            }
        }
        (None, None)
    }

    // Even in test builds, only the owner check may read a rejected response.
    pub(crate) async fn non_stream(mut response: Response) {
        if response.status() != StatusCode::OK || FACTS.try_with(|_| ()).is_err() {
            return;
        }
        const LIMIT: usize = 64 * 1024;
        let mut bytes = Vec::new();
        while bytes.len() < LIMIT {
            let Ok(Some(chunk)) = response.chunk().await else {
                break;
            };
            bytes.extend_from_slice(&chunk[..chunk.len().min(LIMIT - bytes.len())]);
        }
        record(|facts| {
            facts.invalid = Some(PlanInvalid::ContentType {
                bytes: bytes.len(),
                limited: bytes.len() == LIMIT,
                body: facts.body(&bytes),
            });
        });
    }

    pub async fn observe_plan<F: Future>(future: F) -> (F::Output, PlanFacts) {
        FACTS
            .scope(Cell::default(), async {
                (future.await, FACTS.with(Cell::take))
            })
            .await
    }

    pub(crate) fn record(update: impl FnOnce(&mut PlanFacts)) {
        let _ = FACTS.try_with(|slot| {
            let mut facts = slot.take();
            update(&mut facts);
            slot.set(facts);
        });
    }
}

/// OpenAI's usual list takes precedence, even when it is empty.
pub(crate) fn model_ids(v: &serde_json::Value) -> Vec<String> {
    if v["data"].is_array() {
        #[cfg(feature = "test-util")]
        probe::record(|facts| facts.shape = Some("data[].id"));
        return data_ids(v);
    }
    #[cfg(feature = "test-util")]
    probe::record(|facts| {
        facts.shape = Some(if v["models"].is_array() {
            "models[].slug"
        } else {
            "unrecognised"
        });
    });
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|m| m["slug"].as_str().map(str::to_owned))
        .collect()
}
