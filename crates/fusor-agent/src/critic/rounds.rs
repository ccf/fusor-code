//! Review state belongs to the lead log, independent of the current model,
//! task attempt and (possibly compacted) conversation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use fusor_protocol::critic::{Finding, Limits, Outcome, Request, RoundKey, Work};
use fusor_protocol::task::{GitSha, TaskId};
use fusor_protocol::{Access, AgentRole, Billing, BlobRef, Effort, LogEvent, Usage};
use fusor_provider::Destination;
use fusor_store::{LiveLock, LogRecord, SessionStore, StoreError};
use fusor_tools::envelope::Nonces;
use rust_decimal::Decimal;
use tokio_util::sync::CancellationToken;

use super::{Client, CriticRefused, Observations, Prepared, Report};

#[derive(Default)]
pub(crate) struct Book {
    work: HashMap<Work, Review>,
    // Independent of stage: a previous resume may have closed the round
    // without ever getting to write the missing receipt.
    pending: BTreeMap<u64, Access>,
    disabled: Option<&'static str>,
    meter: Option<Arc<crate::SpendMeter>>,
    prior_spend: Decimal,
    preloaded: Option<Preloaded>,
    pub(crate) lead: Option<fusor_protocol::ModelRef>,
    /// The choice for the next review, shared by the lead and every task.
    pub(crate) client: Option<Arc<Client>>,
    /// The lead's request in progress was captured from its start.
    covers_request: bool,
    turn: Option<CancellationToken>,
    // TaskReview returns advice inside the action result. Carry its delivery
    // metadata alongside that result, without parsing model-visible text.
    action: Option<crate::LeadEvent>,
    // A takeover can span lead requests, so its commands do not belong to
    // the request that ran them.
    pub(super) observed: HashMap<TaskId, Observations>,
}

/// The supervisor opened this run under the same lock as the lead.
struct Preloaded {
    interrupted: Vec<RoundKey>,
    ready: CancellationToken,
    log_start: (usize, u64),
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
    // Feedback is in the inbox or a tool result, but the lead has not
    // yet seen it. In particular it cannot address it in this tool batch.
    Queued(Vec<Finding>),
    Delivered(usize),
    Fixed,
    Closed,
}

impl Book {
    fn is_current(&self, client: &Arc<Client>) -> bool {
        self.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, client))
    }

    pub(crate) fn rebuild(log: &[LogRecord]) -> Self {
        let mut book = Self {
            prior_spend: crate::critic_costs(log).sum(),
            ..Self::default()
        };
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
        if let Some(r) = self.lookup(id) {
            let n = match &r.stage {
                Stage::Advice(items) | Stage::Queued(items) => items.len(),
                _ => return,
            };
            r.stage = Stage::Delivered(n);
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

    /// Open the run before returning the book to any task driver. The
    /// resume marker must precede even the first new claim, both for live
    /// accounting and for the next replay. Settle old claims now: the lead
    /// may never start, and the pending map will soon hold live sends.
    pub(crate) fn preload(
        &mut self,
        store: &SessionStore,
        lock: &LiveLock,
        model: &fusor_protocol::ModelRef,
        enabled: bool,
    ) -> Result<(), StoreError> {
        if self.preloaded.is_some() || !self.work.is_empty() {
            return Ok(());
        }
        let (log, offset) = store.read_log_with_end(lock.id())?;
        let mut recovered = Self::rebuild(&log);
        if !enabled && recovered.pending.is_empty() {
            return Ok(());
        }
        // Even without a critic now, since a chat can still choose one.
        recovered.restore_calls(store, lock.id(), &log, None);
        let model = self.lead.as_ref().unwrap_or(model);
        store.append(
            lock,
            &LogEvent::SessionResumed {
                model: model.clone(),
                fusor_version: env!("CARGO_PKG_VERSION").into(),
            },
        )?;
        let interrupted = recovered.close_interrupted(store, lock)?;
        recovered.preloaded = Some(Preloaded {
            interrupted,
            ready: CancellationToken::new(),
            log_start: (log.len(), offset),
        });
        recovered.lead = Some(model.clone());
        self.restore(recovered);
        Ok(())
    }

    /// The log restores the rounds. The critic is this run's own choice.
    fn restore(&mut self, recovered: Self) {
        let client = self.client.take();
        *self = recovered;
        self.client = client;
    }

    pub(crate) fn preloaded_start(&self) -> Option<(usize, u64)> {
        self.preloaded.as_ref().map(|p| p.log_start)
    }

    pub(crate) fn resume(
        &mut self,
        recovered: Self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> Result<Vec<RoundKey>, StoreError> {
        if let Some(preloaded) = self.preloaded.take() {
            // The prior subtotal and missing receipts were fixed at preload.
            // Replaying over the live meter would count new charges twice.
            preloaded.ready.cancel();
            return Ok(preloaded.interrupted);
        }
        // A clone may have advanced the log while we were rebuilding. Only
        // seed a freshly acquired lock from disk.
        if self.work.is_empty() {
            self.restore(recovered);
        }
        self.close_interrupted(store, lock)
    }

    fn close_interrupted(
        &mut self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> Result<Vec<RoundKey>, StoreError> {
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

/// When a resume lost some commands, only a check the round did not have is
/// a change. A missing one shows nothing.
fn same_evidence(req: &Request, p: &Prepared) -> bool {
    req.evidence_sha256 == p.evidence_sha256
        && p.checks.is_subset(&req.checks)
        && (p.checks_missing || p.checks.len() == req.checks.len())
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

    pub fn meter(&self, parent: &Arc<crate::SpendMeter>) -> Arc<crate::SpendMeter> {
        self.book()
            .meter
            .get_or_insert_with(|| Arc::new(crate::SpendMeter::new(None, Some(parent.clone()))))
            .clone()
    }

    pub(crate) fn spent(&self) -> Decimal {
        let book = self.book();
        book.prior_spend + book.meter.as_ref().map_or(Decimal::ZERO, |m| m.spent())
    }

    pub fn action_result(&self, event: crate::LeadEvent) {
        self.book().action = Some(event);
    }

    pub(crate) fn take_action(&self) -> Option<crate::LeadEvent> {
        self.book().action.take()
    }

    pub fn disabled(&self) -> Option<&'static str> {
        self.book().disabled
    }

    /// As [`Self::disabled`], for a review that began with `client`. What stopped a
    /// later choice does not stop it.
    pub fn stopped(&self, client: &Arc<Client>) -> Option<&'static str> {
        let book = self.book();
        book.disabled.filter(|_| book.is_current(client))
    }

    /// Turn reviews off for this run. False once another choice has replaced `client`,
    /// whose failure says nothing about the new one.
    pub(super) fn disable(&self, client: &Arc<Client>, reason: &'static str) -> bool {
        let mut book = self.book();
        let current = book.is_current(client);
        if current {
            book.disabled = Some(reason);
        }
        current
    }

    /// The lead in use changed. Returns the critic this turned off, since a model
    /// cannot review its own work. Recorded under the same lock as a choice, so the
    /// last record is always the critic in use.
    pub(crate) fn set_lead(
        &self,
        model: &fusor_protocol::ModelRef,
    ) -> Result<Option<fusor_protocol::ModelRef>, StoreError> {
        let mut book = self.book();
        book.lead = Some(model.clone());
        let Some(critic) = book
            .client
            .take_if(|c| fusor_provider::models::same_model(&c.model, model))
        else {
            return Ok(None);
        };
        let event = LogEvent::CriticChanged {
            choice: "none".into(),
            source: "lead change".into(),
            model: None,
            depth: Default::default(),
            destination: None,
            payer: None,
        };
        self.record(&mut book, event)?;
        Ok(Some(critic.model.clone()))
    }

    /// Checked against the lead and installed under one lock, so neither a switch
    /// nor an undo can slip in between.
    pub(super) fn choose(
        &self,
        client: Option<Arc<Client>>,
        event: LogEvent,
    ) -> Result<(), CriticRefused> {
        let mut book = self.book();
        if let (Some(client), Some(lead)) = (&client, &book.lead)
            && fusor_provider::models::same_model(&client.model, lead)
        {
            return Err(CriticRefused::IsLead);
        }
        self.record(&mut book, event)
            .map_err(CriticRefused::Store)?;
        book.client = client;
        // What stopped the last critic says nothing about this one.
        book.disabled = None;
        Ok(())
    }

    /// Move a critic at `provider` to that client, keeping the choice. True when there
    /// was one on other access.
    pub(super) fn use_key(
        &self,
        provider: Arc<dyn fusor_provider::Provider>,
        event: LogEvent,
    ) -> Result<bool, StoreError> {
        let mut book = self.book();
        let Some(client) = book.client.clone().filter(|c| {
            c.provider.id() == provider.id() && c.provider.access() != provider.access()
        }) else {
            return Ok(false);
        };
        self.record(&mut book, event)?;
        book.client = Some(Arc::new(Client {
            provider,
            ..(*client).clone()
        }));
        book.disabled = None;
        Ok(true)
    }

    pub fn client(&self) -> Option<Arc<Client>> {
        self.book().client.clone()
    }

    pub(super) fn is_current(&self, client: &Arc<Client>) -> bool {
        self.book().is_current(client)
    }

    /// The models of reviews already sent, including one waiting to retry.
    pub(super) fn in_flight(&self) -> Vec<fusor_protocol::ModelRef> {
        let mut models = Vec::new();
        for review in self.book().work.values() {
            if matches!(review.stage, Stage::InFlight | Stage::Retry)
                && let Some((_, req)) = &review.last
                && !models.contains(&req.model)
            {
                models.push(req.model.clone());
            }
        }
        models
    }

    /// Rounds can outlive the critic that made them.
    pub fn in_use(&self) -> bool {
        let book = self.book();
        book.client.is_some() || !book.work.is_empty()
    }

    pub(crate) fn cover_request(&self, covered: bool) {
        self.book().covers_request = covered;
    }

    pub(super) fn covers_request(&self) -> bool {
        self.book().covers_request
    }

    pub fn is_lead(&self, model: &fusor_protocol::ModelRef) -> bool {
        self.book()
            .lead
            .as_ref()
            .is_some_and(|m| fusor_provider::models::same_model(m, model))
    }

    /// Wait for the lead to finish opening its history before an automatic
    /// review. Recovery of already returned advice requires no provider.
    pub async fn wait_for_resume(&self) {
        let pending = self.book().preloaded.as_ref().map(|p| p.ready.clone());
        if let Some(ready) = pending {
            ready.cancelled().await;
        }
    }

    pub(crate) fn set_turn(&self, turn: CancellationToken) {
        self.book().turn = Some(turn);
    }

    pub fn turn(&self) -> Option<CancellationToken> {
        self.book().turn.clone()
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

    pub(super) fn book(&self) -> MutexGuard<'_, Book> {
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

    /// A retry or changed patch must not consume the lead's fix round.
    pub fn first(&self, work: Work) -> bool {
        self.book()
            .work
            .get(&work)
            .is_none_or(|r| matches!(r.stage, Stage::Ready))
    }

    /// Even an empty report can carry undelivered omissions. Only a
    /// fresh preparation can establish whether coverage was complete.
    pub fn pending_findings(&self, work: Work) -> Option<usize> {
        match &self.book().work.get(&work)?.stage {
            Stage::Advice(items) => Some(items.len()),
            _ => None,
        }
    }

    /// Drop recorded advice that no longer covers this work, and say so once.
    /// A complete report without findings had nothing left to deliver.
    pub fn drop_stale(&self, work: Work, p: &Prepared, what: &str) -> Option<String> {
        let stale = match self.book().work.get(&work) {
            Some(Review {
                stage: Stage::Advice(items),
                last: Some((_, req)),
                ..
            }) => (!items.is_empty() || req.partial) && matches!(self.matches(req, p), Ok(false)),
            _ => false,
        };
        stale.then(|| {
            let _ = self.skip(work, "The work changed.");
            format!(
                "An earlier critic review was not delivered because the work changed. This {what} was not reviewed."
            )
        })
    }

    /// Whether the last request for this work left something out.
    pub fn partial(&self, work: Work) -> bool {
        let book = self.book();
        let last = book.work.get(&work).and_then(|r| r.last.as_ref());
        last.is_some_and(|(_, req)| req.partial)
    }

    pub fn has_advice(&self, work: Work) -> bool {
        self.pending_findings(work).is_some()
    }

    pub fn queued(&self, work: Work) -> bool {
        self.book()
            .work
            .get(&work)
            .is_some_and(|r| matches!(r.stage, Stage::Queued(_)))
    }

    /// The takeover action was discarded before reaching lead history. Restore
    /// only that exact attempt, so a later finish can validate and rewrap it.
    pub fn discard_feedback(&self, id: u64) {
        let mut book = self.book();
        if let Some(review) = book.lookup(id)
            && let Stage::Queued(items) = &mut review.stage
        {
            review.stage = Stage::Advice(std::mem::take(items));
        }
    }

    pub(crate) fn sent(&self, id: u64) {
        self.book().deliver(id);
    }

    pub fn takeover_eligible(&self, work: Work) -> bool {
        self.book()
            .work
            .get(&work)
            .is_none_or(|r| matches!(r.stage, Stage::Ready | Stage::Fixed | Stage::Advice(_)))
    }

    pub(crate) fn eligible(&self, work: Work) -> bool {
        self.book()
            .work
            .get(&work)
            .is_some_and(|r| matches!(r.stage, Stage::Ready | Stage::Fixed | Stage::Advice(_)))
    }

    /// At a proposed answer an unchanged marked fix is a terminal skip.
    /// Probing claim() alone must not use up a possible later fix.
    pub fn unchanged_fix(&self, work: Work, p: &Prepared) -> bool {
        self.book().work.get(&work).is_some_and(|r| {
            matches!(r.stage, Stage::Fixed)
                && r.last
                    .as_ref()
                    .is_some_and(|(_, req)| same_evidence(req, p))
        })
    }

    pub fn delivered(&self, work: Work) -> Option<u64> {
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

    pub fn skip(&self, work: Work, reason: impl Into<String>) -> Result<bool, StoreError> {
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
        self.claim_in(&mut self.book(), work, revision, p, access, effort, limits)
    }

    /// `None` when another choice replaced `client` first. Checked under the claim's own
    /// lock, so a choice either comes before the send or finds it in flight.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn claim_for(
        &self,
        client: &Arc<Client>,
        work: Work,
        revision: Option<GitSha>,
        p: &Prepared,
        access: Access,
        effort: Effort,
        limits: Limits,
    ) -> Result<Option<Option<u64>>, StoreError> {
        let mut book = self.book();
        if !book.is_current(client) {
            return Ok(None);
        }
        self.claim_in(&mut book, work, revision, p, access, effort, limits)
            .map(Some)
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_in(
        &self,
        book: &mut Book,
        work: Work,
        revision: Option<GitSha>,
        p: &Prepared,
        access: Access,
        effort: Effort,
        limits: Limits,
    ) -> Result<Option<u64>, StoreError> {
        let Some(r) = book.work.get(&work) else {
            return Ok(None);
        };
        let round = match (&r.stage, &r.last) {
            (Stage::Ready, None) => 1,
            (Stage::Fixed, Some((_, req)))
                if req.key.round < r.allowance && !same_evidence(req, p) =>
            {
                req.key.round + 1
            }
            _ => return Ok(None),
        };
        let Some(message) = &p.message else {
            self.record(
                book,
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
            partial: p.partial,
            message: put(
                &serde_json::to_vec(message).map_err(|_| invalid("invalid critic message"))?
            )?,
            instructions: put(&p.instructions)?,
            content_sha256: p.content_sha256.clone(),
            evidence_sha256: p.evidence_sha256.clone(),
            checks: p.checks.clone(),
        });
        self.record(book, LogEvent::CriticRequested { request })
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
            || !same_evidence(req, p)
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
        self.deliver_with(work, p, |id, body| {
            let wrapped = super::wrap(&self.nonces, "critic-feedback", &body).map_err(invalid)?;
            append(id, wrapped)
        })
    }

    /// Task results apply their own envelope and page limits to this item.
    pub fn task_feedback(
        &self,
        task: fusor_protocol::task::TaskId,
        p: &Prepared,
    ) -> Result<Option<(u64, String)>, StoreError> {
        let mut item = None;
        self.deliver_with(Work::Task(task), p, |id, body| {
            item = Some((id, body));
            Ok(())
        })?;
        Ok(item)
    }

    fn deliver_with(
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
        if items.is_empty() && !req.partial && !p.partial {
            // The verified input settles the ambiguity of an empty reply. A
            // resume has no output, so it cannot see that some was cut.
            // There is nothing to deliver, even on a later takeover.
            if let Some(r) = book.work.get_mut(&work) {
                r.stage = Stage::Closed;
            }
            return Ok(false);
        }
        let id = *id;
        // The reply was checked against the lines of its own round before
        // logging. A resume may no longer have them. Redact it again against
        // current rules, and report the omissions of that round.
        let body = match p
            .clean(items.clone())
            .and_then(|items| p.feedback_body(items, &req.omissions))
        {
            Ok(body) => body,
            Err(reason) => return self.withhold(&mut book, work, reason),
        };
        append(id, body)?;
        // A direct tool caller gets the result synchronously. A running
        // lead session first flushes tools and queued events to history.
        if matches!(work, Work::Task(_)) && book.turn.is_some() {
            if let Some(review) = book.lookup(id)
                && let Stage::Advice(items) = &mut review.stage
            {
                review.stage = Stage::Queued(std::mem::take(items));
            }
        } else {
            book.deliver(id);
        }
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
