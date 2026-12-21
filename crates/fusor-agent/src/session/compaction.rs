//! The worker can pay for and log a single attempt. Only the lead decides
//! when to wait, how it ended, and whether to replace a prefix.
use super::*;
use crate::CompactionWait;
use tokio::task::JoinHandle;

pub(super) struct Background {
    pub(super) attempted: bool,
    pub(super) destination: u64,
    pub(super) last_input: Option<Source>,
    job: Option<Job>,
    pub(super) run: CancellationToken,
}

impl Background {
    pub(super) fn has_job(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn new(attempted: bool) -> Self {
        Self {
            attempted,
            destination: 0,
            last_input: None,
            job: None,
            run: CancellationToken::new(),
        }
    }
}

/// Captured at send time, including the sequence of shared plan stops.
/// Even a round trip to the same model or access invalidates the old input.
pub(super) struct Source {
    destination: u64,
    model: ModelRef,
    provider: Arc<dyn Provider>,
    access: Access,
    plan_epoch: Option<u64>,
}

/// What needs a summary at this boundary. A check below the hard
/// threshold can take a ready result, but must never wait.
#[derive(Clone, Copy)]
pub(super) enum Boundary<'a> {
    Early,
    Threshold,
    Overflow,
    Requested(&'a Arc<PendingSwitch>, Option<u64>),
}

impl Boundary<'_> {
    fn reason(self) -> Option<CompactionReason> {
        match self {
            Self::Early => None,
            Self::Threshold => Some(CompactionReason::Threshold),
            Self::Overflow => Some(CompactionReason::Overflow),
            Self::Requested(..) => Some(CompactionReason::Requested),
        }
    }

    fn withdrawn(self, switch: &ModelSwitch) -> bool {
        matches!(self, Self::Requested(choice, _) if switch.pending().is_none_or(|p| !Arc::ptr_eq(&p, choice)))
    }
}

struct Ticket {
    link: CompactionLink,
    source: Source,
    /// The strict size limit for a speculative result. Serial calls have none.
    start: Option<u64>,
    wait: CompactionWait,
}

enum Job {
    Running(Ticket, JoinHandle<Report>),
    Ready(Prepared),
}

pub(super) struct Prepared {
    ticket: Ticket,
    summary: String,
    /// A new model choice still has to decide this joined result's fate.
    pending_notice: bool,
}

pub(super) enum Preparation {
    Ready(Prepared),
    Ended(Compacted),
}

enum Reply {
    Summary(String),
    Invalid,
    Failed(ErrorClass),
    Cancelled,
}

struct Report {
    link: CompactionLink,
    spend: Decimal,
    reply: Result<Reply, StoreError>,
}

/// All the worker receives. In particular, there is no route back into the
/// session to run a tool, change the model or read the supervisor's plan.
struct Attempt {
    req: ModelRequest,
    background: bool,
    link: CompactionLink,
    provider: Arc<dyn Provider>,
    access: Access,
    price: ModelPrice,
    meter: Arc<SpendMeter>,
    store: Arc<SessionStore>,
    lock: Arc<LiveLock>,
    scanner: Arc<Scanner>,
    clock: Arc<dyn Clock>,
}

impl Attempt {
    async fn send(self, cancel: &CancellationToken) -> Report {
        let mut spend = Decimal::ZERO;
        let reply = self.record(cancel, &mut spend).await;
        Report {
            link: self.link,
            spend,
            reply,
        }
    }

    async fn record(
        &self,
        cancel: &CancellationToken,
        spend: &mut Decimal,
    ) -> Result<Reply, StoreError> {
        if cancel.is_cancelled() {
            return Ok(Reply::Cancelled);
        }
        let started = self.clock.now();
        // Serial Esc still interrupts a held stream. On shutdown the
        // worker takes a terminal result if one is already available.
        // No cancellation point separates usage, payment and logging.
        let sent = tokio::select! {
            biased;
            _ = cancel.cancelled(), if !self.background => return Ok(Reply::Cancelled),
            r = stream_turn(self.provider.as_ref(), &self.req, None) => r,
            _ = cancel.cancelled(), if self.background => return Ok(Reply::Cancelled),
        };
        let usage = match &sent {
            Ok((_, usage, _)) => Some(usage),
            Err(e) => e.usage.as_ref(),
        };
        let (cost, billing) = charge_attempt(self.access, &self.price, usage, spend, &self.meter);
        match sent {
            Err(e) => {
                self.store.append(
                    &self.lock,
                    &LogEvent::ProviderError {
                        class: e.class.clone(),
                        attempt: 1,
                        model: Some(ModelRef {
                            provider: self.provider.id(),
                            model: self.req.model.clone(),
                        }),
                        usage: e.usage,
                        message: Some(
                            self.scanner
                                .redact(&e.message)
                                .text
                                .chars()
                                .take(PROVIDER_MESSAGE_CHARS)
                                .collect(),
                        ),
                        billing,
                        compaction: Some(self.link),
                    },
                )?;
                Ok(Reply::Failed(e.class))
            }
            Ok((stop, usage, mut message)) => {
                // Even a rejected summary can contain tool input in its log.
                skills::redact_calls(&mut message, &self.scanner);
                let summary = message_text(&message);
                let accepted = stop == StopReason::EndTurn
                    && !has_tool_use(&message)
                    && !summary.trim().is_empty()
                    && usage.output.saturating_mul(2) < usage.prompt_tokens();
                self.store.append(
                    &self.lock,
                    &LogEvent::ModelTurn {
                        draft: None,
                        model: self.req.model.clone(),
                        request: request_meta(
                            &self.store,
                            &self.lock,
                            &self.req,
                            self.provider.id(),
                            self.access,
                        )?,
                        message,
                        usage,
                        cost_usd: cost,
                        stop,
                        duration_ms: millis(self.clock.now(), started),
                        billing,
                        compaction: Some(self.link),
                    },
                )?;
                Ok(if accepted {
                    Reply::Summary(summary)
                } else {
                    Reply::Invalid
                })
            }
        }
    }
}

impl Session {
    pub(super) fn source(&self) -> Source {
        let access = self.provider.access();
        Source {
            destination: self.background.destination,
            model: self.cfg.model.clone(),
            provider: self.provider.clone(),
            access,
            plan_epoch: self.plan_epoch(access),
        }
    }

    fn plan_epoch(&self, access: Access) -> Option<u64> {
        if access == Access::Plan
            && let Some(compactor) = &self.compactor
        {
            return compactor.plan_epoch();
        }
        Some(0)
    }

    fn current(&self, source: &Source) -> bool {
        source.destination == self.background.destination
            && source.model == self.cfg.model
            && Arc::ptr_eq(&source.provider, &self.provider)
            && source.access == self.provider.access()
            && source.plan_epoch == self.plan_epoch(source.access)
    }

    fn start(
        &mut self,
        reason: CompactionReason,
        n: usize,
        start: Option<u64>,
    ) -> Result<Option<(Ticket, Attempt)>, StoreError> {
        let mut req = self.request(n);
        req.messages.push(instruction());
        req.origins.push(None);
        let messages = u32::try_from(n)
            .map_err(|_| StoreError::Corrupt("compaction cut exceeds u32".into()))?;
        // Copying a large snapshot takes time. Recheck the client and
        // shared plan after the copy, retaining the successful input's
        // original epoch even if the plan has already reopened.
        self.apply_pending_key();
        let source = if start.is_some() {
            let Some(source) = self.background.last_input.take() else {
                return Ok(None);
            };
            if self.turn.is_cancelled() || source.plan_epoch.is_none() || !self.current(&source) {
                return Ok(None);
            }
            source
        } else {
            self.source()
        };
        let id = self.log(&LogEvent::CompactionStarted {
            reason,
            messages,
            model: Some(source.model.clone()),
            access: Some(source.access),
            background: Some(start.is_some()),
        })?;
        let link = CompactionLink { id, messages };
        let attempt = Attempt {
            req,
            background: start.is_some(),
            link,
            provider: source.provider.clone(),
            access: source.access,
            price: self.price.clone(),
            meter: self.meter.clone(),
            store: self.store.clone(),
            lock: self.lock.clone(),
            scanner: self.scanner.clone(),
            clock: self.clock.clone(),
        };
        Ok(Some((
            Ticket {
                link,
                source,
                start,
                wait: CompactionWait::default(),
            },
            attempt,
        )))
    }

    fn close_compaction(
        &self,
        ticket: &Ticket,
        disposition: CompactionDisposition,
    ) -> Result<(), StoreError> {
        let (join_reason, waited_ms) = ticket.wait.fields();
        self.log(&LogEvent::CompactionClosed {
            id: ticket.link.id,
            disposition,
            join_reason,
            waited_ms,
        })?;
        Ok(())
    }

    fn finish_attempt(
        &mut self,
        ticket: Ticket,
        report: Report,
    ) -> Result<Preparation, StoreError> {
        self.spend += report.spend;
        let reply = report.reply?;
        if ticket.link != report.link {
            return Err(StoreError::Corrupt(
                "summary outcome differs from its start".into(),
            ));
        }
        // Only background work can go stale. Leave a serial plan stop's
        // pending key visible to plan_stop until the next send.
        if ticket.start.is_some() {
            self.apply_pending_key();
        }
        let (disposition, result) = match reply {
            Reply::Cancelled => (CompactionDisposition::Cancelled, Compacted::Interrupted),
            _ if ticket.start.is_some() && !self.current(&ticket.source) => {
                (CompactionDisposition::Discarded, Compacted::Discarded)
            }
            Reply::Summary(summary) => {
                return Ok(Preparation::Ready(Prepared {
                    ticket,
                    summary,
                    pending_notice: false,
                }));
            }
            Reply::Invalid => (CompactionDisposition::Rejected, Compacted::Rejected),
            Reply::Failed(class) => {
                let result = match class {
                    ErrorClass::SignInEnded | ErrorClass::PlanLimit => {
                        Compacted::PlanStopped(class)
                    }
                    ErrorClass::ContextOverflow => Compacted::Transient,
                    _ if matches!(
                        retry_action(&class),
                        RetryAction::Backoff | RetryAction::WaitFor(_)
                    ) =>
                    {
                        Compacted::Transient
                    }
                    _ => Compacted::Rejected,
                };
                (CompactionDisposition::Failed, result)
            }
        };
        self.close_compaction(&ticket, disposition)?;
        Ok(Preparation::Ended(result))
    }

    pub(super) async fn prepare(
        &mut self,
        reason: CompactionReason,
        n: usize,
        announce: bool,
    ) -> Result<Preparation, StoreError> {
        let Some((ticket, attempt)) = self.start(reason, n, None)? else {
            return Ok(Preparation::Ended(Compacted::Interrupted));
        };
        if announce {
            self.show(LiveEvent::CompactionStarted { reason });
        }
        let report = attempt.send(&self.turn).await;
        self.finish_attempt(ticket, report)
    }

    pub(super) fn install(
        &mut self,
        prepared: Prepared,
        limit: Option<u64>,
    ) -> Result<Compacted, StoreError> {
        let link = prepared.ticket.link;
        let n = link.messages as usize;
        if !self.can_compact(n) {
            self.close_compaction(&prepared.ticket, CompactionDisposition::Rejected)?;
            return Ok(Compacted::Rejected);
        }
        let mut content = vec![text(format!(
            "<fusor_summary>\n{}\n</fusor_summary>",
            prepared.summary.trim()
        ))];
        if let Some(compactor) = &self.compactor {
            match compactor.reinject() {
                Ok(blocks) => content.extend(blocks),
                Err(e) => {
                    tracing::error!(error = %e, "re-injected state unavailable; compaction rejected");
                    self.close_compaction(&prepared.ticket, CompactionDisposition::Rejected)?;
                    return Ok(Compacted::Rejected);
                }
            }
        }
        // Only bodies inside the summarized range: one placed later is still in the kept tail.
        content.extend(
            self.placed
                .iter()
                .filter(|(at, _)| *at < n)
                .map(|(_, body)| text(body.clone())),
        );
        content.extend(self.skill_history.restore(n, self.price.context_window));
        content.push(text(CONTINUE.to_owned()));
        // Redacted as every history message is; text already redacted stays as it was.
        for block in &mut content {
            if let ContentBlock::Text { text: t, .. } = block {
                *t = self.redact(std::mem::take(t), true)?;
            }
        }
        let message = Message {
            role: Role::User,
            content,
        };
        let too_large = prepared.ticket.start.is_some_and(|start| {
            let tokens = size::tokens(
                self.prefix_len
                    + size::message_bytes(std::slice::from_ref(&message))
                    + size::message_bytes(&self.history[n..]),
            );
            tokens >= start || limit.is_some_and(|max| tokens >= max)
        });
        let (join_reason, waited_ms) = prepared.ticket.wait.fields();
        let replacement = LogEvent::HistoryReplaced {
            messages: link.messages,
            message: message.clone(),
            id: Some(link.id),
            join_reason,
            waited_ms,
        };
        self.apply_pending_key();
        if prepared.ticket.start.is_some() && !self.current(&prepared.ticket.source) {
            self.close_compaction(&prepared.ticket, CompactionDisposition::Discarded)?;
            // Access changed during reinjection. Recheck this boundary
            // without counting the stale candidate as its attempt.
            return Ok(Compacted::Reconsider);
        }
        // A serial attempt that already returned a paid answer completes
        // its splice. Only background work can wait for a later boundary.
        if prepared.ticket.start.is_some() && self.turn.is_cancelled() {
            self.background.job = Some(Job::Ready(prepared));
            return Ok(Compacted::Interrupted);
        }
        if too_large {
            self.close_compaction(&prepared.ticket, CompactionDisposition::Discarded)?;
            return Ok(Compacted::Discarded);
        }
        self.log(&replacement)?;
        // A tail of paused replies alone does not retain the last user message.
        self.spoke &= self.history[n..].iter().any(|m| m.role == Role::User);
        replace_history(
            &mut self.history,
            &mut self.origins,
            &mut self.placed,
            n,
            message,
        );
        self.skill_history.replace(n);
        if let Some(skills) = &mut self.skills {
            skills.index.reset();
        }
        // Installing consumes the sole job. No work can span this
        // replacement, and the next generation needs a new accepted input.
        debug_assert!(!self.background.has_job());
        self.background.attempted = false;
        self.background.last_input = None;
        self.prompt_tokens = 0;
        self.last_ok = 0;
        self.publish_size();
        if prepared.ticket.start.is_some() {
            let reading = ContextReading {
                tokens: self.switch.size(),
                estimated: true,
            };
            self.context = Some(reading);
            self.show(LiveEvent::CompactionInstalled(reading));
        } else {
            self.estimate_context();
        }
        Ok(Compacted::Accepted)
    }

    /// The ordinary reply is already in history. Freeze its input only, so
    /// any calls in the reply will stay together with their future results.
    pub(super) fn speculate(&mut self) -> Result<(), StoreError> {
        let Some(threshold) = self.cfg.compact_at else {
            return Ok(());
        };
        let start = threshold - threshold / 10;
        self.apply_pending_key();
        if self.cfg.role != AgentRole::Lead
            || !self.cfg.compact_background
            || self.background.attempted
            || self.background.job.is_some()
            || self.compact_failed
            || self.turn.is_cancelled()
            || self.cfg.max_turns.is_some_and(|max| self.turns >= max)
            || self
                .background
                .last_input
                .as_ref()
                .is_none_or(|s| s.plan_epoch.is_none() || !self.current(s))
            || self.prompt_with_growth() < start
            || !self.can_compact(self.last_ok)
            || self.meter.capped()
        {
            return Ok(());
        }
        let Some((ticket, attempt)) =
            self.start(CompactionReason::Threshold, self.last_ok, Some(start))?
        else {
            return Ok(());
        };
        self.background.attempted = true;
        let run = self.background.run.clone();
        let live = self.live.clone();
        let task = tokio::spawn(async move {
            // A failed write must stop an idle lead, an active tool or a
            // foreground retry. The session still collects the paid amount.
            let guard = run.clone().drop_guard();
            let report = attempt.send(&run.child_token()).await;
            if let Ok(reply) = &report.reply {
                guard.disarm();
                if !matches!(reply, Reply::Cancelled)
                    && let Some(live) = live
                {
                    let _ = live.send(LiveEvent::SpendChanged);
                }
            }
            report
        });
        self.background.job = Some(Job::Running(ticket, task));
        Ok(())
    }

    pub(super) fn running(&self) -> bool {
        matches!(self.background.job, Some(Job::Running(..)))
    }

    /// Await the handle by reference. An interrupted join leaves the worker
    /// and cumulative timer in their slot. An idle collection has no timer.
    pub(super) async fn collect(
        &mut self,
        join: Option<CompactionReason>,
    ) -> Result<Option<Compacted>, StoreError> {
        let Some(Job::Running(ticket, task)) = &mut self.background.job else {
            return Ok(None);
        };
        let report = if let Some(reason) = join {
            let start = self.clock.now();
            let result = tokio::select! {
                biased;
                _ = self.turn.cancelled() => None,
                result = task => Some(result),
            };
            ticket.wait.add(reason, start, self.clock.now());
            let Some(result) = result else {
                return Ok(Some(Compacted::Interrupted));
            };
            result
        } else {
            task.await
        };
        let Some(Job::Running(ticket, _)) = self.background.job.take() else {
            unreachable!()
        };
        let report =
            report.map_err(|e| StoreError::Corrupt(format!("compaction worker stopped: {e}")))?;
        match self.finish_attempt(ticket, report)? {
            Preparation::Ready(prepared) => {
                self.background.job = Some(Job::Ready(prepared));
                Ok(None)
            }
            Preparation::Ended(result) => Ok(Some(result)),
        }
    }

    pub(super) fn discard_stale(&mut self) -> Result<(), StoreError> {
        if let Some(Job::Ready(p)) = &self.background.job
            && !self.current(&p.ticket.source)
        {
            self.close_compaction(&p.ticket, CompactionDisposition::Discarded)?;
            let pending_notice = p.pending_notice;
            self.background.job = None;
            if pending_notice {
                self.finish_compaction(None, Compacted::Discarded);
            }
        }
        Ok(())
    }

    pub(super) async fn stop_compaction(&mut self) -> Result<(), StoreError> {
        self.background.run.cancel();
        self.collect(None).await?;
        if let Some(Job::Ready(p)) = self.background.job.take() {
            self.close_compaction(&p.ticket, CompactionDisposition::Discarded)?;
        }
        Ok(())
    }

    /// At an ordinary boundary, an available result takes priority over a
    /// new attempt. Below the threshold nothing here may wait for a stream.
    pub(super) async fn automatic(&mut self) -> Result<Compacted, StoreError> {
        let required = self.cfg.role == AgentRole::Lead
            && !self.compact_failed
            && self.last_ok > 0
            && self
                .cfg
                .compact_at
                .is_some_and(|at| self.prompt_with_growth() >= at);
        let boundary = if required {
            Boundary::Threshold
        } else {
            Boundary::Early
        };
        let (outcome, _) = self.compact(boundary).await?;
        if !required && outcome != Compacted::Interrupted {
            self.speculate()?;
        }
        Ok(outcome)
    }

    /// A required attempt may join a running job. A stale stream holds the
    /// slot only for accounting. A failed speculative call already finished
    /// before this check leaves the blocking attempt available.
    ///
    /// The second result says whether a compatible background job supplied
    /// this attempt. Waiting only to close stale work does not count.
    pub(super) async fn compact(
        &mut self,
        boundary: Boundary<'_>,
    ) -> Result<(Compacted, bool), StoreError> {
        self.apply_pending_key();
        self.discard_stale()?;
        let required = boundary.reason();
        let n = match boundary {
            Boundary::Overflow if !self.can_compact(self.last_ok) => {
                return Ok((Compacted::Rejected, false));
            }
            Boundary::Overflow => self.last_ok,
            _ => self.history.len(),
        };
        // A serial attempt checks its budget and cut before logging the
        // start. The send then observes Esc and closes it as cancelled.
        let serial = required.is_some() && !self.background.has_job();
        if !serial && self.turn.is_cancelled() {
            return Ok((Compacted::Interrupted, false));
        }

        let mut announced = false;
        if let Some(Job::Running(_, task)) = &self.background.job {
            let join = if task.is_finished() {
                None
            } else {
                let Some(reason) = required else {
                    return Ok((Compacted::Discarded, false));
                };
                self.show(LiveEvent::CompactionStarted { reason });
                announced = true;
                Some(reason)
            };
            let ended = self.collect(join).await?;
            if announced && let Some(result) = ended {
                if result != Compacted::Discarded {
                    return Ok((self.finish_compaction(required, result), true));
                }
                // The old job was only blocking the slot. Check the new
                // destination's limit before paying for a serial summary.
                if matches!(boundary, Boundary::Threshold) && self.switch.pending().is_some() {
                    return Ok((
                        self.finish_compaction(required, Compacted::Reconsider),
                        false,
                    ));
                }
            }
        }

        // A compatible candidate can still need a serial fit fallback.
        // Recheck the choice and cancellation before paying for that call.
        let mut used_job = false;
        let result = loop {
            if !serial && self.turn.is_cancelled() {
                break Compacted::Interrupted;
            }
            if boundary.withdrawn(&self.switch) {
                break Compacted::Reconsider;
            }
            if let Some(Job::Ready(mut prepared)) = self.background.job.take() {
                announced |= std::mem::take(&mut prepared.pending_notice);
                let limit = match boundary {
                    Boundary::Requested(_, limit) => limit,
                    _ => None,
                };
                let outcome = self.install(prepared, limit)?;
                if outcome == Compacted::Reconsider {
                    continue;
                }
                used_job = true;
                match outcome {
                    // CompactionInstalled already published the new size and line.
                    Compacted::Accepted => return Ok((Compacted::Accepted, true)),
                    // Only an unusable candidate can warrant a serial fallback.
                    // At the threshold a join was already this pass's attempt.
                    Compacted::Discarded
                        if matches!(boundary, Boundary::Requested(..) | Boundary::Overflow)
                            || (!announced && matches!(boundary, Boundary::Threshold)) =>
                    {
                        continue;
                    }
                    outcome => break outcome,
                }
            }

            let Some(reason) = required else {
                return Ok((Compacted::Discarded, false));
            };
            if self.meter.exhausted() || !self.can_compact(n) {
                break Compacted::Rejected;
            }
            let outcome = match self.prepare(reason, n, !announced).await? {
                Preparation::Ready(p) => self.install(p, None)?,
                Preparation::Ended(result) => result,
            };
            announced = true;
            break outcome;
        };
        let outcome = if announced {
            self.finish_compaction(required, result)
        } else {
            // A ready install has no notice to finish. Its rejection at
            // the hard threshold still rules out another paid attempt.
            if used_job && matches!(boundary, Boundary::Threshold) && result == Compacted::Rejected
            {
                self.compact_failed = true;
            }
            result
        };
        Ok((outcome, used_job))
    }

    fn finish_compaction(
        &mut self,
        reason: Option<CompactionReason>,
        result: Compacted,
    ) -> Compacted {
        // Withdrawing a choice can still leave this summary eligible on
        // the same boundary. Its install or discard ends the original wait.
        if result == Compacted::Reconsider
            && let Some(Job::Ready(p)) = &mut self.background.job
        {
            p.pending_notice = true;
            return result;
        }
        if result == Compacted::Rejected && reason != Some(CompactionReason::Requested) {
            self.compact_failed = true;
        }
        if result != Compacted::Accepted {
            self.estimate_context();
        }
        // The interruption itself ends the wait. A retained job has
        // no compaction outcome to announce yet.
        if result != Compacted::Interrupted || !self.background.has_job() {
            self.show(LiveEvent::CompactionDone {
                accepted: result == Compacted::Accepted,
            });
        }
        result
    }
}
