//! Rebuilding a session's requests, and its history, from its log.

use std::collections::HashMap;
use std::path::PathBuf;

use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{
    AgentRole, BlobRef, ContentBlock, InstructionPlacement, LogEvent, Message, ModelRef,
    RequestMeta, Role,
};
use fusor_provider::prefix::parse_prefix;
use fusor_provider::pricing::{PriceTable, turn_cost};
use fusor_provider::{Destination, ModelRequest};
use fusor_store::{LogRecord, SessionId, SessionStore, StoreError};
use fusor_tools::StoredBlobs;
use rust_decimal::Decimal;

use crate::compact::instruction;

/// Whether the log contains a turn or failed attempt covered by the plan.
pub fn has_plan_records(log: &[LogRecord]) -> bool {
    log.iter().any(|r| {
        matches!(
            r.event,
            LogEvent::ModelTurn {
                billing: Some(_),
                ..
            } | LogEvent::ProviderError {
                billing: Some(_),
                ..
            }
        )
    })
}

/// The lead's metered attempts in log order, excluding plan records. A completed
/// turn has its own logged cost. A failure with usage is priced at the model it logged,
/// falling back to the lead's model in use at the time. Its cost is unknown if that
/// model has no price.
pub fn billed_costs(
    log: &[LogRecord],
    prices: &PriceTable,
) -> impl Iterator<Item = Option<Decimal>> {
    billed_attempts(log, prices).map(|(_, cost)| cost)
}

/// As [`billed_costs`], retaining the record so a caller can attribute usage
/// to a particular interval of the session.
pub fn billed_attempts<'a>(
    log: &'a [LogRecord],
    prices: &PriceTable,
) -> impl Iterator<Item = (&'a LogRecord, Option<Decimal>)> {
    let mut requested = None;
    log.iter().filter_map(move |r| {
        match &r.event {
            LogEvent::SessionStarted { meta } => requested = Some(&meta.model),
            LogEvent::SessionResumed { model, .. }
            | LogEvent::ModelSwitch {
                role: AgentRole::Lead,
                to: model,
                ..
            } => requested = Some(model),
            LogEvent::ModelTurn {
                cost_usd,
                billing: None,
                ..
            } => return Some((r, Some(*cost_usd))),
            LogEvent::ProviderError {
                model,
                usage: Some(usage),
                billing: None,
                ..
            } => {
                let price = model
                    .as_ref()
                    .or(requested)
                    .and_then(|m| prices.lookup_ref(m));
                return Some((r, price.map(|p| turn_cost(p, usage))));
            }
            _ => {}
        }
        None
    })
}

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
            origins: turn.origins,
            tools,
            // A plan request sends no limit, so there is no number to recover.
            max_tokens: turn.request.max_tokens.unwrap_or(0),
            effort: turn.request.effort,
            cache_intent: turn.request.cache_intent,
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
    pub(crate) origins: Vec<Option<Destination>>,
}

/// The history a log replays to, record by record, by [`rebuild_requests`]'s rules, and what
/// a resumed session needs besides: the results logged for the calls of the last turn, its
/// turns and spend, and the prompt size of its last ordinary turn.
#[derive(Default)]
pub(crate) struct Replay {
    pub(crate) history: Vec<Message>,
    pub(crate) origins: Vec<Option<Destination>>,
    lead: Option<ModelRef>,
    /// On-demand instruction bodies and their positions in the current history.
    pub(crate) placed: Vec<(usize, String)>,
    /// All files placed in those bodies, including before compaction.
    pub(crate) loaded_paths: Vec<PathBuf>,
    /// The messages a compaction started summarizing, until its turn, its failed attempt or
    /// the next message.
    compacting: Option<usize>,
    /// Each tool result logged since the last ordinary `ModelTurn`, by call id.
    pub(crate) results: HashMap<String, (String, bool)>,
    /// Ordinary model turns, the summaries' not counted.
    pub(crate) turns: u32,
    /// Known costs of all billed attempts, including summaries and failures.
    pub(crate) spend: Decimal,
    /// The prompt tokens of the last ordinary turn, reset by a compaction.
    pub(crate) prompt_tokens: u64,
    /// The message count of the last ordinary turn, reset by a compaction.
    pub(crate) last_ok: usize,
}

impl Replay {
    /// Rebuilds a session's state, including the allowlist shared with its tools.
    /// Only structured pointers in this session's log and journal grant access,
    /// even across compactions.
    pub(crate) fn resume(
        store: &SessionStore,
        id: &SessionId,
        prices: &PriceTable,
        stored: &StoredBlobs,
    ) -> Result<Self, StoreError> {
        let log = store.read_log(id)?;
        let mut replay = Self {
            spend: billed_costs(&log, prices).flatten().sum(),
            ..Self::default()
        };
        for record in log {
            replay.step(&record)?;
            if let LogEvent::ToolResult {
                pointer: Some(blob),
                pointer_source,
                content,
                ..
            } = &record.event
            {
                match pointer_source
                    .as_deref()
                    .or_else(|| legacy_source(content, blob))
                {
                    Some(source) => stored
                        .remember_labelled(blob, source)
                        .map_err(|e| StoreError::Corrupt(format!("seq {}: {e}", record.seq)))?,
                    None => stored.remember(blob),
                }
            }
        }
        // The lead can resume alone when delegation is off or its journal
        // unreadable. In the latter case no supervisor pointer grants access.
        for record in store.read_journal(id).unwrap_or_default() {
            let remember = |blob: &BlobRef, source: &str| {
                stored
                    .remember_labelled(blob, source)
                    .map_err(|e| StoreError::Corrupt(format!("journal seq {}: {e}", record.seq)))
            };
            match &record.entry {
                JournalEntry::BlobLabelled { blob, source } => match source {
                    Some(source) => remember(blob, source)?,
                    None => stored.remember(blob),
                },
                // Older supervisors recorded these pointers with the result.
                JournalEntry::TaskResult { result, .. } => {
                    if let Some(patch) = &result.review.patch {
                        remember(patch, "diff")?;
                    }
                    for blob in result.review.logs.values() {
                        remember(blob, "gate_log")?;
                    }
                }
                JournalEntry::FinalGates { logs, .. } => {
                    for blob in logs {
                        remember(blob, "gate_log")?;
                    }
                }
                _ => {}
            }
        }
        Ok(replay)
    }

    /// Takes in one record; for a `ModelTurn`, the request it rebuilds.
    pub(crate) fn step(&mut self, record: &LogRecord) -> Result<Option<Turn>, StoreError> {
        match &record.event {
            LogEvent::SessionStarted { meta } => self.lead = Some(meta.model.clone()),
            LogEvent::SessionResumed { model, .. }
            | LogEvent::ModelSwitch {
                role: AgentRole::Lead,
                to: model,
                ..
            } => self.lead = Some(model.clone()),
            LogEvent::HistoryMessage {
                message,
                instructions,
                ..
            } => {
                self.compacting = None;
                for placement in instructions
                    .clone()
                    .unwrap_or_else(|| legacy_instructions(message))
                {
                    let Some(ContentBlock::Text { text, .. }) =
                        message.content.get(placement.block)
                    else {
                        return Err(StoreError::Corrupt(format!(
                            "seq {}: instruction block {} is missing or not text",
                            record.seq, placement.block
                        )));
                    };
                    self.placed.push((self.history.len(), text.clone()));
                    self.loaded_paths.extend(placement.paths);
                }
                self.history.push(message.clone());
                self.origins.push(None);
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
                replace_history(
                    &mut self.history,
                    &mut self.origins,
                    &mut self.placed,
                    n,
                    message.clone(),
                );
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
                ..
            } => {
                let count = request.message_count as usize;
                let summary = self
                    .compacting
                    .take()
                    .filter(|n| count == n + 1 && *n <= self.history.len());
                let n = summary.unwrap_or(count);
                if n > self.history.len() {
                    return Err(StoreError::Corrupt(format!(
                        "seq {}: request has {count} messages, but the log holds {}",
                        record.seq,
                        self.history.len()
                    )));
                }
                let mut messages = self.history[..n].to_vec();
                let mut origins = self.origins[..n].to_vec();
                if summary.is_some() {
                    messages.push(instruction());
                    origins.push(None);
                } else {
                    // Older logs can change OpenRouter vendor without a switch record.
                    // The turn itself always names the model that produced the reply.
                    let origin = self
                        .lead
                        .as_ref()
                        .map(|lead| Destination::at(lead.provider, model));
                    self.history.push(message.clone());
                    self.origins.push(origin);
                    self.results.clear();
                    self.turns += 1;
                    self.prompt_tokens = usage.prompt_tokens();
                    self.last_ok = count;
                }
                return Ok(Some(Turn {
                    model: model.clone(),
                    request: request.clone(),
                    messages,
                    origins,
                }));
            }
            _ => {}
        }
        Ok(None)
    }

    /// Repair the whole trailing exchange. A paused reply can carry a call
    /// even when its continuation has none.
    pub(crate) fn unanswered(&self) -> Vec<String> {
        let start = self
            .history
            .iter()
            .rposition(|m| m.role != Role::Assistant)
            .map_or(0, |i| i + 1);
        self.history[start..]
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Before placements were logged, only a system message reliably identified an
/// instruction body. A person could paste the same text into any user message.
fn legacy_instructions(message: &Message) -> Vec<InstructionPlacement> {
    let mut placements = Vec::new();
    if message.role != Role::System {
        return placements;
    }
    for (block, content) in message.content.iter().enumerate() {
        if let ContentBlock::Text { text, .. } = content
            && text.starts_with("<instructions path=\"")
        {
            let paths = text
                .split("\n</instructions>\n\n")
                .filter_map(|file| {
                    let (path, _) = file
                        .strip_prefix("<instructions path=\"")?
                        .split_once("\">\n")?;
                    Some(PathBuf::from(path))
                })
                .collect();
            placements.push(InstructionPlacement { block, paths });
        }
    }
    placements
}

/// Before `pointer_source`, a labelled pointer came with either the session's
/// oversize notice or a takeover Bash page (possibly withheld).
fn legacy_source<'a>(content: &'a str, blob: &BlobRef) -> Option<&'a str> {
    // A plain result can itself quote either form. Its cap marker names this blob.
    if content
        .lines()
        .any(|line| line.starts_with("[output truncated:") && line.contains(&format!(" at {blob}")))
    {
        return None;
    }
    if let Some(notice) = content.strip_prefix("[fusor: the ") {
        return notice
            .split_once(" result holds ")
            .or_else(|| notice.split_once(" content could not be wrapped "))
            .map(|(source, _)| source);
    }
    let tag = content
        .strip_prefix("<untrusted-data id=\"")?
        .split_once('>')?
        .0;
    let (_, source) = tag.split_once("\" source=\"")?;
    Some(source.split_once('"')?.0)
}

/// In both live history and replay, summarized instructions now sit in the summary
/// message. The rest move up with their messages in the kept tail.
pub(crate) fn replace_history(
    history: &mut Vec<Message>,
    origins: &mut Vec<Option<Destination>>,
    placed: &mut [(usize, String)],
    n: usize,
    message: Message,
) {
    history.splice(..n, [message]);
    origins.splice(..n, [None]);
    for (at, _) in placed {
        *at = if *at < n { 0 } else { *at - n + 1 };
    }
}
