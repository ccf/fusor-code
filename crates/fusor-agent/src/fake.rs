//! A scripted provider for tests, here and in other crates.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use fusor_protocol::{ContentBlock, ErrorClass, Message, ProviderId, Role, StopReason, Usage};
#[cfg(any(test, debug_assertions))]
use fusor_provider::Access;
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use futures::stream::{self, BoxStream, StreamExt};
use tokio::sync::Semaphore;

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
    #[cfg(any(test, debug_assertions))]
    on_plan: bool,
    #[cfg(all(feature = "test-rig", debug_assertions))]
    models: Option<Vec<String>>,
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
            #[cfg(any(test, debug_assertions))]
            on_plan: false,
            #[cfg(all(feature = "test-rig", debug_assertions))]
            models: None,
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// The same provider, reporting `id`, so a test can hold two apart.
    pub fn with_id(mut self, id: ProviderId) -> Self {
        self.id = id;
        self
    }

    /// Stand in for plan access. Integration tests link a debug build of this crate
    /// without `cfg(test)`.
    #[cfg(any(test, debug_assertions))]
    pub fn on_plan(mut self) -> Self {
        self.on_plan = true;
        self
    }

    #[cfg(all(feature = "test-rig", debug_assertions))]
    pub fn with_models(mut self, ids: Vec<String>) -> Self {
        self.models = Some(ids);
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
    /// Records `req` and returns the next scripted response's stream events.
    fn events(&self, req: &ModelRequest) -> Result<Vec<Event>, ProviderError> {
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
        let mut events: Vec<Event> = Vec::new();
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
        Ok(events)
    }
}

type Event = Result<StreamEvent, ProviderError>;

/// A [`FakeProvider`] whose every response stream stops after its first text delta (or, with
/// no text, before its first event) until [`HeldProvider::release`] lets it go on: one release
/// per request. For tests that look at a session while its answer is still streaming.
#[derive(Debug)]
pub struct HeldProvider {
    inner: FakeProvider,
    gate: Arc<Semaphore>,
}

impl HeldProvider {
    pub fn new(script: Vec<Result<ScriptedTurn, ProviderError>>) -> Self {
        Self {
            inner: FakeProvider::new(script),
            gate: Arc::new(Semaphore::new(0)),
        }
    }

    /// Lets one held stream, the oldest, go on to its end.
    pub fn release(&self) {
        self.gate.add_permits(1);
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.inner.requests()
    }
}

#[async_trait]
impl Provider for HeldProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let mut rest = self.inner.events(req)?;
        let split = rest
            .iter()
            .position(|e| matches!(e, Ok(StreamEvent::TextDelta(_))))
            .map_or(0, |i| i + 1);
        let first: Vec<Event> = rest.drain(..split).collect();
        let gate = self.gate.clone();
        let hold = stream::once(async move {
            if let Ok(p) = gate.acquire().await {
                p.forget();
            }
        })
        .filter_map(|()| async { None::<Event> });
        Ok(stream::iter(first)
            .chain(hold)
            .chain(stream::iter(rest))
            .boxed())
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

    #[cfg(all(feature = "test-rig", debug_assertions))]
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        Ok(self.models.clone())
    }

    #[cfg(any(test, debug_assertions))]
    fn access(&self) -> Access {
        if self.on_plan {
            Access::Plan
        } else {
            Access::Metered
        }
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        Ok(stream::iter(self.events(req)?).boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unconfigured_fake_has_no_list() {
        let fake = FakeProvider::new(vec![]);
        assert_eq!(fake.check().await.unwrap(), None);
        #[cfg(all(feature = "test-rig", debug_assertions))]
        {
            let ids = vec!["listed".into()];
            assert_eq!(
                fake.with_models(ids.clone()).check().await.unwrap(),
                Some(ids)
            );
        }
    }
}
