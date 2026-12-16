//! Only the request builder sees this view. The history keeps each destination's
//! original blocks, including reasoning it can use again on a switch back.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

use fusor_protocol::{ContentBlock, Message, ProviderId};

use crate::{Destination, ModelRequest};

pub(crate) fn messages(req: &ModelRequest, provider: ProviderId) -> Cow<'_, [Message]> {
    attributed(req, provider).0
}

/// The view, and for each message in it whether another destination produced it. The
/// flags are empty when the history is passed through.
pub(crate) fn attributed(
    req: &ModelRequest,
    provider: ProviderId,
) -> (Cow<'_, [Message]>, Vec<bool>) {
    let own = Destination::at(provider, &req.model);
    let is_foreign = |origin: &Option<Destination>| origin.as_ref().is_some_and(|d| d != &own);
    if !req.origins.iter().take(req.messages.len()).any(is_foreign) {
        return (Cow::Borrowed(&req.messages), Vec::new());
    }

    let mut view = Vec::with_capacity(req.messages.len());
    let mut flags = Vec::with_capacity(req.messages.len());
    let mut ids = Replacements::new(&req.messages);
    for (i, original) in req.messages.iter().enumerate() {
        let foreign = req.origins.get(i).is_some_and(is_foreign);
        let mut message = original.clone();
        if !foreign && ids.open.is_empty() {
            view.push(message);
            flags.push(false);
            continue;
        }
        message.content.retain_mut(|block| {
            match block {
                // Results usually have no origin. Only a call whose id changed
                // changes its answer, even when the answer also carries a prompt.
                ContentBlock::ToolResult {
                    tool_use_id, extra, ..
                } => {
                    if foreign {
                        extra.clear();
                    }
                    if let Some(id) = ids.answer(tool_use_id) {
                        *tool_use_id = id;
                    }
                }
                // An own call can reuse an earlier destination's id. Its results
                // must go back unchanged.
                ContentBlock::ToolUse { id, .. } if !foreign => {
                    ids.open.remove(id);
                }
                _ if !foreign => {}
                ContentBlock::Text { text, extra } => {
                    extra.clear();
                    return !text.trim().is_empty();
                }
                ContentBlock::ToolUse { id, extra, .. } => {
                    extra.clear();
                    if !fits(id) {
                        *id = ids.replace(id);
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
            flags.push(foreign);
        }
    }
    (Cow::Owned(view), flags)
}

/// The ids given in place of the ones a provider would refuse. They depend only on the
/// history, in order, so a resend and a resumed session send the same ones.
struct Replacements<'a> {
    /// Every call and result id in the history. No replacement may equal one.
    taken: HashSet<&'a str>,
    given: HashSet<String>,
    /// For each refused id, the occurrence number its next call starts from.
    next: HashMap<String, u64>,
    /// For each refused id, the replacements of its calls not yet answered, oldest first.
    open: HashMap<String, VecDeque<String>>,
}

impl<'a> Replacements<'a> {
    fn new(history: &'a [Message]) -> Self {
        let taken = history
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                _ => None,
            })
            .collect();
        Self {
            taken,
            given: HashSet::new(),
            next: HashMap::new(),
            open: HashMap::new(),
        }
    }

    /// The replacement for one more call with the refused `id`.
    fn replace(&mut self, id: &str) -> String {
        let next = self.next.entry(id.to_owned()).or_default();
        let new = loop {
            let candidate = derived(id, *next);
            *next += 1;
            if !self.taken.contains(candidate.as_str()) && self.given.insert(candidate.clone()) {
                break candidate;
            }
        };
        self.open
            .entry(id.to_owned())
            .or_default()
            .push_back(new.clone());
        new
    }

    /// The replacement of the first unanswered call with the refused `id`, if any.
    fn answer(&mut self, id: &str) -> Option<String> {
        let waiting = self.open.get_mut(id)?;
        let new = waiting.pop_front();
        if waiting.is_empty() {
            self.open.remove(id);
        }
        new
    }
}

fn fits(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The replacement for the call numbered `occurrence`, from 0, among those with this id.
fn derived(id: &str, occurrence: u64) -> String {
    // FNV-1a over the original bytes, stable across resends and replay. A later
    // occurrence adds a byte no id holds, then its number.
    let mut hash = 0xcbf29ce484222325_u64;
    let mut add = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    };
    id.bytes().for_each(&mut add);
    if occurrence > 0 {
        add(0xff);
        occurrence.to_le_bytes().into_iter().for_each(&mut add);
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
        assert_eq!(derived("", 0), "call_cbf29ce484222325");
        assert_eq!(derived("é", 0), "call_0ac21707b7181e01");
        assert_ne!(derived("", 1), derived("", 0));
        assert_ne!(derived("", 1), derived("", 2));
    }
}
