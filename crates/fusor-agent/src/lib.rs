//! The lead agent loop.

mod fake;
mod prompt;
mod rebuild;
mod session;

pub use fake::{FakeProvider, ScriptedTurn};
pub use prompt::{env_facts, system_prompt};
pub use rebuild::rebuild_requests;
pub use session::{LeadConfig, Session, SessionDeps, SessionError, TurnOutcome};
