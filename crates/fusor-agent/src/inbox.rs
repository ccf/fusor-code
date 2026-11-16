//! The inbox: how the runtime reaches a running session between requests, and what a session
//! waits on when it would otherwise stop.

use std::sync::Mutex;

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
    /// The person interrupted the turn (Ruling T6). Calls left unanswered have an
    /// "interrupted by the user" result; the session goes on if the wait returns events.
    Interrupted,
}

/// Ends the turn in progress without ending the session (Ruling T6). Distinct from the
/// session's cancel token: firing it stops the stream, kills running commands and pauses
/// with [`Pause::Interrupted`]. Each turn waits on a fresh signal, so a fire while the
/// session waits between turns stops nothing later.
#[derive(Debug, Default)]
pub struct TurnInterrupt {
    current: Mutex<Option<CancellationToken>>,
}

impl TurnInterrupt {
    pub fn new() -> Self {
        Self::default()
    }

    /// Interrupts the turn in progress, if there is one.
    pub fn fire(&self) {
        if let Some(t) = self.lock().as_ref() {
            t.cancel();
        }
    }

    /// A fresh signal for the turn that starts now: cancelled by [`TurnInterrupt::fire`],
    /// or when `session` is.
    pub fn arm(&self, session: &CancellationToken) -> CancellationToken {
        let t = session.child_token();
        *self.lock() = Some(t.clone());
        t
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<CancellationToken>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What a safe point brings: events to send with the next request, and whether the step's
/// deadline has passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafePoint {
    pub events: Vec<LeadEvent>,
    pub deadline: bool,
}

/// The runtime's way into a running session.
///
/// Every event returned by [`Inbox::at_safe_point`] or [`Inbox::wait`] is the session's from
/// then on: it goes to the model with the next request, and it is logged as sent history only
/// when that request is built. If the session ends first (a pause ends the run, or a cancel
/// races the resume), the session logs it as `UndeliveredEvents` instead, so nothing is
/// recorded as sent that the model never saw. The session drops a pending `at_safe_point`
/// when its cancel fires, so an implementation must not lose events when its future is
/// dropped before it returns.
#[async_trait]
pub trait Inbox: Send + Sync {
    /// Called before each request after the first. Its events follow the tool results in the
    /// same user message.
    async fn at_safe_point(&self) -> SafePoint;

    /// Called before each tool call is decided, so the runtime can bring the session's policy
    /// up to date first: a policy change applies from the very next tool call, as Claude Code
    /// applies settings edits (Ruling 87). Does nothing by default.
    async fn before_call(&self) {}

    /// Called when the session would stop for `why`. `Some(events)` continues the session
    /// with them; `None` ends it with the outcome `why` names.
    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>>;
}
