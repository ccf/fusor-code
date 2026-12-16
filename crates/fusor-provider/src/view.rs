//! Only the request builder sees this view. The history keeps each destination's
//! original blocks, including reasoning it can use again on a switch back.

use std::borrow::Cow;
use std::collections::HashMap;

use fusor_protocol::{ContentBlock, Message, ProviderId};

use crate::{Destination, ModelRequest};

pub(crate) fn messages(req: &ModelRequest, provider: ProviderId) -> Cow<'_, [Message]> {
    let own = Destination::at(provider, &req.model);
    let is_foreign = |origin: &Option<Destination>| origin.as_ref().is_some_and(|d| d != &own);
    if !req.origins.iter().take(req.messages.len()).any(is_foreign) {
        return Cow::Borrowed(&req.messages);
    }

    let mut view = Vec::with_capacity(req.messages.len());
    let mut replaced = HashMap::new();
    for (i, original) in req.messages.iter().enumerate() {
        let foreign = req.origins.get(i).is_some_and(is_foreign);
        let mut message = original.clone();
        if !foreign && replaced.is_empty() {
            view.push(message);
            continue;
        }
        message.content.retain_mut(|block| {
            match block {
                // Results usually have no origin. Only a call whose id changed
                // changes its answer, even when the answer also carries a prompt.
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    if let Some(id) = replaced.get(tool_use_id) {
                        tool_use_id.clone_from(id);
                    }
                }
                // An own call can reuse an earlier destination's id. Its results
                // must go back unchanged.
                ContentBlock::ToolUse { id, .. } if !foreign => {
                    replaced.remove(id);
                }
                _ if !foreign => {}
                ContentBlock::Text { text, extra } => {
                    extra.clear();
                    return !text.trim().is_empty();
                }
                ContentBlock::ToolUse { id, extra, .. } => {
                    extra.clear();
                    if !fits(id) {
                        let new = derived(id);
                        replaced.insert(std::mem::replace(id, new.clone()), new);
                    }
                }
                ContentBlock::Thinking { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Raw(_) => return false,
            }
            true
        });
        if !foreign || !message.content.is_empty() {
            view.push(message);
        }
    }
    Cow::Owned(view)
}

fn fits(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn derived(id: &str) -> String {
    // FNV-1a over the original bytes, stable across resends and replay.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("call_{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::{CacheIntent, Effort, Role};

    #[test]
    fn no_foreign_message_borrows_the_original_slice() {
        let mut req = ModelRequest {
            model: "~anthropic/claude-opus-5.5".into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: vec![],
            }],
            origins: vec![],
            system: vec![],
            tools: vec![],
            max_tokens: 4096,
            effort: Effort::High,
            cache_intent: CacheIntent::Long,
            session_key: None,
        };
        let provider = ProviderId::OpenRouter;
        let own = Destination::at(provider, "anthropic/claude-haiku-5.5");
        let other = Destination::at(provider, "openai/gpt-6-luna");
        for origins in [vec![], vec![None], vec![Some(own)], vec![None, Some(other)]] {
            req.origins = origins;
            let Cow::Borrowed(slice) = messages(&req, provider) else {
                panic!("copied a history with no foreign messages");
            };
            assert!(std::ptr::eq(slice, req.messages.as_slice()));
        }
    }

    #[test]
    fn tool_ids_accept_one_to_64_ascii_letters_digits_underscores_or_hyphens() {
        assert!(fits("-"));
        assert!(fits(&"aZ0_".repeat(16)));
        for id in ["", &"x".repeat(65), "a b", "tool:1", "é"] {
            assert!(!fits(id));
        }
        assert_eq!(derived(""), "call_cbf29ce484222325");
        assert_eq!(derived("é"), "call_0ac21707b7181e01");
    }
}
