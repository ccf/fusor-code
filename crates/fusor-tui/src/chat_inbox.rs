//! The inbox that keeps one lead session open for the whole conversation (Ruling T4).

use std::sync::Arc;

use async_trait::async_trait;
use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint};
use fusor_supervisor::Supervisor;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

/// What the person sends the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserInput {
    /// A message for the lead, already checked for known secrets (Ruling T5).
    Message(String),
    /// End the session at its next stop.
    Quit,
}

/// Wraps the supervisor's inbox, or none, and when the lead ends its turn waits for the
/// person's next message instead of ending the session. `/quit` (or a closed channel) ends
/// it normally.
pub struct ChatInbox {
    inner: Option<Arc<dyn Inbox>>,
    sup: Option<Arc<Supervisor>>,
    user: Mutex<mpsc::UnboundedReceiver<UserInput>>,
}

impl ChatInbox {
    /// The inbox and the sender the person's input goes through.
    pub fn new(
        inner: Option<Arc<dyn Inbox>>,
        sup: Option<Arc<Supervisor>>,
    ) -> (Self, mpsc::UnboundedSender<UserInput>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let inbox = Self {
            inner,
            sup,
            user: Mutex::new(rx),
        };
        (inbox, tx)
    }

    /// The person's first message, which starts the session's run, journalled when there is
    /// a supervisor (it reaches the lead as the run's prompt, not as an event). `None` when
    /// they quit, or `cancel` fired, first.
    pub async fn first_message(&self, cancel: &CancellationToken) -> Option<String> {
        let text = self.next(cancel).await?;
        if let Some(sup) = &self.sup {
            sup.record_human_message(&text);
        }
        Some(text)
    }

    /// The next message, or `None` on a quit, a closed channel or `cancel`.
    async fn next(&self, cancel: &CancellationToken) -> Option<String> {
        let mut rx = self.user.lock().await;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            m = rx.recv() => match m {
                Some(UserInput::Message(t)) => Some(t),
                Some(UserInput::Quit) | None => None,
            },
        }
    }
}

#[async_trait]
impl Inbox for ChatInbox {
    async fn at_safe_point(&self) -> SafePoint {
        match &self.inner {
            Some(i) => i.at_safe_point().await,
            None => SafePoint::default(),
        }
    }

    async fn before_call(&self) {
        if let Some(i) = &self.inner {
            i.before_call().await;
        }
    }

    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        if let Some(i) = &self.inner {
            let got = i.wait(why.clone(), cancel).await;
            match got {
                Some(ev) if !ev.is_empty() => return Some(ev),
                // Anything but an end of turn ends as the inner inbox says.
                other if why != Pause::EndTurn => return other,
                _ => {}
            }
        } else if why != Pause::EndTurn {
            return None;
        }
        let text = self.next(cancel).await?;
        match (&self.sup, &self.inner) {
            // The supervisor journals the message and queues it; its inbox returns it, so it
            // reaches the lead once.
            (Some(sup), Some(inner)) => {
                if sup.human_message(&text).is_err() {
                    return Some(Vec::new());
                }
                inner.wait(Pause::EndTurn, cancel).await
            }
            _ => Some(vec![LeadEvent::human(text)]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn end_of_turn_waits_for_the_next_message_and_quit_ends() {
        let (inbox, tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        tx.send(UserInput::Message("one".into())).unwrap();
        assert_eq!(inbox.first_message(&cancel).await.as_deref(), Some("one"));
        tx.send(UserInput::Message("two".into())).unwrap();
        assert_eq!(
            inbox.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::human("two")])
        );
        // Without a supervisor nothing else resumes the session.
        assert_eq!(inbox.wait(Pause::BudgetReached, &cancel).await, None);
        tx.send(UserInput::Quit).unwrap();
        assert_eq!(inbox.wait(Pause::EndTurn, &cancel).await, None);
        cancel.cancel();
        assert_eq!(inbox.first_message(&cancel).await, None);
    }
}
