//! Changing the sidekick of a running chat: what a change finds, what it does and its words.

use fusor_protocol::journal::PlanCause;
use fusor_protocol::{Access, Effort, ModelRef};
use fusor_provider::Destination;
use fusor_supervisor::{Changed, SidekickChange, TaskCount, TaskCounts};

use crate::app::App;
use crate::commands::{Controls, fixed_by};
use crate::models::{name, sent_to};

/// Why None cannot be chosen, to follow a refusal or a row.
pub(crate) const NO_NONE: &str =
    "a running chat keeps its sidekick. For a lead alone, start with --no-delegate.";

/// A sidekick checked against launch's rules, and what a change to it finds now.
#[derive(Clone)]
pub(crate) struct SidekickPick {
    pub(crate) model: ModelRef,
    /// The lead chosen with it, or the one it will work for, whose pair sets its effort.
    pub(crate) lead: ModelRef,
    pub(crate) from: ModelRef,
    pub(crate) access: Access,
    pub(crate) tasks: TaskCounts,
    /// Its plan has stopped, so new tasks are refused there.
    pub(crate) refused: bool,
    /// The effort its pair gives it, when that is not the one in force. An effort the
    /// person set takes its place.
    pub(crate) effort: Option<Effort>,
}

impl SidekickPick {
    /// Whether it sends task briefs somewhere they are not sent now.
    pub(crate) fn crosses(&self) -> bool {
        Destination::of(&self.model) != Destination::of(&self.from)
    }

    /// Whether a person is asked first.
    pub(crate) fn asks(&self) -> bool {
        self.crosses() || self.tasks != TaskCounts::default()
    }

    /// Whether the change does more than `asked` told the person. A task that has ended or
    /// moved on since needs no new answer.
    pub(crate) fn exceeds(&self, asked: &Self) -> bool {
        let more = |now: &TaskCount, then: &TaskCount| {
            now.count > then.count || now.models.iter().any(|m| !then.models.contains(m))
        };
        let (now, then) = (&self.tasks, &asked.tasks);
        self.from != asked.from
            || self.access != asked.access
            || self.refused != asked.refused
            || more(&now.in_progress, &then.in_progress)
            || more(&now.waiting.restarts, &then.waiting.restarts)
            || more(&now.waiting.stays, &then.waiting.stays)
            || more(&now.paused.restarts, &then.paused.restarts)
            || more(&now.paused.stays, &then.paused.stays)
    }
}

/// What a change to `next` does to each group of tasks it finds, `None` when it finds none.
pub(crate) fn tasks_text(tasks: &TaskCounts, next: &ModelRef) -> Option<String> {
    let next = name(next);
    let own = |group: &TaskCount| {
        let names: Vec<_> = group.models.iter().map(name).collect();
        names.join(" and ")
    };
    let groups = [
        (&tasks.in_progress, "in progress", "finish", None),
        (&tasks.waiting.restarts, "waiting", "restart", Some(&next)),
        (&tasks.waiting.stays, "waiting", "stay", None),
        (&tasks.paused.restarts, "paused", "restart", Some(&next)),
        (&tasks.paused.stays, "paused", "stay", None),
    ];
    let texts: Vec<_> = groups
        .into_iter()
        .filter(|(group, ..)| group.count > 0)
        .map(|(group, state, verb, on)| {
            let verb = match (group.count, verb) {
                (1, "finish") => "finishes".to_owned(),
                (1, verb) => format!("{verb}s"),
                _ => verb.to_owned(),
            };
            let on = on.cloned().unwrap_or_else(|| own(group));
            format!("{} {state} {verb} on {on}", group.count)
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join(" · "))
}

/// A change that was made.
pub(crate) enum Made {
    Changed,
    /// The supervisor stopped in the middle of it.
    Stopped,
}

impl Controls {
    /// The sidekick in use, when the session delegates. The supervisor is asked each time: a
    /// copy kept here would go on naming the one launch chose.
    pub(crate) fn sidekick(&self) -> Option<ModelRef> {
        #[cfg(test)]
        if self.sup.is_none() {
            return self.stand_in.clone();
        }
        Some(self.sup.as_ref()?.sidekick_model())
    }

    /// The profile of the models in use. A lead that waits may never lead.
    pub(crate) fn profile(&self) -> String {
        self.profile_with(&self.model)
    }

    /// The profile of `lead` with the sidekick in use.
    pub(crate) fn profile_with(&self, lead: &ModelRef) -> String {
        match self.sidekick() {
            Some(sidekick) => (self.pair)(lead, &sidekick).label,
            None => self.solo_profile.clone(),
        }
    }

    /// Why this chat cannot change its sidekick, or `None` when it can.
    pub(crate) fn sidekick_stays(&self) -> Option<String> {
        let sidekick = self.sidekick();
        match (&self.fixed.sidekick, &sidekick, &self.delegation_off) {
            (Some(source), Some(model), _) => {
                let fixed = fixed_by(source);
                Some(format!("This chat keeps {}: {fixed}.", name(model)))
            }
            (Some(source), None, _) => {
                Some(format!("This chat has no sidekick: {}.", fixed_by(source)))
            }
            (None, Some(_), _) => None,
            (None, None, Some(why)) => Some(format!(
                "This chat has no sidekick. Delegation is off: {}.",
                why.trim_end_matches('.')
            )),
            (None, None, None) => Some("This chat has no sidekick. Delegation is off.".to_owned()),
        }
    }

    /// Checks a sidekick by launch's rules and builds its client, sending nothing. `lead` is
    /// one chosen with it, ahead of one that waits.
    pub(crate) fn pick_sidekick(
        &self,
        model: &ModelRef,
        lead: Option<&ModelRef>,
    ) -> Result<SidekickPick, String> {
        if let Some(why) = self.sidekick_stays() {
            return Err(why);
        }
        let sup = self.sup.as_ref().ok_or("the session does not delegate")?;
        sup.can_change_sidekick().map_err(|no| no.to_string())?;
        // A plan that leaves the model out refuses it here. No key takes its place.
        self.roles
            .usable(model, self.openai_key.is_some())
            .map_err(|no| format!("{} {}.", name(model), no.why))?;
        if !self.priced(model) {
            return Err(format!("{} has no price.", name(model)));
        }
        let access = self.client(model.provider)?.access();
        let stopped = !sup.plan_stops().closed.is_empty();
        let lead = lead
            .cloned()
            .or_else(|| self.waiting())
            .unwrap_or_else(|| self.model.clone());
        let effort = match self.effort_for_sidekick(None) {
            Some(_) => None,
            None => Some((self.pair)(&lead, model).sidekick_effort),
        };
        Ok(SidekickPick {
            effort: effort.filter(|effort| *effort != sup.sidekick_effort()),
            lead,
            from: sup.sidekick_model(),
            tasks: sup.task_counts(model),
            refused: stopped && access == Access::Plan,
            model: model.clone(),
            access,
        })
    }

    /// Destinations besides the sidekick's that its tasks still send code to: each attempt
    /// ends on the model it began with. A paused one sends nothing.
    pub(crate) fn left_behind(&self) -> Vec<String> {
        let Some(sup) = &self.sup else {
            return Vec::new();
        };
        let now = sup.sidekick_model();
        let tasks = sup.task_counts(&now);
        let models = tasks.in_progress.models.iter();
        let mut names = Vec::new();
        for model in models.chain(&tasks.waiting.stays.models) {
            let destination = Destination::of(model);
            let name = sent_to(&destination);
            if destination != Destination::of(&now) && !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}

/// Uses a sidekick that was checked and, where it had to be, confirmed. It must run on the
/// session's runtime, which the restarted tasks need. An effort the person set, with it as
/// `picked` or before, holds for it. Otherwise it gets its pair's.
pub(crate) fn use_sidekick(
    app: &mut App,
    pick: &SidekickPick,
    picked: Option<Effort>,
    confirmed: bool,
) -> Result<Made, String> {
    let ctl = app.ctl.as_ref().ok_or("the session has not started")?;
    let sup = ctl.sup.clone().ok_or("the session does not delegate")?;
    let was = sup.sidekick_effort();
    let pair = (ctl.pair)(&pick.lead, &pick.model);
    let change = SidekickChange {
        model: pick.model.clone(),
        provider: Some(ctl.client(pick.model.provider)?),
        effort: ctl
            .effort_for_sidekick(picked)
            .unwrap_or(pair.sidekick_effort),
        cache_intent: pair.cache_intent,
        fusion: None,
        profile: Some(pair.label),
        confirmed,
    };
    let Changed { tasks, stopped } = sup.change_sidekick(change).map_err(|no| no.to_string())?;
    app.plan_prompt.sidekick_moved(pick.access == Access::Plan);
    app.status.delegating = sup.accepting_tasks();
    if let Some(why) = stopped {
        app.transcript.aside_note(&format!(
            "sidekick: changed to {}. Then {why}. No task was restarted.",
            pick.model
        ));
        app.close_overlay();
        return Ok(Made::Stopped);
    }
    let mut note = format!("sidekick: {} from the next attempt.", pick.model);
    if pick.crosses() {
        note.push_str(&format!(
            " New task briefs, and the files they name, are sent to {}.",
            sent_to(&Destination::of(&pick.model))
        ));
    }
    if let (Some(effort), None) = (pick.effort, picked) {
        note.push_str(&format!(
            " Its effort is {}, its default here. It was {}.",
            effort.as_str(),
            was.as_str()
        ));
    }
    if let Some(tasks) = tasks_text(&tasks, &pick.model) {
        note.push_str(&format!(" Tasks: {tasks}."));
    }
    if pick.refused {
        note.push_str(match sup.plan_stops().closed.first() {
            Some(PlanCause::SignInEnded) => {
                " New tasks are refused until you sign in to ChatGPT again."
            }
            _ => " New tasks are refused until your ChatGPT plan has usage again.",
        });
    }
    app.transcript.aside_note(&note);
    app.close_overlay();
    Ok(Made::Changed)
}

#[cfg(test)]
pub(crate) mod tests;
