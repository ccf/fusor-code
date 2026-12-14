//! Session log events and the types they carry.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::Message;
use crate::task::TaskId;
use crate::usage::{Effort, ModelRef, StopReason, Usage};

/// A content-addressed blob in the session store, displayed as `fusor://blob/<sha256>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlobRef {
    pub sha256: String,
    pub len: u64,
}

impl fmt::Display for BlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fusor://blob/{}", self.sha256)
    }
}

/// How a provider error is handled. Task 6 gives it behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Overloaded,
    Dropped,
    RateLimited { retry_after: Option<Duration> },
    SpendCap,
    CreditsExhausted,
    Auth,
    RetiredModel,
    ContextOverflow,
    Invalid,
}

/// Who may answer an Ask (Ruling S1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskClass {
    /// A Bash command whose every ask is one bypass mode would allow: the `auto` reviewer
    /// may answer it.
    Reviewable,
    /// Only a person may answer it. A record written before asks had a class reads as
    /// this.
    #[default]
    Person,
}

/// The policy decision for a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask {
        reason: String,
        #[serde(default)]
        class: AskClass,
    },
    Deny {
        reason: String,
    },
}

/// Prompt-cache lifetime, serialized as the API's `ttl` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CacheTtl {
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

/// The settings of one model request.
///
/// `prefix` is the blob of the request's `tools` and `system` JSON exactly as sent, and
/// `message_count` is how many messages the request carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestMeta {
    pub effort: Effort,
    pub cache_ttl: CacheTtl,
    pub max_tokens: u32,
    pub prefix: BlobRef,
    pub message_count: u32,
}

/// Session metadata, written to `meta.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub created_at: DateTime<Utc>,
    pub cwd: PathBuf,
    pub project_root: PathBuf,
    pub model: ModelRef,
    pub effort: Effort,
    pub cache_ttl: CacheTtl,
    pub unattended: bool,
    pub fusor_version: String,
    /// The task a sidekick session works on; `None` for a lead.
    #[serde(default)]
    pub parent: Option<ParentRef>,
    #[serde(default)]
    pub role: AgentRole,
    /// Whether the run approved executable-config changes up front (`--approve-exec-config`).
    #[serde(default)]
    pub approve_exec_config: bool,
}

/// The lead session, task and attempt a sidekick session belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentRef {
    pub session: String,
    pub task: TaskId,
    pub attempt: u8,
}

/// Which side of a delegation a session is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    #[default]
    Lead,
    Sidekick,
}

/// How a session ended. Mirrors the agent's turn outcome without its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Completed,
    Truncated,
    Refused,
    MaxTurns,
    BudgetReached,
    Paused {
        class: ErrorClass,
    },
    Failed {
        class: ErrorClass,
    },
    Interrupted,
    /// A sidekick ended its session by reporting.
    Reported,
}

/// On-demand instruction files placed together in one history message text block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionPlacement {
    /// Zero-based index in `Message::content`.
    pub block: usize,
    pub paths: Vec<PathBuf>,
}

/// One line of the session log.
///
/// `HistoryMessage` records every non-assistant message appended to history, exactly as
/// sent. With `ModelTurn.message` it lets the log rebuild every request.
///
/// Logs are read back by later versions: a field added to any variant needs
/// `#[serde(default)]` so old logs still parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogEvent {
    SessionStarted {
        meta: SessionMeta,
    },
    HistoryMessage {
        message: Message,
        /// Only the session can place instructions. Older logs lack this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Vec<InstructionPlacement>>,
        /// Indices in a user message of the prompt and human inbox messages.
        /// Older logs do not distinguish these from the environment or runtime events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        typed: Option<Vec<usize>>,
    },
    ModelTurn {
        model: String,
        request: RequestMeta,
        message: Message,
        usage: Usage,
        cost_usd: Decimal,
        stop: StopReason,
        duration_ms: u64,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
        decision: Decision,
    },
    ToolResult {
        id: String,
        content: String,
        pointer: Option<BlobRef>,
        /// Source of an untrusted blob. ReadStored must keep wrapping it after resume.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pointer_source: Option<String>,
        is_error: bool,
        duration_ms: u64,
    },
    /// A failed provider attempt. `usage` is what the attempt was billed for, present
    /// when the response started before it failed. `message` is the error's text, redacted,
    /// such as the request backstop's reason naming a variable (Ruling S10); logs written
    /// before it was recorded have none.
    ProviderError {
        class: ErrorClass,
        attempt: u32,
        /// The model requested for this attempt. Older logs use the session's initial model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    SessionEnded {
        outcome: SessionOutcome,
    },
    /// The session was opened again to continue it: its history is the log's, as
    /// `rebuild_requests` replays it, and its requests from here on go to `model`.
    SessionResumed {
        model: ModelRef,
        fusor_version: String,
    },
    /// Inbox events the session took but never sent to the model, because the run ended
    /// (or was cancelled) before a request carried them.
    UndeliveredEvents {
        events: Vec<UndeliveredEvent>,
    },
    /// The secret scanner redacted `count` hits in one item, a tool result or an event,
    /// before it was logged or sent (Ruling S10). `kinds` names each rule or variable that
    /// matched, once each, in order of first hit; never a value.
    SecretRedacted {
        kinds: Vec<String>,
        count: u32,
    },
    /// The lead starts compacting: it sends its first `messages` history messages with the
    /// fixed compaction instruction. The next `ModelTurn` whose request holds `messages + 1`
    /// messages is the summary's; neither the instruction nor the reply joins the history.
    CompactionStarted {
        reason: CompactionReason,
        messages: u32,
    },
    /// The summary was accepted: the first `messages` history messages became `message`,
    /// and the messages after them follow it unchanged.
    HistoryReplaced {
        messages: u32,
        message: Message,
    },
}

/// Why the lead compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionReason {
    /// A turn's prompt reached the threshold.
    Threshold,
    /// The provider refused a request as too long for the context window.
    Overflow,
}

/// An inbox event that never reached the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndeliveredEvent {
    pub text: String,
    /// Whether it was a human's message.
    pub human: bool,
}
