//! Solo review happens at the last interruptible point before an answer
//! becomes public. Only the lead can continue the conversation or edit files.

use super::*;
use crate::changes::Revision;
use crate::critic::{self, Client, Context, Depth, Prepared, Report, Review, Runner};
use fusor_protocol::critic::Work;
use fusor_provider::models::same_model;
use tokio::time::Instant;

const BUDGET: &str =
    "The budget leaves no lead turn to check the review. Keeping the lead’s answer.";

impl Session {
    pub(super) fn show_message(&self, message: &Message) {
        for block in &message.content {
            if let ContentBlock::Text { text, .. } = block {
                self.show(LiveEvent::TextDelta(text.clone()));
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
        if let Err(e) = self.log(&LogEvent::ReplyReleased {
            turn,
            text: text.clone(),
            progress: false,
        }) {
            tracing::error!(error = %e, "logging the earlier answer failed");
        }
        self.notice("The lead did not finish checking the review. Showing its earlier answer.");
        self.show(LiveEvent::TextDelta(text.clone()));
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
        // The inbox boundary was set before TurnDone. Only steering already
        // queued for this request can arrive here. Later input starts a new one.
        let mut progress = false;
        if let Some(inbox) = self.inbox.clone() {
            let point = tokio::select! {
                biased;
                _ = self.turn.cancelled() => {
                    self.review_interrupted();
                    return Ok(true);
                },
                point = inbox.at_safe_point() => point,
            };
            progress = !point.events.is_empty();
            self.queue_events(point.events);
        }
        let mut check = false;
        if !progress
            && let Some(client) = self.critic.clone()
            && let Some(work) = self.changes.as_ref().and_then(Tracker::work)
            && self.reviews.eligible(work)
        {
            let deadline = client.deadline();
            check = self.check_proposal(work, client, deadline).await;
        }
        if self.turn.is_cancelled() {
            self.review_interrupted();
            return Ok(true);
        }
        if check {
            self.held_answer = Some((turn, message_text(message)));
        } else {
            self.log(&LogEvent::ReplyReleased {
                turn,
                text: message_text(message),
                progress,
            })?;
            self.held_answer = None;
            self.show_message(message);
        }
        if progress || check {
            if let Some(inbox) = &self.inbox {
                inbox.set_request_closing(false);
            }
            return Ok(true);
        }
        self.release_request().await;
        if self.critic.is_none() {
            self.changes = None;
            if let Some(inbox) = &self.inbox {
                inbox.set_request_closing(false);
            }
            self.specs.retain(|t| t.name != "TaskReview");
            self.prefix_len = size::prefix_len(&self.system, &self.specs);
        }
        Ok(false)
    }

    async fn check_proposal(&mut self, work: Work, client: Arc<Client>, deadline: Instant) -> bool {
        if same_model(&client.model, &self.cfg.model) {
            self.skip_review(work, "The lead cannot review its own work.");
            return false;
        }
        if self.meter.exhausted() {
            self.skip_review(work, BUDGET);
            return false;
        }
        // The callback runs on the snapshot worker. It cannot claim a round
        // or send anything, even if it finishes after timeout or cancellation.
        let prices = self.switch.prices.clone();
        let nonces = self.reviews.nonces();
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
                depth: Depth::Diff,
                policy: proposal.policy,
                ignore: &config.ignore,
                scanner: proposal.scanner,
                nonces: &nonces,
            }
            .prepare(proposal.goal, proposal.revision, Context::default());
            (revision, input)
        };
        let policy = self.overlay.apply(&self.policy, self.task);
        let Some(changes) = &mut self.changes else {
            return false;
        };
        let prepared = changes
            .propose(&self.ctx, policy, Some(deadline), pack)
            .await;
        if self.turn.is_cancelled() {
            let _ = self.reviews.skip(work, "interrupted");
            return false;
        }
        if Instant::now() >= deadline {
            let _ = self.reviews.skip(work, "timed out");
            self.notice(timeout(client.limits.timeout_seconds));
            return false;
        }
        let Some((warn, (revision, input))) = prepared else {
            self.skip_review(work, "Could not prepare the review.");
            return false;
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
                return false;
            }
        };
        if self.reviews.unchanged_fix(work, &input) {
            self.skip_review(work, "The reviewed evidence is unchanged.");
            return false;
        }
        let meter = SpendMeter::new(None, Some(self.meter.clone()));
        let result = Runner {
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
        self.spend += meter.spent();
        self.show(LiveEvent::SpendChanged);
        if self.turn.is_cancelled() {
            return false;
        }
        if matches!(result, Ok(Report::Reviewed { .. } | Report::Skipped))
            && Instant::now() >= deadline
        {
            let _ = self.reviews.skip(work, "timed out");
            self.notice(timeout(client.limits.timeout_seconds));
            return false;
        }
        match result {
            Ok(Report::TimedOut) => self.notice(timeout(client.limits.timeout_seconds)),
            Ok(Report::Interrupted) => (),
            Ok(Report::Budget) => self.notice(BUDGET),
            Ok(Report::Failed(reason)) => self.notice(format!(
                "Critic review failed ({reason}). The lead will finish without a review."
            )),
            Ok(Report::Disabled(reason)) => {
                let line = format!("Critic off for the rest of this run ({reason}).");
                self.notice(&line);
                self.queue_events(vec![LeadEvent::runtime(line)]);
                self.critic = None;
            }
            Ok(Report::Skipped) if input.message.is_none() => {
                self.notice("Critic review skipped. No safe changes to review.");
            }
            Ok(Report::Reviewed { major: 0, minor: 0 }) if !input.partial => {
                self.notice("Critic found no issues.");
            }
            Ok(report @ (Report::Reviewed { .. } | Report::Skipped)) => {
                // A skipped claim can still have undelivered advice on resume.
                return self.check_findings(work, &input, report);
            }
            Err(_) => self
                .notice("Could not record critic review. The lead will finish without a review."),
        }
        false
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
                if let Report::Reviewed { major, minor } = report
                    && major + minor > 0
                {
                    let kinds = match (major, minor) {
                        (0, n) => format!("{n} minor"),
                        (n, 0) => format!("{n} major"),
                        (m, n) => format!("{m} major and {n} minor"),
                    };
                    let (issues, pronoun) = if major + minor == 1 {
                        ("issue", "it")
                    } else {
                        ("issues", "them")
                    };
                    self.notice(format!(
                        "Critic found {kinds} {issues}. The lead will check {pronoun}."
                    ));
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
