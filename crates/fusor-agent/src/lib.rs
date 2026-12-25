//! The lead agent loop.

pub mod approval;
pub mod changes;
mod compact;
mod compactions;
pub mod critic;
pub mod extensions;
mod fake;
pub mod inbox;
pub mod live;
pub mod meter;
mod prompt;
mod rebuild;
pub mod scanning;
mod session;
pub mod size;
mod skill_grants;
mod skill_history;
mod skill_index;
mod skill_template;
mod task_role;
mod task_skills;

pub use approval::{
    Answer, Answered, ApprovalCause, ApprovalCoverage, ApprovalDetails, ApprovalRequest, Approver,
    Asker, ChannelApprover, CommandPart, DenyAll, SkillCommand, command_parts,
};
pub use compact::{COMPACT_INSTRUCTION, Compactor, compact_at};
pub use compactions::{CompactionInfo, CompactionWait, classify_compactions};
pub use fake::{FakeProvider, HeldProvider, ScriptedTurn};
pub use inbox::{Inbox, LeadEvent, Pause, SafePoint, TurnInterrupt};
pub use live::{ContextReading, LiveEvent, SwitchDrop};
pub use meter::SpendMeter;
pub use prompt::{
    DELEGATION_PROMPT, SIDEKICK_PROMPT, env_facts, lead_system_prompt,
    lead_system_prompt_with_attribution, sidekick_system, sidekick_system_with_attribution,
    system_prompt, tag_escaped,
};
pub use rebuild::{
    billed_attempts, billed_costs, critic_costs, critic_receipts, has_plan_records,
    rebuild_requests, unfinished_critic_requests,
};
pub use scanning::{InputRefused, ScanningProvider, check_input};
pub use session::{
    AccessSwitch, CreatedSession, EffortSwitch, LeadConfig, ModelSwitch, Session, SessionDeps,
    SessionError, SwitchRequest, TurnOutcome, refused,
};
pub use skill_grants::ignored_tools;
pub use task_role::TaskRole;
pub use task_skills::{SharedSkills, TaskPlace, TaskSkills};
