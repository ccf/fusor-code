//! Spend meters: one per session, step, task share or attempt, chained to the session's
//! ceiling (Ruling 57).

use std::sync::{Arc, Mutex, MutexGuard};

use fusor_protocol::Usage;
use rust_decimal::Decimal;

/// Spend in USD against an optional limit. A charge counts on every meter up the chain, and
/// a meter is exhausted when it or any meter above it is at its limit.
#[derive(Debug)]
pub struct SpendMeter {
    state: Mutex<State>,
    parent: Option<Arc<SpendMeter>>,
}

#[derive(Debug)]
struct State {
    spent: Decimal,
    direct: Decimal,
    limit: Option<Decimal>,
    has_plan: bool,
    partial: bool,
    usage: Usage,
}

impl SpendMeter {
    pub fn new(limit: Option<Decimal>, parent: Option<Arc<SpendMeter>>) -> Self {
        Self {
            state: Mutex::new(State {
                spent: Decimal::ZERO,
                direct: Decimal::ZERO,
                limit,
                has_plan: false,
                partial: false,
                usage: Usage::default(),
            }),
            parent,
        }
    }

    /// Adds `usd` to this meter and every meter above it.
    pub fn charge(&self, usd: Decimal) {
        self.charge_with_usage(usd, None);
    }

    /// Count reported tokens along the same chain as dollars, even for a zero
    /// charge. A checkpoint with only a dollar amount supplies no token count.
    pub fn charge_with_usage(&self, usd: Decimal, usage: Option<&Usage>) {
        self.add(usd, usage, true);
    }

    fn add(&self, usd: Decimal, usage: Option<&Usage>, direct: bool) {
        {
            let mut state = self.lock();
            if direct {
                state.direct += usd;
            }
            state.spent += usd;
            if let Some(usage) = usage {
                state.usage.add(usage);
            }
        }
        if let Some(p) = &self.parent {
            p.add(usd, usage, false);
        }
    }

    /// Dollars, plan coverage and reported token totals from one reading.
    /// Providers can return all zeros when no counts are available.
    pub fn totals(&self) -> (Decimal, bool, Option<Usage>) {
        let state = self.lock();
        let u = state.usage;
        let known = u.prompt_tokens() > 0 || u.output > 0 || u.thinking.unwrap_or_default() > 0;
        (state.spent, state.has_plan, known.then_some(u))
    }

    /// Record plan usage here and on every meter above, without charging anything.
    pub fn mark_plan(&self) {
        self.lock().has_plan = true;
        if let Some(p) = &self.parent {
            p.mark_plan();
        }
    }

    /// Whether any attempt under this meter was covered by the plan.
    pub fn has_plan(&self) -> bool {
        self.lock().has_plan
    }

    /// The displayed amount excludes an unknown charge. This flag has no
    /// effect on the totals or the budget.
    pub fn mark_partial(&self) {
        self.lock().partial = true;
        if let Some(parent) = &self.parent {
            parent.mark_partial();
        }
    }

    pub fn is_partial(&self) -> bool {
        self.lock().partial
    }

    /// Everything charged to this meter, through it or through a meter below it.
    pub fn spent(&self) -> Decimal {
        self.lock().spent
    }

    /// Charges made here, excluding every child meter. One reading avoids
    /// observing a concurrent child charge halfway through propagation.
    pub fn direct_spend(&self) -> Decimal {
        self.lock().direct
    }

    /// The meter above this one, if any.
    pub fn parent(&self) -> Option<&Arc<SpendMeter>> {
        self.parent.as_ref()
    }

    /// This meter's own limit.
    pub fn limit(&self) -> Option<Decimal> {
        self.lock().limit
    }

    /// Concurrent requests cannot reserve a share of a finite ceiling.
    pub(crate) fn capped(&self) -> bool {
        self.limit().is_some() || self.parent().is_some_and(|p| p.capped())
    }

    /// Whether this meter or any meter above it is at its limit.
    pub fn exhausted(&self) -> bool {
        let own = {
            let s = self.lock();
            s.limit.is_some_and(|l| s.spent >= l)
        };
        own || self.parent.as_ref().is_some_and(|p| p.exhausted())
    }

    /// Raises this meter's limit by `usd`. A meter without a limit keeps none.
    pub fn raise(&self, usd: Decimal) {
        if let Some(l) = &mut self.lock().limit {
            *l += usd;
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn token_totals_are_unknown_until_any_count_is_positive() {
        let empty = Usage::default();
        for usage in [
            Usage { input: 1, ..empty },
            Usage { output: 1, ..empty },
            Usage {
                cache_read: 1,
                ..empty
            },
            Usage::with_write(fusor_protocol::CacheTier::M5, 1),
            Usage {
                thinking: Some(1),
                ..empty
            },
        ] {
            let step = Arc::new(SpendMeter::new(None, None));
            let attempt = SpendMeter::new(None, Some(step.clone()));
            attempt.charge(Decimal::ONE);
            assert_eq!(step.totals().2, None);
            attempt.charge_with_usage(Decimal::ZERO, Some(&empty));
            assert_eq!(step.totals().2, None);
            let zero = Usage {
                thinking: Some(0),
                ..empty
            };
            attempt.charge_with_usage(Decimal::ZERO, Some(&zero));
            assert_eq!(step.totals().2, None);
            attempt.charge_with_usage(Decimal::ZERO, Some(&usage));
            attempt.charge_with_usage(Decimal::ZERO, Some(&empty));
            let mut expected = zero;
            expected.add(&usage);
            assert_eq!(step.totals(), (Decimal::ONE, false, Some(expected)));
        }
    }

    #[test]
    fn charge_adds_up_the_chain_and_any_limit_exhausts() {
        let session = Arc::new(SpendMeter::new(Some(d("1.00")), None));
        let step = Arc::new(SpendMeter::new(Some(d("5.00")), Some(session.clone())));
        let attempt = SpendMeter::new(None, Some(step.clone()));
        attempt.charge(d("0.60"));
        assert_eq!(attempt.spent(), d("0.60"));
        assert_eq!(step.spent(), d("0.60"));
        assert_eq!(session.spent(), d("0.60"));
        assert!(!attempt.exhausted());
        // The session's ceiling, not the step's own limit, is reached first.
        session.charge(d("0.40"));
        assert_eq!(session.direct_spend(), d("0.40"));
        assert_eq!(attempt.direct_spend(), d("0.60"));
        assert!(session.exhausted());
        assert!(step.exhausted());
        assert!(attempt.exhausted());
        assert_eq!(step.spent(), d("0.60"));
    }

    #[test]
    fn the_plan_flag_goes_up_the_chain_and_never_exhausts_a_meter() {
        let session = Arc::new(SpendMeter::new(Some(d("1.00")), None));
        let step = Arc::new(SpendMeter::new(Some(d("5.00")), Some(session.clone())));
        let attempt = SpendMeter::new(Some(d("0.01")), Some(step.clone()));
        let meters = [&attempt, step.as_ref(), session.as_ref()];
        for meter in meters {
            assert!(!meter.has_plan());
            assert!(!meter.exhausted());
        }
        for _ in 0..2 {
            attempt.mark_plan();
            for meter in meters {
                assert!(meter.has_plan());
                assert_eq!(meter.spent(), Decimal::ZERO);
                assert!(!meter.exhausted());
            }
        }

        let zero = SpendMeter::new(Some(Decimal::ZERO), Some(session));
        assert!(!zero.has_plan());
        assert!(zero.exhausted());
        zero.mark_plan();
        assert!(zero.has_plan());
        assert!(zero.exhausted());
        assert_eq!(zero.spent(), Decimal::ZERO);
        zero.raise(d("0.01"));
        assert!(!zero.exhausted());
    }

    #[test]
    fn raise_lifts_the_limit_and_no_limit_stays_none() {
        let m = SpendMeter::new(Some(d("0.10")), None);
        m.charge(d("0.10"));
        assert!(m.exhausted());
        m.raise(d("0.05"));
        assert!(!m.exhausted());
        assert_eq!(m.limit(), Some(d("0.15")));
        let free = SpendMeter::new(None, None);
        free.raise(d("1"));
        assert_eq!(free.limit(), None);
    }
}
