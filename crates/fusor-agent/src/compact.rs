//! Compaction, first version: the lead summarizes its history in an ordinary model turn and
//! starts again from the summary (Ruling P11).
//!
//! The session owns the call. A [`Compactor`] only supplies what is re-injected after the
//! summary, such as the plan and each task's state.

use fusor_protocol::{ContentBlock, Message, Role};
use serde_json::Map;

/// The user message sent after the history to ask for the summary. It never joins the
/// history.
pub const COMPACT_INSTRUCTION: &str = "Your context is nearly full, so this conversation \
     will be replaced by a summary you write now. Write it as plain text, with no tool calls. \
     Cover: the user's requests and goals in their own words; decisions made and why; the \
     files, functions and commands that matter, with exact paths and names; work done and \
     its state; errors met and how they were fixed; anything still open or in progress; and \
     the next step. Be complete but brief: you will continue from this summary alone, \
     together with the plan and task states the runtime adds after it.";

/// The text that follows the summary and the re-injected blocks.
pub(crate) const CONTINUE: &str = "Continue from here.";

/// The share of the window at which the lead compacts, in percent.
const THRESHOLD_PERCENT: u64 = 85;

/// What is re-injected after a summary (Ruling P11).
pub trait Compactor: Send + Sync {
    /// Blocks to place after the summary in the replaced history, built fresh each time.
    /// An error rejects the compaction: the history stays whole.
    fn reinject(&self) -> Result<Vec<ContentBlock>, String>;

    /// Sequence of stops on shared plan access. A closed plan is ineligible
    /// even if the lead itself has not received a refusal yet.
    fn plan_epoch(&self) -> Option<u64> {
        Some(0)
    }
}

/// The prompt size at which the lead compacts: 85% of the smaller of the model's `window`
/// and `autoCompactWindow`. `None` when the window is unknown or compaction is turned off.
pub fn compact_at(window: Option<u64>, enabled: bool, auto_window: Option<u64>) -> Option<u64> {
    if !enabled {
        return None;
    }
    let window = window?;
    let w = auto_window.map_or(window, |a| a.min(window));
    Some(w / 100 * THRESHOLD_PERCENT + w % 100 * THRESHOLD_PERCENT / 100)
}

/// The instruction as the user message the summary request ends with.
pub(crate) fn instruction() -> Message {
    Message {
        role: Role::User,
        content: vec![text(COMPACT_INSTRUCTION)],
    }
}

pub(crate) fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.to_owned(),
        extra: Map::new(),
    }
}
