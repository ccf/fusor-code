//! Changing the sidekick of a running chat: what a change finds, what it does and its words.

use fusor_protocol::journal::PlanCause;
use fusor_protocol::{Access, AgentRole, Effort, LogEvent, ModelRef};
use fusor_provider::Destination;
use fusor_supervisor::{Changed, SidekickChange, Supervisor, TaskCount, TaskCounts};

use crate::app::App;
use crate::commands::{Controls, fixed_by};
use crate::models::{name, sent_to};
use crate::resume::LastSidekick;

/// What a sidekick question or pick changes to.
#[derive(Clone)]
pub(crate) enum SidekickTo {
    Model(Box<SidekickPick>),
    /// The lead works alone, in place of this sidekick.
    None {
        from: ModelRef,
    },
}

impl SidekickTo {
    pub(crate) fn model(&self) -> Option<&ModelRef> {
        match self {
            Self::Model(pick) => Some(&pick.model),
            Self::None { .. } => None,
        }
    }

    /// The lead a model was picked for.
    pub(crate) fn lead(&self) -> Option<&ModelRef> {
        match self {
            Self::Model(pick) => Some(&pick.lead),
            Self::None { .. } => None,
        }
    }

    /// Whether a person is asked first. None sends nothing anywhere and stops no task.
    pub(crate) fn asks(&self) -> bool {
        matches!(self, Self::Model(pick) if pick.asks())
    }

    /// Whether the change does more than `asked` told the person.
    pub(crate) fn exceeds(&self, asked: &Self) -> bool {
        match (self, asked) {
            (Self::Model(now), Self::Model(asked)) => now.exceeds(asked),
            (Self::None { from: now }, Self::None { from: asked }) => now != asked,
            _ => true,
        }
    }
}

/// A sidekick checked against launch's rules, and what a change to it finds now.
#[derive(Clone)]
pub(crate) struct SidekickPick {
    pub(crate) model: ModelRef,
    /// The lead chosen with it, or the one it will work for, whose pair sets its effort.
    pub(crate) lead: ModelRef,
    /// The sidekick in use, `None` where there is none.
    pub(crate) from: Option<ModelRef>,
    /// The lead in use, whose destination gets the code while there is no sidekick.
    pub(crate) in_use: ModelRef,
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
        let now = self.from.as_ref().unwrap_or(&self.in_use);
        Destination::of(&self.model) != Destination::of(now)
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
            || self.crosses() && !asked.crosses()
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
        self.sup.as_ref()?.sidekick()
    }

    /// Whether the person chose None in this chat, which can delegate again.
    pub(crate) fn dropped_sidekick(&self) -> bool {
        self.sup.is_some() && self.sidekick().is_none()
    }

    /// The sidekick as `/model save` writes it. None is saved only where the person chose it
    /// in this session.
    pub(crate) fn sidekick_choice(&self) -> Option<String> {
        match self.sidekick() {
            Some(model) => Some(model.to_string()),
            None => (self.none_chosen || self.dropped_sidekick()).then(|| "none".to_owned()),
        }
    }

    /// Whether a pick of the sidekick in use, or of None where there is none, has nothing to
    /// record: a resume starts on it already, or managed policy decides.
    pub(crate) fn sidekick_kept(&self) -> bool {
        self.fixed.sidekick.is_some() || self.last_sidekick == chosen(self.sidekick())
    }

    /// Which tasks keep None from being chosen, and what to do about them.
    pub(crate) fn unfinished_tasks(&self) -> Option<String> {
        const SHOWN: usize = 3;
        let sup = self.sup.as_ref()?;
        let ids = sup.unfinished();
        let rows = sup.task_rows();
        let mut names: Vec<_> = rows
            .iter()
            .filter(|row| ids.contains(&row.id))
            .map(|row| {
                let state = crate::panel::state_text(row.state, row.paused.as_ref());
                format!("{} ({state})", row.id)
            })
            .collect();
        let count = names.len();
        if count > SHOWN {
            names.truncate(SHOWN);
            names.push(format!("{} more", count - SHOWN));
        }
        let last = names.pop()?;
        let names = match names.as_slice() {
            [] => last,
            _ => format!("{} and {last}", names.join(", ")),
        };
        let (is, them) = if count == 1 {
            ("is", "it")
        } else {
            ("are", "them")
        };
        Some(format!(
            "{names} {is} not finished. Ask the lead to finish or cancel {them}, then choose \
             None."
        ))
    }

    /// The profile of the models in use. A lead that waits may never lead.
    pub(crate) fn profile(&self) -> String {
        self.profile_with(&self.model)
    }

    /// The profile of `lead` with the sidekick in use.
    pub(crate) fn profile_with(&self, lead: &ModelRef) -> String {
        match self.sidekick() {
            Some(sidekick) => (self.pair)(lead, &sidekick).label,
            None => (self.solo)(lead),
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
            (None, None, _) if self.sup.is_some() => None,
            (None, None, why) => {
                let why = why.as_ref().map_or_else(String::new, |why| {
                    format!(": {}", why.trim_end_matches('.'))
                });
                Some(format!(
                    "This chat started without a sidekick and cannot add one. Delegation is \
                     off{why}."
                ))
            }
        }
    }

    /// Checks a sidekick by launch's rules and builds its client, sending nothing. `None` is
    /// no sidekick. `lead` is one chosen with it, ahead of one that waits.
    pub(crate) fn pick_sidekick(
        &self,
        model: Option<&ModelRef>,
        lead: Option<&ModelRef>,
    ) -> Result<SidekickTo, String> {
        if let Some(why) = self.sidekick_stays() {
            return Err(why);
        }
        let sup = self.sup.as_ref().ok_or("the session does not delegate")?;
        sup.can_change_sidekick().map_err(|no| no.to_string())?;
        let Some(model) = model else {
            return match self.unfinished_tasks() {
                Some(why) => Err(why),
                None => Ok(SidekickTo::None {
                    from: sup.sidekick_model(),
                }),
            };
        };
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
        let from = sup.sidekick();
        Ok(SidekickTo::Model(Box::new(SidekickPick {
            // After None there is none in force to compare it with.
            effort: effort.filter(|effort| from.is_some() && *effort != sup.sidekick_effort()),
            lead,
            from,
            in_use: self.model.clone(),
            tasks: sup.task_counts(model),
            refused: stopped && access == Access::Plan,
            model: model.clone(),
            access,
        })))
    }

    /// Other models still receiving code from attempts that started before a switch.
    /// A paused attempt sends nothing.
    pub(crate) fn left_behind(&self) -> Vec<ModelRef> {
        let Some(sup) = &self.sup else {
            return Vec::new();
        };
        let now = sup.sidekick_model();
        let tasks = sup.task_counts(&now);
        let mut models = Vec::new();
        for model in tasks
            .in_progress
            .models
            .into_iter()
            .chain(tasks.waiting.stays.models)
        {
            if model != now && !models.contains(&model) {
                models.push(model);
            }
        }
        models
    }
}

/// A person's choice of a sidekick or None, as the session's log gives it back.
fn chosen(model: Option<ModelRef>) -> Option<LastSidekick> {
    Some(LastSidekick {
        model,
        unavailable: false,
        at_start: false,
    })
}

/// Records the sidekick in use, or None, as the session's own choice, and says what a resume
/// now starts on. Nothing else changes. `None` when it was the last choice already.
pub(crate) fn keep_sidekick(app: &mut App) -> Result<Option<String>, String> {
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    if ctl.fixed.sidekick.is_none() && ctl.sidekick().is_none() {
        ctl.none_chosen = true;
    }
    if ctl.sidekick_kept() {
        return Ok(None);
    }
    let from = ctl.last_sidekick.as_ref().and_then(|l| l.model.clone());
    let role = AgentRole::Sidekick;
    let (record, note) = match ctl.sidekick() {
        Some(to) => {
            let note = format!("A resume of this session now starts on the sidekick {to}.");
            let record = LogEvent::ModelSwitch {
                role,
                from,
                to,
                fusion: None,
                profile: Some(ctl.profile()),
                prompt_tokens: 0,
                estimate_usd: None,
                confirmed: false,
            };
            (record, note)
        }
        None => {
            // As in a chat that delegates, None waits for every task.
            if let Some(why) = &ctl.recoverable {
                return Ok(Some(format!("It holds for this chat only, as {why}")));
            }
            let record = LogEvent::RoleDisabled {
                role,
                from,
                unavailable: false,
                at_start: false,
            };
            let note = "A resume of this session now starts without a sidekick.";
            (record, note.into())
        }
    };
    ctl.store
        .append(&ctl.lock, &record)
        .map_err(|e| format!("writing the choice to the session log failed: {e}"))?;
    ctl.last_sidekick = chosen(ctl.sidekick());
    ctl.sidekick_source = Some("session".into());
    Ok(Some(note))
}

const POLICY_BLOCKED: &str = "policy reload failed. Check your settings files";

/// A failed reload blocks any sidekick. A plan stop still applies if the person
/// picks a sidekick on that plan after choosing None.
pub(crate) fn delegation_block(sup: &Supervisor) -> Option<&'static str> {
    if sup.policy_blocked() {
        return Some(POLICY_BLOCKED);
    }
    Some(match sup.plan_stops().closed.first()? {
        PlanCause::SignInEnded => "ChatGPT sign-in ended",
        PlanCause::PlanLimit => "ChatGPT plan limit reached",
    })
}

/// Leaves the chat without a sidekick, where no task is unfinished.
pub(crate) fn use_no_sidekick(app: &mut App) -> Result<Made, String> {
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    let sup = ctl.sup.clone().ok_or("the session does not delegate")?;
    // A task may have started since the check.
    sup.choose_no_sidekick()
        .map_err(|no| ctl.unfinished_tasks().unwrap_or_else(|| no.to_string()))?;
    ctl.last_sidekick = chosen(None);
    ctl.sidekick_source = Some("session".into());
    app.plan_prompt.sidekick_moved(false);
    app.status.delegating = sup.accepting_tasks();
    if let Some(reason) = delegation_block(&sup) {
        app.transcript.aside_note(&format!(
            "sidekick: None. The lead does the work itself. Delegation off · {reason}."
        ));
    } else {
        app.transcript.aside_note(
            "sidekick: None. The lead does the work itself, and new tasks are refused until you \
             pick a sidekick.",
        );
    }
    app.close_overlay();
    Ok(Made::Changed)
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
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    let sup = ctl.sup.clone().ok_or("the session does not delegate")?;
    let was = sup.sidekick_effort();
    let pair = (ctl.pair)(&pick.lead, &pick.model);
    let change = SidekickChange {
        model: pick.model.clone(),
        lead: ctl.model.clone(),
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
    ctl.last_sidekick = chosen(Some(pick.model.clone()));
    ctl.sidekick_source = Some("session".into());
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
    let mut note = match pick.from {
        Some(_) => format!("sidekick: {} from the next attempt.", pick.model),
        None if app.status.delegating => {
            format!("sidekick: {}. The lead can delegate again.", pick.model)
        }
        None => format!("sidekick: {}.", pick.model),
    };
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
    if sup.policy_blocked() {
        note.push_str(&format!(" Delegation off · {POLICY_BLOCKED}."));
    } else if pick.refused {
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
