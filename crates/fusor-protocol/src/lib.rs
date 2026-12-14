//! Protocol types shared across Fusor crates: messages, content blocks and events, and the
//! delegation types in `task`, `plan` and `journal`.
//!
//! This is the leaf crate: it depends on no other workspace crate.

mod event;
pub mod journal;
mod message;
mod model_input;
pub mod plan;
pub mod task;
mod usage;

pub use event::{
    AgentRole, AskClass, BlobRef, CacheTtl, CompactionReason, Decision, ErrorClass,
    InstructionPlacement, LogEvent, ParentRef, RequestMeta, SessionMeta, SessionOutcome,
    UndeliveredEvent,
};
pub use message::{ContentBlock, Message, Role, ToolSpec};
pub use usage::{Effort, ModelRef, ProviderId, StopReason, Usage};
