//! A scripted provider for tests, here and in other crates.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, Message, ProviderId, StopReason, Usage};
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
/// request. A scripted `Ok` streams each block as `BlockDone`, then `Done`; a scripted `Err`
/// fails the request before its stream starts. Past the end of the script, every request
/// fails with `Invalid`.
#[derive(Debug, Default)]
pub struct FakeProvider {
    script: Mutex<VecDeque<Result<ScriptedTurn, ProviderError>>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl FakeProvider {
    pub fn new(script: Vec<Result<ScriptedTurn, ProviderError>>) -> Self {
        Self {
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        lock(&self.requests).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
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
        let mut events: Vec<Result<StreamEvent, ProviderError>> = turn
            .message
            .content
            .iter()
            .cloned()
            .map(|b| Ok(StreamEvent::BlockDone(b)))
            .collect();
        events.push(Ok(StreamEvent::Done {
            stop: turn.stop,
            usage: turn.usage,
            message: turn.message,
        }));
        Ok(stream::iter(events).boxed())
    }
}
