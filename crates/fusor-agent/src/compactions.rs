//! Read compaction links once, with the count heuristic confined to old starts.

use std::time::{Duration, Instant};

use fusor_protocol::{
    Access, CompactionDisposition, CompactionLink, CompactionReason, LogEvent, Message, ModelRef,
};
use fusor_store::{LogRecord, StoreError};

/// A foreground wait may span several joins, with input pauses in between.
#[derive(Default)]
pub struct CompactionWait {
    first: Option<CompactionReason>,
    elapsed: Duration,
}

impl CompactionWait {
    /// Add only the blocked interval, including one interrupted by the user.
    pub fn add(&mut self, reason: CompactionReason, start: Instant, end: Instant) {
        self.first.get_or_insert(reason);
        self.elapsed = self
            .elapsed
            .saturating_add(end.saturating_duration_since(start));
    }

    /// Round once at the end. A sub-millisecond join still has a reason.
    pub fn fields(&self) -> (Option<CompactionReason>, Option<u64>) {
        (
            self.first,
            self.first
                .map(|_| u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX)),
        )
    }
}

/// Classification of one log record for replay, statistics and chat.
#[derive(Default)]
pub struct CompactionInfo<'a> {
    /// The cut on a summary success or error, including a legacy one.
    pub summary: Option<u32>,
    /// The captured destination of a linked outcome, even after a switch.
    pub model: Option<&'a ModelRef>,
    /// Set for the start, outcome and ending of a background job.
    pub background: bool,
}

#[derive(PartialEq)]
enum Outcome {
    Pending,
    Success,
    Error,
}

impl Outcome {
    fn permits(&self, disposition: CompactionDisposition) -> bool {
        match disposition {
            CompactionDisposition::Failed => *self == Self::Error,
            CompactionDisposition::Rejected => *self == Self::Success,
            CompactionDisposition::Cancelled => *self == Self::Pending,
            CompactionDisposition::Discarded => *self != Self::Pending,
        }
    }
}

struct Open<'a> {
    link: CompactionLink,
    model: &'a ModelRef,
    access: Access,
    background: bool,
    outcome: Outcome,
}

/// Classify one session in log order. Borrow messages for the same tool-pair
/// and cut checks the live session makes, without copying the snapshot.
pub fn classify_compactions(
    records: &[LogRecord],
) -> impl Iterator<Item = Result<(&LogRecord, CompactionInfo<'_>), StoreError>> {
    let mut reader = Compactions::default();
    records
        .iter()
        .map(move |record| reader.step(record).map(|info| (record, info)))
}

#[derive(Default)]
struct Compactions<'a> {
    history: Vec<&'a Message>,
    legacy: Option<u32>,
    open: Option<Open<'a>>,
}

impl<'a> Compactions<'a> {
    fn step(&mut self, record: &'a LogRecord) -> Result<CompactionInfo<'a>, StoreError> {
        let corrupt = |why: &str| StoreError::Corrupt(format!("seq {}: {why}", record.seq));
        let mut info = CompactionInfo::default();
        match &record.event {
            LogEvent::SessionStarted { .. } | LogEvent::SessionResumed { .. } => {
                self.open = None;
                self.legacy = None;
            }
            LogEvent::CompactionStarted {
                messages,
                model,
                access,
                background,
                ..
            } => {
                if self.open.is_some() {
                    return Err(corrupt("compaction already open"));
                }
                match (model, access, background) {
                    (None, None, None) if record.schema < 4 => self.legacy = Some(*messages),
                    (Some(model), Some(access), Some(background)) => {
                        if record.schema != 4 {
                            return Err(corrupt("compaction start requires schema 4"));
                        }
                        if !crate::session::safe_cut(&self.history, *messages as usize) {
                            return Err(corrupt("impossible compaction cut"));
                        }
                        self.legacy = None;
                        info.background = *background;
                        self.open = Some(Open {
                            link: CompactionLink {
                                id: record.seq,
                                messages: *messages,
                            },
                            model,
                            access: *access,
                            background: *background,
                            outcome: Outcome::Pending,
                        });
                    }
                    _ => return Err(corrupt("incomplete compaction start")),
                }
            }
            LogEvent::HistoryMessage { message, .. } => {
                self.legacy = None;
                self.history.push(message);
            }
            LogEvent::ModelTurn {
                compaction: Some(link),
                billing,
                ..
            }
            | LogEvent::ProviderError {
                compaction: Some(link),
                billing,
                ..
            } => {
                let job = self
                    .open
                    .as_mut()
                    .filter(|j| j.link == *link && j.outcome == Outcome::Pending)
                    .ok_or_else(|| corrupt("unmatched or duplicate compaction outcome"))?;
                if record.schema != 4 {
                    return Err(corrupt("compaction outcome requires schema 4"));
                }
                if (job.access == Access::Plan) != billing.is_some() {
                    return Err(corrupt("summary billing disagrees with access"));
                }
                job.outcome = match &record.event {
                    LogEvent::ModelTurn { request, model, .. } if model == &job.model.model => {
                        if link.messages.checked_add(1) != Some(request.message_count) {
                            return Err(corrupt("summary message count disagrees with cut"));
                        }
                        Outcome::Success
                    }
                    LogEvent::ProviderError {
                        model: Some(model), ..
                    } if model == job.model => Outcome::Error,
                    _ => return Err(corrupt("summary model differs from start")),
                };
                info.summary = Some(link.messages);
                info.model = Some(job.model);
                info.background = job.background;
            }
            LogEvent::ModelTurn {
                request, message, ..
            } => {
                info.summary = self
                    .legacy
                    .take()
                    .filter(|n| n.checked_add(1) == Some(request.message_count));
                if info.summary.is_none() {
                    self.history.push(message);
                }
            }
            LogEvent::ProviderError { .. } => info.summary = self.legacy.take(),
            LogEvent::HistoryReplaced {
                id: None,
                messages,
                message,
                join_reason: None,
                waited_ms: None,
                ..
            } if record.schema < 4 && self.open.is_none() => {
                // Some legacy statistics logs omit earlier history. Replay
                // still checks that the replaced range exists.
                let n = self.history.len().min(*messages as usize);
                self.history.splice(..n, [message]);
            }
            LogEvent::HistoryReplaced {
                id: Some(id),
                join_reason,
                waited_ms,
                ..
            }
            | LogEvent::CompactionClosed {
                id,
                join_reason,
                waited_ms,
                ..
            } => {
                let job = self
                    .open
                    .take()
                    .filter(|j| j.link.id == *id)
                    .ok_or_else(|| corrupt("unmatched compaction ending"))?;
                if record.schema != 4 {
                    return Err(corrupt("compaction ending requires schema 4"));
                }
                if join_reason.is_some() != waited_ms.is_some() {
                    return Err(corrupt("join_reason and waited_ms must appear together"));
                }
                if !job.background && join_reason.is_some() {
                    return Err(corrupt("serial compaction cannot have a wait"));
                }
                info.background = job.background;
                match &record.event {
                    LogEvent::HistoryReplaced {
                        messages, message, ..
                    } => {
                        if *messages != job.link.messages {
                            return Err(corrupt("replacement cut differs from snapshot"));
                        }
                        if job.outcome != Outcome::Success {
                            return Err(corrupt("replacement without a successful summary"));
                        }
                        if !crate::session::safe_cut(&self.history, *messages as usize) {
                            return Err(corrupt("unsafe replacement cut"));
                        }
                        self.history.splice(..*messages as usize, [message]);
                    }
                    LogEvent::CompactionClosed { disposition, .. }
                        if job.outcome.permits(*disposition) => {}
                    _ => return Err(corrupt("compaction disposition disagrees with outcome")),
                }
            }
            LogEvent::HistoryReplaced { .. } => return Err(corrupt("missing compaction id")),
            _ => {}
        }
        Ok(info)
    }
}
