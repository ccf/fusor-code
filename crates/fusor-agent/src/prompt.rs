//! The lead's system prompt and the volatile facts sent with the first user message.

use std::path::Path;

use fusor_config::InstructionFile;
use fusor_protocol::Timestamp;
use fusor_provider::SystemBlock;

/// The lead's base prompt.
const LEAD_PROMPT: &str = include_str!("../prompts/lead.md");

/// The lead's delegation instructions, sent only when the lead tools are registered.
pub const DELEGATION_PROMPT: &str = include_str!("../prompts/delegation.md");

/// The sidekick's base prompt.
pub const SIDEKICK_PROMPT: &str = include_str!("../prompts/sidekick.md");

/// The system prompt: the base prompt, then each instruction file as its own block. It holds
/// nothing that changes during a session, so it stays a stable cached prefix; the last block
/// carries the cache breakpoint.
pub fn system_prompt(instructions: &[InstructionFile]) -> Vec<SystemBlock> {
    lead_system_prompt(instructions, false)
}

/// The lead's system prompt. With `delegation`, `delegation.md` is a second block after the
/// base prompt; without it, this is [`system_prompt`] byte for byte (Ruling 77).
pub fn lead_system_prompt(instructions: &[InstructionFile], delegation: bool) -> Vec<SystemBlock> {
    let mut head = vec![LEAD_PROMPT];
    if delegation {
        head.push(DELEGATION_PROMPT);
    }
    blocks(&head, instructions)
}

/// A sidekick's system prompt: `sidekick.md`, the plan prefix, then each instruction file,
/// with the breakpoint on the last block. An empty plan prefix sends no block, since the API
/// refuses empty text.
pub fn sidekick_system(plan_prefix: &str, instructions: &[InstructionFile]) -> Vec<SystemBlock> {
    let mut head = vec![SIDEKICK_PROMPT];
    if !plan_prefix.is_empty() {
        head.push(plan_prefix);
    }
    blocks(&head, instructions)
}

/// `head`, then each instruction file, one block each; the last carries the cache breakpoint.
fn blocks(head: &[&str], instructions: &[InstructionFile]) -> Vec<SystemBlock> {
    let mut blocks: Vec<SystemBlock> = head
        .iter()
        .map(|t| SystemBlock {
            text: (*t).to_owned(),
            cache: false,
        })
        .collect();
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

/// Keep a path from adding tags or lines to the first message.
fn escaped_path(path: &Path) -> String {
    tag_escaped(&path.to_string_lossy())
}

/// `text` for a prompt block, when a folder could have chosen it (a path, a directory
/// name): `&`, `"`, `<` and `>` are written as entities, so it can open or close no tag, and
/// a control character or a direction mark is written `?`, so it adds no line.
pub fn tag_escaped(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => escaped.push('?'),
            c if c.is_control() => escaped.push('?'),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Facts about the environment that change between sessions, such as the date. They go in
/// the first user message, never the system prompt, so the cached prefix survives them.
///
/// The working directory is escaped ([`tag_escaped`]). When that wrote an entity, the line
/// says so, so the model can read the real name back; any other path is sent as it is.
pub fn env_facts(cwd: &Path, now: Timestamp) -> String {
    let dir = escaped_path(cwd);
    let entities = if cwd.to_string_lossy().contains(['&', '"', '<', '>']) {
        " (&, \", < and > in this path are written &amp;, &quot;, &lt; and &gt;)"
    } else {
        ""
    };
    format!(
        "<environment>\nWorking directory: {dir}{entities}\nPlatform: {}\nToday's date: {}\n</environment>",
        std::env::consts::OS,
        now.utc_date(),
    )
}
