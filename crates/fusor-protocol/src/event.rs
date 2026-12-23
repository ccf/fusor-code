//! Session log events and the types they carry.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::critic::{self, Work};
use crate::message::Message;
use crate::task::TaskId;
use crate::usage::{Effort, ModelRef, StopReason, Usage};
use crate::{CacheIntent, CacheTier, Timestamp, present};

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
    SignInEnded,
    PlanLimit,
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

/// Both kinds of metadata accept an old TTL or the new pair, never a mixture.
#[derive(Deserialize)]
struct LoggedCache {
    #[serde(default, deserialize_with = "present")]
    cache_ttl: Option<CacheTier>,
    #[serde(default, deserialize_with = "present")]
    cache_intent: Option<CacheIntent>,
    #[serde(default, deserialize_with = "present")]
    cache_tier: Option<CacheTier>,
}

impl LoggedCache {
    fn pair<E: serde::de::Error>(self) -> Result<(CacheIntent, CacheTier), E> {
        match (self.cache_ttl, self.cache_intent, self.cache_tier) {
            // Keep the old name. Only the reader knows the model's family.
            (Some(tier @ (CacheTier::M5 | CacheTier::H1)), None, None) => Ok((tier.intent(), tier)),
            (None, Some(intent), Some(tier))
                if tier != CacheTier::Auto && tier.intent() != intent =>
            {
                Err(E::custom("cache_intent and cache_tier disagree"))
            }
            (None, Some(intent), Some(tier)) => Ok((intent, tier)),
            _ => Err(E::custom(
                "expected cache_ttl (5m or 1h) or both cache_intent and cache_tier",
            )),
        }
    }
}

/// Who pays for a request this provider serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// An API key billed per token. Dollar budgets count these requests.
    Metered,
    /// The person's ChatGPT plan. Fusor cannot price these requests.
    Plan,
}

/// How a request was paid for when it was not metered. Key requests omit the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    Plan,
}

/// The settings of one model request.
///
/// `prefix` is the blob of the request's `tools` and `system` JSON exactly as sent, and
/// `message_count` is how many messages the request carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestMeta {
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    pub cache_tier: CacheTier,
    /// The limit sent, or `null` when the request sent no limit.
    pub max_tokens: Option<u32>,
    pub prefix: BlobRef,
    pub message_count: u32,
}

impl<'de> Deserialize<'de> for RequestMeta {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct LoggedRequest {
            effort: Effort,
            #[serde(flatten)]
            cache: LoggedCache,
            // Require the key even when its value is null.
            #[serde(deserialize_with = "Option::deserialize")]
            max_tokens: Option<u32>,
            prefix: BlobRef,
            message_count: u32,
        }

        let r = LoggedRequest::deserialize(d)?;
        let (cache_intent, cache_tier) = r.cache.pair()?;
        Ok(Self {
            effort: r.effort,
            cache_intent,
            cache_tier,
            max_tokens: r.max_tokens,
            prefix: r.prefix,
            message_count: r.message_count,
        })
    }
}

/// Session metadata, written to `meta.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionMeta {
    pub created_at: Timestamp,
    pub cwd: PathBuf,
    pub project_root: PathBuf,
    pub model: ModelRef,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    pub cache_tier: CacheTier,
    pub unattended: bool,
    pub fusor_version: String,
    /// The task a sidekick session works on; `None` for a lead.
    pub parent: Option<ParentRef>,
    pub role: AgentRole,
    /// Whether the run approved executable-config changes up front (`--approve-exec-config`).
    pub approve_exec_config: bool,
}

impl<'de> Deserialize<'de> for SessionMeta {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct LoggedSession {
            created_at: Timestamp,
            cwd: PathBuf,
            project_root: PathBuf,
            model: ModelRef,
            effort: Effort,
            #[serde(flatten)]
            cache: LoggedCache,
            unattended: bool,
            fusor_version: String,
            #[serde(default)]
            parent: Option<ParentRef>,
            #[serde(default)]
            role: AgentRole,
            #[serde(default)]
            approve_exec_config: bool,
        }

        let s = LoggedSession::deserialize(d)?;
        let (cache_intent, cache_tier) = s.cache.pair()?;
        Ok(Self {
            created_at: s.created_at,
            cwd: s.cwd,
            project_root: s.project_root,
            model: s.model,
            effort: s.effort,
            cache_intent,
            cache_tier,
            unattended: s.unattended,
            fusor_version: s.fusor_version,
            parent: s.parent,
            role: s.role,
            approve_exec_config: s.approve_exec_config,
        })
    }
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

/// On-demand instructions placed together in one history message text block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionPlacement {
    /// Zero-based index in `Message::content`.
    pub block: usize,
    pub paths: Vec<PathBuf>,
    /// Skill text appears in the indicated block. Older logs place only files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillPlacement>,
}

/// Local provenance for a redacted expansion or a change to the launch listing.
/// The text of a message alone never identifies an invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillPlacement {
    Changes,
    Invocation {
        id: String,
        name: String,
        source: String,
        version: String,
        /// What its file listed then, for the record. It grants nothing when read back.
        allowed_tools: Option<Vec<String>>,
        disallowed_tools: Vec<String>,
    },
}

/// Private session data needed if a skill succeeds before its batch is flushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillActivation {
    /// The redacted expansion and its typed invocation metadata.
    pub expansion: BlobRef,
    /// The latest catalog if discovery changed it earlier in this batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<BlobRef>,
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
    CriticChanged {
        choice: String,
        source: String,
        #[serde(default)]
        model: Option<ModelRef>,
        #[serde(default)]
        depth: critic::Depth,
        #[serde(default)]
        destination: Option<String>,
        #[serde(default)]
        payer: Option<Access>,
    },
    CriticStarted {
        work: Work,
        #[serde(default)]
        baseline: Option<crate::task::GitSha>,
        /// The pin and omission metadata stay in a private blob.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint: Option<BlobRef>,
        rounds: u8,
    },
    CriticRequested {
        #[serde(flatten)]
        request: Box<critic::Request>,
    },
    CriticFinished {
        request: u64,
        #[serde(default)]
        usage: Option<Usage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<Decimal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        billing: Option<Billing>,
        duration_ms: u64,
        outcome: critic::Outcome,
        closed: bool,
    },
    CriticSkipped {
        work: Work,
        reason: String,
    },
    /// One-based numbers in the delivered report addressed by the lead.
    CriticFixed {
        request: u64,
        findings: Vec<usize>,
    },
    /// What a resumed context review needs to know about a finished tool call.
    /// Written before its result.
    CriticCall {
        id: String,
        call: critic::Call,
    },
    HistoryMessage {
        message: Message,
        /// Sequence of the critic request whose feedback this message delivers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<u64>,
        /// Local discovery snapshot when it changes. Never a readable tool-result pointer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill_catalog: Option<BlobRef>,
        /// Only the session can place instructions. Older logs lack this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Vec<InstructionPlacement>>,
        /// Indices in a user message of the prompt and human inbox messages.
        /// Older logs do not distinguish these from the environment or runtime events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        typed: Option<Vec<usize>>,
    },
    /// The visible answer, released only after review. The turn number
    /// links back to the private message without charging it again.
    ReplyReleased {
        turn: u64,
        text: String,
        /// Steering continued the same request after this visible progress.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        progress: bool,
    },
    ModelTurn {
        /// When present, the assistant message is private until release.
        /// The inline message is empty. Only history replay opens the blob.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft: Option<BlobRef>,
        model: String,
        request: RequestMeta,
        message: Message,
        usage: Usage,
        cost_usd: Decimal,
        stop: StopReason,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        billing: Option<Billing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction: Option<CompactionLink>,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
        decision: Decision,
    },
    /// A live scout's private record. Its blob is not a ReadStored grant.
    ScoutObservation {
        observation: Box<crate::evidence::Observation>,
    },
    ToolResult {
        id: String,
        content: String,
        pointer: Option<BlobRef>,
        /// Source of an untrusted blob. ReadStored must keep wrapping it after resume.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pointer_source: Option<String>,
        /// Private recovery copy of a redacted skill expansion and its placement.
        /// Unlike `pointer`, this never grants access through ReadStored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill_activation: Option<SkillActivation>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        billing: Option<Billing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction: Option<CompactionLink>,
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
    /// The record's sequence number identifies this snapshot in the session.
    /// Before schema 4 only the reason and cut were recorded.
    CompactionStarted {
        reason: CompactionReason,
        messages: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<Access>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<bool>,
    },
    /// Commit the replacement of the first `messages` entries, keeping the tail.
    HistoryReplaced {
        messages: u32,
        message: Message,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_reason: Option<CompactionReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waited_ms: Option<u64>,
    },
    /// End a compaction without changing history. Only provider outcomes carry usage.
    CompactionClosed {
        id: u64,
        disposition: CompactionDisposition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_reason: Option<CompactionReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waited_ms: Option<u64>,
    },
    /// The lead's or the sidekicks' model changed. Written to the lead's log when the change
    /// takes effect, before the first request that uses it.
    ModelSwitch {
        role: AgentRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<ModelRef>,
        to: ModelRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fusion: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        prompt_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        estimate_usd: Option<Decimal>,
        #[serde(default)]
        confirmed: bool,
    },
    /// A person left a role without a model in a running session. A later `ModelSwitch` for
    /// the role gives it one again. Written to the lead's log when it takes effect.
    RoleDisabled {
        role: AgentRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<ModelRef>,
        /// `from` could not run, and the person went on without it. Not a choice of None: it
        /// is the role's model again once it can run.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unavailable: bool,
        /// The answer to the model screen that opened before the session, not a choice made in
        /// it. The session keeps it, and saving its models leaves it out.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        at_start: bool,
    },
}

/// The start sequence and the number of messages captured for a summary request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionLink {
    pub id: u64,
    pub messages: u32,
}

/// Why a compaction ended without a replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionDisposition {
    Failed,
    Rejected,
    Cancelled,
    Discarded,
}

/// Why the lead compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionReason {
    /// A turn's prompt reached the threshold.
    Threshold,
    /// The provider refused a request as too long for the context window.
    Overflow,
    /// A person asked for it before a model change.
    Requested,
}

/// An inbox event that never reached the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndeliveredEvent {
    pub text: String,
    /// Whether it was a human's message.
    pub human: bool,
}
