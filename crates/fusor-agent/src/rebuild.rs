//! Rebuilding a session's requests, and its history, from its log.

use std::collections::HashMap;

use fusor_protocol::{ContentBlock, LogEvent, Message, RequestMeta, Role};
use fusor_provider::ModelRequest;
use fusor_provider::prefix::parse_prefix;
use fusor_store::{LogRecord, SessionId, SessionStore, StoreError};
use rust_decimal::Decimal;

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
    let mut replay = Replay::default();
    let mut requests = Vec::new();
    for record in store.read_log(id)? {
        let Some(turn) = replay.step(&record)? else {
            continue;
        };
        let bytes = store.get_blob(id, &turn.request.prefix, None)?;
        let (system, tools) = parse_prefix(&bytes)
            .map_err(|e| StoreError::Corrupt(format!("prefix {}: {e}", turn.request.prefix)))?;
        requests.push(ModelRequest {
            model: turn.model,
            system,
            messages: turn.messages,
            tools,
            max_tokens: turn.request.max_tokens,
            effort: turn.request.effort,
            cache_ttl: turn.request.cache_ttl,
            session_key: Some(id.to_string()),
        });
    }
    Ok(requests)
}

/// One request a `ModelTurn` record rebuilds, but for its prefix blob.
pub(crate) struct Turn {
    pub(crate) model: String,
    pub(crate) request: RequestMeta,
    pub(crate) messages: Vec<Message>,
}

/// The history a log replays to, record by record, by [`rebuild_requests`]'s rules, and what
/// a resumed session needs besides: the results logged for the calls of the last turn, its
/// turns and spend, and the prompt size of its last ordinary turn.
#[derive(Default)]
pub(crate) struct Replay {
    pub(crate) history: Vec<Message>,
    /// The messages a compaction started summarizing, until its turn, its failed attempt or
    /// the next message.
    compacting: Option<usize>,
    /// Each tool result logged since the last ordinary `ModelTurn`, by call id.
    pub(crate) results: HashMap<String, (String, bool)>,
    /// Ordinary model turns, the summaries' not counted.
    pub(crate) turns: u32,
    /// Every turn's logged cost, the summaries' included.
    pub(crate) spend: Decimal,
    /// The prompt tokens of the last ordinary turn, reset by a compaction.
    pub(crate) prompt_tokens: u64,
    /// The message count of the last ordinary turn, reset by a compaction.
    pub(crate) last_ok: usize,
}

impl Replay {
    /// Takes in one record; for a `ModelTurn`, the request it rebuilds.
    pub(crate) fn step(&mut self, record: &LogRecord) -> Result<Option<Turn>, StoreError> {
        match &record.event {
            LogEvent::HistoryMessage { message } => {
                self.compacting = None;
                self.history.push(message.clone());
            }
            LogEvent::CompactionStarted { messages, .. } => {
                self.compacting = Some(*messages as usize);
            }
            // The summary makes one attempt: its failure ends the compaction.
            LogEvent::ProviderError { .. } => self.compacting = None,
            LogEvent::HistoryReplaced { messages, message } => {
                let n = *messages as usize;
                if n > self.history.len() {
                    return Err(StoreError::Corrupt(format!(
                        "seq {}: {n} messages replaced, but the log holds {}",
                        record.seq,
                        self.history.len()
                    )));
                }
                self.history.splice(..n, [message.clone()]);
                self.prompt_tokens = 0;
                self.last_ok = 0;
            }
            LogEvent::ToolResult {
                id,
                content,
                is_error,
                ..
            } => {
                self.results
                    .insert(id.clone(), (content.clone(), *is_error));
            }
            LogEvent::ModelTurn {
                model,
                request,
                message,
                usage,
                cost_usd,
                ..
            } => {
                let count = request.message_count as usize;
                let summary = self
                    .compacting
                    .take()
                    .filter(|n| count == n + 1 && *n <= self.history.len());
                let messages = match summary {
                    Some(n) => {
                        let mut m = self.history[..n].to_vec();
                        m.push(instruction());
                        m
                    }
                    _ if count <= self.history.len() => self.history[..count].to_vec(),
                    _ => {
                        return Err(StoreError::Corrupt(format!(
                            "seq {}: request has {count} messages, but the log holds {}",
                            record.seq,
                            self.history.len()
                        )));
                    }
                };
                self.spend += *cost_usd;
                if summary.is_none() {
                    self.history.push(message.clone());
                    self.results.clear();
                    self.turns += 1;
                    self.prompt_tokens = usage.prompt_tokens();
                    self.last_ok = count;
                }
                return Ok(Some(Turn {
                    model: model.clone(),
                    request: request.clone(),
                    messages,
                }));
            }
            _ => {}
        }
        Ok(None)
    }

    /// The tool calls of the history's last message, when it is an assistant turn that no
    /// message answers yet: a session that stopped mid-tool.
    pub(crate) fn unanswered(&self) -> Vec<String> {
        match self.history.last() {
            Some(m) if m.role == Role::Assistant => m
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}
