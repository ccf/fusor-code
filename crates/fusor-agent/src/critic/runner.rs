//! One deadline covers evidence collection, both sends and any wait.
//! Only a synced request in the lead log authorises an attempt.

use std::sync::Arc;
use std::time::Duration;

use fusor_protocol::critic::{Finding, Limits, ReplyLimits, Severity, Work};
use fusor_protocol::task::GitSha;
use fusor_protocol::{
    Access, CacheIntent, ContentBlock, Effort, ErrorClass, Message, ModelRef, ProviderId,
    StopReason,
};
use fusor_provider::errors::{RetryAction, retry_action};
use fusor_provider::models::same_model;
use fusor_provider::pricing::PriceTable;
use fusor_provider::retry::{RateLimitWaits, RetryPolicy};
use fusor_provider::{ModelRequest, Provider, SystemBlock};
use fusor_store::StoreError;
use rust_decimal::Decimal;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;

use super::{Client, Prepared, Rounds, encode_instructions};
use crate::SpendMeter;
use crate::session::{LeadConfig, charge_attempt, stream_turn};

/// Count these same instructions in the input share before packing the evidence.
pub fn instructions(reply: ReplyLimits) -> Vec<SystemBlock> {
    vec![SystemBlock {
        text: format!(
            "{}Return at most {} findings. Limit each problem to {} characters.",
            include_str!("../../prompts/critic.md"),
            reply.max_findings,
            reply.max_problem_chars
        ),
        cache: false,
    }]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Skipped,
    /// Another choice was made before anything was sent or recorded.
    Changed,
    Reviewed {
        major: usize,
        minor: usize,
    },
    Failed(&'static str),
    Disabled(&'static str),
    Interrupted,
    TimedOut,
    Budget,
}

impl Report {
    pub(super) fn reviewed(items: &[Finding]) -> Self {
        let major = items
            .iter()
            .filter(|item| item.severity == Severity::Major)
            .count();
        Self::Reviewed {
            major,
            minor: items.len() - major,
        }
    }

    pub fn findings_notice(self) -> Option<String> {
        let Self::Reviewed { major, minor } = self else {
            return None;
        };
        let kinds = match (major, minor) {
            (0, 0) => return None,
            (0, n) => format!("{n} minor"),
            (n, 0) => format!("{n} major"),
            (m, n) => format!("{m} major and {n} minor"),
        };
        let (issues, pronoun) = if major + minor == 1 {
            ("issue", "it")
        } else {
            ("issues", "them")
        };
        Some(format!(
            "Critic found {kinds} {issues}. The lead will check {pronoun}."
        ))
    }

    fn provider_error(class: &ErrorClass) -> Self {
        // Never log provider text, which can quote the request or a raw reply.
        match class {
            ErrorClass::PlanLimit => Self::Disabled("plan limit reached"),
            ErrorClass::SignInEnded => Self::Disabled("sign-in ended"),
            ErrorClass::Overloaded => Self::Failed("provider overloaded"),
            ErrorClass::Dropped => Self::Failed("connection dropped"),
            ErrorClass::RateLimited { .. } => Self::Failed("rate limit reached"),
            ErrorClass::SpendCap => Self::Failed("provider spending cap reached"),
            ErrorClass::CreditsExhausted => Self::Failed("provider credits exhausted"),
            ErrorClass::Auth => Self::Failed("authentication failed"),
            ErrorClass::RetiredModel => Self::Failed("model retired"),
            ErrorClass::ContextOverflow => Self::Failed("input too long"),
            ErrorClass::Invalid => Self::Failed("request rejected"),
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Failed(reason) | Self::Disabled(reason) => reason,
            Self::Interrupted => "interrupted",
            Self::TimedOut => "timed out",
            Self::Budget => "budget exhausted",
            Self::Skipped | Self::Changed | Self::Reviewed { .. } => {
                unreachable!("only failures carry a reason")
            }
        }
    }
}

pub struct Runner<'a> {
    /// The choice this review began with, which it keeps once anything is sent.
    pub client: &'a Arc<Client>,
    pub provider: &'a dyn Provider,
    pub prices: &'a PriceTable,
    /// Shared by this run's critic attempts and chained to the session ceiling.
    pub meter: &'a SpendMeter,
    pub rounds: &'a Rounds,
    pub limits: Limits,
    pub deadline: Instant,
    pub cancel: &'a CancellationToken,
}

impl Runner<'_> {
    fn stopped(&self) -> Option<Report> {
        if self.cancel.is_cancelled() {
            Some(Report::Interrupted)
        } else if Instant::now() >= self.deadline {
            Some(Report::TimedOut)
        } else {
            None
        }
    }

    fn before_send(&self) -> Option<Report> {
        self.stopped()
            .or_else(|| self.rounds.stopped(self.client).map(Report::Disabled))
            .or_else(|| self.meter.exhausted().then_some(Report::Budget))
    }

    fn skip(&self, work: Work, report: Report) -> Result<Report, StoreError> {
        self.rounds.skip(work, report.reason())?;
        Ok(report)
    }

    pub async fn run(
        &self,
        work: Work,
        revision: Option<GitSha>,
        p: &Prepared,
    ) -> Result<Report, StoreError> {
        if !self.rounds.is_current(self.client) {
            return Ok(Report::Changed);
        }
        let Some(price) = self.prices.lookup_ref(&p.model) else {
            return self.skip(work, Report::Failed("missing model price"));
        };
        let system = instructions(self.limits.reply);
        if self.provider.id() != p.model.provider
            || encode_instructions(&system).as_ref() != Ok(&p.instructions)
        {
            return self.skip(
                work,
                Report::Failed("critic settings changed during preparation"),
            );
        }
        if let Some(stop) = self.before_send() {
            return self.skip(work, stop);
        }
        let access = self.provider.access();
        let mut limits = self.limits;
        limits.max_tokens = (access == Access::Metered).then(|| output_limit(p));
        let effort = Effort::High;
        let claimed =
            self.rounds
                .claim_for(self.client, work, revision, p, access, effort, limits)?;
        let mut id = match claimed {
            Some(Some(id)) => id,
            Some(None) => return Ok(Report::Skipped),
            None => return Ok(Report::Changed),
        };
        let request = ModelRequest {
            system,
            model: p.model.model.clone(),
            messages: vec![p.message.clone().expect("a claim requires evidence")],
            origins: vec![None],
            tools: vec![],
            effort,
            max_tokens: limits.max_tokens.unwrap_or_default(),
            cache_intent: CacheIntent::Short,
            session_key: None,
        };

        let mut spend = Decimal::ZERO;
        let mut retried = false;
        loop {
            // Syncing the claim may itself have used the remaining time.
            if let Some(stop) = self.before_send() {
                self.rounds.unsent(id, stop.reason())?;
                return Ok(stop);
            }
            let started = Instant::now();
            // Take a ready terminal result even on cancellation so reported
            // usage survives. Nothing awaits between receipt and charging.
            let sent = tokio::select! {
                biased;
                r = stream_turn(self.provider, &request, None) => Some(r),
                _ = self.cancel.cancelled() => None,
                _ = sleep_until(self.deadline) => None,
            };
            let usage = match &sent {
                Some(Ok((_, usage, _))) => Some(*usage),
                Some(Err(err)) => err.usage,
                None => None,
            };
            let (cost, _) = charge_attempt(access, price, usage.as_ref(), &mut spend, self.meter);
            if access == Access::Metered && usage.is_none() {
                self.meter.mark_partial();
            }
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let mut wait = None;
            let mut report = match (self.stopped(), sent) {
                (Some(stop), _) => stop,
                (_, None) => Report::TimedOut,
                (_, Some(Ok((StopReason::EndTurn, _, message)))) => {
                    let Some(reply) = reply_text(message) else {
                        let reason = "unexpected action in critic reply";
                        self.rounds.fail(id, reason, usage, cost, elapsed, false)?;
                        return Ok(Report::Failed(reason));
                    };
                    return self
                        .rounds
                        .finish_report(id, p, &reply, usage, cost, elapsed);
                }
                (_, Some(Ok((StopReason::Refusal, _, _)))) => {
                    Report::Failed("model refused the review")
                }
                (_, Some(Ok((StopReason::MaxTokens, _, _)))) => Report::Failed("reply truncated"),
                (_, Some(Ok(_))) => Report::Failed("incomplete critic reply"),
                (_, Some(Err(err))) => {
                    if !retried {
                        wait = retry_delay(&err.class, self.deadline);
                    }
                    if wait.is_some() && self.meter.exhausted() {
                        wait = None;
                        Report::Budget
                    } else {
                        Report::provider_error(&err.class)
                    }
                }
            };
            if let Report::Disabled(reason) = report
                && !self.rounds.disable(self.client, reason)
            {
                report = Report::Failed(reason);
            }
            self.rounds
                .fail(id, report.reason(), usage, cost, elapsed, wait.is_some())?;
            let Some(delay) = wait else {
                return Ok(report);
            };
            tokio::select! {
                _ = self.cancel.cancelled() => return self.skip(work, Report::Interrupted),
                _ = sleep_until(self.deadline) => return self.skip(work, Report::TimedOut),
                _ = sleep(delay) => (),
            }
            if let Some(stop) = self.before_send() {
                return self.skip(work, stop);
            }
            let Some(retry) = self.rounds.retry(id)? else {
                return Ok(Report::Skipped);
            };
            id = retry;
            retried = true;
        }
    }
}

fn retry_delay(class: &ErrorClass, deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let policy = RetryPolicy {
        max_wait: remaining,
        ..RetryPolicy::default()
    };
    let delay = match retry_action(class) {
        RetryAction::WaitFor(after) => RateLimitWaits::default().next(&policy, after)?,
        RetryAction::Backoff => policy.backoff(1),
        RetryAction::Pause | RetryAction::Fail => return None,
    };
    (delay < remaining).then_some(delay)
}

fn output_limit(p: &Prepared) -> u32 {
    // The picker specifies these models' output ceilings. Use Fusor's
    // ordinary request limit when the model has no documented ceiling.
    let is_upstream = |id: &str| {
        same_model(
            &p.model,
            &ModelRef {
                provider: ProviderId::OpenAi,
                model: id.into(),
            },
        )
    };
    let ceiling = if ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra"]
        .into_iter()
        .any(is_upstream)
    {
        128_000
    } else {
        LeadConfig::DEFAULT_MAX_TOKENS
    };
    u32::try_from(p.window.saturating_sub(p.tokens))
        .unwrap_or(u32::MAX)
        .min(ceiling)
}

fn reply_text(message: Message) -> Option<String> {
    let mut text = String::new();
    for block in message.content {
        match block {
            ContentBlock::Text { text: part, .. } => text.push_str(&part),
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => return None,
            _ => {}
        }
    }
    Some(text)
}
