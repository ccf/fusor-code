//! A plan stop closes new delegation for its cause until the person acts.
//! The run keeps the stops even after a task is cancelled or delegation reopens.

use std::collections::BTreeSet;
#[cfg(feature = "test-util")]
use std::sync::Arc;

use fusor_agent::LeadEvent;
#[cfg(feature = "test-util")]
use fusor_agent::ScanningProvider;
#[cfg(feature = "test-util")]
use fusor_protocol::ProviderId;
use fusor_protocol::journal::{JournalEntry, PlanAnswer, PlanCause};
use fusor_protocol::task::TaskId;
use fusor_provider::Access;
#[cfg(feature = "test-util")]
use fusor_provider::Provider;

use crate::supervisor::{State, Supervisor, lock};

/// A snapshot for the chat. Each stop advances `seq`, including a late stop
/// from a session still running on the plan after the person chose the key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanStops {
    pub seq: u64,
    pub closed: Vec<PlanCause>,
    pub stops: Vec<(TaskId, PlanCause)>,
    pub on_key: bool,
}

/// The first cause and each affected task in stop order, with its own cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStopReport {
    pub cause: PlanCause,
    pub tasks: Vec<(TaskId, PlanCause)>,
}

/// Live state of this run only. The oldest outstanding cause explains a refusal.
#[derive(Debug, Default)]
pub(crate) struct PlanState {
    closed: Vec<PlanCause>,
    stops: Vec<(TaskId, PlanCause)>,
    seq: u64,
    on_key: bool,
}

impl PlanState {
    pub(crate) fn stop(&mut self, task: TaskId, cause: PlanCause) -> bool {
        self.stops.push((task, cause));
        self.seq += 1;
        if !self.on_key && !self.closed.contains(&cause) {
            self.closed.push(cause);
        }
        !self.closed.is_empty()
    }

    fn refuses(&self, sidekick: Access) -> Option<PlanCause> {
        match sidekick {
            Access::Plan => self.closed.first().copied(),
            Access::Metered => None,
        }
    }

    /// True only for the transition from closed to open.
    fn reopen(&mut self, cause: PlanCause) -> bool {
        let was_closed = !self.closed.is_empty();
        self.closed.retain(|&c| c != cause);
        was_closed && self.closed.is_empty()
    }

    #[cfg(any(test, feature = "test-util"))]
    fn key_chosen(&mut self) -> bool {
        self.on_key = true;
        let was_closed = !self.closed.is_empty();
        self.closed.clear();
        was_closed
    }

    pub(crate) fn report(&self) -> Option<PlanStopReport> {
        let &(_, cause) = self.stops.first()?;
        let mut seen = BTreeSet::new();
        let tasks = self
            .stops
            .iter()
            .copied()
            .filter(|&(id, _)| seen.insert(id))
            .collect();
        Some(PlanStopReport { cause, tasks })
    }

    fn view(&self) -> PlanStops {
        PlanStops {
            seq: self.seq,
            closed: self.closed.clone(),
            stops: self.stops.clone(),
            on_key: self.on_key,
        }
    }
}

impl Supervisor {
    /// Whether delegation is open for this session, before any per-task checks.
    pub fn accepting_tasks(&self) -> bool {
        let st = lock(&self.state);
        st.stopped.is_none() && st.plan_access.closed.is_empty() && !st.policy_blocked
    }

    pub fn plan_stops(&self) -> PlanStops {
        lock(&self.state).plan_access.view()
    }

    /// Check before admission and again under the lock that claims the task.
    pub(crate) fn plan_refusal(&self, st: &State) -> Result<(), String> {
        let provider = lock(&self.providers)
            .get(self.sidekick.model.provider)
            .map_err(|e| e.to_string())?;
        let why = match st.plan_access.refuses(provider.access()) {
            None => return Ok(()),
            Some(PlanCause::SignInEnded) => "ChatGPT sign-in ended.",
            Some(PlanCause::PlanLimit) => {
                "ChatGPT plan limit reached: the person's plan allowance, or the limit they set for Fusor."
            }
        };
        Err(format!(
            "{why} The sidekick cannot run until the person acts. Do the work yourself."
        ))
    }

    /// The lead's stop is recorded but does not close delegation.
    pub fn record_lead_plan_stop(&self, cause: PlanCause) -> Result<(), String> {
        self.journal(&JournalEntry::PlanAccessStopped {
            cause,
            tasks: vec![],
        })
        .map_err(|s| s.message())
    }

    /// Record a dismissal without changing delegation.
    pub fn record_plan_answer(&self, cause: PlanCause, answer: PlanAnswer) -> Result<(), String> {
        self.journal(&JournalEntry::PlanAccessAnswer { cause, answer })
            .map_err(|s| s.message())
    }

    /// Answer just this cause. An open delegation accepts new tasks, leaving
    /// the paused ones to the lead. A dismissal is `record_plan_answer`'s and
    /// the key choice is `use_openai_key`'s: neither reopens here.
    pub fn reopen_plan_delegation(
        &self,
        cause: PlanCause,
        answer: PlanAnswer,
    ) -> Result<(), String> {
        if matches!(answer, PlanAnswer::NotNow | PlanAnswer::UseKey) {
            return Err("this answer does not reopen plan delegation".into());
        }
        let mut st = lock(&self.state);
        self.append(&mut st, &JournalEntry::PlanAccessAnswer { cause, answer })
            .map_err(|s| s.message())?;
        if st.plan_access.reopen(cause) {
            self.delegation_open(&mut st, "");
        }
        Ok(())
    }

    /// Only a confirmed, journalled choice changes the provider of future
    /// OpenAI sessions. Running sessions retain their original client.
    ///
    /// Behind `test-util` until the chat's confirmed caller and its guard exist
    /// (sign-in step 4g): no production build can move OpenAI to the key.
    #[cfg(feature = "test-util")]
    pub fn use_openai_key(
        &self,
        cause: PlanCause,
        provider: Arc<dyn Provider>,
    ) -> Result<(), String> {
        if provider.id() != ProviderId::OpenAi || provider.access() != Access::Metered {
            return Err("expected a metered OpenAI provider".into());
        }
        let model = &self.sidekick.model;
        if model.provider == ProviderId::OpenAi && self.prices.lookup_ref(model).is_none() {
            return Err(format!("no price for the sidekick model {model}"));
        }
        // There must be a plan to leave. No entry is a plan lead whose sidekicks
        // are elsewhere.
        let current = lock(&self.providers).get(ProviderId::OpenAi);
        if current.is_ok_and(|p| p.access() == Access::Metered) {
            return Err("OpenAI requests already use an API key".into());
        }
        let mut st = lock(&self.state);
        self.append(
            &mut st,
            &JournalEntry::PlanAccessAnswer {
                cause,
                answer: PlanAnswer::UseKey,
            },
        )
        .map_err(|s| s.message())?;
        let scanned = Arc::new(ScanningProvider {
            inner: provider,
            scanner: self.scanner.clone(),
        });
        {
            let mut providers = lock(&self.providers);
            *providers = std::mem::take(&mut *providers).with(scanned);
        }
        if st.plan_access.key_chosen() {
            let paused = st
                .tasks
                .values()
                .any(|t| t.live() && t.paused.as_ref().and_then(PlanCause::of).is_some());
            let note = if paused {
                ", on the person's API key. A paused task stays paused; cancel it and delegate again to redo its work."
            } else {
                ", on the person's API key."
            };
            self.delegation_open(&mut st, note);
        }
        Ok(())
    }

    fn delegation_open(&self, st: &mut State, note: &str) {
        self.queue(st, LeadEvent::runtime(format!(
            "<fusor_event kind=\"delegation\" status=\"open\">\nthe person acted: new tasks are accepted again{note}\n</fusor_event>"
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_protocol::journal::PlanCause::{PlanLimit, SignInEnded};
    use fusor_protocol::task::TaskId;
    use fusor_provider::Access::{Metered, Plan};

    #[test]
    fn each_cause_closes_delegation_and_the_refusal_names_the_first() {
        let mut state = PlanState::default();
        assert_eq!(state.report(), None);
        assert!(state.stop(TaskId(1), PlanLimit));
        assert!(state.stop(TaskId(2), SignInEnded));
        assert_eq!(state.refuses(Plan), Some(PlanLimit));
        let tasks = vec![(TaskId(1), PlanLimit), (TaskId(2), SignInEnded)];
        assert_eq!(state.view().seq, 2);
        assert_eq!(state.view().stops, tasks);
        assert_eq!(
            state.report(),
            Some(PlanStopReport {
                cause: PlanLimit,
                tasks
            })
        );
        assert!(state.stop(TaskId(3), PlanLimit));
        assert_eq!(state.view().closed, [PlanLimit, SignInEnded]);
        assert_eq!(state.view().seq, 3);
        state.stop(TaskId(3), PlanLimit);
        assert_eq!(state.view().seq, 4);
        assert_eq!(state.report().unwrap().tasks.len(), 3);
    }

    #[test]
    fn a_metered_sidekick_is_never_refused() {
        let mut state = PlanState::default();
        state.stop(TaskId(1), PlanLimit);
        assert_eq!(state.refuses(Metered), None);
    }

    #[test]
    fn a_reopen_opens_and_keeps_the_list() {
        let mut state = PlanState::default();
        state.stop(TaskId(1), PlanLimit);
        assert!(state.reopen(PlanLimit));
        assert_eq!(state.refuses(Plan), None);
        assert_eq!(state.report().unwrap().tasks, [(TaskId(1), PlanLimit)]);
        assert!(!state.reopen(PlanLimit));
        assert!(state.stop(TaskId(2), PlanLimit));
        assert_eq!(state.view().seq, 2);
        assert_eq!(state.refuses(Plan), Some(PlanLimit));
    }

    #[test]
    fn a_reopen_of_one_cause_leaves_the_other_closed() {
        for [first, second] in [[SignInEnded, PlanLimit], [PlanLimit, SignInEnded]] {
            let mut state = PlanState::default();
            state.stop(TaskId(1), first);
            state.stop(TaskId(2), second);
            assert_eq!(state.refuses(Plan), Some(first));
            assert!(!state.reopen(PlanLimit));
            assert_eq!(state.refuses(Plan), Some(SignInEnded));
            assert!(state.reopen(SignInEnded));
            assert_eq!(state.refuses(Plan), None);
        }
    }

    #[test]
    fn after_the_key_a_stop_is_listed_and_closes_nothing() {
        let mut state = PlanState::default();
        state.stop(TaskId(1), PlanLimit);
        state.stop(TaskId(2), SignInEnded);
        assert!(state.key_chosen());
        assert!(!state.key_chosen());
        assert!(!state.stop(TaskId(3), PlanLimit));
        assert!(state.view().on_key);
        assert_eq!(state.refuses(Plan), None);
        assert_eq!(state.report().unwrap().tasks[2], (TaskId(3), PlanLimit));
    }
}
