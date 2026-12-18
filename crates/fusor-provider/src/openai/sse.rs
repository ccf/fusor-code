//! Turns the Responses API's server-sent events into `StreamEvent`s.
//!
//! Visible text streams from `response.output_text.delta`; every finished output item
//! arrives whole in `response.output_item.done`, which is where blocks are built, so the
//! argument and content-part deltas need no state. The response ends with
//! `response.completed`, `response.incomplete` or `response.failed`, each carrying the
//! usage, or with an `error` event.

use std::collections::VecDeque;
use std::fmt::Display;

use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason, Usage};
use futures::stream::{self, BoxStream, Stream, StreamExt};
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use super::plan;
use super::request::{APPLY_PATCH, ITEM_ID_KEY, Wire};
use crate::anthropic::INVALID_JSON_KEY;
use crate::anthropic::sse::Decoder;
use crate::cache::RequestCache;
use crate::errors::{classify_openai, classify_openai_plan};
use crate::provider::{ProviderError, StreamEvent};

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

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

/// A `ResponseUsage` as Fusor's `Usage`. `input_tokens` includes the cached and the
/// written tokens, so ordinary input is what is left. Writes the per-TTL breakdown does
/// not cover go to the 30-minute tier, the API's default, which is the short tier
/// (Ruling P4). Earlier models have only `auto`. `output_tokens` includes reasoning.
fn usage(u: &Value, cache: RequestCache) -> Usage {
    let details = &u["input_tokens_details"];
    let cached = count(&details["cached_tokens"]);
    let written = count(&details["cache_write_tokens"]);
    let by_ttl = &details["cache_write_tokens_details"];
    let long = count(&by_ttl["ttl_12h_tokens"]);
    let short = count(&by_ttl["ttl_30m_tokens"]).max(written.saturating_sub(long));
    let cache_writes = cache.split_writes(short, long);
    Usage {
        input: count(&u["input_tokens"])
            .saturating_sub(cached)
            .saturating_sub(cache_writes.total()),
        cache_writes,
        cache_read: cached,
        output: count(&u["output_tokens"]),
        thinking: Some(count(&u["output_tokens_details"]["reasoning_tokens"])),
    }
}

/// The state of one response as its events arrive.
struct Accumulator {
    cache: RequestCache,
    wire: Wire,
    done: Vec<(u64, ContentBlock)>,
    tool_use: bool,
    refusal: bool,
}

impl Accumulator {
    /// A finished output item as a block: a message as text (a refusal's text included),
    /// a function call or an `apply_patch` call as a tool call, and anything else, such as a reasoning item, kept
    /// verbatim to be sent back.
    fn block(&mut self, item: Value) -> ContentBlock {
        let mut extra = Map::new();
        if let Some(id) = item.get("id") {
            extra.insert(ITEM_ID_KEY.to_owned(), id.clone());
        }
        let field = |k: &str| item[k].as_str().unwrap_or("").to_owned();
        match item["type"].as_str() {
            Some("message") => {
                let mut text = String::new();
                for part in item["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("output_text") => text.push_str(part["text"].as_str().unwrap_or("")),
                        Some("refusal") => {
                            self.refusal = true;
                            text.push_str(part["refusal"].as_str().unwrap_or(""));
                        }
                        _ => {}
                    }
                }
                ContentBlock::Text { text, extra }
            }
            Some("function_call") => {
                self.tool_use = true;
                let raw = field("arguments");
                let input = if raw.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&raw).unwrap_or_else(|_| json!({ INVALID_JSON_KEY: raw }))
                };
                ContentBlock::ToolUse {
                    id: field("call_id"),
                    name: field("name"),
                    input,
                    extra,
                }
            }
            Some("apply_patch_call") => {
                self.tool_use = true;
                ContentBlock::ToolUse {
                    id: field("call_id"),
                    name: APPLY_PATCH.to_owned(),
                    input: item["operation"].clone(),
                    extra,
                }
            }
            _ => ContentBlock::Raw(item),
        }
    }

    fn stop(&self, response: &Value) -> StopReason {
        if response["status"] == "incomplete" {
            return match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => StopReason::MaxTokens,
                Some("content_filter") => StopReason::Refusal,
                other => StopReason::Other(other.unwrap_or("incomplete").to_owned()),
            };
        }
        if self.refusal {
            StopReason::Refusal
        } else if self.tool_use {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        }
    }

    /// Applies one event's data, pushing what it yields onto `out`. Returns `Ok(true)`
    /// after `Done`, when the response is over.
    fn handle(
        &mut self,
        data: &str,
        #[cfg(feature = "test-util")] name: Option<String>,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> Result<bool, ProviderError> {
        // Neither marker finishes a plan response. EOF still means Dropped.
        if self.wire == Wire::Plan && matches!(data, "" | "[DONE]") {
            return Ok(false);
        }
        let mut event: Value = serde_json::from_str(data).map_err(|e| match self.wire {
            Wire::Key => invalid(format!("malformed stream event: {e}")),
            Wire::Plan => {
                crate::provider::observe!(invalid_event(name, data));
                invalid(plan::INVALID_EVENT)
            }
        })?;
        #[cfg(feature = "test-util")]
        if self.wire == Wire::Plan {
            crate::provider::probe::record(|facts| facts.event(&event));
        }
        match event["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => {
                let delta = event["delta"].as_str().unwrap_or("").to_owned();
                out.push_back(Ok(StreamEvent::TextDelta(delta)));
            }
            "response.output_item.done" => {
                let index = count(&event["output_index"]);
                let block = self.block(event["item"].take());
                out.push_back(Ok(StreamEvent::BlockDone(block.clone())));
                self.done.push((index, block));
            }
            "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                let mut done = std::mem::take(&mut self.done);
                done.sort_by_key(|(index, _)| *index);
                out.push_back(Ok(StreamEvent::Done {
                    stop: self.stop(response),
                    usage: usage(&response["usage"], self.cache),
                    message: Message {
                        role: Role::Assistant,
                        content: done.into_iter().map(|(_, b)| b).collect(),
                    },
                }));
                return Ok(true);
            }
            "response.failed" | "error" => {
                let mut e = match self.wire {
                    Wire::Key => {
                        let class = classify_openai(None, &HeaderMap::new(), data);
                        error(class, data)
                    }
                    Wire::Plan => {
                        let failure = classify_openai_plan(None, &HeaderMap::new(), data);
                        error(failure.class, plan::plan_message(failure.code.as_deref()))
                    }
                };
                let u = &event["response"]["usage"];
                e.usage = u.is_object().then(|| usage(u, self.cache));
                return Err(e);
            }
            _ => {}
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
    fn fail(&mut self, e: ProviderError) {
        self.queue.push_back(Err(e));
        self.over = true;
    }
}

/// Parses a Responses API event stream. The stream ends after `Done` or after its first
/// error, which carries the billed usage when a failed response reports it. Bytes that
/// stop before the response ends, or a transport error, yield `Dropped`.
pub fn events<S, B, E>(
    input: S,
    cache: RequestCache,
    wire: Wire,
) -> BoxStream<'static, Result<StreamEvent, ProviderError>>
where
    S: Stream<Item = Result<B, E>> + Send + Unpin + 'static,
    B: AsRef<[u8]>,
    E: Display,
{
    let state = State {
        input,
        decoder: Decoder::default(),
        acc: Accumulator {
            cache,
            wire,
            done: Vec::new(),
            tool_use: false,
            refusal: false,
        },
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
                            match st.acc.handle(
                                &data,
                                #[cfg(feature = "test-util")]
                                st.decoder.names.pop_front().flatten(),
                                &mut st.queue,
                            ) {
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
                    Err(e) => {
                        #[cfg(feature = "test-util")]
                        if st.acc.wire == Wire::Plan {
                            crate::provider::observe!(invalid_utf8());
                        }
                        st.fail(e);
                    }
                },
                Some(Err(e)) => st.fail(match st.acc.wire {
                    Wire::Key => error(ErrorClass::Dropped, format!("stream interrupted: {e}")),
                    Wire::Plan => error(ErrorClass::Dropped, plan::CUT_STREAM),
                }),
                None => st.fail(error(
                    ErrorClass::Dropped,
                    "stream ended before the response completed",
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

    fn cache() -> RequestCache {
        RequestCache::new(ProviderId::OpenAi, "gpt-6-luna", CacheIntent::Long)
    }

    async fn run(body: &str) -> Vec<Result<StreamEvent, ProviderError>> {
        let chunks: Vec<Result<Vec<u8>, String>> = vec![Ok(body.as_bytes().to_vec())];
        events(stream::iter(chunks), cache(), Wire::Key)
            .collect()
            .await
    }

    fn sse(events: &[&str]) -> String {
        events.iter().map(|d| format!("data: {d}\n\n")).collect()
    }

    async fn run_plan(data: &[&str]) -> Vec<Result<StreamEvent, ProviderError>> {
        let input = stream::iter([Ok::<_, String>(sse(data))]);
        events(input, RequestCache::provider_decided(), Wire::Plan)
            .collect()
            .await
    }

    #[tokio::test]
    async fn plan_stream_skips_empty_data_and_done_around_completion() {
        let delta = r#"{"type":"response.output_text.delta","delta":"Hi"}"#;
        let end = r#"{"type":"response.completed","response":{"status":"completed"}}"#;
        for marker in ["", "[DONE]"] {
            let got = run_plan(&[delta, marker, end, "[DONE]"]).await;
            assert!(matches!(
                got.as_slice(),
                [Ok(StreamEvent::TextDelta(s)), Ok(StreamEvent::Done { .. })] if s == "Hi"
            ));
        }
    }

    #[tokio::test]
    async fn plan_stream_ending_with_only_a_marker_is_dropped() {
        for marker in ["[DONE]", ""] {
            let got = run_plan(&[marker]).await;
            assert!(matches!(got.as_slice(), [Err(e)] if e.class == ErrorClass::Dropped));
        }
    }

    #[tokio::test]
    async fn plan_stream_rejects_other_non_json_data() {
        for data in ["not JSON", " ", " [DONE]", "[DONE] ", "[done]"] {
            let got = run_plan(&[data]).await;
            assert_eq!(got, [Err(invalid(plan::INVALID_EVENT))]);
        }
    }

    #[tokio::test]
    async fn incomplete_at_the_token_limit_stops_at_max_tokens() {
        let end = r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":5,"output_tokens_details":{"reasoning_tokens":5}}}}"#;
        let got = run(&sse(&[end])).await;
        match got.last() {
            Some(Ok(StreamEvent::Done { stop, usage, .. })) => {
                assert_eq!(*stop, StopReason::MaxTokens);
                assert_eq!((usage.input, usage.output), (10, 5));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn failed_response_is_classified_and_carries_its_usage() {
        let failed = r#"{"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"oops"},"usage":{"input_tokens":7,"output_tokens":0}}}"#;
        let got = run(&sse(&[failed])).await;
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Overloaded);
        assert_eq!(err.usage.map(|u| u.input), Some(7));
        assert_eq!(&*err.message, failed);
    }

    #[tokio::test]
    async fn a_key_stream_keeps_its_two_error_texts() {
        let got = run(&sse(&["not JSON"])).await;
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert!(err.message.starts_with("malformed stream event: "));

        let input = stream::iter([Err::<Vec<u8>, _>("connection reset")]);
        let mut stream = events(input, cache(), Wire::Key);
        let err = stream.next().await.unwrap().unwrap_err();
        assert_eq!(&*err.message, "stream interrupted: connection reset");
    }

    #[tokio::test]
    async fn stream_cut_off_is_dropped() {
        let delta = r#"{"type":"response.output_text.delta","delta":"Hi"}"#;
        let got = run(&sse(&[delta])).await;
        assert!(matches!(got.first(), Some(Ok(StreamEvent::TextDelta(_)))));
        let err = got.last().unwrap().as_ref().unwrap_err();
        assert_eq!(err.class, ErrorClass::Dropped);
        assert_eq!(err.usage, None);
    }

    #[test]
    fn writes_the_breakdown_misses_go_to_the_short_tier() {
        let u = usage(
            &json!({
                "input_tokens": 100,
                "input_tokens_details": {"cached_tokens": 10, "cache_write_tokens": 50},
                "output_tokens": 1,
            }),
            cache(),
        );
        assert_eq!(u.input, 40);
        assert_eq!(u.cache_writes.get(CacheTier::M30), 50);
        assert_eq!(u.cache_writes.get(CacheTier::H12), 0);
        assert_eq!(u.thinking, Some(0));
    }
}
