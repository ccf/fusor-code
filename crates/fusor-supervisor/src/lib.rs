//! The delegation supervisor: the task state machine and the limits that bound it.
//!
//! [`machine`] is the spec's State machine table as one pure function, with no I/O. Later
//! tasks drive it from the supervisor, the lead's tools, gates and the merge queue; every
//! state change they make goes through [`machine::next`].

pub mod limits;
pub mod machine;

pub use limits::Limits;
