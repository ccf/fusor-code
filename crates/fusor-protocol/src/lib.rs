//! Protocol types shared across Fusor crates: messages, content blocks and events.
//!
//! This is the leaf crate: it depends on no other workspace crate.

mod event;
mod message;
mod usage;

pub use event::{
    BlobRef, CacheTtl, Decision, ErrorClass, LogEvent, RequestMeta, SessionMeta, SessionOutcome,
};
pub use message::{ContentBlock, Message, Role, ToolSpec};
pub use usage::{Effort, ModelRef, ProviderId, StopReason, Usage};
