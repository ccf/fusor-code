//! Rebuilding a session's requests from its log.

use fusor_protocol::LogEvent;
use fusor_provider::ModelRequest;
use fusor_provider::prefix::parse_prefix;
use fusor_store::{SessionId, SessionStore, StoreError};

use crate::compact::instruction;

/// Every successful request of the session, rebuilt from its log and blobs, in order.
///
/// History is replayed from `HistoryMessage` and `ModelTurn.message` events in log order.
/// Each `ModelTurn` gives its request's first `message_count` messages, its settings, its
/// `model`, and its `system` and `tools` from the prefix blob; `session_key` is the session
/// id, as the session sets it. Failed attempts log no `ModelTurn`, so they are not rebuilt.
///
/// After `CompactionStarted { messages }`, the next `ModelTurn` whose request held
/// `messages + 1` messages is the summary's: it is rebuilt from the first `messages` history
/// messages and the compaction instruction, and neither joins the history. Only
/// `HistoryReplaced` changes the history, so a rejected summary leaves replay where the
/// live session is.
pub fn rebuild_requests(
    store: &SessionStore,
    id: &SessionId,
) -> Result<Vec<ModelRequest>, StoreError> {
    let mut history = Vec::new();
    let mut requests = Vec::new();
    // The messages a compaction started summarizing, until its turn, its failed attempt or
    // the next message.
    let mut compacting: Option<usize> = None;
    for record in store.read_log(id)? {
        match record.event {
            LogEvent::HistoryMessage { message } => {
                compacting = None;
                history.push(message);
            }
            LogEvent::CompactionStarted { messages, .. } => {
                compacting = Some(messages as usize);
            }
            // The summary makes one attempt: its failure ends the compaction.
            LogEvent::ProviderError { .. } => compacting = None,
            LogEvent::HistoryReplaced { messages, message } => {
                let n = messages as usize;
                if n > history.len() {
                    return Err(StoreError::Corrupt(format!(
                        "seq {}: {n} messages replaced, but the log holds {}",
                        record.seq,
                        history.len()
                    )));
                }
                history.splice(..n, [message]);
            }
            LogEvent::ModelTurn {
                model,
                request,
                message,
                ..
            } => {
                let count = request.message_count as usize;
                let summary = compacting
                    .take()
                    .filter(|n| count == n + 1 && *n <= history.len());
                let messages = match summary {
                    Some(n) => {
                        let mut m = history[..n].to_vec();
                        m.push(instruction());
                        m
                    }
                    _ if count <= history.len() => history[..count].to_vec(),
                    _ => {
                        return Err(StoreError::Corrupt(format!(
                            "seq {}: request has {count} messages, but the log holds {}",
                            record.seq,
                            history.len()
                        )));
                    }
                };
                let bytes = store.get_blob(id, &request.prefix, None)?;
                let (system, tools) = parse_prefix(&bytes)
                    .map_err(|e| StoreError::Corrupt(format!("prefix {}: {e}", request.prefix)))?;
                requests.push(ModelRequest {
                    model,
                    system,
                    messages,
                    tools,
                    max_tokens: request.max_tokens,
                    effort: request.effort,
                    cache_ttl: request.cache_ttl,
                    session_key: Some(id.to_string()),
                });
                if summary.is_none() {
                    history.push(message);
                }
            }
            _ => {}
        }
    }
    Ok(requests)
}
