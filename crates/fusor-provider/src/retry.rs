//! The retry driver: runs a request until it succeeds or its error class says stop.

use std::future::Future;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fusor_protocol::Timestamp;

use crate::errors::{RetryAction, retry_action};
use crate::provider::ProviderError;

/// How hard to retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Backoff retries after the first attempt, in total, before giving up.
    pub max_backoff_attempts: u32,
    /// The first backoff's ceiling, each later one doubling it; also the shortest
    /// server-requested wait, so `retry-after: 0` cannot spin.
    pub base: Duration,
    /// The most any one backoff can be.
    pub cap: Duration,
    /// The most time one `with_retries` call spends on server-requested waits, in total.
    /// A wait that would pass it returns the error instead, so the caller can pause.
    pub max_wait: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_backoff_attempts: 8,
            base: Duration::from_secs(1),
            cap: Duration::from_secs(60),
            max_wait: Duration::from_secs(15 * 60),
        }
    }
}

impl RetryPolicy {
    /// Draw the wait for a backoff, numbered from one. A caller that owns
    /// an absolute deadline can check this delay before committing to retry.
    pub fn backoff(&self, n: u32) -> Duration {
        full_jitter(self.ceiling(n))
    }

    /// The ceiling of backoff number `n`, counted from 1: `min(cap, base * 2^(n-1))`.
    fn ceiling(&self, n: u32) -> Duration {
        let factor = 1u32.checked_shl(n.saturating_sub(1)).unwrap_or(u32::MAX);
        self.base.saturating_mul(factor).min(self.cap)
    }
}

/// The first wait for a rate limit with no reset time; each later one doubles it.
const UNKNOWN_RESET_FIRST: Duration = Duration::from_secs(60);
/// The longest wait for a rate limit with no reset time.
const UNKNOWN_RESET_CAP: Duration = Duration::from_secs(15 * 60);

/// The rate-limit waits of one `with_retries` call, against `max_wait`. Public so a
/// caller's `on_attempt` can track the same decisions and announce each wait.
#[derive(Debug, Clone, Copy, Default)]
pub struct RateLimitWaits {
    waited: Duration,
    unknown: u32,
}

impl RateLimitWaits {
    /// The wait for the next rate limit, or `None` when it would take the total past
    /// `p.max_wait`. A server's wait lasts at least `p.base`; with no reset time the
    /// waits run 1, 2, 4, 8 and then 15 minutes.
    pub fn next(&mut self, p: &RetryPolicy, retry_after: Option<Duration>) -> Option<Duration> {
        let d = match retry_after {
            Some(d) => d.max(p.base),
            None => {
                let factor = 1u32.checked_shl(self.unknown).unwrap_or(u32::MAX);
                UNKNOWN_RESET_FIRST
                    .saturating_mul(factor)
                    .min(UNKNOWN_RESET_CAP)
            }
        };
        if self.waited.saturating_add(d) > p.max_wait {
            return None;
        }
        self.waited += d;
        if retry_after.is_none() {
            self.unknown += 1;
        }
        Some(d)
    }
}

/// Time, injectable so retries can be tested without waiting.
#[async_trait]
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn utc_now(&self) -> Timestamp;
    async fn sleep(&self, d: Duration);
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

#[async_trait]
impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn utc_now(&self) -> Timestamp {
        Timestamp::now()
    }

    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d).await;
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use fake::FakeClock;

#[cfg(any(test, feature = "test-util"))]
mod fake {
    use std::sync::Mutex;

    use super::*;

    /// A clock whose `sleep` returns at once, advancing its time and recording the wait.
    #[derive(Debug)]
    pub struct FakeClock {
        start: Instant,
        utc_start: Timestamp,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl Default for FakeClock {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FakeClock {
        pub fn new() -> Self {
            Self {
                start: Instant::now(),
                utc_start: Timestamp::now(),
                sleeps: Mutex::new(Vec::new()),
            }
        }

        /// Every sleep so far, in order.
        pub fn sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().expect("lock").clone()
        }

        fn elapsed(&self) -> Duration {
            self.sleeps.lock().expect("lock").iter().sum()
        }
    }

    #[async_trait]
    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.start + self.elapsed()
        }

        fn utc_now(&self) -> Timestamp {
            let elapsed = fusor_protocol::timestamp::from_std(self.elapsed()).expect("in range");
            self.utc_start + elapsed
        }

        async fn sleep(&self, d: Duration) {
            self.sleeps.lock().expect("lock").push(d);
        }
    }
}

/// Runs `f` until it succeeds or its error's class says stop.
///
/// `on_attempt` is called once for every failed attempt, the last included, with the
/// error (whose `usage` is what that attempt was billed for) and the attempt number
/// counted from 1, before any wait. If it returns `Break`, no further attempt is made and
/// that attempt's error is returned, so a caller can stop on its own limits (a budget, a
/// failed log write). Backoff retries are bounded by
/// `max_backoff_attempts` and use full jitter. Rate-limit waits (see `RateLimitWaits`)
/// share one `max_wait` budget: a wait that would take the total past it returns the
/// `RateLimited` error at once, so the caller can pause.
pub async fn with_retries<T, F, Fut, A>(
    p: &RetryPolicy,
    clock: &dyn Clock,
    mut on_attempt: A,
    mut f: F,
) -> Result<T, ProviderError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
    A: FnMut(&ProviderError, u32) -> ControlFlow<()>,
{
    let mut attempt = 0u32;
    let mut backoffs = 0u32;
    let mut waits = RateLimitWaits::default();
    loop {
        attempt = attempt.saturating_add(1);
        let e = match f().await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        if on_attempt(&e, attempt).is_break() {
            return Err(e);
        }
        let wait = match retry_action(&e.class) {
            RetryAction::Pause | RetryAction::Fail => return Err(e),
            RetryAction::WaitFor(retry_after) => match waits.next(p, retry_after) {
                Some(d) => d,
                None => return Err(e),
            },
            RetryAction::Backoff if backoffs >= p.max_backoff_attempts => return Err(e),
            RetryAction::Backoff => {
                backoffs += 1;
                p.backoff(backoffs)
            }
        };
        tracing::debug!(attempt, class = ?e.class, ?wait, "retrying provider request");
        clock.sleep(wait).await;
    }
}

/// A uniformly random duration in `[0, ceiling]`.
fn full_jitter(ceiling: Duration) -> Duration {
    let nanos = u64::try_from(ceiling.as_nanos()).unwrap_or(u64::MAX);
    Duration::from_nanos(fastrand::u64(0..=nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceilings_double_to_the_cap() {
        let p = RetryPolicy::default();
        let got: Vec<u64> = (1..=8).map(|n| p.ceiling(n).as_secs()).collect();
        assert_eq!(got, vec![1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(p.ceiling(40), Duration::from_secs(60));
    }

    #[test]
    fn jitter_stays_within_its_ceiling() {
        let c = Duration::from_millis(5);
        assert!((0..1000).all(|_| full_jitter(c) <= c));
        assert_eq!(full_jitter(Duration::ZERO), Duration::ZERO);
    }
}
