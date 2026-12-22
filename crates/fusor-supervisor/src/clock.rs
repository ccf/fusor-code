//! A step's wall clock (Ruling 44): it runs only while a task of the step is Running with the
//! sidekick slot or in Gates, and no sidekick of the step has an approval pending; it stops
//! in every other state. `Supervisor::sync_clock` applies that rule after every change.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fusor_provider::retry::Clock;

/// The wall clock of one step, against the step's budget.
pub struct StepClock {
    clock: Arc<dyn Clock>,
    budget: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Time run before the current stretch.
    banked: Duration,
    /// When the current stretch started, if the clock is running.
    since: Option<Instant>,
    /// Time added by a budget raise.
    extra: Duration,
    suspended: bool,
    restart: bool,
}

impl StepClock {
    /// A stopped clock with `budget` to spend.
    pub fn new(clock: Arc<dyn Clock>, budget: Duration) -> StepClock {
        StepClock {
            clock,
            budget,
            state: Mutex::new(State::default()),
        }
    }

    /// Starts the clock; a running clock keeps running.
    pub fn start(&self) {
        let now = self.clock.now();
        let mut s = self.lock();
        if s.suspended {
            s.restart = true;
        } else if s.since.is_none() {
            s.since = Some(now);
        }
    }

    /// Stops the clock, banking the stretch that ran; a stopped clock stays stopped.
    pub fn stop(&self) {
        let now = self.clock.now();
        let mut s = self.lock();
        s.restart = false;
        if let Some(since) = s.since.take() {
            s.banked += now.saturating_duration_since(since);
        }
    }

    /// Hold the takeover clock through preview and both attempts, including
    /// any intervening calls that would otherwise restart it. Dropping the
    /// future on an interrupt releases the hold too.
    pub(crate) fn suspend(&self) -> Option<Suspension<'_>> {
        let mut s = self.lock();
        if s.suspended {
            return None;
        }
        s.suspended = true;
        s.restart = s.since.is_some();
        if let Some(since) = s.since.take() {
            s.banked += self.clock.now().saturating_duration_since(since);
        }
        Some(Suspension(self))
    }

    /// Whether the clock is running.
    pub fn running(&self) -> bool {
        self.lock().since.is_some()
    }

    /// The time the step has run so far.
    pub fn elapsed(&self) -> Duration {
        let now = self.clock.now();
        let s = self.lock();
        s.banked
            + s.since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    /// The step's remaining time; zero once the budget is spent.
    pub fn remaining(&self) -> Duration {
        let extra = self.lock().extra;
        (self.budget + extra).saturating_sub(self.elapsed())
    }

    /// The step's budget, raises included.
    pub fn limit(&self) -> Duration {
        self.budget + self.lock().extra
    }

    /// Adds `d` to the step's budget (a raise).
    pub fn extend(&self, d: Duration) {
        self.lock().extra += d;
    }

    /// Bank a completed interval from the journal without starting the clock.
    pub(crate) fn add_elapsed(&self, d: Duration) {
        self.lock().banked += d;
    }

    /// Whether the budget is spent.
    pub fn expired(&self) -> bool {
        self.remaining().is_zero()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct Suspension<'a>(&'a StepClock);

impl Drop for Suspension<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.suspended = false;
        if s.restart {
            s.since = Some(self.0.clock.now());
        }
    }
}

#[cfg(test)]
mod tests {
    use fusor_provider::retry::FakeClock;

    use super::*;

    #[tokio::test]
    async fn runs_only_while_started() {
        let fake = Arc::new(FakeClock::new());
        let c = StepClock::new(fake.clone(), Duration::from_secs(10));
        fake.sleep(Duration::from_secs(3)).await;
        assert_eq!(c.elapsed(), Duration::ZERO);
        c.start();
        fake.sleep(Duration::from_secs(4)).await;
        c.stop();
        fake.sleep(Duration::from_secs(100)).await;
        assert_eq!(c.elapsed(), Duration::from_secs(4));
        assert_eq!(c.remaining(), Duration::from_secs(6));
        c.start();
        fake.sleep(Duration::from_secs(7)).await;
        assert!(c.expired());
        assert_eq!(c.remaining(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_raise_extends_the_budget() {
        let fake = Arc::new(FakeClock::new());
        let c = StepClock::new(fake.clone(), Duration::from_secs(10));
        c.start();
        fake.sleep(Duration::from_secs(12)).await;
        assert!(c.expired());
        c.extend(Duration::from_secs(10));
        assert!(!c.expired());
        assert_eq!(c.remaining(), Duration::from_secs(8));
    }
}
