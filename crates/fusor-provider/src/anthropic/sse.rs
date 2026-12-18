//! Turns the Messages API's server-sent events into `StreamEvent`s.
//!
//! Event shapes: https://platform.claude.com/docs/en/build-with-claude/streaming

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Display;

use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason, Usage};
use futures::stream::{self, BoxStream, Stream, StreamExt};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cache::RequestCache;
use crate::errors::classify_anthropic;
use crate::provider::{ProviderError, StreamEvent};

/// The `input` a tool call gets when its streamed input is not valid JSON. The raw text
/// is kept under this key so the caller can answer with an error `tool_result`.
pub const INVALID_JSON_KEY: &str = "__invalid_json__";

/// An error with no usage yet; the stream attaches the billed usage before yielding it.
fn error(class: ErrorClass, message: impl Into<Box<str>>) -> ProviderError {
    ProviderError {
        class,
        status: None,
        message: message.into(),
        usage: None,
    }
}

fn invalid(message: impl Into<Box<str>>) -> ProviderError {
    error(ErrorClass::Invalid, message)
}

/// Splits a byte stream into SSE events and yields each event's `data`.
///
/// Only `data` fields matter: every Messages API and Responses API event repeats its type
/// inside the JSON.
/// An event still incomplete when the bytes end is discarded, as the SSE spec requires.
#[derive(Default)]
pub(crate) struct Decoder {
    buf: Vec<u8>,
    data: Option<String>,
    // The plan probe needs the wire name even when the data isn't JSON.
    #[cfg(feature = "test-util")]
    name: Option<String>,
    #[cfg(feature = "test-util")]
    pub(crate) names: VecDeque<Option<String>>,
}

impl Decoder {
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, ProviderError> {
        #[cfg(feature = "test-util")]
        self.names.clear();
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8(line).map_err(|_| invalid("event stream is not UTF-8"))?;
            #[cfg(feature = "test-util")]
            if let Some(value) = line.strip_prefix("event:") {
                self.name = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
            }
            if line.is_empty() {
                #[cfg(feature = "test-util")]
                {
                    let name = self.name.take().filter(|s| !s.is_empty());
                    if self.data.is_some() {
                        self.names.push_back(name);
                    }
                }
                out.extend(self.data.take());
            } else if let Some(value) = line.strip_prefix("data:") {
                let value = value.strip_prefix(' ').unwrap_or(value);
                match &mut self.data {
                    Some(data) => {
                        data.push('\n');
                        data.push_str(value);
                    }
                    None => self.data = Some(value.to_owned()),
                }
            }
        }
        Ok(out)
    }
}

/// A content block still streaming: its `content_block_start` object with the deltas
/// applied so far, and the tool input text when `input_json_delta`s arrive.
struct OpenBlock {
    block: Map<String, Value>,
    input_json: Option<String>,
}

impl OpenBlock {
    /// Appends `s` to the string field `key`, creating it if absent.
    fn append(&mut self, key: &str, s: &str) {
        match self.block.get_mut(key) {
            Some(Value::String(v)) => v.push_str(s),
            _ => {
                self.block
                    .insert(key.to_owned(), Value::String(s.to_owned()));
            }
        }
    }

    /// The finished block, built through `ContentBlock`'s `Deserialize` so unmodelled
    /// fields land in `extra` and unknown types in `Raw`.
    fn finish(mut self) -> Result<ContentBlock, ProviderError> {
        if let Some(raw) = self.input_json
            && !raw.trim().is_empty()
        {
            let input = serde_json::from_str::<Value>(&raw)
                .unwrap_or_else(|_| json!({ INVALID_JSON_KEY: raw }));
            self.block.insert("input".to_owned(), input);
        }
        serde_json::from_value(Value::Object(self.block))
            .map_err(|e| invalid(format!("malformed content block: {e}")))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    MessageStart {
        message: StartMessage,
    },
    ContentBlockStart {
        index: u64,
        content_block: Map<String, Value>,
    },
    ContentBlockDelta {
        index: u64,
        delta: Map<String, Value>,
    },
    ContentBlockStop {
        index: u64,
    },
    MessageDelta {
        delta: MessageDeltaBody,
        usage: Option<DeltaUsage>,
    },
    MessageStop,
    Error,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct StartMessage {
    usage: StartUsage,
}

#[derive(Deserialize)]
struct StartUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Default, Deserialize)]
struct CacheCreation {
    #[serde(default)]
    ephemeral_5m_input_tokens: u64,
    #[serde(default)]
    ephemeral_1h_input_tokens: u64,
}

#[derive(Deserialize)]
struct MessageDeltaBody {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct DeltaUsage {
    output_tokens: Option<u64>,
}

/// The state of one response as its events arrive.
struct Accumulator {
    cache: RequestCache,
    /// Set once `message_start` arrives: from then on the attempt is billed.
    usage: Option<Usage>,
    stop: Option<StopReason>,
    open: BTreeMap<u64, OpenBlock>,
    done: Vec<(u64, ContentBlock)>,
}

impl Accumulator {
    fn new(cache: RequestCache) -> Self {
        Self {
            cache,
            usage: None,
            stop: None,
            open: BTreeMap::new(),
            done: Vec::new(),
        }
    }

    /// The usage from `message_start`, merging `cache_creation_input_tokens` with the
    /// per-TTL breakdown: tokens the breakdown does not cover (it may be null or absent)
    /// go to the request's resolved tier.
    fn start_usage(&self, u: StartUsage) -> Usage {
        let split = u.cache_creation.unwrap_or_default();
        let mut cache_writes = self.cache.split_writes(
            split.ephemeral_5m_input_tokens,
            split.ephemeral_1h_input_tokens,
        );
        let uncovered = u
            .cache_creation_input_tokens
            .unwrap_or(0)
            .saturating_sub(cache_writes.total());
        cache_writes.add(self.cache.tier, uncovered);
        Usage {
            input: u.input_tokens,
            cache_writes,
            cache_read: u.cache_read_input_tokens.unwrap_or(0),
            output: u.output_tokens,
            thinking: None,
        }
    }

    /// Applies one event's data, pushing what it yields onto `out`. Returns `Ok(true)`
    /// after `Done`, when the response is over.
    fn handle(
        &mut self,
        data: &str,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> Result<bool, ProviderError> {
        let event: Event = serde_json::from_str(data)
            .map_err(|e| invalid(format!("malformed stream event: {e}")))?;
        match event {
            Event::MessageStart { message } => {
                self.usage = Some(self.start_usage(message.usage));
            }
            Event::ContentBlockStart {
                index,
                content_block,
            } => {
                self.open.insert(
                    index,
                    OpenBlock {
                        block: content_block,
                        input_json: None,
                    },
                );
            }
            Event::ContentBlockDelta { index, delta } => {
                let open = self
                    .open
                    .get_mut(&index)
                    .ok_or_else(|| invalid(format!("delta for unopened block {index}")))?;
                let field = |k: &str| delta.get(k).and_then(Value::as_str).unwrap_or("");
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        let text = field("text");
                        open.append("text", text);
                        out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
                    }
                    Some("thinking_delta") => open.append("thinking", field("thinking")),
                    Some("signature_delta") => open.append("signature", field("signature")),
                    Some("input_json_delta") => open
                        .input_json
                        .get_or_insert_default()
                        .push_str(field("partial_json")),
                    Some("citations_delta") => {
                        let citation = delta.get("citation").cloned().unwrap_or(Value::Null);
                        match open.block.get_mut("citations") {
                            Some(Value::Array(list)) => list.push(citation),
                            _ => {
                                open.block
                                    .insert("citations".to_owned(), Value::Array(vec![citation]));
                            }
                        }
                    }
                    // A delta type this client does not know yet: nothing to apply.
                    other => {
                        tracing::warn!(
                            delta_type = other.unwrap_or(""),
                            "unknown delta type skipped"
                        );
                    }
                }
            }
            Event::ContentBlockStop { index } => {
                let open = self
                    .open
                    .remove(&index)
                    .ok_or_else(|| invalid(format!("stop for unopened block {index}")))?;
                let block = open.finish()?;
                out.push_back(Ok(StreamEvent::BlockDone(block.clone())));
                self.done.push((index, block));
            }
            Event::MessageDelta { delta, usage } => {
                if let Some(stop) = delta.stop_reason {
                    self.stop = Some(StopReason::from(stop.as_str()));
                }
                // Cumulative: the last value wins.
                if let Some(output) = usage.and_then(|u| u.output_tokens) {
                    self.usage.get_or_insert_default().output = output;
                }
            }
            Event::MessageStop => {
                if let Some(index) = self.open.keys().next() {
                    return Err(invalid(format!(
                        "message_stop with block {index} still open"
                    )));
                }
                let stop = self
                    .stop
                    .take()
                    .ok_or_else(|| invalid("message_stop without a stop_reason"))?;
                let mut done = std::mem::take(&mut self.done);
                done.sort_by_key(|(index, _)| *index);
                out.push_back(Ok(StreamEvent::Done {
                    stop,
                    usage: self.usage.unwrap_or_default(),
                    message: Message {
                        role: Role::Assistant,
                        content: done.into_iter().map(|(_, b)| b).collect(),
                    },
                }));
                return Ok(true);
            }
            // The raw data keeps the `{"type":"error","error":{..}}` envelope an HTTP
            // error body has, so both are classified alike.
            Event::Error => {
                let class = classify_anthropic(None, &HeaderMap::new(), data);
                return Err(error(class, data));
            }
            Event::Other => {}
        }
        Ok(false)
    }
}

struct State<S> {
    input: S,
    decoder: Decoder,
    acc: Accumulator,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    over: bool,
}

impl<S> State<S> {
    /// Ends the stream with `e`, carrying the usage billed so far.
    fn fail(&mut self, mut e: ProviderError) {
        e.usage = self.acc.usage;
        self.queue.push_back(Err(e));
        self.over = true;
    }
}

/// Parses a Messages API event stream with the request's resolved cache tier. The stream
/// ends after `Done` or after its first error, which carries the usage billed so far
/// once `message_start` has arrived. Bytes that stop before `message_stop`, or a
/// transport error, yield `Dropped`.
pub fn events<S, B, E>(
    input: S,
    cache: RequestCache,
) -> BoxStream<'static, Result<StreamEvent, ProviderError>>
where
    S: Stream<Item = Result<B, E>> + Send + Unpin + 'static,
    B: AsRef<[u8]>,
    E: Display,
{
    let state = State {
        input,
        decoder: Decoder::default(),
        acc: Accumulator::new(cache),
        queue: VecDeque::new(),
        over: false,
    };
    stream::unfold(state, |mut st| async move {
        loop {
            if let Some(item) = st.queue.pop_front() {
                return Some((item, st));
            }
            if st.over {
                return None;
            }
            match st.input.next().await {
                Some(Ok(chunk)) => match st.decoder.push(chunk.as_ref()) {
                    Ok(datas) => {
                        for data in datas {
                            match st.acc.handle(&data, &mut st.queue) {
                                Ok(false) => {}
                                Ok(true) => {
                                    st.over = true;
                                    break;
                                }
                                Err(e) => {
                                    st.fail(e);
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => st.fail(e),
                },
                Some(Err(e)) => st.fail(error(
                    ErrorClass::Dropped,
                    format!("stream interrupted: {e}"),
                )),
                None => st.fail(error(
                    ErrorClass::Dropped,
                    "stream ended before message_stop",
                )),
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::{CacheIntent, CacheTier, ProviderId};

    const FIXTURE: &str = include_str!("../../tests/fixtures/anthropic/tool_turn.sse");

    fn cache(intent: CacheIntent) -> RequestCache {
        RequestCache::new(ProviderId::Anthropic, "claude-opus-5-5", intent)
    }

    async fn collect(
        chunks: Vec<Result<Vec<u8>, String>>,
    ) -> Vec<Result<StreamEvent, ProviderError>> {
        events(stream::iter(chunks), cache(CacheIntent::Long))
            .collect()
            .await
    }

    async fn run(body: &str, intent: CacheIntent) -> Vec<Result<StreamEvent, ProviderError>> {
        let chunks: Vec<Result<Vec<u8>, String>> = vec![Ok(body.as_bytes().to_vec())];
        events(stream::iter(chunks), cache(intent)).collect().await
    }

    fn sse(events: &[&str]) -> String {
        events.iter().map(|d| format!("data: {d}\n\n")).collect()
    }

    const STOP: [&str; 2] = [
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
        r#"{"type":"message_stop"}"#,
    ];

    fn done_usage(got: &[Result<StreamEvent, ProviderError>]) -> Usage {
        match got.last() {
            Some(Ok(StreamEvent::Done { usage, .. })) => *usage,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn uncovered_cache_writes_go_to_the_request_ttl() {
        // 1800 written, of which the breakdown accounts for 1000 in the 1h tier.
        let start = r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"cache_creation_input_tokens":1800,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1000},"output_tokens":1}}}"#;
        let body = sse(&[start, STOP[0], STOP[1]]);
        let five = done_usage(&run(&body, CacheIntent::Short).await);
        assert_eq!(five.cache_writes.get(CacheTier::M5), 800);
        assert_eq!(five.cache_writes.get(CacheTier::H1), 1000);
        let one = done_usage(&run(&body, CacheIntent::Long).await);
        assert_eq!(one.cache_writes.get(CacheTier::M5), 0);
        assert_eq!(one.cache_writes.get(CacheTier::H1), 1800);
    }

    #[tokio::test]
    async fn breakdown_without_a_total_is_used_as_is() {
        let start = r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"cache_creation":{"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":7},"output_tokens":1}}}"#;
        let u = done_usage(&run(&sse(&[start, STOP[0], STOP[1]]), CacheIntent::Long).await);
        assert_eq!(u.cache_writes.get(CacheTier::M5), 5);
        assert_eq!(u.cache_writes.get(CacheTier::H1), 7);
    }

    const START: &str =
        r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"output_tokens":1}}}"#;

    #[tokio::test]
    async fn block_left_open_at_message_stop_is_an_error() {
        let open =
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
        let got = run(&sse(&[START, open, STOP[0], STOP[1]]), CacheIntent::Long).await;
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Invalid);
        assert!(err.message.contains("block 0"), "{err:?}");
        assert!(err.usage.is_some());
        assert!(
            !got.iter()
                .any(|e| matches!(e, Ok(StreamEvent::Done { .. })))
        );
    }

    #[tokio::test]
    async fn unknown_delta_type_is_skipped() {
        let open =
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
        let odd =
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"future_delta","x":1}}"#;
        let close = r#"{"type":"content_block_stop","index":0}"#;
        let got = run(
            &sse(&[START, open, odd, close, STOP[0], STOP[1]]),
            CacheIntent::Long,
        )
        .await;
        assert!(
            matches!(got.last(), Some(Ok(StreamEvent::Done { .. }))),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn failure_before_message_start_has_no_usage() {
        let got = run("", CacheIntent::Long).await;
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Dropped);
        assert_eq!(err.usage, None);
    }

    #[tokio::test]
    async fn byte_at_a_time_matches_one_chunk_with_crlf() {
        let whole = collect(vec![Ok(FIXTURE.as_bytes().to_vec())]).await;
        let crlf = FIXTURE.replace('\n', "\r\n");
        let split = collect(crlf.bytes().map(|b| Ok(vec![b])).collect()).await;
        assert_eq!(whole, split);
        assert!(matches!(whole.last(), Some(Ok(StreamEvent::Done { .. }))));
    }

    #[tokio::test]
    async fn transport_error_mid_stream_is_dropped_and_ends_the_stream() {
        let half = FIXTURE.len() / 2;
        let got = collect(vec![
            Ok(FIXTURE.as_bytes()[..half].to_vec()),
            Err("connection reset".to_owned()),
            Ok(FIXTURE.as_bytes()[half..].to_vec()),
        ])
        .await;
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Dropped);
        assert!(err.message.contains("connection reset"));
        assert!(
            !got.iter()
                .any(|e| matches!(e, Ok(StreamEvent::Done { .. })))
        );
    }

    #[tokio::test]
    async fn nothing_follows_done() {
        let body =
            format!("{FIXTURE}event: error\ndata: {{\"type\":\"error\",\"error\":{{}}}}\n\n");
        let got = collect(vec![Ok(body.into_bytes())]).await;
        assert!(matches!(got.last(), Some(Ok(StreamEvent::Done { .. }))));
    }
}
