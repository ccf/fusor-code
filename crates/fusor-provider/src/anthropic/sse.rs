//! Turns the Messages API's server-sent events into `StreamEvent`s.
//!
//! Event shapes: https://platform.claude.com/docs/en/build-with-claude/streaming

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Display;

use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason, Usage};
use futures::stream::{self, BoxStream, Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::provider::{ProviderError, StreamEvent};

/// The `input` a tool call gets when its streamed input is not valid JSON. The raw text
/// is kept under this key so the caller can answer with an error `tool_result`.
pub const INVALID_JSON_KEY: &str = "__invalid_json__";

fn error(class: ErrorClass, message: impl Into<String>) -> ProviderError {
    ProviderError {
        class,
        status: None,
        message: message.into(),
    }
}

fn dropped(message: impl Into<String>) -> ProviderError {
    error(ErrorClass::Dropped, message)
}

/// Splits a byte stream into SSE events and yields each event's `data`.
///
/// Only `data` fields matter: every Messages API event repeats its type inside the JSON.
/// An event still incomplete when the bytes end is discarded, as the SSE spec requires.
#[derive(Default)]
struct Decoder {
    buf: Vec<u8>,
    data: Option<String>,
}

impl Decoder {
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, ProviderError> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8(line)
                .map_err(|_| error(ErrorClass::Invalid, "event stream is not UTF-8"))?;
            if line.is_empty() {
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
            .map_err(|e| error(ErrorClass::Invalid, format!("malformed content block: {e}")))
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
    Error {
        error: Value,
    },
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
    cache_creation: Option<CacheCreation>,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Deserialize)]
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
#[derive(Default)]
struct Accumulator {
    usage: Usage,
    stop: Option<StopReason>,
    open: BTreeMap<u64, OpenBlock>,
    done: Vec<(u64, ContentBlock)>,
}

impl Accumulator {
    /// Applies one event's data, pushing what it yields onto `out`. Returns `true` once
    /// the response is over, after `Done` or an error.
    fn handle(
        &mut self,
        data: &str,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> bool {
        let event: Event = match serde_json::from_str(data) {
            Ok(e) => e,
            Err(e) => {
                out.push_back(Err(error(
                    ErrorClass::Invalid,
                    format!("malformed stream event: {e}"),
                )));
                return true;
            }
        };
        match event {
            Event::MessageStart { message } => {
                let u = message.usage;
                let cache = u.cache_creation.unwrap_or(CacheCreation {
                    ephemeral_5m_input_tokens: 0,
                    ephemeral_1h_input_tokens: 0,
                });
                self.usage = Usage {
                    input: u.input_tokens,
                    cache_write_5m: cache.ephemeral_5m_input_tokens,
                    cache_write_1h: cache.ephemeral_1h_input_tokens,
                    cache_read: u.cache_read_input_tokens.unwrap_or(0),
                    output: u.output_tokens,
                    thinking: None,
                };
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
                let Some(open) = self.open.get_mut(&index) else {
                    out.push_back(Err(error(
                        ErrorClass::Invalid,
                        format!("delta for unopened block {index}"),
                    )));
                    return true;
                };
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
                    _ => {}
                }
            }
            Event::ContentBlockStop { index } => {
                let Some(open) = self.open.remove(&index) else {
                    out.push_back(Err(error(
                        ErrorClass::Invalid,
                        format!("stop for unopened block {index}"),
                    )));
                    return true;
                };
                match open.finish() {
                    Ok(block) => {
                        out.push_back(Ok(StreamEvent::BlockDone(block.clone())));
                        self.done.push((index, block));
                    }
                    Err(e) => {
                        out.push_back(Err(e));
                        return true;
                    }
                }
            }
            Event::MessageDelta { delta, usage } => {
                if let Some(stop) = delta.stop_reason {
                    self.stop = Some(StopReason::from(stop.as_str()));
                }
                // Cumulative: the last value wins.
                if let Some(output) = usage.and_then(|u| u.output_tokens) {
                    self.usage.output = output;
                }
            }
            Event::MessageStop => {
                let Some(stop) = self.stop.take() else {
                    out.push_back(Err(error(
                        ErrorClass::Invalid,
                        "message_stop without a stop_reason",
                    )));
                    return true;
                };
                let mut done = std::mem::take(&mut self.done);
                done.sort_by_key(|(index, _)| *index);
                out.push_back(Ok(StreamEvent::Done {
                    stop,
                    usage: self.usage,
                    message: Message {
                        role: Role::Assistant,
                        content: done.into_iter().map(|(_, b)| b).collect(),
                    },
                }));
                return true;
            }
            // Provisional class until Task 6 classifies Anthropic errors.
            Event::Error { error: body } => {
                out.push_back(Err(error(ErrorClass::Invalid, body.to_string())));
                return true;
            }
            Event::Other => {}
        }
        false
    }
}

struct State<S> {
    input: S,
    decoder: Decoder,
    acc: Accumulator,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    over: bool,
}

/// Parses a Messages API event stream. The stream ends after `Done` or after its first
/// error. Bytes that stop before `message_stop`, or a transport error, yield `Dropped`.
pub fn events<S, B, E>(input: S) -> BoxStream<'static, Result<StreamEvent, ProviderError>>
where
    S: Stream<Item = Result<B, E>> + Send + Unpin + 'static,
    B: AsRef<[u8]>,
    E: Display,
{
    let state = State {
        input,
        decoder: Decoder::default(),
        acc: Accumulator::default(),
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
                            if st.acc.handle(&data, &mut st.queue) {
                                st.over = true;
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        st.queue.push_back(Err(e));
                        st.over = true;
                    }
                },
                Some(Err(e)) => {
                    st.queue
                        .push_back(Err(dropped(format!("stream interrupted: {e}"))));
                    st.over = true;
                }
                None => {
                    st.queue
                        .push_back(Err(dropped("stream ended before message_stop")));
                    st.over = true;
                }
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/anthropic/tool_turn.sse");

    async fn collect(
        chunks: Vec<Result<Vec<u8>, String>>,
    ) -> Vec<Result<StreamEvent, ProviderError>> {
        events(stream::iter(chunks)).collect().await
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
