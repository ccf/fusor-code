//! The delegation supervisor: the task state machine, the limits that bound it, gates, flags
//! and the review packet.
//!
//! [`machine`] is the spec's State machine table as one pure function, with no I/O. Later
//! tasks drive it from the supervisor, the lead's tools, gates and the merge queue; every
//! state change they make goes through [`machine::next`]. [`gates`] runs a task's acceptance
//! commands in a fresh gate checkout, [`flags`] raises what the lead and the user review, and
//! [`packet`] builds the review packet the lead reads. [`Supervisor`] starts a session's
//! delegation, gives the lead its tools and inbox, and runs each task's sidekick, and
//! [`queue`] merges accepted results into the integration branch one at a time, and
//! [`landing`] lands merged work in the user's tree. [`end_run`] ends a run, and [`reconcile`]
//! recovers the sessions a crash left. [`profile`] holds the built-in pairing profiles and
//! their Standard and Max levels, and [`router`] advises from a level's routing rules.

pub mod admit;
mod approvals;
pub mod base_fs;
pub mod citations;
pub mod clock;
mod compactor;
pub mod end_run;
pub mod events;
mod evidence;
pub mod flags;
pub mod gates;
pub mod landing;
pub mod limits;
pub mod machine;
pub mod manifest;
pub mod packet;
mod plan_access;
pub mod profile;
pub mod protected;
pub mod queue;
pub mod reconcile;
mod redact;
mod review;
pub mod router;
mod scout_git;
mod sidekick;
mod skills;
mod supervisor;
mod takeover;
mod task;
mod tools;

pub use admit::{QUOTES_A_NONCE, Refusal};
pub use approvals::{ModeSwitch, mode_is_stricter};
pub use end_run::{RunEnd, RunReport};
pub use limits::Limits;
pub use plan_access::{PlanStopReport, PlanStops};
pub use sidekick::{ChangeRefused, Changed, Held, SidekickChange, TaskCount, TaskCounts};
pub use supervisor::{
    IdleHook, PREPARING_COPY, ReloadPolicy, SidekickConfig, Supervisor, SupervisorDeps,
    SupervisorError, TaskRow, result_cap,
};
