//! What a running session shows as it happens, for a terminal UI (Ruling T8).

use fusor_protocol::{
    CompactionReason, Decision, ErrorClass, ModelRef, ProviderId, Timestamp, Usage,
};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::inbox::Pause;

/// Identifies one input in this chat only, including attempts that never enter history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct InputId(pub(crate) u64);

/// In a batch with a skill, the display already has the text by the time it is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveMessage {
    Text(String),
    Pending(InputId),
}

impl From<&str> for LiveMessage {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// The ordinary prompt as measured by the provider, or an estimate of the next input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextReading {
    pub tokens: u64,
    pub estimated: bool,
}

/// Why a requested model change did not take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchDrop {
    NoProvider,
    TooLarge,
    StillTooLarge,
    CompactionFailed,
    /// It would have sent the conversation to another destination than the model in use
    /// does, and no person had answered a warning for it.
    Unconfirmed,
}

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
    /// The request failed with this class and is sent again: the text the failed attempt
    /// streamed is not part of the answer, which streams again from its start.
    Retrying(ErrorClass),
    /// A tool call and the decision on it, as it is logged, before it runs.
    ToolCall {
        id: String,
        name: String,
        input: Value,
        decision: Decision,
        /// The file a `Write`, `Edit` or `apply_patch` acts on, as it was before the call
        /// ran, for a diff: the UI may see this event only after the call changed the file.
        /// `None` for other tools, a denied call, or a file that does not exist, is not a
        /// regular file, is not text or is past the tools' size limit.
        before: Option<String>,
        /// The file existed as a regular file before the call, whether or not `before` could
        /// hold it.
        existing: bool,
    },
    /// A tool call's result, redacted, as it is logged.
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
    },
    /// A message that may appear with an approval before its sent echo.
    PendingInput { id: InputId, text: String },
    /// This invocation will have no sent echo. Refused returns the original input separately.
    SkillDropped(InputId),
    /// A skill or command that lists tools is in use from now until the request ends.
    SkillActive {
        name: String,
        /// What it can do without asking, as "git add, npm test, edit files".
        tools: String,
    },
    /// The conversation's context figure changed.
    Context(ContextReading),
    /// Redraw the shared meter without ending a foreground response.
    SpendChanged,
    /// Review can only see the request's recorded direct edits.
    SnapshotUnavailable,
    /// A recovery or logging limitation that does not end the lead session.
    CriticNotice(String),
    /// A change or undo made the critic's model the lead, so the critic is off.
    CriticCleared { critic: ModelRef, lead: ModelRef },
    /// An ordinary model turn finished and was charged.
    TurnDone { usage: Usage, cost_usd: Decimal },
    /// The session waits on its inbox for this.
    Paused(Pause),
    /// The inbox ended the pause with something for the model: a new turn starts, whether
    /// the person spoke or not.
    Resumed,
    /// The person's messages were refused before they reached the session, with why (a
    /// known secret, say): the model never sees them. `waiting`: the session still waits
    /// for the person, as nothing else resumed it. `more`: another of their messages from
    /// the same batch goes on to the model, so [`LiveEvent::HumanSent`] follows.
    Refused {
        texts: Vec<String>,
        reason: String,
        waiting: bool,
        more: bool,
    },
    /// The session started summarizing its history.
    CompactionStarted { reason: CompactionReason },
    /// Show the background installation and the whole new estimate together.
    CompactionInstalled(ContextReading),
    /// A serial attempt finished or a wait ended without installing.
    CompactionDone { accepted: bool },
    /// The lead changed models, or went back after a refused first request.
    ModelSwitched {
        from: ModelRef,
        to: ModelRef,
        /// The refusal that sent the lead back, or `None` for a requested change.
        undone: Option<ErrorClass>,
    },
    /// The change could not be applied. The lead stays on `kept`.
    ModelSwitchDropped {
        to: ModelRef,
        kept: ModelRef,
        size: u64,
        /// Zero when there was no limit to compare the size with.
        limit: u64,
        why: SwitchDrop,
    },
    /// The provider's rate limit asked for a wait, which the session now waits out before
    /// it sends again.
    RateLimitWait {
        provider: ProviderId,
        until: Timestamp,
    },
    /// The person's messages, as the request that carries them is built: after the tool
    /// results they follow. Includes a typed skill accepted as the first prompt.
    HumanSent(Vec<LiveMessage>),
}

/// A time for a person to read, in the user's time zone.
pub fn clock_time(t: Timestamp) -> String {
    t.local_clock()
}

/// The line a lead's rate-limit wait shows: `<provider> rate limit; waiting until <time>`.
pub fn wait_line(provider: ProviderId, until: Timestamp) -> String {
    format!(
        "{} rate limit; waiting until {}",
        provider.as_str(),
        clock_time(until)
    )
}
