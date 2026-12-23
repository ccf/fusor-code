//! The sidekick's model and effort, which a person may change while the session runs.
//!
//! An attempt takes one snapshot of the [`Choice`] in the lock block that marks its session
//! live, and runs on it to its end. The next attempt of any task, a retry included, takes the
//! choice in force then. A change also starts a new attempt of each task it frees from a
//! rate limit or a provider's pause. A change of the effort alone starts none. Limits, routing
//! and permissions stay as launched.
//!
//! The locks are taken in this order: the state, the sidekick, the providers. None is held
//! across an await.

use std::fmt;
use std::sync::Arc;

use fusor_agent::{LeadEvent, ScanningProvider};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{
    AgentRole, CacheIntent, ContentBlock, Effort, ErrorClass, LogEvent, ModelRef, ProviderId,
};
use fusor_provider::{Destination, Provider};
use fusor_store::LogRecord;

use crate::events;
use crate::machine::Event;
use crate::supervisor::{MoveError, State, Stopped, Supervisor, lock};
use crate::task::Task;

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
    /// The lead in use. After None its destination is the one known to the person.
    pub lead: ModelRef,
    /// The client for the model's provider. Used only when the supervisor has none for that
    /// provider, so a change never undoes the choice of an API key over a plan.
    pub provider: Option<Arc<dyn Provider>>,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    /// Written to the record as given.
    pub fusion: Option<String>,
    pub profile: Option<String>,
    /// A person confirmed this change. One to another destination than the sidekick's now, or
    /// after None than the lead's, is refused without it.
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

/// Tasks their provider holds up, by what a change of the sidekick does to them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    /// The change removes what holds them up: each starts a new attempt on the new sidekick,
    /// without using one of its attempts.
    pub restarts: TaskCount,
    /// The cause is still there, or the new sidekick is on a plan that has stopped. Each
    /// stays as it is, with the model it has.
    pub stays: TaskCount,
}

/// The tasks a change of the sidekick to one model finds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCounts {
    /// The attempt runs, or waits for the lead's decision. It finishes on its own model.
    pub in_progress: TaskCount,
    /// The attempt waits out a provider's rate limit.
    pub waiting: Held,
    /// The provider paused the task, for a cause only a person can remove.
    pub paused: Held,
}

/// A change that was made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changed {
    /// The tasks the change found, and what it did to them. Empty when `stopped` is set:
    /// the stop parked every task, and none was restarted.
    pub tasks: TaskCounts,
    /// The supervisor stopped while the change moved its tasks, with its message. The
    /// sidekick is changed all the same.
    pub stopped: Option<String>,
}

/// Why the sidekick was not changed. Nothing else changed either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeRefused {
    /// The supervisor has stopped, with its message.
    Stopped(String),
    /// The run is ending.
    Ending,
    /// These tasks are unfinished, so the sidekick cannot be dropped.
    Busy(Vec<TaskId>),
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
            Self::Busy(tasks) => {
                let names: Vec<_> = tasks.iter().map(TaskId::to_string).collect();
                let verb = if names.len() == 1 { "is" } else { "are" };
                write!(f, "{} {verb} not finished", names.join(", "))
            }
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
    /// The sidekick, or `None` once the person chose to have none.
    pub fn sidekick(&self) -> Option<ModelRef> {
        let st = lock(&self.state);
        (!st.no_sidekick).then(|| self.sidekick_model())
    }

    /// The model an attempt that starts now would run on, or the last one chosen before None.
    pub fn sidekick_model(&self) -> ModelRef {
        lock(&self.sidekick).model.clone()
    }

    /// The effort an attempt that starts now would ask for.
    pub fn sidekick_effort(&self) -> Effort {
        lock(&self.sidekick).effort
    }

    /// The tasks a change to `next` made now would find, and what it would do to them. A
    /// change to the model in use restarts none.
    pub fn task_counts(&self, next: &ModelRef) -> TaskCounts {
        counts(&self.found(&lock(&self.state), next))
    }

    /// Whether this run still takes a change, for a caller that asks a person first.
    pub fn can_change_sidekick(&self) -> Result<(), ChangeRefused> {
        still_open(&lock(&self.state))
    }

    /// The tasks that keep None from being chosen: every one still to finish or cancel, with
    /// those that wait for the lead. One pending reconciliation cannot move, and is left out.
    pub fn unfinished(&self) -> Vec<TaskId> {
        unfinished(&lock(&self.state))
    }

    /// Closes delegation to new tasks until a sidekick is picked, and tells the lead. The
    /// supervisor goes on: finished work can still land, and what the lead may do itself stays
    /// as it was. Refused while a task is unfinished. Chosen again it changes nothing.
    ///
    /// The state stays locked from the check to the last write, as in [`change_sidekick`], so
    /// a task that starts at the same moment is either found here or refused.
    ///
    /// [`change_sidekick`]: Self::change_sidekick
    pub fn choose_no_sidekick(&self) -> Result<(), ChangeRefused> {
        let mut st = lock(&self.state);
        still_open(&st)?;
        if st.no_sidekick {
            return Ok(());
        }
        let busy = unfinished(&st);
        if !busy.is_empty() {
            return Err(ChangeRefused::Busy(busy));
        }
        let record = LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from: Some(self.sidekick_model()),
            unavailable: false,
            at_start: false,
        };
        self.store
            .append(self.lead.lock(), &record)
            .map_err(|e| ChangeRefused::Record(e.to_string()))?;
        st.no_sidekick = true;
        self.queue(
            &mut st,
            LeadEvent::runtime(format!(
                "{CLOSED}\nthe person chose no sidekick for this chat: new tasks are refused. Do \
                 the work yourself. Fusor says when tasks are accepted again\n</fusor_event>",
            )),
        );
        Ok(())
    }

    /// Tells the lead that it can delegate, in a session resumed with a sidekick after None,
    /// where the last it was told is that new tasks are refused.
    pub fn reopened_after_none(&self) {
        let log = self.store.read_log(self.lead.id());
        if !log.is_ok_and(|log| last_told_closed(&log)) {
            return;
        }
        let mut st = lock(&self.state);
        if self.delegation_refusal(&st).is_ok() {
            let model = self.sidekick_model();
            self.delegation_open(&mut st, &format!(", on the sidekick {model}."));
        }
    }

    /// Changes the sidekick for every attempt that starts from now, and restarts each task
    /// that waits on a rate limit or a pause the change removes, unless the new sidekick is on
    /// a plan that has stopped. The model in use is no change: nothing is written, its effort
    /// included. After None any model is a change, and opens delegation again unless a plan
    /// stop still closes it.
    ///
    /// The state stays locked from the first check to the last write, so no attempt can take
    /// its snapshot between the record and the change it describes. The record is one short
    /// synced line, as each journal entry written under this lock is.
    ///
    /// Call it on the runtime the session runs on, which the restarted tasks' drivers need.
    pub fn change_sidekick(
        self: &Arc<Self>,
        change: SidekickChange,
    ) -> Result<Changed, ChangeRefused> {
        let mut st = lock(&self.state);
        still_open(&st)?;
        let from = (!st.no_sidekick).then(|| self.sidekick_model());
        let SidekickChange {
            model,
            lead,
            provider,
            effort,
            cache_intent,
            fusion,
            profile,
            confirmed,
        } = change;
        let mut found = self.found(&st, &model);
        if from.as_ref() == Some(&model) {
            return Ok(Changed {
                tasks: counts(&found),
                stopped: None,
            });
        }
        if self.prices.lookup_ref(&model).is_none() {
            return Err(ChangeRefused::NoPrice(model));
        }
        if !confirmed && Destination::of(&model) != Destination::of(from.as_ref().unwrap_or(&lead))
        {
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
            from,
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

        // Only memory until the tasks move, so the change cannot be made by half.
        let was_closed = self.delegation_refusal(&st).is_err();
        st.no_sidekick = false;
        if let Some(inner) = install {
            self.install_provider(inner);
        }
        *lock(&self.sidekick) = Choice {
            model: model.clone(),
            effort,
            cache_intent,
        };
        // Every move is journalled before any task is woken: a failed write stops the
        // supervisor, and then no task has restarted.
        for f in found.iter_mut().filter(|f| f.restarts) {
            match self.move_locked(&mut st, f.task, Event::SidekickChanged) {
                Ok(_) => {}
                Err(MoveError::Stopped(why)) => {
                    return Ok(Changed {
                        tasks: TaskCounts::default(),
                        stopped: Some(why.message()),
                    });
                }
                Err(MoveError::Invalid(_) | MoveError::NoTask) => f.restarts = false,
            }
        }
        for f in found.iter().filter(|f| f.restarts) {
            self.restart_locked(&mut st, f.task);
        }
        if was_closed && self.delegation_refusal(&st).is_ok() {
            self.delegation_open(&mut st, &format!(", on the sidekick {model}."));
        }
        for f in found.iter().filter(|f| f.restarts) {
            let text = format!(
                "<fusor_event kind=\"task\" task=\"{}\" state=\"{}\" \
                 status=\"restarted\">\nthe person changed the sidekick's model: the task runs \
                 again, as a new attempt on {model}. Do not do its work yourself; its result \
                 comes as usual\n</fusor_event>",
                f.task,
                events::state_name(TaskState::Running),
            );
            self.queue(&mut st, LeadEvent::runtime(text));
        }
        Ok(Changed {
            tasks: counts(&found),
            stopped: None,
        })
    }

    /// Changes the effort for every attempt that starts from now, a retry included. It moves
    /// no task and writes no record: each attempt's own log has the effort it asks for.
    pub fn set_sidekick_effort(&self, effort: Effort) -> Result<(), ChangeRefused> {
        let st = lock(&self.state);
        still_open(&st)?;
        lock(&self.sidekick).effort = effort;
        Ok(())
    }

    /// Starts the new attempt of a task that `SidekickChanged` has just moved. A driver that
    /// has not let go of the task, in the wait or in the reap after a pause, makes the
    /// restart itself: another beside it could lose its processes to that reap.
    fn restart_locked(self: &Arc<Self>, st: &mut State, id: TaskId) {
        let Some(t) = st.tasks.get_mut(&id) else {
            return;
        };
        t.paused = None;
        t.limit_waits = 0;
        let note = restart_note(t);
        if t.busy {
            t.restart = Some(note);
            t.wait_over.cancel();
        } else {
            t.busy = true;
            t.generation += 1;
            self.rerun(id, note, t.generation);
        }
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

    /// A task between two attempts, or before its first, is not found: its next attempt takes
    /// the sidekick in use then. That holds for one a change has just restarted. One its
    /// provider stopped has no next attempt, and is paused from the moment its session ends.
    fn found(&self, st: &State, next: &ModelRef) -> Vec<Found> {
        let same = self.sidekick_model() == *next;
        // New tasks are refused there, so a restart would only be stopped too. With no client
        // for the provider yet, none has stopped.
        let refused = lock(&self.providers)
            .get(next.provider)
            .is_ok_and(|p| st.plan_access.refuses(p.access()).is_some());
        let mut found = Vec::new();
        for t in st.tasks.values().filter(|t| t.live()) {
            let Some(model) = &t.model else { continue };
            if t.restart.is_some() {
                continue;
            }
            let group = match t.state {
                TaskState::Waiting if t.cx.saved == Some(TaskState::Running) => Group::Waiting,
                TaskState::Running if t.paused.is_some() => Group::Paused,
                TaskState::Running | TaskState::LeadDecision if t.session_live => Group::InProgress,
                _ => continue,
            };
            let restarts = group != Group::InProgress
                && !same
                && !refused
                && t.paused.as_ref().is_some_and(|c| removes(c, model, next));
            found.push(Found {
                task: t.id,
                group,
                model: model.clone(),
                restarts,
            });
        }
        found
    }
}

/// How the lead's messages about delegation begin.
const CLOSED: &str = "<fusor_event kind=\"delegation\" status=\"closed\">";
pub(crate) const OPEN: &str = "<fusor_event kind=\"delegation\" status=\"open\">";

/// Whether the last word on delegation in the lead's history is that it is closed. A message
/// still queued when its chat ended never got there. What a person typed is not Fusor's word.
fn last_told_closed(log: &[LogRecord]) -> bool {
    let told = log.iter().rev().find_map(|r| {
        let LogEvent::HistoryMessage { message, typed, .. } = &r.event else {
            return None;
        };
        let typed = typed.as_deref().unwrap_or_default();
        let blocks = message.content.iter().enumerate().rev();
        blocks
            .filter(|(i, _)| !typed.contains(i))
            .find_map(|(_, block)| match block {
                ContentBlock::Text { text, .. } if text.starts_with(CLOSED) => Some(true),
                ContentBlock::Text { text, .. } if text.starts_with(OPEN) => Some(false),
                _ => None,
            })
    });
    told == Some(true)
}

fn unfinished(st: &State) -> Vec<TaskId> {
    st.tasks
        .values()
        .filter(|t| !t.unreconciled && !t.state.is_terminal())
        .map(|t| t.id)
        .collect()
}

fn still_open(st: &State) -> Result<(), ChangeRefused> {
    if let Some(why) = &st.stopped {
        return Err(ChangeRefused::Stopped(Stopped(why.clone()).message()));
    }
    if st.end.ending {
        return Err(ChangeRefused::Ending);
    }
    Ok(())
}

const RESTARTED: &str = "The sidekick's model was changed.";

/// What a restarted attempt is told: why, and what the stopped one was told beside the brief,
/// such as the lead's hints on a rejected result or its answer to a question.
fn restart_note(t: &Task) -> String {
    if t.note.starts_with(RESTARTED) {
        return t.note.clone();
    }
    // A scout changes nothing, so what it finds changed is the person's.
    let left = if t.scout() {
        ""
    } else {
        " An earlier attempt on another model may have left changes in the working directory."
    };
    let note = format!("{RESTARTED}{left} Continue the task.");
    if t.note.is_empty() {
        note
    } else {
        format!("{note}\n{}", t.note)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    InProgress,
    Waiting,
    Paused,
}

/// One task a change finds.
struct Found {
    task: TaskId,
    group: Group,
    model: ModelRef,
    restarts: bool,
}

fn counts(found: &[Found]) -> TaskCounts {
    let mut counts = TaskCounts::default();
    for f in found {
        let held = match f.group {
            Group::InProgress => {
                counts.in_progress.add(&f.model);
                continue;
            }
            Group::Waiting => &mut counts.waiting,
            Group::Paused => &mut counts.paused,
        };
        if f.restarts {
            held.restarts.add(&f.model);
        } else {
            held.stays.add(&f.model);
        }
    }
    counts
}

/// Whether a change of the sidekick to `next` removes the cause that holds up a task whose
/// last attempt ran on `own`: a limit or a retirement is the model's, the rest are the
/// account's with its provider. Any other class is a property of neither.
fn removes(cause: &ErrorClass, own: &ModelRef, next: &ModelRef) -> bool {
    match cause {
        ErrorClass::RateLimited { .. } | ErrorClass::RetiredModel => own != next,
        ErrorClass::SpendCap
        | ErrorClass::CreditsExhausted
        | ErrorClass::Auth
        | ErrorClass::SignInEnded
        | ErrorClass::PlanLimit => own.provider != next.provider,
        ErrorClass::Overloaded
        | ErrorClass::Dropped
        | ErrorClass::ContextOverflow
        | ErrorClass::Invalid => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_removes_the_causes_that_the_model_or_its_account_has() {
        let model = |provider, model: &str| ModelRef {
            provider,
            model: model.into(),
        };
        let own = model(ProviderId::Anthropic, "a");
        let within = model(ProviderId::Anthropic, "b");
        // The same name at another provider is another model.
        let away = model(ProviderId::OpenRouter, "a");
        for (cause, by_model, by_provider) in [
            (ErrorClass::RateLimited { retry_after: None }, true, true),
            (ErrorClass::RetiredModel, true, true),
            (ErrorClass::SpendCap, false, true),
            (ErrorClass::CreditsExhausted, false, true),
            (ErrorClass::Auth, false, true),
            (ErrorClass::SignInEnded, false, true),
            (ErrorClass::PlanLimit, false, true),
            (ErrorClass::Overloaded, false, false),
            (ErrorClass::Dropped, false, false),
            (ErrorClass::ContextOverflow, false, false),
            (ErrorClass::Invalid, false, false),
        ] {
            assert!(!removes(&cause, &own, &own), "{cause:?}");
            assert_eq!(removes(&cause, &own, &within), by_model, "{cause:?}");
            assert_eq!(removes(&cause, &own, &away), by_provider, "{cause:?}");
        }
    }
}
