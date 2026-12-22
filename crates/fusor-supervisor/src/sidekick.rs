//! The sidekick's model, which a person may change while the session runs.
//!
//! An attempt takes one snapshot of the [`Choice`] in the lock block that marks its session
//! live, and runs on it to its end. The next attempt of any task, a retry included, takes the
//! choice in force then. Limits, routing and permissions stay as launched.
//!
//! The locks are taken in this order: the state, the sidekick, the providers. None is held
//! across an await.

use std::fmt;
use std::sync::Arc;

use fusor_agent::ScanningProvider;
use fusor_protocol::task::TaskState;
use fusor_protocol::{AgentRole, CacheIntent, Effort, LogEvent, ModelRef, ProviderId};
use fusor_provider::{Destination, Provider};

use crate::supervisor::{State, Stopped, Supervisor, lock};

/// What a new attempt runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub model: ModelRef,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
}

/// A person's change of the sidekick.
#[derive(Clone)]
pub struct SidekickChange {
    pub model: ModelRef,
    /// The client for the model's provider. Used only when the supervisor has none for that
    /// provider, so a change never undoes the choice of an API key over a plan.
    pub provider: Option<Arc<dyn Provider>>,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    /// Written to the record as given.
    pub fusion: Option<String>,
    pub profile: Option<String>,
    /// A person confirmed this change. One to another destination than the sidekick's now is
    /// refused without it.
    pub confirmed: bool,
}

/// Some of the session's tasks, and what they run on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCount {
    pub count: u32,
    /// The models of those tasks' attempts, each once, in the tasks' order.
    pub models: Vec<ModelRef>,
}

impl TaskCount {
    fn add(&mut self, model: &ModelRef) {
        self.count += 1;
        if !self.models.contains(model) {
            self.models.push(model.clone());
        }
    }
}

/// The tasks a change of the sidekick finds. Each keeps the model it has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCounts {
    /// The attempt runs, or waits for the lead's decision.
    pub in_progress: TaskCount,
    /// The attempt waits out a provider's rate limit.
    pub waiting: TaskCount,
    /// The provider paused the task, for a cause only a person can remove.
    pub paused: TaskCount,
}

/// Why the sidekick was not changed. Nothing else changed either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeRefused {
    /// The supervisor has stopped, with its message.
    Stopped(String),
    /// The run is ending.
    Ending,
    NoPrice(ModelRef),
    /// The model is at another destination, and no person confirmed it.
    Unconfirmed,
    /// Neither the supervisor nor the change has a client for the provider.
    NoClient(ProviderId),
    /// The client given is not for this provider, the model's.
    WrongClient(ProviderId),
    /// The change could not be written to the lead's log.
    Record(String),
}

impl fmt::Display for ChangeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped(why) => f.write_str(why),
            Self::Ending => f.write_str("the run is ending"),
            Self::NoPrice(model) => write!(f, "no price for {model}"),
            Self::Unconfirmed => {
                f.write_str("sending the sidekick's work to a new destination was not confirmed")
            }
            Self::NoClient(provider) => write!(f, "no client for provider {}", provider.as_str()),
            Self::WrongClient(provider) => {
                write!(
                    f,
                    "the client given is not for provider {}",
                    provider.as_str()
                )
            }
            Self::Record(why) => write!(f, "writing the change to the session log failed: {why}"),
        }
    }
}

impl std::error::Error for ChangeRefused {}

impl Supervisor {
    /// The model an attempt that starts now would run on.
    pub fn sidekick_model(&self) -> ModelRef {
        lock(&self.sidekick).model.clone()
    }

    /// The effort an attempt that starts now would ask for.
    pub fn sidekick_effort(&self) -> Effort {
        lock(&self.sidekick).effort
    }

    /// The tasks a change made now would find.
    pub fn task_counts(&self) -> TaskCounts {
        Self::counts(&lock(&self.state))
    }

    /// Changes the sidekick for every attempt that starts from now, and returns the tasks it
    /// found. The model in use is no change: nothing is written, its effort included.
    ///
    /// The state stays locked from the first check to the last write, so no attempt can take
    /// its snapshot between the record and the change it describes. The record is one short
    /// synced line, as each journal entry written under this lock is.
    pub fn change_sidekick(&self, change: SidekickChange) -> Result<TaskCounts, ChangeRefused> {
        let mut st = lock(&self.state);
        if let Some(why) = &st.stopped {
            return Err(ChangeRefused::Stopped(Stopped(why.clone()).message()));
        }
        if st.end.ending {
            return Err(ChangeRefused::Ending);
        }
        let from = self.sidekick_model();
        let SidekickChange {
            model,
            provider,
            effort,
            cache_intent,
            fusion,
            profile,
            confirmed,
        } = change;
        if model == from {
            return Ok(Self::counts(&st));
        }
        if self.prices.lookup_ref(&model).is_none() {
            return Err(ChangeRefused::NoPrice(model));
        }
        if !confirmed && Destination::of(&model) != Destination::of(&from) {
            return Err(ChangeRefused::Unconfirmed);
        }
        let held = lock(&self.providers).get(model.provider).is_ok();
        let install = match provider {
            _ if held => None,
            None => return Err(ChangeRefused::NoClient(model.provider)),
            Some(p) if p.id() != model.provider => {
                return Err(ChangeRefused::WrongClient(model.provider));
            }
            Some(p) => Some(p),
        };
        let record = LogEvent::ModelSwitch {
            role: AgentRole::Sidekick,
            from: Some(from),
            to: model.clone(),
            fusion,
            profile,
            prompt_tokens: 0,
            estimate_usd: None,
            confirmed,
        };
        self.store
            .append(self.lead.lock(), &record)
            .map_err(|e| ChangeRefused::Record(e.to_string()))?;

        // Only memory from here on, so nothing can fail halfway.
        let was_closed = self.plan_refusal(&st).is_err();
        if let Some(inner) = install {
            self.install_provider(inner);
        }
        *lock(&self.sidekick) = Choice {
            model: model.clone(),
            effort,
            cache_intent,
        };
        if was_closed && self.plan_refusal(&st).is_ok() {
            self.delegation_open(&mut st, &format!(", on the sidekick {model}."));
        }
        Ok(Self::counts(&st))
    }

    /// Adds a client, or replaces the one for its provider. Every sidekick request is
    /// scanned, whoever built the client (Ruling S10).
    pub(crate) fn install_provider(&self, inner: Arc<dyn Provider>) {
        let scanned = Arc::new(ScanningProvider {
            inner,
            scanner: self.scanner.clone(),
        });
        let mut providers = lock(&self.providers);
        *providers = std::mem::take(&mut *providers).with(scanned);
    }

    /// A task between two attempts, or before its first, is in no group: its next attempt
    /// takes the sidekick in use then. One its provider stopped has no next attempt, and is
    /// paused from the moment its session ends.
    fn counts(st: &State) -> TaskCounts {
        let mut counts = TaskCounts::default();
        for t in st.tasks.values().filter(|t| t.live()) {
            let Some(model) = &t.model else { continue };
            let group = match t.state {
                TaskState::Waiting if t.cx.saved == Some(TaskState::Running) => &mut counts.waiting,
                TaskState::Running if t.paused.is_some() => &mut counts.paused,
                TaskState::Running | TaskState::LeadDecision if t.session_live => {
                    &mut counts.in_progress
                }
                _ => continue,
            };
            group.add(model);
        }
        counts
    }
}
