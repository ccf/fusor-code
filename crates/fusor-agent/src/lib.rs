//! The lead agent loop.

pub mod approval;
mod fake;
pub mod inbox;
pub mod meter;
mod prompt;
mod rebuild;
mod session;

pub use approval::{Answer, Answered, ApprovalRequest, Approver, Asker, ChannelApprover, DenyAll};
pub use fake::{FakeProvider, ScriptedTurn};
pub use inbox::{Inbox, LeadEvent, Pause, SafePoint};
pub use meter::SpendMeter;
pub use prompt::{
    DELEGATION_PROMPT, SIDEKICK_PROMPT, env_facts, lead_system_prompt, sidekick_system,
    system_prompt,
};
pub use rebuild::rebuild_requests;
pub use session::{CreatedSession, LeadConfig, Session, SessionDeps, SessionError, TurnOutcome};
