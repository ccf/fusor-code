//! The inbox: how the runtime reaches a running session between requests, and what a session
//! waits on when it would otherwise stop.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use fusor_protocol::ErrorClass;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// One event for the session's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadEvent {
    pub text: String,
    /// A human's message, sent as plain text. Runtime events are sent as given.
    pub human: bool,
    /// A message queued while working, even if it arrived through an end-turn wait.
    pub steering: bool,
    /// The logged critic attempt carried by this task result.
    pub review: Option<u64>,
    /// A runtime-generated notice for the person, separate from model text.
    pub critic_notice: Option<String>,
    /// Only for matching a live approval to its eventual echo.
    pub(crate) display: Option<crate::live::InputId>,
}

impl LeadEvent {
    pub(crate) fn live_message(&self) -> crate::live::LiveMessage {
        self.display.map_or_else(
            || self.text.as_str().into(),
            crate::live::LiveMessage::Pending,
        )
    }

    /// A runtime event.
    pub fn runtime(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            human: false,
            steering: false,
            review: None,
            critic_notice: None,
            display: None,
        }
    }

    /// Steering that caught up with a proposed answer.
    pub fn steering(text: impl Into<String>) -> Self {
        Self {
            steering: true,
            ..Self::human(text)
        }
    }

    /// A human's message.
    pub fn human(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            human: true,
            steering: false,
            review: None,
            critic_notice: None,
            display: None,
        }
    }
}

/// Why a session waits.
#[derive(Debug, Clone, PartialEq)]
pub enum Pause {
    /// The model ended its turn.
    EndTurn,
    /// The model called the session's final tool with this input.
    Reported(Value),
    /// The session's meter, or one above it, reached its limit.
    BudgetReached,
    /// A safe point reported the step's deadline.
    Deadline,
    /// The supervisor can wait out a sidekick's rate limit and retry the same request.
    RateLimited { retry_after: Option<Duration> },
    /// A lead on the plan stopped for `sign_in_ended` or `plan_limit`. The wait
    /// returns events to send with the same request again.
    PlanStopped(ErrorClass),
    /// The person interrupted the turn (Ruling T6). Calls left unanswered have an
    /// "interrupted by the user" result; the session goes on if the wait returns events.
    Interrupted,
}

/// Ends the turn in progress without ending the session (Ruling T6). Distinct from the
/// session's cancel token: firing it stops the stream, kills running commands and pauses
/// with [`Pause::Interrupted`]. Each turn waits on a fresh signal. A fire while no turn is
/// armed (before the first, or once the session has paused) is kept for the next turn to
/// start, so an interrupt sent right after a message reaches that message's turn, and never
/// the turn before it; the chat clears it when it goes idle.
#[derive(Debug, Default)]
pub struct TurnInterrupt {
    state: Mutex<Armed>,
}

#[derive(Debug, Default)]
struct Armed {
    current: Option<CancellationToken>,
    /// Fired while no turn was armed: the next turn starts interrupted.
    pending: bool,
}

impl TurnInterrupt {
    pub fn new() -> Self {
        Self::default()
    }

    /// Interrupts the turn in progress, or else the next one to start.
    pub fn fire(&self) {
        let mut s = self.lock();
        match &s.current {
            Some(t) => t.cancel(),
            None => s.pending = true,
        }
    }

    /// A fresh signal for the turn that starts now: cancelled by [`TurnInterrupt::fire`],
    /// or when `session` is. Already cancelled if a fire is pending.
    pub fn arm(&self, session: &CancellationToken) -> CancellationToken {
        let t = session.child_token();
        let mut s = self.lock();
        if std::mem::take(&mut s.pending) {
            t.cancel();
        }
        s.current = Some(t.clone());
        t
    }

    /// The turn is over (the session pauses): a fire from now on is for the next turn.
    pub fn disarm(&self) {
        self.lock().current = None;
    }

    /// Drops a pending fire: the chat is idle, so it was for a turn already over.
    pub fn clear(&self) {
        self.lock().pending = false;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Armed> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What a safe point brings: events to send with the next request, and whether the step's
/// deadline has passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafePoint {
    pub events: Vec<LeadEvent>,
    pub deadline: bool,
}

/// The runtime's way into a running session.
///
/// Every event returned by [`Inbox::at_safe_point`] or [`Inbox::wait`] is the session's from
/// then on: it goes to the model with the next request, and it is logged as sent history only
/// when that request is built. If the session ends first (a pause ends the run, or a cancel
/// races the resume), the session logs it as `UndeliveredEvents` instead, so nothing is
/// recorded as sent that the model never saw. The session drops a pending `at_safe_point`
/// when its cancel fires, so an implementation must not lose events when its future is
/// dropped before it returns.
#[async_trait]
pub trait Inbox: Send + Sync {
    /// Called before each request after the first. Its events follow the tool results in the
    /// same user message.
    async fn at_safe_point(&self) -> SafePoint;

    /// Called before each tool call is decided, so the runtime can bring the session's policy
    /// up to date first: a policy change applies from the very next tool call, as Claude Code
    /// applies settings edits (Ruling 87). Does nothing by default.
    async fn before_call(&self) {}

    /// The session accepted `text`, which starts with a slash and could have been refused.
    /// Only now does it count as something the person said.
    fn accepted(&self, _text: &str) {}

    /// Distinguish messages typed during the closing snapshot from steering
    /// that was already queued for this turn. Called only for reviewed work.
    fn set_request_closing(&self, _closing: bool) {}

    /// After draining steering, wait for work that can still wake the lead,
    /// including a reminder about undecided tasks. Stop before final gates
    /// or a wait for the person. Like a safe point, this can be interrupted.
    async fn before_review(&self, _cancel: &CancellationToken) -> Vec<LeadEvent> {
        Vec::new()
    }

    /// Don't attribute a change to an identical landing from an earlier request.
    fn landed_through(&self) -> Option<crate::changes::LandingMark> {
        None
    }

    /// Writes since request start already covered by task review.
    fn reviewed_landings(
        &self,
        _after: Option<crate::changes::LandingMark>,
    ) -> Vec<crate::changes::ReviewedLanding> {
        Vec::new()
    }

    /// Finish an unattended run while the reviewed answer is still private.
    /// A final gate failure can wake the lead for a fix. Let the supervisor
    /// settle its own cancellation so landing records stay paired.
    async fn finish_answer(&self) -> Vec<LeadEvent> {
        Vec::new()
    }

    /// Called when the session would stop for `why`. `Some(events)` continues the session
    /// with them; `None` ends it with the outcome `why` names.
    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fire_before_the_turn_is_armed_interrupts_it() {
        let i = TurnInterrupt::new();
        let session = CancellationToken::new();
        i.fire();
        assert!(i.arm(&session).is_cancelled());
        // Taken by that turn: the next one starts clean.
        assert!(!i.arm(&session).is_cancelled());
    }

    #[test]
    fn a_fire_after_the_turn_ended_interrupts_the_next_one_not_the_old() {
        let i = TurnInterrupt::new();
        let session = CancellationToken::new();
        let old = i.arm(&session);
        i.disarm();
        i.fire();
        assert!(!old.is_cancelled());
        assert!(i.arm(&session).is_cancelled());
    }

    #[test]
    fn a_fire_during_a_turn_ends_it_and_nothing_later() {
        let i = TurnInterrupt::new();
        let session = CancellationToken::new();
        let t = i.arm(&session);
        i.fire();
        assert!(t.is_cancelled());
        i.disarm();
        assert!(!i.arm(&session).is_cancelled());
    }

    #[test]
    fn clear_drops_a_fire_no_turn_took() {
        let i = TurnInterrupt::new();
        let session = CancellationToken::new();
        i.fire();
        i.clear();
        assert!(!i.arm(&session).is_cancelled());
    }
}
