//! How long a pick holds that no file has saved.
//!
//! A run holds at most one set of picks. It is for new chats: the first one, and those that
//! `/clear` starts.
//!
//! - The first-run screen and a launch question write it, when they ask for a new chat. An
//!   answer given while a session is resumed is for that session only.
//! - A lead or sidekick that is held has replaced its flag for the rest of the run, so the flag
//!   does not come back once the set is empty.
//! - A successful `/model save` empties the set, so the next new chat reads the files. A change
//!   made in a chat without saving leaves it alone.
//! - A resumed session takes only the held sidekick or None, because the person may have
//!   excluded a destination, and only if it has no choice of its own. Its log does not get it.
//! - Managed policy and a `--settings` file come before a held lead or sidekick.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fusor_config::{Scope, Setting};
use fusor_protocol::{Effort, ModelRef};

use crate::headless::RunArgs;
use crate::launch_plan::Interactive;

/// What the person picked. `None` is a role that they did not pick, which reads settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Answered {
    pub lead: Option<ModelRef>,
    /// A sidekick, or a deliberate None.
    pub sidekick: Option<Option<ModelRef>>,
    /// As the settings spell it.
    pub critic: Option<String>,
    pub effort: Option<Effort>,
}

/// The run's one set. A clone is the same set.
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<Answered>>);

impl Held {
    /// Replaces the set with an answer, unless a resumed session asked for it.
    pub fn hold(&self, ctx: &Interactive<'_>, picks: Answered) {
        if ctx.recorded.is_none() {
            self.set(picks);
        }
    }

    /// Adds the answer to the question about a critic, `None` for no critic.
    pub fn hold_critic(&self, ctx: &Interactive<'_>, critic: Option<&ModelRef>) {
        if ctx.recorded.is_none() {
            let critic = critic.map_or_else(|| "none".to_owned(), ToString::to_string);
            self.lock().critic = Some(critic);
        }
    }

    /// Drops the flags that a held lead or sidekick has replaced. The chat's loop calls it after
    /// each launch, before a save can empty the set.
    pub fn spend_flags(&self, args: &mut RunArgs) {
        let held = self.lock();
        if held.lead.is_some() {
            args.model = None;
        }
        if held.sidekick.is_some() {
            args.sidekick_model = None;
        }
    }

    /// Empties the set, as the files have what the person wants now.
    pub fn saved(&self) {
        self.set(Answered::default());
    }

    /// The picks that this launch uses.
    pub fn picks(&self, ctx: &Interactive<'_>) -> Answered {
        let mut picks = self.lock().clone();
        if ctx.recorded.is_some() {
            picks = Answered {
                sidekick: picks.sidekick.filter(|_| ctx.recorded_sidekick.is_none()),
                ..Answered::default()
            };
        }
        let first = |choice: Option<Setting<'_, &str>>| {
            choice.is_some_and(|s| matches!(s.scope, Scope::Managed | Scope::Flag))
        };
        if first(ctx.settings.lead_choice()) {
            picks.lead = None;
        }
        if ctx.sidekick_refusal.is_some() || first(ctx.settings.sidekick_choice()) {
            picks.sidekick = None;
        }
        picks
    }

    fn set(&self, picks: Answered) {
        *self.lock() = picks;
    }

    fn lock(&self) -> MutexGuard<'_, Answered> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn fill(&self, picks: Answered) {
        self.set(picks);
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        *self.lock() == Answered::default()
    }
}
