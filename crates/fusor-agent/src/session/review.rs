//! Review of the lead’s own work happens at the last interruptible point before an answer
//! becomes public. Only the lead can continue the conversation or edit files.

use super::*;
use crate::changes::Revision;
use crate::critic::{self, Client, Context, Depth, Prepared, Report, Review, Runner};
use fusor_protocol::critic::Work;
use fusor_provider::models::same_model;
use tokio::time::Instant;

const BUDGET: &str =
    "The budget leaves no lead turn to check the review. Keeping the lead’s answer.";
const UNSEEN: &str = "Critic review skipped. There was no snapshot, and no file edits were available to review. Command changes may be missing.";

enum AnswerReview {
    Release,
    Check,
    /// The first edit could still come from fixing a failed final gate.
    Empty(Work, String),
    /// Another choice was made before anything was sent.
    Changed,
}

impl Session {
    pub(super) fn show_message(&self, message: &Message, ts: Timestamp) {
        for block in &message.content {
            if let ContentBlock::Text { text, .. } = block {
                self.show(LiveEvent::Released {
                    text: text.clone(),
                    ts,
                });
                self.show(LiveEvent::BlockDone);
            }
        }
    }

    fn notice(&self, line: impl Into<String>) {
        self.show(LiveEvent::CriticNotice(line.into()));
    }

    /// Called only after the ordinary decision, approval and tool-call log.
    pub(super) fn review_action(&self, input: &Value) -> ToolOutput {
        #[derive(serde::Deserialize)]
        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
        enum Action {
            SkipCritic {},
            Fixed { findings: Vec<usize> },
        }
        let Some(work) = self.changes.as_ref().and_then(Tracker::work) else {
            return ToolOutput::error("No active review.");
        };
        let result = match serde_json::from_value::<Action>(input.clone()) {
            Ok(Action::SkipCritic {}) => {
                let result = self.reviews.skip(work, "Skipped by the lead.");
                if matches!(result, Ok(true)) {
                    self.notice("The lead skipped critic review for this request.");
                }
                result.map(|done| (done, "Critic review skipped."))
            }
            Ok(Action::Fixed { findings }) => {
                let Some(id) = self.reviews.delivered(work) else {
                    return ToolOutput::error("There are no delivered findings to mark.");
                };
                self.reviews
                    .fixed(id, &findings)
                    .map(|done| (done, "Fixes recorded."))
            }
            Err(_) => return ToolOutput::error("Invalid TaskReview action or finding numbers."),
        };
        match result {
            Ok((true, text)) => ToolOutput::ok(text),
            Ok((false, _)) => {
                ToolOutput::error("Review is closed or the finding numbers are invalid.")
            }
            Err(_) => ToolOutput::error("Could not record the review decision."),
        }
    }

    /// The answer is already in private history. Releasing its visible
    /// text neither appends an assistant message nor creates another turn.
    pub(super) fn release_held_answer(&mut self) -> Option<String> {
        let (turn, text) = self.held_answer.take()?;
        let event = match self.log_with_time(&LogEvent::ReplyReleased {
            turn,
            text: text.clone(),
            progress: false,
        }) {
            Ok((_, ts)) => LiveEvent::Released {
                ts,
                text: text.clone(),
            },
            Err(e) => {
                tracing::error!(error = %e, "logging the earlier answer failed");
                LiveEvent::TextDelta(text.clone())
            }
        };
        self.notice("The lead did not finish checking the review. Showing its earlier answer.");
        self.show(event);
        self.show(LiveEvent::BlockDone);
        Some(text)
    }

    fn review_interrupted(&mut self) {
        // Even in a second round, an interrupt during review must never
        // make a private answer visible.
        self.held_answer = None;
        self.notice("Review interrupted. The lead's answer was not shown.");
    }

    /// True continues the drive loop without entering the end-turn wait.
    pub(super) async fn review_answer(
        &mut self,
        turn: u64,
        message: &Message,
    ) -> Result<bool, StoreError> {
        // In unattended runs a task wake makes this progress, even after
        // review closes. Only final checks may hold it as a fallback then.
        // Chat can show a closed review's answer and wait for input at once.
        let work = self
            .changes
            .as_ref()
            .and_then(Tracker::work)
            .filter(|work| self.critic.is_some() && self.reviews.eligible(*work));
        let review = work
            .zip(self.reviews.client())
            .filter(|_| self.reviews.disabled().is_none());
        let mut progress = false;
        while let Some(inbox) = self.inbox.clone() {
            let events = tokio::select! {
                biased;
                _ = self.turn.cancelled() => {
                    self.review_interrupted();
                    return Ok(true);
                },
                events = async {
                    let point = inbox.at_safe_point().await;
                    if point.events.is_empty() && (self.policy.unattended || review.is_some()) {
                        inbox.before_review(&self.turn).await
                    } else {
                        point.events
                    }
                } => events,
            };
            let arrived = !events.is_empty();
            let events = self.run_typed_events(events, None).await?;
            progress = !events.is_empty();
            if arrived && !progress && !self.turn.is_cancelled() {
                // All of them were refused, so the answer still waits and is still the
                // request's last. The events had cleared that mark.
                inbox.set_request_closing(self.changes.is_some());
                continue;
            }
            self.queue_events(events);
            break;
        }
        let mut decision = AnswerReview::Release;
        if !progress
            && !self.turn.is_cancelled()
            && let Some((work, client)) = review
            && self.reviews.disabled().is_none()
        {
            let deadline = client.deadline();
            let mut client = Some(client);
            while let Some(chosen) = client.take() {
                decision = self.check_proposal(work, chosen, deadline, message).await;
                if matches!(decision, AnswerReview::Changed) {
                    client = self.reviews.client();
                }
            }
        }
        let mut check = matches!(decision, AnswerReview::Check);
        if !progress
            && !check
            && !self.turn.is_cancelled()
            && let Some(inbox) = &self.inbox
        {
            let events = inbox.finish_answer().await;
            let events = self.run_typed_events(events, None).await?;
            check = !events.is_empty();
            self.queue_events(events);
        }
        if self.turn.is_cancelled() {
            self.review_interrupted();
            return Ok(true);
        }
        if check {
            self.held_answer = Some((turn, message_text(message)));
        } else {
            if let AnswerReview::Empty(work, notes) = decision {
                let _ = self.reviews.skip(work, notes);
                self.notice("Critic review skipped. No safe changes to review.");
            } else if !progress
                && self.reviews.client().is_none()
                && let Some(work) = work
            {
                let _ = self.reviews.skip(work, "The critic was turned off.");
            }
            let (_, ts) = self.log_with_time(&LogEvent::ReplyReleased {
                turn,
                text: message_text(message),
                progress,
            })?;
            self.held_answer = None;
            self.show_message(message, ts);
        }
        if progress || check {
            if let Some(inbox) = &self.inbox {
                inbox.set_request_closing(false);
            }
            return Ok(true);
        }
        self.release_request().await;
        if self.reviews.disabled().is_some() {
            self.critic = None;
            // Another choice can start reviews again.
            self.idle_changes = self.changes.take();
            if let Some(inbox) = &self.inbox {
                inbox.set_request_closing(false);
            }
            if !self.cfg.delegation {
                self.review_tool = false;
                self.specs.retain(|t| t.name != "TaskReview");
                self.prefix_len = size::prefix_len(&self.system, &self.specs);
            }
        }
        Ok(false)
    }

    async fn check_proposal(
        &mut self,
        work: Work,
        client: Arc<Client>,
        deadline: Instant,
        message: &Message,
    ) -> AnswerReview {
        if same_model(&client.model, &self.cfg.model) {
            self.skip_review(work, "The lead cannot review its own work.");
            return AnswerReview::Release;
        }
        if self.meter.exhausted() {
            self.skip_review(work, BUDGET);
            return AnswerReview::Release;
        }
        // The callback runs on the snapshot worker. It cannot claim a round
        // or send anything, even if it finishes after timeout or cancellation.
        let prices = self.switch.prices.clone();
        let nonces = self.reviews.nonces();
        let draft = match client.depth {
            Depth::Context => message_text(message),
            Depth::Diff => String::new(),
        };
        let config = client.clone();
        let pack = move |proposal: changes::Proposal<'_>| {
            let revision = match &proposal.revision {
                Revision::Snapshots { after, .. } => Some(after.commit.clone()),
                _ => None,
            };
            let input = Review {
                model: &config.model,
                prices: &prices,
                instructions: &critic::instructions(config.limits.reply),
                context_percent: config.context_percent,
                depth: config.depth,
                policy: proposal.policy,
                ignore: &config.ignore,
                scanner: proposal.scanner,
                nonces: &nonces,
            }
            .prepare_excluding(
                proposal.goal,
                proposal.revision,
                Context {
                    draft: &draft,
                    commands: proposal.commands,
                },
                proposal.gaps,
                proposal.landed,
            );
            (revision, input)
        };
        let policy = self.overlay.apply(&self.policy, self.task);
        let Some(changes) = &mut self.changes else {
            return AnswerReview::Release;
        };
        let prepared = changes
            .propose(
                &self.ctx,
                policy,
                self.inbox.as_deref(),
                Some(deadline),
                pack,
            )
            .await;
        if self.turn.is_cancelled() {
            let _ = self.reviews.skip(work, "interrupted");
            return AnswerReview::Release;
        }
        if Instant::now() >= deadline {
            let _ = self.reviews.skip(work, "timed out");
            self.notice(timeout(client.limits.timeout_seconds));
            return AnswerReview::Release;
        }
        let Some((warn, (revision, input))) = prepared else {
            self.skip_review(work, "Could not prepare the review.");
            return AnswerReview::Release;
        };
        if warn {
            let notice = changes.fallback();
            self.show_fallback(notice);
            self.queue_events(vec![LeadEvent::runtime(notice)]);
        }
        let input = match input {
            Ok(input) => input,
            Err(reason) => {
                self.skip_review(work, reason);
                return AnswerReview::Release;
            }
        };
        if let Some(line) = self.reviews.drop_stale(work, &input, "answer") {
            self.notice(&line);
            // An unattended run can end here. Unlike an event, this then
            // still reaches the lead's history for a later resume.
            self.outbox.push(text(line));
            return AnswerReview::Release;
        }
        if self.cfg.delegation && input.message.is_none() && input.files == 0 && !input.partial {
            return AnswerReview::Empty(work, input.notes);
        }
        if self.reviews.unchanged_fix(work, &input) {
            self.skip_review(work, "The reviewed evidence is unchanged.");
            return AnswerReview::Release;
        }
        let snapshot = revision.is_some();
        let meter = self.reviews.meter(&self.meter);
        let result = Runner {
            client: &client,
            provider: client.provider.as_ref(),
            prices: &self.switch.prices,
            meter: &meter,
            rounds: &self.reviews,
            limits: client.limits,
            deadline,
            cancel: &self.turn,
        }
        .run(work, revision, &input)
        .await;
        self.show(LiveEvent::SpendChanged);
        if self.turn.is_cancelled() {
            return AnswerReview::Release;
        }
        if matches!(result, Ok(Report::Reviewed { .. } | Report::Skipped))
            && Instant::now() >= deadline
        {
            let _ = self.reviews.skip(work, "timed out");
            self.notice(timeout(client.limits.timeout_seconds));
            return AnswerReview::Release;
        }
        match result {
            Ok(Report::TimedOut) => self.notice(timeout(client.limits.timeout_seconds)),
            Ok(Report::Interrupted) => (),
            Ok(Report::Changed) => return AnswerReview::Changed,
            Ok(Report::Budget) => self.notice(BUDGET),
            Ok(Report::Failed(reason)) => self.notice(format!(
                "Critic review failed ({reason}). The lead will finish without a review."
            )),
            Ok(Report::Disabled(reason)) => {
                let line = format!("Critic off for the rest of this run ({reason}).");
                self.notice(&line);
                self.queue_events(vec![LeadEvent::runtime(line)]);
            }
            Ok(Report::Skipped) if input.message.is_none() => self.notice(if snapshot {
                "Critic review skipped. No safe changes to review."
            } else {
                UNSEEN
            }),
            Ok(Report::Reviewed { major: 0, minor: 0 }) if !input.partial => {
                self.notice("Critic found no issues.");
            }
            Ok(report @ (Report::Reviewed { .. } | Report::Skipped)) => {
                // A skipped claim can still have undelivered advice on resume.
                if self.check_findings(work, &input, report) {
                    return AnswerReview::Check;
                }
            }
            Err(_) => self
                .notice("Could not record critic review. The lead will finish without a review."),
        }
        AnswerReview::Release
    }

    fn skip_review(&self, work: Work, reason: &'static str) {
        let _ = self.reviews.skip(work, reason);
        self.notice(format!("Critic review skipped. {reason}"));
    }

    fn check_findings(&mut self, work: Work, input: &Prepared, report: Report) -> bool {
        if self.meter.exhausted() {
            self.notice(BUDGET);
            return false;
        }
        if self.cfg.max_turns.is_some_and(|max| self.turns >= max) {
            self.notice("The turn limit leaves no lead turn to check the review. Keeping the lead’s answer.");
            return false;
        }
        let result = self.reviews.clone().deliver(work, input, |id, body| {
            self.queue_events(vec![
                LeadEvent::runtime(crate::prompt::CHECK_REVIEW),
                LeadEvent::runtime(body),
            ]);
            self.flush_with_review(Some(id))
        });
        match result {
            Ok(true) => {
                if input.missed > 0 {
                    let n = input.missed;
                    let count = match n {
                        1 => "One file".into(),
                        2 => "Two files".into(),
                        n => format!("{n} files"),
                    };
                    self.notice(format!(
                        "Critic reviewed {} of {} files. {count} did not fit.",
                        input.files.saturating_sub(n),
                        input.files
                    ));
                } else if input.partial {
                    self.notice("Critic review covered only part of the changes. The lead will check the rest.");
                }
                if let Some(line) = report.findings_notice() {
                    self.notice(line);
                }
                true
            }
            Ok(false) => false,
            Err(_) => {
                self.notice("Could not deliver critic feedback. Keeping the lead’s answer.");
                false
            }
        }
    }
}

fn timeout(seconds: u64) -> String {
    let (count, unit) = if seconds.is_multiple_of(60) {
        (seconds / 60, "minute")
    } else {
        (seconds, "second")
    };
    let suffix = if count == 1 { "" } else { "s" };
    format!("Critic timed out after {count} {unit}{suffix}. The lead will finish without a review.")
}
