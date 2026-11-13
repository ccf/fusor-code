//! The delegation supervisor: the task state machine, the limits that bound it, gates, flags
//! and the review packet.
//!
//! [`machine`] is the spec's State machine table as one pure function, with no I/O. Later
//! tasks drive it from the supervisor, the lead's tools, gates and the merge queue; every
//! state change they make goes through [`machine::next`]. [`gates`] runs a task's acceptance
//! commands in a fresh gate checkout, [`flags`] raises what the lead and the user review, and
//! [`packet`] builds the review packet the lead reads.

pub mod flags;
pub mod gates;
pub mod limits;
pub mod machine;
pub mod manifest;
pub mod packet;
pub mod protected;

pub use limits::Limits;
