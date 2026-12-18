//! One prompt per cause, in the order raised. Only a person's key can answer.
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use fusor_protocol::journal::{JournalEntry, PlanAnswer, PlanCause, PlanCause::*};
use fusor_protocol::task::TaskId;
use fusor_supervisor::PlanStops;

use crate::SignInCause;
use crate::app::App;
use crate::chat_inbox::PlanGo;

fn remedy(why: Option<SignInCause>) -> &'static str {
    match why {
        Some(SignInCause::OtherAccount) => {
            "ChatGPT is now signed in to another account. Start a new session to use it."
        }
        Some(SignInCause::PlanUsageWithdrawn) => "Run fusor login --reconsent in another terminal.",
        _ => "Run fusor login in another terminal.",
    }
}

pub enum Raised {
    New(PlanCause, bool, Option<SignInCause>),
    Changed(&'static str),
    Late(TaskId),
}

pub fn note(raised: &Raised) -> String {
    let lead = if matches!(raised, Raised::New(_, true, _)) {
        "The lead is paused."
    } else {
        "The lead is carrying on without the sidekick."
    };
    match raised {
        Raised::Changed(line) => line.to_string(),
        Raised::Late(id) => format!("Task {id} paused on the ChatGPT plan."),
        Raised::New(SignInEnded, _, why) => {
            format!("ChatGPT sign-in ended. {lead} {}", remedy(*why))
        }
        Raised::New(PlanLimit, ..) => format!(
            "ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. {lead}\n\
             For another sidekick from the next launch, pass --sidekick-model or set sidekick.model. \
             The setting in ~/.fusor/settings.json covers every project, and the flag overrides it."
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    NotNow(PlanCause),
    TryAgain(PlanCause),
}

#[derive(Default, PartialEq)]
enum Focus {
    #[default]
    Out,
    Row,
    Usage,
}

struct Slot {
    cause: PlanCause,
    dismissed: bool,
    tasks: Vec<TaskId>,
    lead: bool,
    why: Option<SignInCause>,
}

#[derive(Default)]
pub struct PlanPrompt {
    // Missing means never raised (or reset by a successful retry).
    slots: Vec<Slot>,
    focus: Focus,
    seen: u64,
    paused: Option<PlanCause>,
    on_key: bool,
    trying_again: bool,
    pub go: Arc<PlanGo>,
}

impl PlanPrompt {
    pub fn key_chosen(&self) -> bool {
        self.on_key
    }

    pub fn new_sign_in(&self, view: &PlanStops) -> bool {
        let from = self.seen as usize;
        view.stops[from..].iter().any(|s| s.1 == SignInEnded)
    }

    pub fn on_stops(&mut self, view: &PlanStops, why: Option<SignInCause>) -> Vec<Raised> {
        self.on_key |= view.on_key;
        let from = std::mem::replace(&mut self.seen, view.seq) as usize;
        // An unpolled stop already covered by the answer did not close delegation again.
        let reopened = self.trying_again && !self.on_key && !view.closed.contains(&PlanLimit);
        view.stops[from..]
            .iter()
            .filter(|s| !reopened || s.1 != PlanLimit)
            .filter_map(|&(id, cause)| self.stop(cause, Some(id), why))
            .collect()
    }

    pub fn on_lead_stop(&mut self, cause: PlanCause, why: Option<SignInCause>) -> Option<Raised> {
        self.paused = Some(cause);
        self.stop(cause, None, why)
    }

    fn stop(
        &mut self,
        cause: PlanCause,
        task: Option<TaskId>,
        why: Option<SignInCause>,
    ) -> Option<Raised> {
        if self.key_chosen() {
            return task.map(Raised::Late);
        }
        let why = why.filter(|_| cause == SignInEnded);
        if let Some(slot) = self.slots.iter_mut().find(|s| s.cause == cause) {
            slot.tasks.extend(task);
            slot.lead |= task.is_none();
            let old = remedy(slot.why);
            slot.why = why.or(slot.why);
            let line = remedy(slot.why);
            return (!slot.dismissed && old != line).then_some(Raised::Changed(line));
        }
        self.slots.push(Slot {
            cause,
            dismissed: false,
            tasks: task.into_iter().collect(),
            lead: task.is_none(),
            why,
        });
        Some(Raised::New(cause, self.paused.is_some(), why))
    }

    pub fn on_lead_resumed(&mut self) {
        self.paused = None;
    }

    pub fn lead_paused(&self) -> Option<PlanCause> {
        self.paused
    }

    fn pending(&self) -> Option<&Slot> {
        self.slots.iter().find(|s| !s.dismissed)
    }

    pub fn row(&self) -> Option<String> {
        let slot = self.pending()?;
        if self.focus == Focus::Usage {
            return Some("Buy usage or raise the limit at https://chatgpt.com/settings/usage  [t] I have, try again [n]ot now".into());
        }
        let (label, buy) = match slot.cause {
            SignInEnded => (format!("ChatGPT sign-in ended. {}", remedy(slot.why)), ""),
            PlanLimit => ("ChatGPT plan limit reached.".into(), "[b]uy more usage "),
        };
        let tab = if self.in_front() { "" } else { "Tab: " };
        let esc = if self.in_front() { " [Esc]" } else { "" };
        Some(format!("{label}  {tab}{buy}[n]ot now{esc}"))
    }

    pub fn in_front(&self) -> bool {
        self.focus != Focus::Out
    }

    pub fn leave_front(&mut self) {
        self.focus = Focus::Out;
    }

    pub fn takes_key(&self, key: &KeyEvent, completing: bool) -> bool {
        self.pending().is_some() && (self.in_front() || (!completing && key.code == KeyCode::Tab))
    }

    pub fn on_key(&mut self, key: KeyEvent, quiet: bool) -> (bool, Option<Act>) {
        use KeyCode::*;
        // App counts even a swallowed key, so a burst after Tab keeps restarting the pause.
        if !quiet && self.takes_key(&key, false) {
            return (true, None);
        }
        let Some(slot) = self.slots.iter_mut().find(|s| !s.dismissed) else {
            return (false, None);
        };
        let cause = slot.cause;
        match key.code {
            Tab => self.focus = Focus::Row,
            Enter | Esc | Char('n') if self.focus != Focus::Out => {
                slot.dismissed = true;
                self.leave_front();
                return (true, Some(Act::NotNow(cause)));
            }
            Char('b') if cause == PlanLimit && self.focus == Focus::Row => {
                self.focus = Focus::Usage;
            }
            Char('t') if self.focus == Focus::Usage => {
                return (true, Some(Act::TryAgain(cause)));
            }
            _ => {
                self.leave_front();
                return (false, None);
            }
        }
        (true, None)
    }

    pub fn notice(&self, cause: PlanCause) -> String {
        let label = match cause {
            PlanLimit => "ChatGPT plan limit reached",
            SignInEnded => "ChatGPT sign-in ended",
        };
        let pending = self.slots.iter().any(|s| s.cause == cause && !s.dismissed);
        let tab = if pending { " Tab answers." } else { "" };
        format!("the lead is paused: {label}.{tab} A message tries again.")
    }

    fn bring_back(&mut self) -> bool {
        self.leave_front();
        for slot in &mut self.slots {
            slot.dismissed = false;
        }
        !self.slots.is_empty()
    }

    fn withdraw(&mut self, cause: PlanCause) {
        self.slots.retain(|s| s.cause != cause);
        self.leave_front();
    }

    fn answered(&mut self, cause: PlanCause) {
        self.withdraw(cause);
        self.trying_again = true;
    }
}

pub fn run(app: &mut App, act: Act) {
    let Some(ctl) = &app.ctl else { return };
    let p = &mut app.plan_prompt;
    let (cause, answer) = match act {
        Act::NotNow(c) => (c, PlanAnswer::NotNow),
        Act::TryAgain(c) => (c, PlanAnswer::TryAgain),
    };
    let result = match (&ctl.sup, answer) {
        (Some(sup), PlanAnswer::TryAgain) => sup.reopen_plan_delegation(cause, answer),
        _ => ctl.record(&JournalEntry::PlanAccessAnswer { cause, answer }),
    };
    let paused = p.lead_paused();
    let error = result.err().map(|e| format!("Journal write failed: {e}"));
    if answer == PlanAnswer::NotNow {
        app.notice = error.or_else(|| paused.map(|c| p.notice(c)));
        app.transcript.aside_note("ChatGPT plan: not now");
    } else if let Some(error) = error {
        app.notice = Some(error);
    } else {
        p.answered(cause);
        app.notice = paused.filter(|&c| c != cause).map(|c| p.notice(c));
        if paused == Some(cause) {
            p.go.give(cause);
        }
        app.transcript.aside_note("ChatGPT plan: trying again");
    }
}

pub fn status_lines(app: &App) -> Vec<String> {
    let mut lines = Vec::new();
    if app.ctl.as_ref().is_some_and(|c| c.plan_hooks.is_some()) {
        let p = &app.plan_prompt;
        for (cause, label) in [(PlanLimit, "limit reached"), (SignInEnded, "sign-in ended")] {
            let answer = match p.slots.iter().find(|s| s.cause == cause) {
                Some(s) if s.dismissed => "not now",
                Some(_) => "not answered",
                None if cause == PlanLimit && p.trying_again => "trying again",
                None => continue,
            };
            lines.push(format!("ChatGPT plan: {label}, {answer}"));
        }
    }
    lines
}

pub fn bring_back(app: &mut App) {
    if !app.plan_prompt.bring_back() {
        app.transcript
            .aside_note("No ChatGPT plan prompt is waiting. /model changes the lead's model.");
    }
}

#[cfg(test)]
mod tests;
