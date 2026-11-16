//! Rebuilding a session's requests from its log.

use fusor_protocol::LogEvent;
use fusor_provider::ModelRequest;
use fusor_provider::prefix::parse_prefix;
use fusor_store::{SessionId, SessionStore, StoreError};

/// Every successful request of the session, rebuilt from its log and blobs, in order.
///
/// History is replayed from `HistoryMessage` and `ModelTurn.message` events in log order.
/// Each `ModelTurn` gives its request's first `message_count` messages, its settings, its
/// `model`, and its `system` and `tools` from the prefix blob; `session_key` is the session
/// id, as the session sets it. Failed attempts log no `ModelTurn`, so they are not rebuilt.
pub fn rebuild_requests(
    store: &SessionStore,
    id: &SessionId,
) -> Result<Vec<ModelRequest>, StoreError> {
    let mut history = Vec::new();
    let mut requests = Vec::new();
    for record in store.read_log(id)? {
        match record.event {
            LogEvent::HistoryMessage { message } => history.push(message),
            LogEvent::ModelTurn {
                model,
                request,
                message,
                ..
            } => {
                let count = request.message_count as usize;
                if count > history.len() {
                    return Err(StoreError::Corrupt(format!(
                        "seq {}: request has {count} messages, but the log holds {}",
                        record.seq,
                        history.len()
                    )));
                }
                let bytes = store.get_blob(id, &request.prefix, None)?;
                let (system, tools) = parse_prefix(&bytes)
                    .map_err(|e| StoreError::Corrupt(format!("prefix {}: {e}", request.prefix)))?;
                requests.push(ModelRequest {
                    model,
                    system,
                    messages: history[..count].to_vec(),
                    tools,
                    max_tokens: request.max_tokens,
                    effort: request.effort,
                    cache_ttl: request.cache_ttl,
                    session_key: Some(id.to_string()),
                });
                history.push(message);
            }
            _ => {}
        }
    }
    Ok(requests)
}
