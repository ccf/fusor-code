//! Protocol types shared across Fusor crates: messages, content blocks and events, and the
//! delegation types in `task`, `plan` and `journal`.
//!
//! This is the leaf crate: it depends on no other workspace crate.

mod cache;
pub mod critic;
mod event;
pub mod evidence;
pub mod journal;
mod message;
mod model_input;
pub mod plan;
pub mod task;
pub mod timestamp;
mod usage;

pub use cache::{CacheIntent, CacheTier, TierFamily};
pub use event::{
    Access, AgentRole, AskClass, Billing, BlobRef, CompactionDisposition, CompactionLink,
    CompactionReason, Decision, ErrorClass, InstructionPlacement, LogEvent, ParentRef, RequestMeta,
    SessionMeta, SessionOutcome, SkillActivation, SkillPlacement, UndeliveredEvent,
};
pub use message::{ContentBlock, Message, Role, ToolSpec};
pub use timestamp::Timestamp;
pub use usage::{CacheWrites, Effort, ModelRef, ProviderId, StopReason, Usage};

/// With `#[serde(default)]`, only an absent field defaults to `None`. An explicit
/// `null` is malformed, including on a record that also has the other form.
fn present<'de, T: serde::Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
