//! Review state belongs to the lead log, independent of the current model,
//! task attempt and (possibly compacted) conversation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use fusor_protocol::critic::{Finding, Limits, Outcome, Request, RoundKey, Work};
use fusor_protocol::task::GitSha;
use fusor_protocol::{Access, AgentRole, Billing, BlobRef, Effort, LogEvent, Usage};
use fusor_provider::Destination;
use fusor_store::{LiveLock, LogRecord, SessionStore, StoreError};
use fusor_tools::envelope::Nonces;
use rust_decimal::Decimal;

use super::{Prepared, Report};

#[derive(Default)]
pub(crate) struct Book {
    work: HashMap<Work, Review>,
    // Independent of stage: a previous resume may have closed the round
    // without ever getting to write the missing receipt.
    pending: BTreeMap<u64, Access>,
}

struct Review {
    allowance: u8,
    last: Option<(u64, Box<Request>)>,
    stage: Stage,
}

enum Stage {
    Ready,
    InFlight,
    Retry,
    Advice(Vec<Finding>),
    Delivered(usize),
    Fixed,
    Closed,
}

impl Book {
    pub(crate) fn rebuild(log: &[LogRecord]) -> Self {
        let mut book = Self::default();
        for record in log {
            book.apply(record.seq, &record.event);
        }
        book
    }

    fn lookup(&mut self, id: u64) -> Option<&mut Review> {
        self.work
            .values_mut()
            .find(|r| r.last.as_ref().is_some_and(|(i, _)| *i == id))
    }

    fn deliver(&mut self, id: u64) {
        if let Some(r) = self.lookup(id)
            && let Stage::Advice(items) = &r.stage
        {
            r.stage = Stage::Delivered(items.len());
        }
    }

    // Both live changes and recovery fold committed records in sequence order.
    fn apply(&mut self, seq: u64, event: &LogEvent) {
        match event {
            LogEvent::CriticStarted { work, rounds, .. } => {
                self.work.entry(*work).or_insert(Review {
                    allowance: *rounds,
                    last: None,
                    stage: Stage::Ready,
                });
            }
            LogEvent::CriticRequested { request } => {
                self.pending.insert(seq, request.access);
                if let Some(r) = self.work.get_mut(&request.key.work) {
                    r.last = Some((seq, request.clone()));
                    r.stage = Stage::InFlight;
                }
            }
            LogEvent::CriticFinished {
                request,
                outcome,
                closed,
                ..
            } => {
                self.pending.remove(request);
                if let Some(r) = self.lookup(*request)
                    && matches!(r.stage, Stage::InFlight)
                {
                    r.stage = match outcome {
                        Outcome::Failure(_) if !closed => Stage::Retry,
                        Outcome::Findings(items) => Stage::Advice(items.clone()),
                        _ => Stage::Closed,
                    };
                }
            }
            LogEvent::HistoryMessage {
                review: Some(id), ..
            } => self.deliver(*id),
            LogEvent::CriticFixed { request, .. } => {
                if let Some(r) = self.lookup(*request)
                    && matches!(r.stage, Stage::Delivered(_))
                {
                    r.stage = Stage::Fixed;
                }
            }
            LogEvent::CriticSkipped { work, .. } => {
                let r = self.work.entry(*work).or_insert(Review {
                    allowance: 0,
                    last: None,
                    stage: Stage::Closed,
                });
                r.stage = Stage::Closed;
            }
            LogEvent::SessionResumed { .. } => {
                self.interrupt();
            }
            _ => {}
        }
    }

    pub(crate) fn resume(
        &mut self,
        recovered: Self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> Result<Vec<RoundKey>, StoreError> {
        // A clone may have advanced the log while we were rebuilding. Only
        // seed a freshly acquired lock from disk.
        if self.work.is_empty() {
            *self = recovered;
        }
        let interrupted = self.interrupt();
        // The original claim may already have reached its provider. Never
        // infer a zero charge from silence or issue a receipt for a retry
        // that was still waiting to be claimed.
        while let Some((&request, &access)) = self.pending.first_key_value() {
            store.append(
                lock,
                &LogEvent::CriticFinished {
                    request,
                    usage: None,
                    cost_usd: None,
                    billing: (access == Access::Plan).then_some(Billing::Plan),
                    duration_ms: 0,
                    outcome: Outcome::Failure("interrupted".into()),
                    closed: true,
                },
            )?;
            self.pending.remove(&request);
        }
        Ok(interrupted)
    }

    fn interrupt(&mut self) -> Vec<RoundKey> {
        let mut interrupted = Vec::new();
        for r in self.work.values_mut() {
            if matches!(r.stage, Stage::InFlight | Stage::Retry)
                && let Some((_, req)) = &r.last
            {
                interrupted.push(req.key.clone());
                r.stage = Stage::Closed;
            }
        }
        interrupted
    }
}

/// The session's live lock excludes other processes. The mutex also excludes
/// concurrent task completions sharing that lock, through the synced append.
pub struct Rounds {
    store: Arc<SessionStore>,
    lock: Arc<LiveLock>,
    role: AgentRole,
    nonces: Arc<Nonces>,
    book: Arc<Mutex<Book>>,
    interrupted: Vec<RoundKey>,
}

fn invalid(reason: &str) -> StoreError {
    StoreError::Corrupt(reason.into())
}

impl Rounds {
    pub(crate) fn new(
        store: Arc<SessionStore>,
        lock: Arc<LiveLock>,
        book: Arc<Mutex<Book>>,
        role: AgentRole,
        nonces: Arc<Nonces>,
        interrupted: Vec<RoundKey>,
    ) -> Self {
        Self {
            store,
            lock,
            role,
            nonces,
            book,
            interrupted,
        }
    }

    pub fn interrupted(&self) -> &[RoundKey] {
        &self.interrupted
    }

    pub fn interruption_notices(&self) -> impl Iterator<Item = String> {
        self.interrupted().iter().map(|key| {
            let work = match key.work {
                Work::Task(task) => format!(" for {task}"),
                Work::Request { .. } => String::new(),
            };
            format!(
                "Critic round {}{work} was interrupted. Fusor won’t resend it.",
                key.round
            )
        })
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, book: &mut Book, event: LogEvent) -> Result<u64, StoreError> {
        if self.role != AgentRole::Lead {
            return Err(invalid("critic records require a lead"));
        }
        let seq = self.store.append(&self.lock, &event)?;
        book.apply(seq, &event);
        Ok(seq)
    }

    pub fn start(
        &self,
        work: Work,
        baseline: Option<GitSha>,
        checkpoint: Option<BlobRef>,
        rounds: u8,
    ) -> Result<bool, StoreError> {
        let mut book = self.book();
        if book.work.contains_key(&work) {
            return Ok(false);
        }
        if !(1..=2).contains(&rounds) {
            return Err(invalid("invalid critic round allowance"));
        }
        self.record(
            &mut book,
            LogEvent::CriticStarted {
                work,
                baseline,
                checkpoint,
                rounds,
            },
        )?;
        Ok(true)
    }

    pub(crate) fn eligible(&self, work: Work) -> bool {
        self.book()
            .work
            .get(&work)
            .is_some_and(|r| matches!(r.stage, Stage::Ready | Stage::Fixed | Stage::Advice(_)))
    }

    /// At a proposed answer an unchanged marked fix is a terminal skip.
    /// Probing claim() alone must not use up a possible later fix.
    pub(crate) fn unchanged_fix(&self, work: Work, p: &Prepared) -> bool {
        self.book().work.get(&work).is_some_and(|r| {
            matches!(r.stage, Stage::Fixed)
                && r.last
                    .as_ref()
                    .is_some_and(|(_, req)| req.evidence_sha256 == p.evidence_sha256)
        })
    }

    pub(crate) fn delivered(&self, work: Work) -> Option<u64> {
        let book = self.book();
        let review = book.work.get(&work)?;
        if matches!(review.stage, Stage::Delivered(_)) {
            return Some(review.last.as_ref()?.0);
        }
        None
    }

    pub(crate) fn nonces(&self) -> Arc<Nonces> {
        self.nonces.clone()
    }

    pub fn skip(&self, work: Work, reason: &'static str) -> Result<bool, StoreError> {
        let mut book = self.book();
        if book
            .work
            .get(&work)
            .is_some_and(|r| matches!(r.stage, Stage::Closed | Stage::InFlight))
        {
            return Ok(false);
        }
        self.record(
            &mut book,
            LogEvent::CriticSkipped {
                work,
                reason: reason.into(),
            },
        )?;
        Ok(true)
    }

    /// A sequence number is the sole permission to send. None means another
    /// claim won, review is closed, or the lead hasn't changed the evidence.
    pub fn claim(
        &self,
        work: Work,
        revision: Option<GitSha>,
        p: &Prepared,
        access: Access,
        effort: Effort,
        limits: Limits,
    ) -> Result<Option<u64>, StoreError> {
        let mut book = self.book();
        let Some(r) = book.work.get(&work) else {
            return Ok(None);
        };
        let round = match (&r.stage, &r.last) {
            (Stage::Ready, None) => 1,
            (Stage::Fixed, Some((_, req)))
                if req.key.round < r.allowance && req.evidence_sha256 != p.evidence_sha256 =>
            {
                req.key.round + 1
            }
            _ => return Ok(None),
        };
        let Some(message) = &p.message else {
            self.record(
                &mut book,
                LogEvent::CriticSkipped {
                    work,
                    reason: p.notes.clone(),
                },
            )?;
            return Ok(None);
        };
        let put = |bytes: &[u8]| self.store.put_verified_blob(&self.lock, bytes);
        let dest = Destination::of(&p.model);
        let route = if dest.vendor.is_empty() {
            dest.provider.to_string()
        } else {
            format!("{}/{}", dest.provider, dest.vendor)
        };
        let request = Box::new(Request {
            key: RoundKey {
                lead_session: self.lock.id().to_string(),
                work,
                round,
            },
            attempt: 1,
            revision,
            model: p.model.clone(),
            access,
            effort,
            limits,
            route,
            depth: p.depth,
            context_percent: p.context_percent,
            window: p.window,
            omissions: p.notes.clone(),
            message: put(
                &serde_json::to_vec(message).map_err(|_| invalid("invalid critic message"))?
            )?,
            instructions: put(&p.instructions)?,
            content_sha256: p.content_sha256.clone(),
            evidence_sha256: p.evidence_sha256.clone(),
        });
        self.record(&mut book, LogEvent::CriticRequested { request })
            .map(Some)
    }

    pub fn retry(&self, id: u64) -> Result<Option<u64>, StoreError> {
        let mut book = self.book();
        let Some(Review {
            stage: Stage::Retry,
            last: Some((_, req)),
            ..
        }) = book.lookup(id)
        else {
            return Ok(None);
        };
        if req.attempt != 1 {
            return Ok(None);
        }
        for blob in [&req.message, &req.instructions] {
            self.store.get_blob(self.lock.id(), blob, None)?;
        }
        let mut request = req.clone();
        request.attempt = 2;
        self.record(&mut book, LogEvent::CriticRequested { request })
            .map(Some)
    }

    fn complete<T>(
        &self,
        id: u64,
        usage: Option<Usage>,
        cost: Option<Decimal>,
        duration_ms: u64,
        retry: bool,
        outcome: impl FnOnce(&Request) -> Result<(Outcome, T), StoreError>,
    ) -> Result<T, StoreError> {
        let mut book = self.book();
        let Some(Review {
            stage: Stage::InFlight,
            last: Some((_, req)),
            ..
        }) = book.lookup(id)
        else {
            return Err(invalid("critic request is not pending"));
        };
        let plan = req.access == Access::Plan;
        let (outcome, report) = outcome(req)?;
        let event = LogEvent::CriticFinished {
            request: id,
            usage,
            cost_usd: if plan { None } else { cost },
            billing: plan.then_some(Billing::Plan),
            duration_ms,
            outcome,
            closed: !retry || req.attempt == 2,
        };
        self.record(&mut book, event)?;
        Ok(report)
    }

    /// A claim that never reached the provider has known zero cost. After
    /// sending, only reported usage can establish the cost of the attempt.
    pub(super) fn unsent(&self, id: u64, reason: &'static str) -> Result<(), StoreError> {
        self.complete(id, None, Some(Decimal::ZERO), 0, false, |_| {
            Ok((Outcome::Failure(reason.into()), ()))
        })
    }

    pub fn fail(
        &self,
        id: u64,
        reason: &'static str,
        usage: Option<Usage>,
        cost: Decimal,
        duration_ms: u64,
        retry: bool,
    ) -> Result<(), StoreError> {
        self.complete(id, usage, usage.map(|_| cost), duration_ms, retry, |_| {
            Ok((Outcome::Failure(reason.into()), ()))
        })
    }

    pub fn finish(
        &self,
        id: u64,
        p: &Prepared,
        reply: &str,
        usage: Option<Usage>,
        cost: Decimal,
        duration_ms: u64,
    ) -> Result<(), StoreError> {
        self.finish_report(id, p, reply, usage, cost, duration_ms)
            .map(drop)
    }

    pub(super) fn finish_report(
        &self,
        id: u64,
        p: &Prepared,
        reply: &str,
        usage: Option<Usage>,
        cost: Decimal,
        duration_ms: u64,
    ) -> Result<Report, StoreError> {
        self.complete(id, usage, usage.map(|_| cost), duration_ms, false, |req| {
            if !self.matches(req, p)? {
                return Err(invalid("different critic input"));
            }
            Ok(match p.findings(reply, req.limits.reply) {
                Ok(items) => {
                    let report = Report::reviewed(&items);
                    (Outcome::Findings(items), report)
                }
                Err(reason) => (Outcome::Failure(reason.into()), Report::Failed(reason)),
            })
        })
    }

    pub fn fixed(&self, request: u64, findings: &[usize]) -> Result<bool, StoreError> {
        let mut book = self.book();
        let Some(Review {
            stage: Stage::Delivered(count),
            last: Some((_, req)),
            allowance,
            ..
        }) = book.lookup(request)
        else {
            return Ok(false);
        };
        if req.key.round >= *allowance
            || findings.is_empty()
            || findings.iter().any(|i| *i == 0 || i > count)
        {
            return Ok(false);
        }
        self.record(
            &mut book,
            LogEvent::CriticFixed {
                request,
                findings: findings.to_vec(),
            },
        )?;
        Ok(true)
    }

    fn matches(&self, req: &Request, p: &Prepared) -> Result<bool, StoreError> {
        let get = |blob| self.store.get_blob(self.lock.id(), blob, None);
        if p.message.is_none()
            || req.key.lead_session != self.lock.id().to_string()
            || req.depth != p.depth
            || req.content_sha256 != p.content_sha256
            || req.evidence_sha256 != p.evidence_sha256
            || get(&req.instructions)? != p.instructions
        {
            return Ok(false);
        }
        // The stored message has a different nonce after a fresh preparation.
        // Verify its integrity against the original address instead.
        get(&req.message)?;
        Ok(true)
    }

    /// Keep the history append and transition together even if several
    /// holders of the same lead lock attempt delivery.
    pub(crate) fn deliver(
        &self,
        work: Work,
        p: &Prepared,
        append: impl FnOnce(u64, String) -> Result<(), StoreError>,
    ) -> Result<bool, StoreError> {
        let mut book = self.book();
        let Some(Review {
            stage: Stage::Advice(items),
            last: Some((id, req)),
            ..
        }) = book.work.get(&work)
        else {
            return Ok(false);
        };
        if items.is_empty() && !p.partial {
            return Ok(false);
        }
        // Stale inputs may still match a later proposal. A damaged private
        // copy cannot be trusted again, but it need not stop the lead.
        match self.matches(req, p) {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(StoreError::Corrupt(_)) => {
                return self.withhold(&mut book, work, "Damaged critic input.");
            }
            Err(StoreError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return self.withhold(&mut book, work, "Missing critic input.");
            }
            Err(e) => return Err(e),
        }
        let id = *id;
        // The response was checked before logging. Redaction can lengthen
        // a problem. Check citations and redact again against current rules
        // without applying the original text length limit to the markers.
        let reply = serde_json::json!({"findings":items}).to_string();
        let mut limits = req.limits.reply;
        limits.max_problem_chars = usize::MAX;
        let body = match p.feedback(&reply, limits, &self.nonces) {
            Ok(body) => body,
            Err(reason) => return self.withhold(&mut book, work, reason),
        };
        append(id, body)?;
        book.deliver(id);
        Ok(true)
    }

    fn withhold(
        &self,
        book: &mut Book,
        work: Work,
        reason: &'static str,
    ) -> Result<bool, StoreError> {
        self.record(
            book,
            LogEvent::CriticSkipped {
                work,
                reason: reason.into(),
            },
        )?;
        Ok(false)
    }
}
