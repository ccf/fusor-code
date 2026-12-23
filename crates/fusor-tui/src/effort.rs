//! One effort for the lead and the sidekick of a running chat: the scale on the model
//! screen, `/effort` and what a change says. The critic keeps its own.

use fusor_protocol::Effort;

use crate::app::App;
use crate::commands::{Controls, fixed_by};
use crate::models::{STOPS, Scale};

impl Controls {
    /// What the sidekick's next attempt asks for, when the session delegates.
    pub(crate) fn sidekick_effort(&self) -> Option<Effort> {
        #[cfg(test)]
        if let (None, Some(sidekick)) = (&self.sup, &self.stand_in) {
            let pair = (self.pair)(&self.model, sidekick).sidekick_effort;
            return Some(self.chosen_effort.unwrap_or(pair));
        }
        // With None in force no attempt asks for one.
        self.sidekick()?;
        Some(self.sup.as_ref()?.sidekick_effort())
    }

    /// Why this chat can change neither effort, or `None` when it can change one.
    pub(crate) fn effort_stays(&self) -> Option<String> {
        let lead = self.fixed.lead_effort.as_ref()?;
        let effort = self.effort.get().as_str();
        let fixed = fixed_by(lead);
        match (self.sidekick_effort(), &self.fixed.sidekick_effort) {
            (Some(_), None) => None,
            (Some(sidekick), Some(_)) if sidekick != self.effort.get() => Some(format!(
                "This chat keeps effort {effort} for the lead and {} for the sidekick: {fixed}.",
                sidekick.as_str()
            )),
            _ => Some(format!("This chat keeps effort {effort}: {fixed}.")),
        }
    }

    /// An effort the person set, for a sidekick that policy leaves free.
    pub(crate) fn effort_for_sidekick(&self, picked: Option<Effort>) -> Option<Effort> {
        let chosen = picked.or(self.chosen_effort);
        chosen.filter(|_| self.fixed.sidekick_effort.is_none())
    }
}

/// `answered` is whether the lead has answered in this session, so that a provider can hold
/// a cache of the conversation. Anthropic and OpenAI both document that another effort can
/// void the messages they hold.
pub(crate) fn scale(ctl: &Controls, answered: bool) -> Scale {
    let sidekick = ctl.sidekick_effort();
    let stays = ctl.effort_stays();
    let detail = stays.clone().unwrap_or_else(|| {
        let rereads = "A change may make the lead re-read the whole conversation.";
        match (&ctl.fixed.lead_effort, &ctl.fixed.sidekick_effort) {
            (Some(source), _) => format!("The sidekick alone. The lead's stays: {source} sets it."),
            (None, Some(source)) if sidekick.is_some() => {
                let rereads = if answered { rereads } else { "" };
                let text = format!("The lead alone. The sidekick's stays: {source} sets it.");
                format!("{text} {rereads}").trim_end().to_owned()
            }
            _ if answered && sidekick.is_some() => format!("Lead and sidekick. {rereads}"),
            _ if answered => rereads.to_owned(),
            _ if sidekick.is_some() => {
                "Lead and sidekick, from the next request and the next attempt.".to_owned()
            }
            _ => "From the lead's next request.".to_owned(),
        }
    });
    Scale {
        lead: ctl.effort.get(),
        sidekick,
        chosen: ctl.chosen_effort,
        usable: stays.is_none(),
        detail,
    }
}

/// Whose effort a question changes, for its row. `rereads` names the lead that has a
/// conversation to read again. `delegates` is whether there is a sidekick once it is answered.
pub(crate) fn effort_change(
    ctl: &Controls,
    effort: Effort,
    rereads: Option<String>,
    delegates: bool,
) -> String {
    let lead = ctl.fixed.lead_effort.is_none();
    let sidekick = delegates && ctl.fixed.sidekick_effort.is_none();
    let whose = match (lead, sidekick) {
        (true, true) => "the lead and sidekick",
        (false, true) => "the sidekick",
        _ => "the lead",
    };
    let text = format!("{} for {whose}", effort.as_str());
    match rereads.filter(|_| lead && ctl.effort.get() != effort) {
        Some(who) => {
            format!("{text}; {who}'s next request may re-read the whole conversation")
        }
        None => text,
    }
}

/// The effort `/effort` was given.
pub(crate) fn named(text: &str) -> Result<Effort, String> {
    let stop = STOPS.into_iter().find(|stop| stop.as_str() == text);
    stop.ok_or_else(|| {
        "choose low, medium or high. For xhigh or max, start Fusor with --effort for the lead, \
         or set pairEffort in settings for both"
            .to_owned()
    })
}

/// Sets `effort` for the lead's next request and the sidekick's next attempt, where policy
/// leaves them free. `sidekick_was` is the sidekick's before a change of its model that was
/// just made with this effort.
pub(crate) fn use_effort(
    app: &mut App,
    effort: Effort,
    sidekick_was: Option<Effort>,
) -> Result<(), String> {
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    if let Some(why) = ctl.effort_stays() {
        return Err(why);
    }
    let mut kept = None;
    if let (Some(was), Some(sup)) = (ctl.sidekick_effort(), &ctl.sup) {
        let stays = match &ctl.fixed.sidekick_effort {
            Some(source) => Some(fixed_by(source)),
            None => sup
                .set_sidekick_effort(effort)
                .err()
                .map(|no| no.to_string()),
        };
        kept = stays.map(|why| {
            let why = why.trim_end_matches('.');
            format!("The sidekick keeps {}: {why}.", was.as_str())
        });
    }
    // With the lead's fixed, a refusal by the supervisor leaves nothing changed.
    if let (Some(source), Some(kept)) = (&ctl.fixed.lead_effort, &kept) {
        let lead = format!("The lead keeps {}", ctl.effort.get().as_str());
        return Err(format!("{lead}: {}. {kept}", fixed_by(source)));
    }
    ctl.chosen_effort = Some(effort);
    let mut from = Vec::new();
    let mut lead_moves = false;
    match &ctl.fixed.lead_effort {
        Some(source) => {
            let lead = ctl.effort.get().as_str();
            kept = Some(format!("The lead keeps {lead}: {}.", fixed_by(source)));
        }
        None if ctl.effort.get() != effort => {
            ctl.effort.set(effort);
            lead_moves = true;
            from.push("the lead's next request");
        }
        None => {}
    }
    if sidekick_was.is_some_and(|was| was != effort) && ctl.sidekick_effort() == Some(effort) {
        from.push("the sidekick's next attempt");
    }
    let mut note = if from.is_empty() {
        format!("effort: already {}", effort.as_str())
    } else {
        format!("effort: {} from {}.", effort.as_str(), from.join(" and "))
    };
    if lead_moves && app.has_answered {
        note.push_str(
            " The provider may not reuse its cache at another effort, so that request may \
             re-read the whole conversation.",
        );
    }
    if let Some(kept) = kept {
        let end = if from.is_empty() { "." } else { "" };
        note.push_str(&format!("{end} {kept}"));
    }
    app.transcript.aside_note(&note);
    app.close_overlay();
    Ok(())
}

#[cfg(test)]
mod tests;
