//! What the person has answered or saved in this run, and what it comes before.
//!
//! For each role and the effort, the last of these comes first in a new chat, which is the
//! run's first chat and each one that `/clear` starts:
//!
//! 1. managed policy
//! 2. what is held here
//! 3. a flag, then a `--settings` file, then the settings files
//!
//! Fusor asks about two kinds of policy that cannot be followed: a sidekick that cannot run, and
//! a lead that names no model (`default` or `opusplan`) where no pair can run. The answer then
//! comes first. Any other lead or critic from policy that cannot run stops the launch.
//!
//! What is held changes in two ways only:
//!
//! - An answer on the first-run screen, or to a question at launch, sets the roles it was
//!   about. A role that was not asked about stays as it was. An answer given while a session is
//!   resumed is for that session, and is not held.
//! - A successful `/model save` sets what it wrote, and the None in use where the file has that
//!   already. What it left out stays as it was.
//!
//! A change in a chat that is not saved changes nothing here.
//!
//! A resumed session starts on its own record. Where a role is held, that record comes before
//! the role's flag and a `--settings` file too, as the person has moved on from those. Without a
//! sidekick or None of its own, the session uses the held one, because the person may have left
//! out a destination. That is not written to its log. It never takes a held lead, critic or
//! effort.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fusor_config::{MergedSettings, Scope};
use fusor_protocol::{Effort, ModelRef};
use fusor_provider::models::parse_model_ref;
use fusor_tui::InUse;
use serde_json::Value;

use crate::headless::OwnChoice;
use crate::launch_plan::Interactive;

/// `None` is a role that is not held, which reads flags and settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Answered {
    pub lead: Option<ModelRef>,
    /// A sidekick, or a deliberate None.
    pub sidekick: Option<Option<ModelRef>>,
    /// As the settings spell it.
    pub critic: Option<String>,
    pub effort: Option<Effort>,
}

impl Answered {
    /// The lead and the sidekick as flags name them.
    pub fn flags(&self) -> (Option<String>, Option<String>) {
        let sidekick = self.sidekick.as_ref().map(sidekick_name);
        (self.lead.as_ref().map(ToString::to_string), sidekick)
    }
}

pub(crate) fn sidekick_name(sidekick: &Option<ModelRef>) -> String {
    let name = sidekick.as_ref().map(ToString::to_string);
    name.unwrap_or_else(|| "none".to_owned())
}

/// The one set of a run. A clone is the same set.
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<Run>>);

#[derive(Default)]
struct Run {
    held: Answered,
    /// Why the critic could not be used that a new chat last asked about.
    refused_critic: Option<String>,
}

impl Held {
    /// Holds an answer, unless a resumed session asked for it.
    pub fn answer(&self, ctx: &Interactive<'_>, answered: Answered) {
        if ctx.recorded.is_none() {
            self.set(answered);
        }
    }

    /// [`Self::answer`] to the question about a critic, `None` for no critic.
    pub fn answer_critic(&self, ctx: &Interactive<'_>, why: &str, critic: Option<&ModelRef>) {
        if ctx.recorded.is_none() {
            let critic = critic.map_or_else(|| "none".to_owned(), ToString::to_string);
            self.set(Answered {
                critic: Some(critic),
                ..Answered::default()
            });
            self.lock().refused_critic = Some(why.to_owned());
        }
    }

    /// Whether the person has answered that question for new chats. A resumed session does not
    /// take the answer, and does not ask again.
    pub fn answered_critic(&self, why: &str) -> bool {
        self.lock().refused_critic.as_deref() == Some(why)
    }

    /// Holds what a successful `/model save` made the default, in the file it wrote.
    pub fn saved(&self, in_use: &InUse, file: &Path) {
        let doc = std::fs::read(file).ok();
        let doc = doc.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        // A role is left out only where the chat has none, for a reason that is not saved.
        let none = |role: &str| {
            let model = doc.as_ref().and_then(|doc| doc.get(role)?.get("model"));
            model.and_then(Value::as_str).filter(|name| *name == "none")
        };
        let sidekick = in_use.sidekick.as_deref();
        let sidekick = sidekick.or_else(|| none("sidekick"));
        let critic = in_use.critic.as_deref().or_else(|| none("critic"));
        self.set(Answered {
            lead: Some(in_use.lead.clone()),
            sidekick: sidekick.and_then(|name| match name {
                "none" => Some(None),
                name => parse_model_ref(name, &|_| None).ok().map(Some),
            }),
            critic: critic.map(str::to_owned),
            effort: in_use.effort,
        });
    }

    /// What this launch would use if policy set nothing.
    pub fn for_launch(&self, ctx: &Interactive<'_>) -> Answered {
        let held = self.lock().held.clone();
        if ctx.recorded.is_none() {
            return held;
        }
        Answered {
            sidekick: held.sidekick.filter(|_| ctx.recorded_sidekick.is_none()),
            ..Answered::default()
        }
    }

    /// [`Self::for_launch`] without the lead and the sidekick that policy sets. The critic and
    /// the effort are compared with policy where they are resolved.
    pub fn picks(&self, ctx: &Interactive<'_>) -> Answered {
        let mut picks = self.for_launch(ctx);
        if ctx.settings.managed_lead() {
            picks.lead = None;
        }
        if managed_sidekick(ctx.settings) {
            picks.sidekick = None;
        }
        picks
    }

    /// The `--model` that a resume reads: none where a lead is held.
    pub fn resume_flag<'a>(&self, flag: Option<&'a str>) -> Option<&'a str> {
        flag.filter(|_| self.lock().held.lead.is_none())
    }

    /// A resumed session's own sidekick or None.
    pub fn own_sidekick<'a>(&self, name: &'a str) -> OwnChoice<'a> {
        let first = self.lock().held.sidekick.is_some();
        OwnChoice { name, first }
    }

    /// A resumed session's own critic.
    pub fn own_critic<'a>(&self, name: &'a str) -> OwnChoice<'a> {
        let first = self.lock().held.critic.is_some();
        OwnChoice { name, first }
    }

    fn set(&self, new: Answered) {
        let held = &mut self.lock().held;
        held.lead = new.lead.or(held.lead.take());
        held.sidekick = new.sidekick.or(held.sidekick.take());
        held.critic = new.critic.or(held.critic.take());
        held.effort = new.effort.or(held.effort);
    }

    fn lock(&self) -> MutexGuard<'_, Run> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn fill(&self, picks: Answered) {
        self.set(picks);
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.lock().held == Answered::default()
    }
}

fn managed_sidekick(settings: &MergedSettings) -> bool {
    let first = settings.sidekick_choice();
    first.is_some_and(|s| s.scope == Scope::Managed)
}
