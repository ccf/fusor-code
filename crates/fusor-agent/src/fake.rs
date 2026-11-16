//! A scripted provider for tests, here and in other crates.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use fusor_protocol::{ContentBlock, ErrorClass, Message, ProviderId, Role, StopReason, Usage};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use futures::stream::{self, BoxStream, StreamExt};

/// One scripted response.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptedTurn {
    pub message: Message,
    pub usage: Usage,
    pub stop: StopReason,
}

/// A provider that answers each request with the next scripted item and records every
/// request. A scripted `Ok` streams each block as `BlockDone`, a text block's text first as one
/// `TextDelta` per line, then `Done`; a scripted `Err`
/// fails the request before its stream starts. Past the end of the script, every request
/// fails with `Invalid`. It is an Anthropic provider unless [`FakeProvider::with_id`] says
/// otherwise.
#[derive(Debug)]
pub struct FakeProvider {
    id: ProviderId,
    script: Mutex<VecDeque<Result<ScriptedTurn, ProviderError>>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl FakeProvider {
    pub fn new(script: Vec<Result<ScriptedTurn, ProviderError>>) -> Self {
        Self {
            id: ProviderId::Anthropic,
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// The same provider, reporting `id`, so a test can hold two apart.
    pub fn with_id(mut self, id: ProviderId) -> Self {
        self.id = id;
        self
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        lock(&self.requests).clone()
    }

    /// Panics unless, in every request received, each assistant `tool_use` has its
    /// `tool_result` in the next message, which is a user message.
    pub fn assert_tool_pairing(&self) {
        for (n, req) in self.requests().iter().enumerate() {
            for (i, m) in req.messages.iter().enumerate() {
                if m.role != Role::Assistant {
                    continue;
                }
                let ids = m.content.iter().filter_map(|b| match b {
                    ContentBlock::ToolUse { id, .. } => Some(id),
                    _ => None,
                });
                for id in ids {
                    let next = req.messages.get(i + 1);
                    let answered = next.is_some_and(|u| {
                        u.role == Role::User
                            && u.content.iter().any(|b| {
                                matches!(b, ContentBlock::ToolResult { tool_use_id, .. }
                                    if tool_use_id == id)
                            })
                    });
                    assert!(
                        answered,
                        "request {n}: tool_use {id} in message {i} has no tool_result in the \
                         next user message"
                    );
                }
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> ProviderId {
        self.id
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        lock(&self.requests).push(req.clone());
        let next = lock(&self.script).pop_front().unwrap_or_else(|| {
            Err(ProviderError {
                class: ErrorClass::Invalid,
                status: None,
                message: "the fake provider's script is exhausted".into(),
                usage: None,
            })
        });
        let turn = next?;
        let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();
        for b in &turn.message.content {
            if let ContentBlock::Text { text, .. } = b {
                events.extend(
                    text.split_inclusive('\n')
                        .map(|line| Ok(StreamEvent::TextDelta(line.to_owned()))),
                );
            }
            events.push(Ok(StreamEvent::BlockDone(b.clone())));
        }
        events.push(Ok(StreamEvent::Done {
            stop: turn.stop,
            usage: turn.usage,
            message: turn.message,
        }));
        Ok(stream::iter(events).boxed())
    }
}
