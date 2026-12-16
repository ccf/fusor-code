//! Estimate the parts of a request for which the provider has given no token count.

use fusor_protocol::{CacheIntent, Effort, Message, ToolSpec};
use fusor_provider::prefix::prefix_bytes;
use fusor_provider::{ModelRequest, SystemBlock};

/// Count one token per three bytes, rounding up.
pub fn tokens(bytes: usize) -> u64 {
    bytes.div_ceil(3) as u64
}

/// The JSON bytes of each message, including its framing.
pub fn message_bytes(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| {
            serde_json::to_vec(message)
                .expect("a message always serializes")
                .len()
        })
        .sum()
}

/// The session's fixed prefix. Both cache intents use two-byte TTLs in this form.
pub fn prefix_len(system: &[SystemBlock], tools: &[ToolSpec]) -> usize {
    prefix_bytes(&ModelRequest {
        model: String::new(),
        system: system.to_vec(),
        messages: Vec::new(),
        origins: Vec::new(),
        tools: tools.to_vec(),
        max_tokens: 0,
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        session_key: None,
    })
    .len()
}

#[cfg(test)]
mod tests {
    use super::tokens;

    #[test]
    fn tokens_are_bytes_over_three_rounded_up() {
        assert_eq!(tokens(0), 0);
        assert_eq!(tokens(1), 1);
        assert_eq!(tokens(3), 1);
        assert_eq!(tokens(4), 2);
    }
}
