//! The lead's system prompt and the volatile facts sent with the first user message.

use std::path::Path;

use chrono::{DateTime, Utc};
use fusor_config::InstructionFile;
use fusor_provider::SystemBlock;

/// The lead's base prompt.
const LEAD_PROMPT: &str = include_str!("../prompts/lead.md");

/// The system prompt: the base prompt, then each instruction file as its own block. It holds
/// nothing that changes during a session, so it stays a stable cached prefix; the last block
/// carries the cache breakpoint.
pub fn system_prompt(instructions: &[InstructionFile]) -> Vec<SystemBlock> {
    let mut blocks = vec![SystemBlock {
        text: LEAD_PROMPT.to_owned(),
        cache: false,
    }];
    blocks.extend(instructions.iter().map(|f| SystemBlock {
        text: instruction_text(f),
        cache: false,
    }));
    if let Some(last) = blocks.last_mut() {
        last.cache = true;
    }
    blocks
}

/// One instruction file wrapped as `<instructions path="...">...</instructions>`.
pub(crate) fn instruction_text(f: &InstructionFile) -> String {
    format!(
        "<instructions path=\"{}\">\n{}\n</instructions>",
        f.path.display(),
        f.text.trim_end()
    )
}

/// Facts about the environment that change between sessions, such as the date. They go in
/// the first user message, never the system prompt, so the cached prefix survives them.
pub fn env_facts(cwd: &Path, now: DateTime<Utc>) -> String {
    format!(
        "<environment>\nWorking directory: {}\nPlatform: {}\nToday's date: {}\n</environment>",
        cwd.display(),
        std::env::consts::OS,
        now.format("%Y-%m-%d"),
    )
}
