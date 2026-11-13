//! The inbox: how the runtime reaches a running session between requests, and what a session
//! waits on when it would otherwise stop.

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// One event for the session's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadEvent {
    pub text: String,
    /// A human's message, sent as plain text. Runtime events are sent as given.
    pub human: bool,
}

impl LeadEvent {
    /// A runtime event.
    pub fn runtime(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            human: false,
        }
    }

    /// A human's message.
    pub fn human(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            human: true,
        }
    }
}

/// Why a session waits.
#[derive(Debug, Clone, PartialEq)]
pub enum Pause {
    /// The model ended its turn.
    EndTurn,
    /// The model called the session's final tool with this input.
    Reported(Value),
    /// The session's meter, or one above it, reached its limit.
    BudgetReached,
    /// A safe point reported the step's deadline.
    Deadline,
}

/// What a safe point brings: events to send with the next request, and whether the step's
/// deadline has passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafePoint {
    pub events: Vec<LeadEvent>,
    pub deadline: bool,
}

#[async_trait]
pub trait Inbox: Send + Sync {
    /// Called before each request after the first. Its events follow the tool results in the
    /// same user message.
    async fn at_safe_point(&self) -> SafePoint;

    /// Called when the session would stop for `why`. `Some(events)` continues the session
    /// with them; `None` ends it with the outcome `why` names.
    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>>;
}
