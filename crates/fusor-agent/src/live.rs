//! What a running session shows as it happens, for a terminal UI (Ruling T8).

use chrono::{DateTime, Utc};
use fusor_protocol::{Decision, ProviderId, Usage};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::inbox::Pause;

/// One thing a session did, sent on `SessionDeps.live` as it happens. The channel is
/// unbounded, so the session never waits on whoever reads it, and a dropped receiver changes
/// nothing. The log stays the record: these events only show it live.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// A piece of the model's visible text, as it streams in. A retried request streams its
    /// text again.
    TextDelta(String),
    /// A content block of the streaming response finished.
    BlockDone,
    /// The request failed and is sent again: the text the failed attempt streamed is not part
    /// of the answer, which streams again from its start.
    Retrying,
    /// A tool call and the decision on it, as it is logged, before it runs.
    ToolCall {
        id: String,
        name: String,
        input: Value,
        decision: Decision,
    },
    /// A tool call's result, redacted, as it is logged.
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
    },
    /// A model turn finished and was charged.
    TurnDone { usage: Usage, cost_usd: Decimal },
    /// The session waits on its inbox for this.
    Paused(Pause),
    /// The provider's rate limit asked for a wait, which the session now waits out before
    /// it sends again.
    RateLimitWait {
        provider: ProviderId,
        until: DateTime<Utc>,
    },
}
