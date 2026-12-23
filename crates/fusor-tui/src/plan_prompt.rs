//! One prompt per cause, in the order raised. Only a person's key can answer.
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use fusor_protocol::ProviderId;
use fusor_protocol::journal::{JournalEntry, PlanAnswer, PlanCause, PlanCause::*};
use fusor_protocol::task::TaskId;
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::PlanStops;

use crate::SignInCause;
use crate::app::App;
use crate::chat_inbox::PlanGo;

pub const CONFIRM_ROW: &str = "Use metered API key? [y] then Enter [n]o";
const MARKED_ROW: &str = "Yes, metered API key. Enter to confirm";
pub const CONFIRM_NOTE: &str = "Use your OpenAI API key for the rest of this session? It is metered: \
    OpenAI bills the key per token, and dollar budgets count it. Press y, pause, then press Enter \
    to confirm. For a lasting change set providers.openai.auth to \"apiKey\" in ~/.fusor/settings.json.";

/// Only for the launch note. A choice in the journal never changes access.
pub fn moved_before(store: &SessionStore, id: &SessionId) -> bool {
    store.read_journal(id).is_ok_and(|journal| {
        journal.iter().any(|r| {
            matches!(
                r.entry,
                JournalEntry::PlanAccessAnswer {
                    answer: PlanAnswer::UseKey,
                    ..
                }
            )
        })
    })
}

pub fn offers_key(app: &App) -> bool {
    let Some(ctl) = &app.ctl else { return false };
    ctl.plan_hooks.as_ref().is_some_and(|h| h.has_key())
        && std::iter::once(&ctl.model).chain(&ctl.sidekick()).all(|m| {
            m.provider != ProviderId::OpenAi || ctl.switch.prices().lookup_ref(m).is_some()
        })
}

pub fn withdraw_confirm(app: &mut App) {
    app.plan_prompt.leave_front();
    app.transcript.aside_note(
        "The API key confirmation does not fit in this window, so it was closed. \
        Nothing changed. Make the window larger, then press Tab and k.",
    );
}

pub fn lost_offer(app: &mut App) {
    app.plan_prompt.leave_front();
    app.notice = Some(
        "The API key is no longer available for these models. OpenAI stays on your ChatGPT plan."
            .into(),
    );
}

fn key_note(paused: &[(TaskId, fusor_protocol::ErrorClass)]) -> String {
    let mut note =
        "OpenAI requests now use your API key for the rest of this session. They are metered."
            .to_owned();
    let ids: Vec<_> = paused.iter().map(|(id, _)| id.to_string()).collect();
    match ids.as_slice() {
        [] => {}
        [id] => note.push_str(&format!(
            " Task {id} stays paused. The lead may cancel it and delegate again."
        )),
        _ => note.push_str(&format!(
            " Tasks {} stay paused. The lead may cancel them and delegate again.",
            ids.join(" and ")
        )),
    }
    note
}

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
    Late(TaskId, PlanCause),
    /// A task on the plan stopped after the sidekick had left it.
    Left(TaskId, PlanCause),
}

/// `sidekick` is whether the sidekick is on the plan and this chat can change it, and
/// `dropped` whether the person chose to have none.
pub fn note(raised: &Raised, sidekick: bool, dropped: bool) -> String {
    let lead = if matches!(raised, Raised::New(_, true, _)) {
        "The lead is paused."
    } else {
        "The lead is carrying on without the sidekick."
    };
    match raised {
        Raised::Changed(line) => line.to_string(),
        Raised::Late(id, cause) | Raised::Left(id, cause) => {
            let why = match cause {
                PlanLimit => "ChatGPT plan limit reached",
                SignInEnded => "ChatGPT sign-in ended",
            };
            // None waits for every task, so this one is over.
            if dropped && matches!(raised, Raised::Left(..)) {
                return format!(
                    "Task {id} stopped on your ChatGPT plan before you chose no sidekick \
                     ({why}). New tasks are refused until you pick a sidekick."
                );
            }
            let new = match raised {
                Raised::Left(..) => "New tasks run on the sidekick you chose since.",
                _ => "New tasks use your API key.",
            };
            format!(
                "Task {id} was still on your ChatGPT plan and has paused ({why}). \
                {new} The lead may cancel it and delegate again."
            )
        }
        Raised::New(SignInEnded, _, why) => {
            format!("ChatGPT sign-in ended. {lead} {}", remedy(*why))
        }
        Raised::New(PlanLimit, paused, _) => {
            let mut text = format!(
                "ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. {lead}"
            );
            text.push_str(match (paused, sidekick) {
                (true, true) => {
                    "\nTo go on without the plan, type /model NAME for another lead and \
                     /model sidekick NAME for another sidekick."
                }
                (true, false) => "\nTo go on without the plan, type /model NAME for another lead.",
                (false, true) => {
                    "\nTo delegate again without the plan, type /model sidekick NAME. It changes \
                     this chat, and /model save keeps it for new ones."
                }
                (false, false) => "",
            });
            text
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    NotNow(PlanCause),
    TryAgain(PlanCause),
    Confirm,
    UseKey(PlanCause),
}

#[derive(Default, PartialEq)]
enum Focus {
    #[default]
    Out,
    Row,
    Usage,
    Confirm,
    Marked,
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
    pub confirm_drawn: bool,
    seen: u64,
    on_key: bool,
    /// The person moved the sidekick off the plan, so a task's stop closes nothing.
    off_plan: bool,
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
        self.go.pause_shown(cause);
        // The task's answer may have preceded this event and had a
        // different cause. Release this wait on its own cause.
        if self.key_chosen() {
            self.go.give(cause);
        }
        self.stop(cause, None, why)
    }

    /// The sidekick changed, to one on the plan or not. The stops are kept: they close
    /// delegation again if it goes back to the plan, and are asked about then.
    pub fn sidekick_moved(&mut self, on_plan: bool) {
        self.leave_front();
        if on_plan && self.off_plan {
            for slot in &mut self.slots {
                slot.dismissed = false;
            }
        }
        self.off_plan = !on_plan;
    }

    /// Whether this stop still holds up the lead or new tasks.
    fn counts(&self, slot: &Slot) -> bool {
        slot.lead || !self.off_plan
    }

    fn stop(
        &mut self,
        cause: PlanCause,
        task: Option<TaskId>,
        why: Option<SignInCause>,
    ) -> Option<Raised> {
        if self.key_chosen() {
            return task.map(|id| Raised::Late(id, cause));
        }
        let why = why.filter(|_| cause == SignInEnded);
        let left = task.filter(|_| self.off_plan);
        // The lead's own stop is news where only tasks had stopped.
        if left.is_none() && self.off_plan {
            self.slots.retain(|s| s.cause != cause || s.lead);
        }
        if let Some(slot) = self.slots.iter_mut().find(|s| s.cause == cause) {
            slot.tasks.extend(task);
            slot.lead |= task.is_none();
            let old = remedy(slot.why);
            slot.why = why.or(slot.why);
            let line = remedy(slot.why);
            if let Some(id) = left {
                return Some(Raised::Left(id, cause));
            }
            return (!slot.dismissed && old != line).then_some(Raised::Changed(line));
        }
        self.slots.push(Slot {
            cause,
            dismissed: false,
            tasks: task.into_iter().collect(),
            lead: task.is_none(),
            why,
        });
        if let Some(id) = left {
            return Some(Raised::Left(id, cause));
        }
        Some(Raised::New(cause, self.lead_paused().is_some(), why))
    }

    pub fn on_lead_resumed(&mut self) {
        self.go.resume_shown();
    }

    pub fn lead_paused(&self) -> Option<PlanCause> {
        self.go.lead_paused()
    }

    fn pending(&self) -> Option<&Slot> {
        let shown = |s: &&Slot| !s.dismissed && self.counts(s);
        self.slots.iter().find(shown)
    }

    #[cfg(test)]
    pub fn row(&self) -> Option<String> {
        self.row_with_offer(false)
    }

    pub fn row_with_offer(&self, offer: bool) -> Option<String> {
        let slot = self.pending()?;
        if let Some(row) = self.confirm_row() {
            return Some(row.into());
        }
        if self.focus == Focus::Usage {
            return Some("Buy usage or raise the limit at https://chatgpt.com/settings/usage  [t] I have, try again [n]ot now".into());
        }
        let (label, buy) = match slot.cause {
            SignInEnded => (format!("ChatGPT sign-in ended. {}", remedy(slot.why)), ""),
            PlanLimit if offer => (
                "ChatGPT plan limit reached.".into(),
                "[b]uy more usage [k] use my API key ",
            ),
            PlanLimit => ("ChatGPT plan limit reached.".into(), "[b]uy more usage "),
        };
        let tab = if self.in_front() { "" } else { "Tab: " };
        let esc = if self.in_front() { " [Esc]" } else { "" };
        Some(format!("{label}  {tab}{buy}[n]ot now{esc}"))
    }

    pub fn in_front(&self) -> bool {
        self.focus != Focus::Out
    }

    /// As Tab does.
    pub fn come_front(&mut self) {
        self.leave_front();
        if self.pending().is_some() {
            self.focus = Focus::Row;
        }
    }

    pub fn leave_front(&mut self) {
        self.focus = Focus::Out;
        self.confirm_drawn = false;
    }

    pub fn confirming(&self) -> bool {
        self.confirm_row().is_some()
    }

    pub fn confirm_row(&self) -> Option<&'static str> {
        match self.focus {
            Focus::Confirm => Some(CONFIRM_ROW),
            Focus::Marked => Some(MARKED_ROW),
            _ => None,
        }
    }

    pub fn takes_key(&self, key: &KeyEvent, completing: bool) -> bool {
        self.pending().is_some() && (self.in_front() || (!completing && key.code == KeyCode::Tab))
    }

    pub fn on_key(&mut self, key: KeyEvent, quiet: bool, offer: bool) -> (bool, Option<Act>) {
        use KeyCode::*;
        let plain = key.kind == KeyEventKind::Press && key.modifiers.is_empty();
        // Even an intervening key swallowed during the pause cancels the mark.
        if self.focus == Focus::Marked && (key.code != Enter || !plain) {
            self.focus = Focus::Confirm;
            self.confirm_drawn = false;
        }
        // App counts even a swallowed key, so a burst after Tab keeps restarting the pause.
        // Keep letters (including the n in "yarn") together in a typing burst.
        let decline = (self.confirming() && key.code == Esc)
            || (self.focus == Focus::Confirm && key.code == Enter);
        if !quiet && !decline && self.takes_key(&key, false) {
            return (true, None);
        }
        let off_plan = self.off_plan;
        let shown = |s: &&mut Slot| !s.dismissed && (s.lead || !off_plan);
        let Some(slot) = self.slots.iter_mut().find(shown) else {
            return (false, None);
        };
        let cause = slot.cause;
        match key.code {
            Tab => {
                self.leave_front();
                self.focus = Focus::Row;
            }
            Enter if self.focus == Focus::Marked => {
                if self.confirm_drawn {
                    self.focus = Focus::Confirm;
                    self.confirm_drawn = false;
                    return (true, Some(Act::UseKey(cause)));
                }
            }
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
            Char('k') if cause == PlanLimit && self.focus == Focus::Row && offer => {
                if plain {
                    self.focus = Focus::Confirm;
                    self.confirm_drawn = false;
                    return (true, Some(Act::Confirm));
                }
            }
            Char('y') if self.focus == Focus::Confirm => {
                if plain && self.confirm_drawn {
                    self.focus = Focus::Marked;
                    self.confirm_drawn = false;
                }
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
        self.pending().is_some()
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
    let (cause, answer) = match act {
        Act::Confirm => return app.transcript.aside_note(CONFIRM_NOTE),
        Act::UseKey(cause) => {
            if !offers_key(app) {
                return lost_offer(app);
            }
            let open = app.request_open();
            let Some(ctl) = &mut app.ctl else { return };
            let Some(build_key) = ctl
                .plan_hooks
                .as_ref()
                .and_then(|h| h.plan_limit_key_hook())
            else {
                return;
            };
            let provider = match build_key() {
                Ok(provider) => provider,
                Err(e) => {
                    app.notice = Some(format!(
                        "Could not use the API key: {e}. OpenAI stays on your ChatGPT plan."
                    ));
                    return;
                }
            };
            let recorded = match &ctl.sup {
                Some(sup) => sup
                    .use_openai_key(cause, provider.clone())
                    .map_err(|why| format!("Could not switch to your API key: {why}.")),
                None => ctl
                    .record(&JournalEntry::PlanAccessAnswer {
                        cause,
                        answer: PlanAnswer::UseKey,
                    })
                    .map_err(|_| {
                        "Could not record the choice. OpenAI stays on your ChatGPT plan.".to_owned()
                    }),
            };
            if let Err(notice) = recorded {
                app.notice = Some(notice);
                return;
            }
            ctl.access.to_key(provider.clone());
            let critic = ctl.critic_to_key(provider.clone(), open);
            ctl.openai_key = Some(provider);
            ctl.plan_provider = None;
            let p = &mut app.plan_prompt;
            p.on_key = true;
            p.slots.clear();
            p.leave_front();
            p.go.give(p.lead_paused().unwrap_or(cause));
            let (critic, notice) = match critic {
                Ok(line) => (line, None),
                Err(why) => (
                    None,
                    Some(format!(
                        "Could not record the critic's change: {why}. It stays on your ChatGPT plan."
                    )),
                ),
            };
            app.notice = notice;
            let paused = ctl
                .sup
                .as_ref()
                .map(|sup| sup.run_report().paused)
                .unwrap_or_default();
            let mut note = key_note(&paused);
            if let Some(line) = critic {
                note.push('\n');
                note.push_str(&line);
            }
            return app.transcript.aside_note(&note);
        }
        Act::NotNow(c) => (c, PlanAnswer::NotNow),
        Act::TryAgain(c) => (c, PlanAnswer::TryAgain),
    };
    let Some(ctl) = &app.ctl else { return };
    let p = &mut app.plan_prompt;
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
    if let Some(ctl) = app.ctl.as_ref().filter(|c| c.plan_hooks.is_some()) {
        let p = &app.plan_prompt;
        if p.key_chosen() {
            return vec![
                "ChatGPT plan: limit reached; you chose your API key for the rest of this session"
                    .into(),
            ];
        }
        for (cause, label) in [(PlanLimit, "limit reached"), (SignInEnded, "sign-in ended")] {
            let answer = match p.slots.iter().find(|s| s.cause == cause) {
                Some(s) if !p.counts(s) && ctl.dropped_sidekick() => "and there is no sidekick",
                Some(s) if !p.counts(s) => "and the sidekick has left the plan",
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
