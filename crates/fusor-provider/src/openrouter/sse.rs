//! Turns OpenRouter's Chat Completions stream into `StreamEvent`s.
//!
//! Each `data:` line is a `chat.completion.chunk`; comment lines (`: OPENROUTER
//! PROCESSING`) are skipped by the decoder. Text, tool-call arguments and reasoning details
//! arrive as deltas on `choices[0].delta` and are joined here; the usage comes once, in the
//! last chunk before `data: [DONE]`. A chunk with a top-level `error` ends the stream.

use std::collections::VecDeque;
use std::fmt::Display;

use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason, Usage};
use futures::stream::{self, BoxStream, Stream, StreamExt};
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use crate::anthropic::INVALID_JSON_KEY;
use crate::anthropic::sse::Decoder;
use crate::cache::RequestCache;
use crate::errors::classify_openrouter;
use crate::provider::{ProviderError, StreamEvent};

fn error(class: ErrorClass, message: impl Into<Box<str>>) -> ProviderError {
    ProviderError {
        class,
        status: None,
        message: message.into(),
        usage: None,
    }
}

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

/// A Chat Completions `usage` as Fusor's `Usage`. `prompt_tokens` includes the cached and
/// the written tokens, so ordinary input is what is left; writes go to the request's tier
/// (Ruling P4). `completion_tokens` already counts the reasoning tokens.
fn usage(u: &Value, cache: RequestCache) -> Usage {
    let details = &u["prompt_tokens_details"];
    let cached = count(&details["cached_tokens"]);
    let written = count(&details["cache_write_tokens"]);
    Usage {
        input: count(&u["prompt_tokens"])
            .saturating_sub(cached)
            .saturating_sub(written),
        cache_read: cached,
        output: count(&u["completion_tokens"]),
        thinking: Some(count(&u["completion_tokens_details"]["reasoning_tokens"])),
        ..Usage::with_write(cache.tier, written)
    }
}

/// A tool call still streaming.
#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

/// The state of one response as its chunks arrive.
struct Accumulator {
    cache: RequestCache,
    text: String,
    calls: Vec<(u64, Call)>,
    /// Reasoning details by their `index`, each with its string fields joined.
    details: Vec<Map<String, Value>>,
    finish: Option<String>,
    usage: Option<Usage>,
}

impl Accumulator {
    fn new(cache: RequestCache) -> Self {
        Self {
            cache,
            text: String::new(),
            calls: Vec::new(),
            details: Vec::new(),
            finish: None,
            usage: None,
        }
    }

    /// Joins a reasoning detail delta onto the detail with the same `index`: `text`,
    /// `summary` and `data` are concatenated, any other field is taken as it comes.
    fn detail(&mut self, d: &Value) {
        let Some(d) = d.as_object() else { return };
        let index = d.get("index");
        let at = self
            .details
            .iter()
            .position(|x| index.is_some() && x.get("index") == index);
        let Some(at) = at else {
            self.details.push(d.clone());
            return;
        };
        let into = &mut self.details[at];
        for (k, v) in d {
            match (k.as_str(), into.get_mut(k), v.as_str()) {
                ("text" | "summary" | "data", Some(Value::String(old)), Some(more)) => {
                    old.push_str(more);
                }
                _ => {
                    into.insert(k.clone(), v.clone());
                }
            }
        }
    }

    fn call(&mut self, c: &Value) {
        let index = count(&c["index"]);
        let at = match self.calls.iter().position(|(i, _)| *i == index) {
            Some(at) => at,
            None => {
                self.calls.push((index, Call::default()));
                self.calls.len() - 1
            }
        };
        let call = &mut self.calls[at].1;
        if let Some(id) = c["id"].as_str() {
            call.id = id.to_owned();
        }
        let f = &c["function"];
        if let Some(name) = f["name"].as_str() {
            call.name.push_str(name);
        }
        if let Some(args) = f["arguments"].as_str() {
            call.arguments.push_str(args);
        }
    }

    /// The finished blocks in the order they are sent back: reasoning, text, tool calls.
    fn blocks(&mut self) -> Vec<ContentBlock> {
        let mut blocks: Vec<ContentBlock> = std::mem::take(&mut self.details)
            .into_iter()
            .map(|d| ContentBlock::Raw(Value::Object(d)))
            .collect();
        if !self.text.is_empty() {
            blocks.push(ContentBlock::Text {
                text: std::mem::take(&mut self.text),
                extra: Map::new(),
            });
        }
        let mut calls = std::mem::take(&mut self.calls);
        calls.sort_by_key(|(i, _)| *i);
        for (_, c) in calls {
            let input = if c.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&c.arguments)
                    .unwrap_or_else(|_| json!({ INVALID_JSON_KEY: c.arguments }))
            };
            blocks.push(ContentBlock::ToolUse {
                id: c.id,
                name: c.name,
                input,
                extra: Map::new(),
            });
        }
        blocks
    }

    fn stop(&self, blocks: &[ContentBlock]) -> StopReason {
        match self.finish.as_deref() {
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            _ if blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. })) =>
            {
                StopReason::ToolUse
            }
            Some("stop") | None => StopReason::EndTurn,
            Some(other) => StopReason::Other(other.to_owned()),
        }
    }

    /// Applies one chunk, pushing what it yields onto `out`. Returns `Ok(true)` after
    /// `Done`, when the response is over.
    fn handle(
        &mut self,
        data: &str,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> Result<bool, ProviderError> {
        if data.trim() == "[DONE]" {
            let blocks = self.blocks();
            let stop = self.stop(&blocks);
            for b in &blocks {
                out.push_back(Ok(StreamEvent::BlockDone(b.clone())));
            }
            out.push_back(Ok(StreamEvent::Done {
                stop,
                usage: self.usage.unwrap_or_default(),
                message: Message {
                    role: Role::Assistant,
                    content: blocks,
                },
            }));
            return Ok(true);
        }
        let chunk: Value = serde_json::from_str(data)
            .map_err(|e| error(ErrorClass::Invalid, format!("malformed stream chunk: {e}")))?;
        if chunk["usage"].is_object() {
            self.usage = Some(usage(&chunk["usage"], self.cache));
        }
        if chunk["error"].is_object() {
            let class = classify_openrouter(None, &HeaderMap::new(), data);
            let mut e = error(class, data);
            e.usage = self.usage;
            return Err(e);
        }
        let choice = &chunk["choices"][0];
        let delta = &choice["delta"];
        if let Some(t) = delta["content"].as_str()
            && !t.is_empty()
        {
            self.text.push_str(t);
            out.push_back(Ok(StreamEvent::TextDelta(t.to_owned())));
        }
        for c in delta["tool_calls"].as_array().into_iter().flatten() {
            self.call(c);
        }
        for d in delta["reasoning_details"].as_array().into_iter().flatten() {
            self.detail(d);
        }
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish = Some(f.to_owned());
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
    /// Ends the stream with `e`, carrying any usage already reported: the attempt was paid
    /// for even though it failed.
    fn fail(&mut self, mut e: ProviderError) {
        e.usage = e.usage.or(self.acc.usage);
        self.queue.push_back(Err(e));
        self.over = true;
    }
}

/// Parses an OpenRouter event stream with the request's resolved tier. The stream ends
/// after `Done` or after its first error. Bytes that stop before `[DONE]`, or a transport
/// error, yield `Dropped`.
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
                None => {
                    let e = error(
                        ErrorClass::Dropped,
                        "stream ended before the response completed",
                    );
                    let usage = st.acc.usage;
                    st.fail(ProviderError { usage, ..e });
                }
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::{CacheIntent, ProviderId};

    async fn run(body: &str) -> Vec<Result<StreamEvent, ProviderError>> {
        let chunks: Vec<Result<Vec<u8>, String>> = vec![Ok(body.as_bytes().to_vec())];
        let cache = RequestCache::new(
            ProviderId::OpenRouter,
            "anthropic/claude-opus-5.5",
            CacheIntent::Long,
        );
        events(stream::iter(chunks), cache).collect().await
    }

    #[tokio::test]
    async fn stream_cut_off_is_dropped() {
        let got = run("data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n").await;
        assert!(matches!(got.first(), Some(Ok(StreamEvent::TextDelta(_)))));
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Dropped);
    }

    #[tokio::test]
    async fn length_stops_at_max_tokens() {
        let got = run(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        match got.last() {
            Some(Ok(StreamEvent::Done { stop, .. })) => assert_eq!(*stop, StopReason::MaxTokens),
            other => panic!("{other:?}"),
        }
    }
}
