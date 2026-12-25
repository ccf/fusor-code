//! The inbox that keeps one lead session open for the whole conversation (Ruling T4).

use std::sync::Arc;

use async_trait::async_trait;
use fusor_agent::{Inbox, LeadEvent, LiveEvent, Pause, SafePoint};
use fusor_protocol::journal::PlanCause;
use fusor_supervisor::Supervisor;
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// The messages the person sends while the lead works (Ruling T7). The lead takes them at its
/// next tool boundary, or when it ends its turn; an interrupt gives back the ones it has not
/// taken.
#[derive(Debug, Default)]
pub struct Steering {
    queue: std::sync::Mutex<Queue>,
    added: Notify,
    /// The closing line may be due, with no event of its own to draw it.
    idled: Notify,
    /// Only the inner inbox knows whether a task can still wake the lead.
    pub(crate) supervised: bool,
}

#[derive(Debug, Default)]
struct Queue {
    /// Steering for the current request, oldest first.
    pending: Vec<String>,
    /// After TurnDone chat can still look busy during the closing snapshot.
    /// These messages need their own request even if a task or some earlier
    /// steering resumes the closing request first.
    next_request: Vec<String>,
    /// Set before TurnDone. The prefix already queued at that point
    /// belongs to a previous capture, even if findings woke the lead.
    closing: Option<usize>,
    /// The inbox resumed an ended turn with queued messages the app has not seen sent yet.
    resuming: bool,
    /// The supervisor has finished its wait without a continuation.
    idle: bool,
}

impl Steering {
    /// Queues a message for the lead.
    pub fn push(&self, text: String) {
        let mut q = self.lock();
        if q.closing.is_some() {
            q.next_request.push(text);
        } else {
            q.pending.push(text);
        }
        drop(q);
        self.added.notify_one();
    }

    /// The messages not yet taken.
    pub fn pending(&self) -> Vec<String> {
        let q = self.lock();
        q.pending.iter().chain(&q.next_request).cloned().collect()
    }

    /// Whether the lead goes on after its end of turn: messages are queued for it, or the
    /// inbox has already resumed it with some.
    pub fn will_resume(&self) -> bool {
        let q = self.lock();
        q.resuming || !q.pending.is_empty() || !q.next_request.is_empty()
    }

    pub(crate) fn idle(&self) -> bool {
        self.lock().idle
    }

    pub(crate) fn set_idle(&self, idle: bool) {
        self.lock().idle = idle;
        if idle {
            self.idled.notify_one();
        }
    }

    /// Returns once for each time the lead became idle, however late it is asked.
    pub(crate) async fn became_idle(&self) {
        self.idled.notified().await;
    }

    /// The app saw the resume through: the lead sent the messages, or its turn was
    /// interrupted.
    pub fn resumed(&self) {
        self.lock().resuming = false;
    }

    /// Removes and returns the messages not yet taken: they never reach the lead.
    pub fn take_back(&self) -> Vec<String> {
        let mut q = self.lock();
        let mut texts = std::mem::take(&mut q.pending);
        texts.append(&mut q.next_request);
        q.closing = None;
        texts
    }

    /// An event or the first line of steering resumed the lead without
    /// a capture. Keep any lines that raced that delivery in this request.
    fn continue_request(&self) {
        let mut q = self.lock();
        if let Some(keep) = q.closing.take() {
            let tail = q.next_request.split_off(keep);
            q.pending.extend(tail);
        }
    }

    /// Puts back messages that wait behind the one taken with them.
    fn put_back(&self, texts: Vec<String>) {
        self.lock().pending.splice(0..0, texts);
    }

    /// Takes the pending messages for the lead.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().pending)
    }

    /// Takes the pending messages to resume an ended turn with, and notes the resume in the
    /// same step, so the app never sees an empty queue and no resume.
    fn take_to_resume(&self, before_review: bool) -> Option<(Vec<String>, bool)> {
        let mut q = self.lock();
        let steering = !q.pending.is_empty();
        let mut taken = std::mem::take(&mut q.pending);
        if before_review {
            // Until the supervisor settles, input queued since TurnDone
            // is steering. Leave prior closing-capture input untouched.
            if let Some(keep) = q.closing {
                taken.extend(q.next_request.drain(keep..));
            }
        } else if !steering && !q.next_request.is_empty() {
            taken = std::mem::take(&mut q.next_request);
            q.closing = None;
        }
        if taken.is_empty() {
            return None;
        }
        q.resuming = true;
        Some((taken, steering || before_review))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the person sends the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserInput {
    /// A message for the lead, already checked for known secrets (Ruling T5).
    Message(String),
    /// End the session at its next stop.
    Quit,
}

/// A go-ahead given after the lead stops, possibly before it starts waiting.
#[derive(Default)]
pub struct PlanGo {
    waits: std::sync::Mutex<PlanWaits>,
    wake: Notify,
}

// The lead emits one ordered PlanStopped event per wait, before entering it.
// The chat may see that event before the wait starts or after it has ended.
#[derive(Default)]
struct PlanWaits {
    shown: u64,
    paused: Option<PlanCause>,
    finished: u64,
    // One slot for wait finished + 1, whether it has started yet or not.
    given: Option<PlanCause>,
}

impl PlanGo {
    pub(crate) fn pause_shown(&self, cause: PlanCause) {
        let mut waits = self.lock();
        waits.shown += 1;
        waits.paused = Some(cause);
    }

    pub(crate) fn resume_shown(&self) {
        self.lock().paused = None;
    }

    pub(crate) fn lead_paused(&self) -> Option<PlanCause> {
        self.lock().paused
    }

    pub fn give(&self, cause: PlanCause) {
        let mut waits = self.lock();
        // A task's prompt can give an early answer when no lead pause is shown.
        // An answer to a displayed pause belongs only to that particular wait.
        if waits.paused.is_some() && waits.shown != waits.finished + 1 {
            return;
        }
        waits.given = Some(cause);
        drop(waits);
        self.wake.notify_waiters();
    }

    fn finish_wait(&self) {
        let mut waits = self.lock();
        waits.given = None;
        waits.finished += 1;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlanWaits> {
        self.waits.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn is_given(&self) -> bool {
        self.lock().given.is_some()
    }
}

/// Wraps the supervisor's inbox, or none, and when the lead ends its turn, or the person
/// interrupts it, waits for the person's next message instead of ending the session. `/quit`
/// (or a closed channel) ends it normally. Messages sent while the lead works go through
/// [`Steering`] and reach it at its next safe point.
pub struct ChatInbox {
    inner: Option<Arc<dyn Inbox>>,
    sup: Option<Arc<Supervisor>>,
    user: Mutex<mpsc::UnboundedReceiver<UserInput>>,
    steer: Arc<Steering>,
    plan_go: Arc<PlanGo>,
    /// The session's live events, where a refused message is told, in order with the rest.
    live: Option<mpsc::UnboundedSender<LiveEvent>>,
}

impl ChatInbox {
    /// The inbox and the sender the person's input goes through.
    pub fn new(
        inner: Option<Arc<dyn Inbox>>,
        sup: Option<Arc<Supervisor>>,
    ) -> (Self, mpsc::UnboundedSender<UserInput>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let inbox = Self {
            steer: Arc::new(Steering {
                supervised: inner.is_some(),
                ..Default::default()
            }),
            inner,
            sup,
            user: Mutex::new(rx),
            plan_go: Arc::default(),
            live: None,
        };
        (inbox, tx)
    }

    /// Tells a refused message on `live`, the channel the session's own events go on.
    pub fn with_live(mut self, live: Option<mpsc::UnboundedSender<LiveEvent>>) -> Self {
        self.live = live;
        self
    }

    /// Hands `texts` to the supervisor, which journals each and queues it for the lead.
    /// Those it refuses are told on the live channel, with `waiting`; returns how many it
    /// took.
    fn hand_over(&self, sup: &Supervisor, texts: Vec<String>, waiting: bool) -> usize {
        let total = texts.len();
        let mut refused = Vec::new();
        let mut reason = None;
        for t in texts {
            if let Err(e) = sup.human_message(&t) {
                reason.get_or_insert_with(|| e.to_string());
                refused.push(t);
            }
        }
        let taken = total - refused.len();
        if let (Some(reason), Some(live)) = (reason, &self.live) {
            let _ = live.send(LiveEvent::Refused {
                texts: refused,
                reason,
                waiting: waiting && taken == 0,
                more: taken > 0,
            });
        }
        taken
    }

    /// The queue of messages sent while the lead works.
    pub fn steering(&self) -> Arc<Steering> {
        self.steer.clone()
    }

    /// Lets the chat resume the lead after a plan stop.
    pub fn plan_go(&self) -> Arc<PlanGo> {
        self.plan_go.clone()
    }

    async fn wait_for_plan(
        &self,
        cause: PlanCause,
        cancel: &CancellationToken,
    ) -> Option<Vec<LeadEvent>> {
        loop {
            // Register first so no answer is lost. A wake only asks us to check
            // again: a late answer for a different stop must be discarded.
            let wake = self.plan_go.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            if self.plan_go.lock().given.take() == Some(cause) {
                return Some(Vec::new());
            }
            let texts = tokio::select! {
                _ = wake => continue,
                texts = self.next_or_queued(cancel) => texts?.0,
            };
            let events = self.deliver(texts, cancel).await?;
            if !events.is_empty() {
                return Some(events);
            }
            // The supervisor refused all the messages. Keep waiting for the person.
        }
    }

    /// The person's first message, which starts the session's run, journalled when there is
    /// a supervisor (it reaches the lead as the run's prompt, not as an event). `None` when
    /// they quit, or `cancel` fired, first.
    pub async fn first_message(&self, cancel: &CancellationToken) -> Option<String> {
        let text = self.next(cancel).await?;
        Some(self.first(text))
    }

    /// The message after a first one that was refused. More can have been queued while that
    /// one was checked, and they wait for the lead as at any other time.
    pub async fn next_first(&self, cancel: &CancellationToken) -> Option<String> {
        let (mut texts, _) = self.next_or_queued(cancel).await?;
        let text = texts.remove(0);
        self.steer.put_back(texts);
        Some(self.first(text))
    }

    fn first(&self, text: String) -> String {
        if let Some(sup) = &self.sup {
            sup.record_human_message(&text);
        }
        text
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

    /// The person's next messages: those queued while the lead worked, or else the next
    /// sent, whichever comes first. `None` on a quit, a closed channel or `cancel`.
    async fn next_or_queued(&self, cancel: &CancellationToken) -> Option<(Vec<String>, bool)> {
        self.next_batch(cancel, false).await
    }

    async fn next_batch(
        &self,
        cancel: &CancellationToken,
        before_review: bool,
    ) -> Option<(Vec<String>, bool)> {
        loop {
            if let Some(batch) = self.steer.take_to_resume(before_review) {
                return Some(batch);
            }
            let mut rx = self.user.lock().await;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                m = rx.recv() => return match m {
                    Some(UserInput::Message(t)) => Some((vec![t], before_review)),
                    Some(UserInput::Quit) | None => {
                        // A pre-review wait is followed by the ordinary wait.
                        // Keep quit observable there too.
                        if before_review { rx.close(); }
                        None
                    },
                },
                // Taken at the loop's top; a stale wake finds nothing and waits again.
                _ = self.steer.added.notified() => {}
            }
        }
    }

    // Steering can arrive after the last tool boundary. Preserve that distinction
    // even when the supervisor journals it and returns it alongside task events.
    async fn resume_end(
        &self,
        (texts, steering): (Vec<String>, bool),
        cancel: &CancellationToken,
    ) -> Option<Vec<LeadEvent>> {
        let mut events = self.deliver(texts, cancel).await?;
        if steering {
            for event in &mut events {
                event.steering = event.human;
            }
        }
        Some(events)
    }

    /// `texts` for the lead: through the supervisor, which journals them and whose inbox
    /// returns them, so each reaches the lead once, or as human events without one.
    async fn deliver(
        &self,
        texts: Vec<String>,
        cancel: &CancellationToken,
    ) -> Option<Vec<LeadEvent>> {
        match (&self.sup, &self.inner) {
            (Some(sup), Some(inner)) => {
                // None taken: the session waits again, and the person has them back.
                if self.hand_over(sup, texts, true) == 0 {
                    return Some(Vec::new());
                }
                inner.wait(Pause::EndTurn, cancel).await
            }
            _ => Some(texts.into_iter().map(LeadEvent::human).collect()),
        }
    }
}

#[async_trait]
impl Inbox for ChatInbox {
    fn landed_through(&self) -> Option<fusor_agent::changes::LandingMark> {
        self.inner.as_deref().and_then(Inbox::landed_through)
    }

    fn reviewed_landings(
        &self,
        after: Option<fusor_agent::changes::LandingMark>,
    ) -> Vec<fusor_agent::changes::ReviewedLanding> {
        self.inner
            .as_ref()
            .map(|i| i.reviewed_landings(after))
            .unwrap_or_default()
    }

    fn accepted(&self, text: &str) {
        if let Some(sup) = &self.sup {
            sup.message_accepted(text);
        }
    }

    async fn before_review(&self, cancel: &CancellationToken) -> Vec<LeadEvent> {
        let Some(inner) = &self.inner else {
            return Vec::new();
        };
        let events = loop {
            let batch = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Vec::new(),
                batch = self.next_batch(cancel, true) => batch,
                events = inner.before_review(cancel) => break events,
            };
            let Some(batch) = batch else {
                // Quit stops the armed lead turn before it can start a
                // review. The chat still decides how to park its tasks.
                cancel.cancel();
                return Vec::new();
            };
            match self.resume_end(batch, cancel).await {
                // A refused message must not end the wait for the task.
                Some(events) if events.is_empty() => continue,
                events => break events.unwrap_or_default(),
            }
        };
        if !events.is_empty() {
            self.steer.continue_request();
        }
        events
    }

    fn set_request_closing(&self, closing: bool) {
        let mut queue = self.steer.lock();
        queue.closing = closing.then_some(queue.next_request.len());
    }

    async fn at_safe_point(&self) -> SafePoint {
        let queued = self.steer.take();
        // With a supervisor the messages are journalled and its safe point returns them.
        if let Some(sup) = &self.sup
            && !queued.is_empty()
        {
            self.hand_over(sup, queued.clone(), false);
        }
        let mut point = match &self.inner {
            Some(i) => i.at_safe_point().await,
            None => SafePoint::default(),
        };
        if self.sup.is_none() {
            point
                .events
                .extend(queued.into_iter().map(LeadEvent::human));
        }
        if !point.events.is_empty() {
            self.steer.continue_request();
        }
        point
    }

    async fn before_call(&self) {
        if let Some(i) = &self.inner {
            i.before_call().await;
        }
    }

    async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        if let Pause::PlanStopped(class) = why {
            let result = self.wait_for_plan(PlanCause::of(&class)?, cancel).await;
            self.plan_go.finish_wait();
            return result;
        }
        let interrupted = why == Pause::Interrupted;
        let turn_over = why == Pause::EndTurn || interrupted;
        // Anything but the end of a turn ends as the inner inbox says.
        if !turn_over {
            return match &self.inner {
                Some(i) => i.wait(why, cancel).await,
                None => None,
            };
        }
        // An interrupt is answered here and never reaches the supervisor, whose wait ends
        // the session on any pause but an end of turn (Ruling T6). The person speaks next:
        // what the supervisor has for the lead goes with their message, so Esc never
        // restarts the lead by itself. Without a supervisor the app takes back the messages
        // the lead did not get (Ruling T7); with one they go on to the lead.
        if interrupted {
            let texts = if self.sup.is_none() {
                vec![self.next(cancel).await?]
            } else {
                self.next_or_queued(cancel).await?.0
            };
            return self.deliver(texts, cancel).await;
        }
        // The end of a turn: the supervisor's next events (a task's result, a landing) or the
        // person's next message, whichever comes first. The supervisor's wait is safe to
        // drop: it takes events only as it returns them.
        if let Some(i) = &self.inner {
            tokio::select! {
                got = i.wait(Pause::EndTurn, cancel) => match got {
                    Some(ev) if !ev.is_empty() => return Some(ev),
                    // Nothing live: only the person can go on.
                    _ => {}
                },
                texts = self.next_or_queued(cancel) => {
                    return self.resume_end(texts?, cancel).await;
                }
            }
        }
        // The lead's EndTurn event preceded the supervisor's wait. Only
        // here do we know that the next request needs a person.
        self.steer.set_idle(!cancel.is_cancelled());
        let texts = self.next_or_queued(cancel).await;
        self.steer.set_idle(false);
        self.resume_end(texts?, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::ErrorClass;
    use futures::FutureExt;
    use tokio::time::{Duration, timeout};

    const STOP: Pause = Pause::PlanStopped(ErrorClass::PlanLimit);
    const LIMIT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn a_plan_stop_waits_for_the_go_ahead_a_message_or_a_quit() {
        let (inbox, tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        let mut waiting = inbox.wait(STOP, &cancel);
        assert!((&mut waiting).now_or_never().is_none());
        inbox.plan_go().give(PlanCause::PlanLimit);
        assert_eq!(timeout(LIMIT, waiting).await.unwrap(), Some(vec![]));
        assert!(!inbox.plan_go().is_given());
        tx.send(UserInput::Message("again".into())).unwrap();
        assert_eq!(
            inbox.wait(STOP, &cancel).await,
            Some(vec![LeadEvent::human("again")])
        );
        tx.send(UserInput::Quit).unwrap();
        assert_eq!(inbox.wait(STOP, &cancel).await, None);
    }

    #[tokio::test]
    async fn a_plan_stop_takes_messages_queued_while_the_lead_worked() {
        let (inbox, _tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        inbox.steering().push("queued".into());
        let got = timeout(LIMIT, inbox.wait(STOP, &cancel)).await.unwrap();
        assert_eq!(got, Some(vec![LeadEvent::human("queued")]));
    }

    #[tokio::test]
    async fn a_go_ahead_given_just_before_the_wait_is_not_lost() {
        let (inbox, tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        inbox.plan_go().give(PlanCause::PlanLimit);
        let got = timeout(LIMIT, inbox.wait(STOP, &cancel)).await.unwrap();
        assert_eq!(got, Some(vec![]));
        let mut second = inbox.wait(STOP, &cancel);
        assert!((&mut second).now_or_never().is_none());
        tx.send(UserInput::Quit).unwrap();
        assert_eq!(second.await, None);
    }

    #[tokio::test]
    async fn a_limit_go_ahead_never_releases_a_sign_in_wait() {
        let (inbox, tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        let go = inbox.plan_go();
        for early in [true, false] {
            let mut waiting = inbox.wait(Pause::PlanStopped(ErrorClass::SignInEnded), &cancel);
            if !early {
                assert!((&mut waiting).now_or_never().is_none());
            }
            go.give(PlanCause::PlanLimit);
            assert!((&mut waiting).now_or_never().is_none());
            assert!(!go.is_given());
            tx.send(UserInput::Message("again".into())).unwrap();
            let got = timeout(LIMIT, waiting).await.unwrap();
            assert_eq!(got, Some(vec![LeadEvent::human("again")]));
        }
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn the_lead_does_not_hang_when_the_answer_lands_between_its_stop_and_its_wait() {
        use crate::tests::{end, env, launch, limit};
        use fusor_agent::{FakeProvider, Session, TurnOutcome};

        struct Gap(ChatInbox);
        #[async_trait]
        impl Inbox for Gap {
            async fn at_safe_point(&self) -> SafePoint {
                self.0.at_safe_point().await
            }

            async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
                if why != STOP {
                    return None;
                }
                self.0.plan_go().give(PlanCause::PlanLimit);
                self.0.wait(why, cancel).await
            }
        }
        let e = env();
        let fake = Arc::new(FakeProvider::new(vec![limit(), end("done")]).on_plan());
        let mut l = launch(&e, fake.clone(), None);
        let (inbox, _tx) = ChatInbox::new(None, None);
        l.deps.inbox = Some(Arc::new(Gap(inbox)));
        let mut session = Session::new(l.deps, l.cfg).unwrap();
        let run = session.run("first".into(), l.cancel);
        assert!(matches!(
            timeout(LIMIT, run).await.unwrap(),
            TurnOutcome::Completed { .. }
        ));
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].messages, requests[1].messages);
    }

    #[tokio::test]
    #[cfg(debug_assertions)]
    async fn a_key_confirmed_between_the_leads_stop_and_its_wait_is_not_lost() {
        use crate::tests::{end, env, launch, limit};
        use fusor_agent::{AccessSwitch, FakeProvider, Session, TurnOutcome};
        use fusor_protocol::ProviderId::OpenAi;
        use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
        use std::sync::OnceLock;

        struct Gap(ChatInbox, OnceLock<AccessSwitch>, Arc<FakeProvider>);
        #[async_trait]
        impl Inbox for Gap {
            async fn at_safe_point(&self) -> SafePoint {
                self.0.at_safe_point().await
            }

            async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
                if why != STOP {
                    return None;
                }
                self.1.get().unwrap().to_key(self.2.clone());
                self.0.plan_go().give(PlanCause::PlanLimit);
                self.0.wait(why, cancel).await
            }
        }
        let e = env();
        let first = Arc::new(FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan());
        let key = Arc::new(FakeProvider::new(vec![end("done")]).with_id(OpenAi));
        let mut l = launch(&e, first.clone(), None);
        l.cfg.model = fusor_provider::models::parse_model_ref("gpt-6-luna", &|_| None).unwrap();
        l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        let (inbox, _tx) = ChatInbox::new(None, None);
        let gap = Arc::new(Gap(inbox, OnceLock::new(), key.clone()));
        l.deps.inbox = Some(gap.clone());
        let mut session = Session::new(l.deps, l.cfg).unwrap();
        assert!(gap.1.set(session.access_switch()).is_ok());
        let run = session.run("first".into(), l.cancel);
        assert!(matches!(
            timeout(LIMIT, run).await.unwrap(),
            TurnOutcome::Completed { .. }
        ));
        assert_eq!(first.requests().len(), 1);
        assert_eq!(key.requests().len(), 1);
        assert_eq!(first.requests()[0].messages, key.requests()[0].messages);
        assert!(session.spend_usd() > Default::default());
    }

    struct WaitingSidekick;

    #[async_trait]
    impl Inbox for WaitingSidekick {
        async fn at_safe_point(&self) -> SafePoint {
            SafePoint::default()
        }

        async fn before_review(&self, _: &CancellationToken) -> Vec<LeadEvent> {
            std::future::pending().await
        }

        async fn wait(&self, _: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
            std::future::pending().await
        }

        fn landed_through(&self) -> Option<fusor_agent::changes::LandingMark> {
            Some((fusor_protocol::journal::LandingId(2), 3))
        }

        fn reviewed_landings(
            &self,
            after: Option<fusor_agent::changes::LandingMark>,
        ) -> Vec<fusor_agent::changes::ReviewedLanding> {
            use fusor_protocol::task::GitSha;
            assert_eq!(after, self.landed_through());
            vec![fusor_agent::changes::ReviewedLanding {
                base: GitSha::parse(&"a".repeat(40)).unwrap(),
                head: GitSha::parse(&"b".repeat(40)).unwrap(),
                written: vec![],
            }]
        }
    }

    #[test]
    fn chat_forwards_the_landing_cursor_and_the_reviewed_range() {
        let (solo, _) = ChatInbox::new(None, None);
        assert_eq!(solo.landed_through(), None);
        assert!(solo.reviewed_landings(None).is_empty());
        let (chat, _) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let mark = chat.landed_through();
        assert_eq!(mark, Some((fusor_protocol::journal::LandingId(2), 3)));
        let landings = chat.reviewed_landings(mark);
        assert_eq!(landings.len(), 1);
        assert_eq!(landings[0].base.to_string(), "a".repeat(40));
        assert_eq!(landings[0].head.to_string(), "b".repeat(40));
    }

    #[tokio::test]
    async fn before_review_takes_steering_even_after_turn_done() {
        let (chat, tx) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let cancel = CancellationToken::new();
        let steer = chat.steering();
        steer.push("pending".into());
        chat.set_request_closing(true);
        assert_eq!(
            chat.before_review(&cancel).now_or_never(),
            Some(vec![LeadEvent::steering("pending")])
        );
        chat.set_request_closing(true);
        let mut waiting = chat.before_review(&cancel);
        assert!((&mut waiting).now_or_never().is_none());
        steer.push("after turn".into());
        assert_eq!(
            waiting.now_or_never(),
            Some(vec![LeadEvent::steering("after turn")])
        );
        tx.send(UserInput::Message("sent".into())).unwrap();
        assert_eq!(
            chat.before_review(&cancel).now_or_never(),
            Some(vec![LeadEvent::steering("sent")])
        );
        assert!(steer.pending().is_empty());
    }

    #[tokio::test]
    async fn before_review_does_not_take_input_from_an_earlier_closing_capture() {
        let (chat, _tx) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let cancel = CancellationToken::new();
        let steer = chat.steering();
        chat.set_request_closing(true);
        steer.push("fresh".into());
        // Findings wake the lead for a fix, then it waits for a sidekick.
        chat.set_request_closing(false);
        chat.set_request_closing(true);
        let mut waiting = chat.before_review(&cancel);
        assert!((&mut waiting).now_or_never().is_none());
        steer.push("steering".into());
        assert_eq!(
            waiting.now_or_never(),
            Some(vec![LeadEvent::steering("steering")])
        );
        assert_eq!(
            chat.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::human("fresh")])
        );
    }

    #[tokio::test]
    async fn taking_back_deferred_input_while_waiting_does_not_hide_new_steering() {
        let (chat, _tx) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let cancel = CancellationToken::new();
        let steer = chat.steering();
        chat.set_request_closing(true);
        steer.push("fresh".into());
        chat.set_request_closing(false);
        chat.set_request_closing(true);
        let mut waiting = chat.before_review(&cancel);
        assert!((&mut waiting).now_or_never().is_none());
        assert_eq!(steer.take_back(), ["fresh"]);
        steer.push("instead".into());
        assert_eq!(
            waiting.now_or_never(),
            Some(vec![LeadEvent::steering("instead")])
        );
    }

    #[tokio::test]
    async fn a_quit_during_the_task_wait_still_ends_the_chat() {
        let (chat, tx) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let cancel = CancellationToken::new();
        let mut waiting = chat.before_review(&cancel);
        assert!((&mut waiting).now_or_never().is_none());
        tx.send(UserInput::Quit).unwrap();
        assert_eq!(waiting.now_or_never(), Some(vec![]));
        assert_eq!(
            chat.wait(Pause::EndTurn, &cancel).now_or_never(),
            Some(None)
        );
    }

    #[tokio::test]
    async fn steering_racing_a_task_event_reaches_the_next_safe_point() {
        let (chat, _tx) = ChatInbox::new(Some(Arc::new(WaitingSidekick)), None);
        let steer = chat.steering();
        chat.set_request_closing(true);
        steer.push("during capture".into());
        chat.set_request_closing(false);
        steer.push("before the turn ended".into());
        chat.set_request_closing(true);
        steer.push("during the last safe point".into());
        // A nonempty safe point resumes the lead without a closing capture.
        assert_eq!(
            chat.at_safe_point().await.events,
            [LeadEvent::human("before the turn ended")]
        );
        chat.set_request_closing(false);
        assert_eq!(
            chat.at_safe_point().await.events,
            [LeadEvent::human("during the last safe point")]
        );
        assert_eq!(steer.pending(), ["during capture"]);
    }

    #[derive(Clone, Copy, PartialEq)]
    enum ReviewState {
        Open,
        /// A command that cannot run comes first, and must leave the wait alone.
        Refused,
        Skipped,
        Closed,
        Quit,
    }

    /// A chat with a critic, `/shell`, a command that cannot run, and `/ship`, one that can.
    async fn with_critic(
        fx: &crate::panel::tests::Fx,
        lead: Arc<dyn fusor_provider::Provider>,
        side: Arc<dyn fusor_provider::Provider>,
        critic: Arc<dyn fusor_provider::Provider>,
    ) -> (crate::TuiLaunch, Arc<Supervisor>) {
        use crate::panel::tests::delegating_with;

        let mut created = None;
        let commands = fx.home.join(".claude/commands");
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(commands.join("shell.md"), "Now: !`date").unwrap();
        std::fs::write(commands.join("ship.md"), "Ship it.").unwrap();
        let (mut launch, sup) = delegating_with(fx, lead, side, None, None, |d| {
            let files = fusor_config::StdFs::new(&Default::default());
            let trust = fusor_config::TrustState::Trusted;
            let (settings, _) = fusor_config::load_settings(&d.paths, &files, trust, None);
            d.lead = d
                .lead
                .clone()
                .with_snapshots(d.paths.clone(), trust, true)
                .with_critic(fusor_agent::critic::Client {
                    depth: fusor_protocol::critic::Depth::Diff,
                    provider: critic.clone(),
                    model: d.sidekick.model.clone(),
                    ignore: d.fusorignore.clone(),
                    context_percent: 75,
                    limits: Default::default(),
                })
                .with_skills(fusor_config::skills::SkillCatalog::new(
                    &d.paths,
                    &files,
                    trust,
                    &settings,
                    Arc::new(|_| true),
                ));
            created = Some(d.lead.clone());
        })
        .await;
        launch.deps.session = created;
        launch.deps.policy.mode = fusor_policy::PermissionMode::BypassPermissions;
        (launch, sup)
    }

    async fn chat_while_a_sidekick_runs(state: ReviewState) {
        use crate::panel::tests::{brief, call, delegate, fixture, journal, report};
        use crate::tests::{chat, end};
        use fusor_agent::{FakeProvider, HeldProvider};
        use fusor_protocol::journal::JournalEntry;
        use fusor_protocol::task::TaskKind;
        use serde_json::json;

        let fx = fixture();
        let mut script = vec![];
        let mut replies = vec![];
        match state {
            ReviewState::Open | ReviewState::Refused => (),
            ReviewState::Quit => script.push(call(
                "first",
                "Write",
                json!({"file_path":"first.txt","content":"initial\n"}),
            )),
            ReviewState::Skipped => {
                script.push(call("skip", "TaskReview", json!({"action":"skip_critic"})))
            }
            ReviewState::Closed => {
                script.push(call(
                    "first",
                    "Write",
                    json!({"file_path":"first.txt","content":"initial\n"}),
                ));
                script.push(end("private draft"));
                replies.push(end(r#"{"findings":[{"path":"first.txt","line":1,"severity":"minor","problem":"Check this."}]}"#));
            }
        }
        script.extend(delegate(&brief(TaskKind::Query, "read the greeting", &[])));
        script.push(end("Checking the greeting."));
        let prompt_turn = script.len();
        script.push(end("I saw the message."));
        script.push(call(
            "later",
            "Write",
            json!({"file_path":"later.txt","content":"after the task\n"}),
        ));
        script.push(end("Updated the note."));
        replies.push(end(r#"{"findings":[]}"#));
        let lead = Arc::new(FakeProvider::new(script));
        let critic = Arc::new(FakeProvider::new(replies));
        let side = Arc::new(HeldProvider::new(vec![call(
            "s",
            "Report",
            report("found it"),
        )]));
        let (launch, sup) = with_critic(&fx, lead.clone(), side.clone(), critic.clone()).await;
        let mut c = chat(launch);
        c.send("find the greeting");
        c.pump_until(|_| !side.requests().is_empty() && lead.requests().len() == prompt_turn)
            .await;
        if matches!(
            state,
            ReviewState::Open | ReviewState::Refused | ReviewState::Quit
        ) {
            // The draft has ended. A queued line must wake this wait, and
            // not be held for the closing capture or the end of the task.
            c.pump_until(|c| {
                fx.store.read_log(&c.id).unwrap().iter().any(|r| {
                    matches!(
                        r.event,
                        fusor_protocol::LogEvent::ModelTurn { draft: Some(_), .. }
                    )
                })
            })
            .await;
            assert!(c.app.busy);
            if state == ReviewState::Quit {
                let ended = c.quit().await;
                assert_eq!(
                    ended.report.unwrap().parked,
                    [fusor_protocol::task::TaskId(1)]
                );
                assert!(critic.requests().is_empty());
                return;
            }
        } else {
            // From idle the next message starts a fresh Git snapshot for the critic.
            // Use the shared 60-second watchdog for both waits. The sidekick stays
            // held through the assertions, so waiting for it would still time out.
            c.idle().await;
            assert!(c.screen().contains("Checking the greeting."));
        }
        if state == ReviewState::Refused {
            c.send("/shell");
            c.pump_until(|c| c.app.editor.text() == "/shell").await;
            assert!(c.app.busy);
            c.app.editor.take();
        }
        c.send("also update the note");
        c.pump_until(|c| {
            lead.requests().len() > prompt_turn && c.screen().contains("Checking the greeting.")
        })
        .await;
        let sent = lead.requests();
        let message = serde_json::to_string(sent[prompt_turn].messages.last().unwrap()).unwrap();
        assert!(message.contains("also update the note"), "{message}");
        assert_eq!(journal(&fx, &sup).iter().filter(|e| matches!(e, JournalEntry::HumanMessage { text } if text == "also update the note")).count(), 1);
        assert_eq!(
            critic.requests().len(),
            usize::from(state == ReviewState::Closed)
        );
        side.release();
        c.idle().await;
        assert!(c.screen().contains("Updated the note."), "{}", c.screen());
        let reviews = critic.requests();
        assert_eq!(reviews.len(), 1 + usize::from(state == ReviewState::Closed));
        let reviewed = serde_json::to_string(&reviews.last().unwrap().messages).unwrap();
        assert!(
            reviewed.contains("later.txt") && reviewed.contains("also update the note"),
            "{reviewed}"
        );
        assert_eq!(
            reviewed.contains("find the greeting"),
            matches!(state, ReviewState::Open | ReviewState::Refused)
        );
        c.quit().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chat_before_review_is_reachable_while_the_sidekick_runs() {
        chat_while_a_sidekick_runs(ReviewState::Open).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_command_before_review_does_not_start_a_critic_call() {
        chat_while_a_sidekick_runs(ReviewState::Refused).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_command_does_not_ask_the_lead_again_about_a_task_it_left() {
        use crate::panel::tests::{brief, call, delegate, fixture, report};
        use crate::tests::{chat, end};
        use fusor_agent::{FakeProvider, HeldProvider};
        use fusor_protocol::task::{TaskId, TaskKind, TaskState};
        use serde_json::json;

        const REMINDER: &str = "These tasks wait for your decision";
        let fx = fixture();
        let write = |file: &str| {
            let input = json!({"file_path": file, "content": "new\n"});
            call(file, "Write", input)
        };
        let mut b = brief(TaskKind::Edit, "write done.txt", &["test -f done.txt"]);
        b.skip_critic = true;
        let mut script = delegate(&b);
        script.extend([
            end("waiting for t1"),
            end("leaving t1"),
            end("t1 can wait"),
            write("mine.txt"),
            end("wrote mine.txt"),
            end("t1 still waits"),
            end("shipped"),
            end("t1 is yours"),
        ]);
        let lead = Arc::new(HeldProvider::new(script));
        let side = Arc::new(FakeProvider::new(vec![
            write("done.txt"),
            call("r", "Report", report("wrote it")),
        ]));
        let critic = Arc::new(FakeProvider::new(vec![end(r#"{"findings":[]}"#)]));
        let (launch, sup) = with_critic(&fx, lead.clone(), side, critic.clone()).await;
        let mut c = chat(launch);
        let last = |lead: &HeldProvider| {
            let requests = lead.requests();
            serde_json::to_string(requests.last().unwrap().messages.last().unwrap()).unwrap()
        };

        // The lead hears of the task it has not decided, and leaves it.
        (0..5).for_each(|_| lead.release());
        c.send("write done.txt");
        c.pump_until(|c| lead.requests().len() == 5 && !c.app.busy)
            .await;
        assert!(last(&lead).contains(REMINDER));
        assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Review));

        // While the chat is idle.
        for _ in 0..2 {
            c.send("/shell");
            c.pump_until(|c| c.app.editor.text() == "/shell").await;
            c.app.editor.take();
            let since = std::time::Instant::now();
            c.pump_until(|c| {
                assert!(!c.app.busy && lead.requests().len() == 5);
                since.elapsed() >= Duration::from_millis(200)
            })
            .await;
        }

        // While the lead writes the answer that a review follows.
        (0..2).for_each(|_| lead.release());
        c.send("write mine.txt");
        c.pump_until(|_| lead.requests().len() == 8).await;
        assert!(last(&lead).contains(REMINDER));
        c.send("/shell");
        assert!(critic.requests().is_empty());
        lead.release();
        c.pump_until(|c| {
            assert_eq!(lead.requests().len(), 8);
            !c.app.busy
        })
        .await;
        assert_eq!(c.app.editor.text(), "/shell");
        assert_eq!(critic.requests().len(), 1);
        c.app.editor.take();

        // A command that runs is a new request, so the lead hears of the task again.
        (0..2).for_each(|_| lead.release());
        c.send("/ship");
        c.pump_until(|c| lead.requests().len() == 10 && !c.app.busy)
            .await;
        assert!(last(&lead).contains(REMINDER));
        c.quit().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn park_and_quit_before_review_does_not_start_a_critic_call() {
        chat_while_a_sidekick_runs(ReviewState::Quit).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chat_after_skip_does_not_wait_for_the_sidekick_to_show_the_answer() {
        chat_while_a_sidekick_runs(ReviewState::Skipped).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chat_after_a_closed_round_does_not_wait_for_the_sidekick_to_show_the_answer() {
        chat_while_a_sidekick_runs(ReviewState::Closed).await;
    }

    #[test]
    fn a_command_refused_beside_a_task_result_leaves_the_chat_idle_after_the_turn() {
        let e = crate::tests::env();
        let steer = Arc::new(Steering::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut a = crate::app::App::new(
            crate::status::Status::default(),
            None,
            tx,
            e.root.clone(),
            steer.clone(),
            Arc::new(fusor_agent::TurnInterrupt::new()),
            crate::editor::History::load(None),
        );
        for more in [false, true] {
            a.busy = true;
            steer.push("/shell".into());
            steer.take_to_resume(false).unwrap();
            a.on_live(LiveEvent::Refused {
                texts: vec!["/shell".into()],
                reason: "not supported yet".into(),
                waiting: false,
                more,
            });
            // Another message of the batch is still on its way.
            assert_eq!(steer.will_resume(), more);
            a.on_live(LiveEvent::Resumed);
            assert!(a.busy);
            a.on_live(LiveEvent::Paused(Pause::EndTurn));
            assert_eq!(a.busy, more);
        }
    }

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

    #[tokio::test]
    async fn text_queued_during_a_closing_capture_resumes_with_a_fresh_request() {
        use crate::tests::{end, env, launch};
        use fusor_agent::{CreatedSession, FakeProvider, Session, TurnOutcome, changes::Revision};
        use fusor_config::{ConfigPaths, StdFs, TrustState};
        use fusor_protocol::AgentRole;

        let e = env();
        std::fs::remove_dir(e.root.join(".git")).unwrap();
        let vars = [("HOME".to_owned(), e.base.join("home").display().to_string())].into();
        let paths = ConfigPaths::from_env(&vars, &e.root, &StdFs::new(&vars));
        let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
        let mut l = launch(&e, fake.clone(), None);
        let meta = l.cfg.meta(
            &e.root,
            &e.root,
            false,
            l.deps.clock.utc_now(),
            AgentRole::Lead,
            None,
        );
        l.deps.session = Some(
            CreatedSession::lead(&e.store, meta)
                .unwrap()
                .with_snapshots(paths, TrustState::Trusted, true),
        );
        let (inbox, user) = ChatInbox::new(None, None);
        let steer = inbox.steering();
        l.deps.inbox = Some(Arc::new(inbox));
        let mut session = Session::new(l.deps, l.cfg).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let edit = e.root.join("between");
        session.on_proposal(move |p| {
            let Revision::Snapshots { before, delta, .. } = p.revision else {
                panic!()
            };
            if p.goal == "first" {
                // TurnDone already happened, but chat is still busy. Its next
                // input goes through the queue and ChatInbox::resume_end.
                std::fs::write(&edit, "already present at second request").unwrap();
                steer.push("second".into());
                user.send(UserInput::Quit).unwrap();
            }
            tx.send((
                p.work,
                p.goal.to_owned(),
                before.reference.clone(),
                delta.changes.len(),
            ))
            .unwrap();
        });
        assert_eq!(
            session.run("first".into(), l.cancel).await,
            TurnOutcome::Completed { text: "two".into() }
        );
        let first = rx.try_recv().unwrap();
        let second = rx.try_recv().unwrap();
        assert_eq!(second.1, "second");
        assert_ne!(first.0, second.0);
        assert_ne!(first.2, second.2);
        assert_eq!(second.3, 0);
        assert_eq!(fake.requests().len(), 2);
    }

    #[tokio::test]
    async fn steering_and_a_later_request_never_share_a_resume() {
        let (inbox, _tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        let steer = inbox.steering();
        steer.push("continue".into());
        inbox.set_request_closing(true);
        steer.push("fresh".into());
        assert_eq!(steer.pending(), ["continue", "fresh"]);
        assert_eq!(
            inbox.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::steering("continue")])
        );
        inbox.set_request_closing(false);
        steer.resumed();
        assert!(steer.will_resume());
        assert!(inbox.at_safe_point().await.events.is_empty());
        inbox.set_request_closing(true);
        assert_eq!(
            inbox.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::human("fresh")])
        );
    }

    #[tokio::test]
    async fn steering_during_resumed_work_reaches_the_next_tool_boundary() {
        let (inbox, _tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        let steer = inbox.steering();
        steer.push("A".into());
        inbox.set_request_closing(true);
        steer.push("B".into());
        assert_eq!(
            inbox.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::steering("A")])
        );
        inbox.set_request_closing(false);
        steer.resumed();

        // The lead is working on A. Only B arrived during the capture.
        steer.push("C".into());
        assert_eq!(inbox.at_safe_point().await.events, [LeadEvent::human("C")]);
        assert_eq!(steer.pending(), ["B"]);
        inbox.set_request_closing(true);
        assert_eq!(
            inbox.wait(Pause::EndTurn, &cancel).await,
            Some(vec![LeadEvent::human("B")])
        );
        assert!(steer.pending().is_empty());
    }

    #[tokio::test]
    async fn queued_messages_go_at_the_safe_point_and_not_after_an_interrupt() {
        let (inbox, tx) = ChatInbox::new(None, None);
        let cancel = CancellationToken::new();
        let steer = inbox.steering();
        steer.push("a".into());
        assert_eq!(
            inbox.at_safe_point().await.events,
            vec![LeadEvent::human("a")]
        );
        assert!(steer.pending().is_empty());
        // After an interrupt the queue is the app's to take back; the next sent message
        // resumes.
        steer.push("b".into());
        tx.send(UserInput::Message("c".into())).unwrap();
        assert_eq!(
            inbox.wait(Pause::Interrupted, &cancel).await,
            Some(vec![LeadEvent::human("c")])
        );
        assert_eq!(steer.take_back(), ["b"]);
        // At an end of turn, a message queued while it waits resumes it.
        let waiting = tokio::spawn(async move {
            let got = inbox.wait(Pause::EndTurn, &cancel).await;
            (inbox, got)
        });
        tokio::task::yield_now().await;
        steer.push("d".into());
        let (_, got) = waiting.await.unwrap();
        assert_eq!(got, Some(vec![LeadEvent::steering("d")]));
        // The app is told the lead goes on, though the queue is empty.
        assert!(steer.pending().is_empty());
        assert!(steer.will_resume());
        steer.resumed();
        assert!(!steer.will_resume());
    }
}
