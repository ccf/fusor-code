//! Rebuilding a session's requests, and its history, from its log.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use fusor_protocol::critic::Request;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{
    Access, AgentRole, BlobRef, ContentBlock, InstructionPlacement, LogEvent, Message, ModelRef,
    RequestMeta, Role,
};
use fusor_provider::prefix::parse_prefix;
use fusor_provider::pricing::{PriceTable, turn_cost};
use fusor_provider::{Destination, ModelRequest, SystemBlock};
use fusor_store::{LogRecord, SessionId, SessionStore, StoreError};
use fusor_tools::StoredBlobs;
use rust_decimal::Decimal;

use crate::compact::instruction;
use crate::skill_history::SkillHistory;
use crate::skill_index::{LAUNCH_TAG, insert_listing};
use crate::{CompactionInfo, classify_compactions};

/// Whether the plan covers a recorded turn or attempt, including a critic
/// request that never got a receipt.
pub fn has_plan_records(log: &[LogRecord]) -> bool {
    log.iter().any(|r| match &r.event {
        LogEvent::CriticRequested { request } => request.access == Access::Plan,
        LogEvent::ModelTurn { billing, .. }
        | LogEvent::CriticFinished { billing, .. }
        | LogEvent::ProviderError { billing, .. } => billing.is_some(),
        _ => false,
    })
}

/// Claims with no receipt, by request sequence. Only the current run may
/// still have a reply in flight. A resume or end closes the preceding run
/// even when the same process already holds the lock for another run.
pub fn unfinished_critic_requests(
    log: &[LogRecord],
    live: bool,
) -> impl Iterator<Item = (u64, &Request)> {
    let mut pending = BTreeMap::new();
    let mut boundary = None;
    for r in log {
        match &r.event {
            LogEvent::CriticRequested { request } => {
                pending.insert(r.seq, request.as_ref());
            }
            LogEvent::CriticFinished { request, .. } => {
                pending.remove(request);
            }
            LogEvent::SessionEnded { .. } | LogEvent::SessionResumed { .. } => {
                boundary = Some(r.seq);
            }
            _ => {}
        }
    }
    pending
        .into_iter()
        .filter(move |(seq, _)| !live || boundary.is_some_and(|end| *seq < end))
}

/// The first receipt for each critic attempt, whether metered or covered by a plan.
pub fn critic_receipts(log: &[LogRecord]) -> impl Iterator<Item = &LogRecord> {
    let mut counted = std::collections::HashSet::new();
    log.iter().filter(move |r| {
        matches!(r.event, LogEvent::CriticFinished { request, .. } if counted.insert(request))
    })
}

/// A critic attempt is charged by its request sequence, independently of
/// a lead or sidekick using the same model. This is the known part only:
/// check [`unfinished_critic_requests`] and receipts before reporting a total.
pub fn critic_costs(log: &[LogRecord]) -> impl Iterator<Item = Decimal> + '_ {
    critic_receipts(log).filter_map(|r| match r.event {
        LogEvent::CriticFinished {
            cost_usd,
            billing: None,
            ..
        } => cost_usd,
        _ => None,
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
/// A summary uses the linked prefix, its origins and the compaction instruction.
/// Neither the instruction nor the summary joins history. Only a replacement
/// commits the splice, even if ordinary answers arrived during preparation.
pub fn rebuild_requests(
    store: &SessionStore,
    id: &SessionId,
) -> Result<Vec<ModelRequest>, StoreError> {
    let mut replay = Replay::default();
    let mut requests = Vec::new();
    for row in classify_compactions(&store.read_log(id)?) {
        let (record, info) = row?;
        let Some(turn) = replay.step(store, id, record, info)? else {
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
    pub(crate) reviews: crate::critic::Book,
    pub(crate) active: Option<crate::changes::Recovery>,
    pub(crate) skill_catalog: Option<BlobRef>,
    pub(crate) history: Vec<Message>,
    pub(crate) origins: Vec<Option<Destination>>,
    pub(crate) lead: Option<ModelRef>,
    /// On-demand instruction bodies and their positions in the current history.
    pub(crate) placed: Vec<(usize, String)>,
    /// All files placed in those bodies, including before compaction.
    pub(crate) loaded_paths: Vec<PathBuf>,
    pub(crate) skill_history: SkillHistory,
    /// Successful activations awaiting their batch's single instruction message.
    pub(crate) pending_activations: Vec<BlobRef>,
    launch_listing: Option<SystemBlock>,
    /// Whether the lead's tools described a brief's `skills`. `None` if it had no `Delegate`.
    pub(crate) skills_in_briefs: Option<bool>,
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
    /// A restart forgets the job, but does not grant another paid attempt.
    pub(crate) attempted: bool,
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
            // Review spend belongs to the shared book, including attempts
            // made by resumed drivers before this history was rebuilt.
            spend: billed_costs(&log, prices).flatten().sum(),
            reviews: crate::critic::Book::rebuild(&log),
            ..Self::default()
        };
        let mut after_answer = 0;
        for (i, row) in classify_compactions(&log).enumerate() {
            let (record, info) = row?;
            let answer = info.summary.is_none()
                && matches!(
                    record.event,
                    LogEvent::ReplyReleased {
                        progress: false,
                        ..
                    } | LogEvent::ModelTurn {
                        draft: None,
                        stop: fusor_protocol::StopReason::EndTurn,
                        ..
                    }
                );
            replay.step(store, id, record, info)?;
            // An answer is durable before the session ends. A summary also
            // ends with EndTurn, and a paused exchange may still owe results.
            if answer
                && !replay
                    .history
                    .iter()
                    .rev()
                    .take_while(|m| m.role == Role::Assistant)
                    .any(crate::session::has_tool_use)
            {
                after_answer = i + 1;
            }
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
        replay.active = crate::changes::Recovery::from_log(&log[after_answer..]);
        replay
            .reviews
            .restore_calls(store, id, &log, replay.active.as_mut());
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
        // Reuse the first successful request's exact listing, including its
        // omissions. Compaction requests use the same prefix as ordinary turns.
        // Older sessions can resume from the log alone, even without a prefix blob.
        let had_skills = replay.skill_catalog.is_some() || !replay.skill_history.is_empty();
        if had_skills
            && let Some(prefix) = log.iter().find_map(|record| match &record.event {
                LogEvent::ModelTurn { request, .. } if request.message_count > 0 => {
                    Some(&request.prefix)
                }
                _ => None,
            })
        {
            let bytes = store.get_blob(id, prefix, None)?;
            let (system, _) = parse_prefix(&bytes)
                .map_err(|e| StoreError::Corrupt(format!("prefix {prefix}: {e}")))?;
            replay.launch_listing = system.into_iter().find(is_listing);
        }
        // Delegation can come and go between launches, so the last request that had it says.
        let mut seen = HashSet::new();
        for record in log.iter().rev().filter(|_| had_skills) {
            let LogEvent::ModelTurn { request, .. } = &record.event else {
                continue;
            };
            if request.message_count == 0 || !seen.insert(&request.prefix) {
                continue;
            }
            let bytes = store.get_blob(id, &request.prefix, None)?;
            let (_, tools) = parse_prefix(&bytes)
                .map_err(|e| StoreError::Corrupt(format!("prefix {}: {e}", request.prefix)))?;
            if let Some(tool) = tools.iter().find(|t| t.name == "Delegate") {
                let field = "/properties/brief/properties/skills";
                replay.skills_in_briefs = Some(tool.input_schema.pointer(field).is_some());
                break;
            }
        }
        Ok(replay)
    }

    /// Only the skill listing is frozen. Other prompt blocks still reflect the
    /// current trust checks, instruction files, attribution and delegation mode.
    pub(crate) fn restore_skill_prefix(&self, system: &mut Vec<SystemBlock>) {
        if self.turns == 0 && self.launch_listing.is_none() {
            return;
        }
        if let Some(i) = system.iter().position(is_listing) {
            system.remove(i);
            if let Some(previous) = system[..i].last_mut() {
                previous.cache = true;
            }
        }
        if let Some(listing) = &self.launch_listing {
            insert_listing(system, listing.clone());
        }
    }

    /// Takes in one record; for a `ModelTurn`, the request it rebuilds.
    fn step(
        &mut self,
        store: &SessionStore,
        id: &SessionId,
        record: &LogRecord,
        info: CompactionInfo<'_>,
    ) -> Result<Option<Turn>, StoreError> {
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
                skill_catalog,
                ..
            } => {
                if let Some(snapshot) = skill_catalog {
                    self.skill_catalog = Some(snapshot.clone());
                }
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
                    if let Some(skill) = placement.skill {
                        if matches!(skill, fusor_protocol::SkillPlacement::Invocation { .. }) {
                            self.pending_activations.clear();
                        }
                        self.skill_history
                            .record(self.history.len(), skill, text.clone());
                    } else {
                        self.placed.push((self.history.len(), text.clone()));
                        self.loaded_paths.extend(placement.paths);
                    }
                }
                self.history.push(message.clone());
                self.origins.push(None);
            }
            LogEvent::CompactionStarted { .. } if info.background => self.attempted = true,
            LogEvent::HistoryReplaced {
                messages, message, ..
            } => {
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
                self.skill_history.replace(n);
                self.prompt_tokens = 0;
                self.last_ok = 0;
                self.attempted = false;
            }
            LogEvent::ToolResult {
                id,
                content,
                is_error,
                skill_activation,
                ..
            } => {
                if !is_error && let Some(activation) = skill_activation {
                    if let Some(snapshot) = &activation.catalog {
                        self.skill_catalog = Some(snapshot.clone());
                    }
                    self.pending_activations.push(activation.expansion.clone());
                }
                self.results
                    .insert(id.clone(), (content.clone(), *is_error));
            }
            LogEvent::ModelTurn {
                draft,
                model,
                request,
                message,
                usage,
                ..
            } => {
                let count = request.message_count as usize;
                let summary = info.summary.map(|n| n as usize);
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
                    let message = match draft {
                        Some(blob) => {
                            let bytes = store.get_blob(id, blob, None)?;
                            let draft: Message = serde_json::from_slice(&bytes)
                                .map_err(|_| StoreError::Corrupt("invalid private draft".into()))?;
                            if draft.role != Role::Assistant || !message.content.is_empty() {
                                return Err(StoreError::Corrupt("invalid draft turn".into()));
                            }
                            draft
                        }
                        None => message.clone(),
                    };
                    self.history.push(message);
                    self.origins.push(origin);
                    self.results.clear();
                    self.pending_activations.clear();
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
    pub(crate) fn unanswered(&mut self) -> Vec<String> {
        let start = self
            .history
            .iter()
            .rposition(|m| m.role != Role::Assistant)
            .map_or(0, |i| i + 1);
        self.history[start..]
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                ContentBlock::ToolUse {
                    id, name, input, ..
                } => {
                    // An older log can have a successful invocation but no
                    // saved expansion. Repair it as interrupted, preserving
                    // refusals and the results of search, support and recall.
                    if name == "Skill"
                        && input.get("name").is_some()
                        && input.get("file").is_none()
                        && self.pending_activations.is_empty()
                        && matches!(self.results.get(id), Some((_, false)))
                    {
                        self.results.remove(id);
                    }
                    Some(id.clone())
                }
                _ => None,
            })
            .collect()
    }
}

fn is_listing(block: &SystemBlock) -> bool {
    block.cache && block.text.starts_with(LAUNCH_TAG)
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
            placements.push(InstructionPlacement {
                block,
                paths,
                skill: None,
            });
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
