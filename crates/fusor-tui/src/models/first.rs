//! The model screen before the first chat: the chat's board, read by the loop that asks the
//! other questions there. Nothing is running yet, so no row is in use, nothing waits, no
//! history is read again and no second question follows. In their place the screen says
//! where every marked model sends code and who pays, and Enter waits until that is in view.
//! `fusor setup` shows the same screen. There Enter only saves, and what is saved already can
//! be changed.

use std::io;
use std::time::Instant;

use super::*;
use crate::Unusable;
use crate::ask::{Answer, Ask, Asking, Step, read};
use crate::{Input, shown_safely};

/// A role as the screen opens.
pub enum FirstRole {
    /// The person's to choose. It starts marked, except as [`Choice::Open`].
    Free(Choice),
    /// Saved already, and the person's to change. The mark starts here, and [`Choice::Open`]
    /// stands for a name that no model has. Only a pick replaces it, also when it cannot run.
    Saved(Choice),
    /// Chosen already, by the setting or flag named, and shown only. [`Choice::Open`] stands
    /// for a name that no model has.
    Set { choice: Choice, by: String },
}

type Usable<'a> = dyn Fn(&ModelRef) -> Result<Access, Unusable> + 'a;
/// What launch does about a critic that is set and cannot review for a lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It ends, so that lead cannot be picked.
    Stops,
    /// It asks for another critic after this screen.
    Asks,
}

/// The critic as one lead leaves it.
pub struct FirstCritic {
    pub role: FirstRole,
    pub refusal: Option<Refusal>,
    /// The critics that are not used beside this lead, and why.
    pub notes: Vec<String>,
}

type Critic<'a> = dyn Fn(&ModelRef) -> FirstCritic + 'a;
type AutoCritic<'a> = dyn Fn(&ModelRef) -> Option<ModelRef> + 'a;
type Efforts<'a> = dyn Fn(&ModelRef, Option<&ModelRef>) -> (Effort, Option<Effort>) + 'a;

/// What a launch knows about the models. Each closure answers from what launch has read, and
/// asks no provider.
pub struct FirstModels<'a> {
    pub lead: FirstRole,
    pub sidekick: FirstRole,
    /// A model cannot review its own work, so what is set can depend on the lead.
    pub critic: Box<Critic<'a>>,
    /// Who pays for a model, or what it lacks.
    pub usable: Box<Usable<'a>>,
    /// The critic that `auto` gives this lead.
    pub auto: Box<AutoCritic<'a>>,
    /// What the lead and the sidekick ask for when the scale is left alone.
    pub efforts: Box<Efforts<'a>>,
    /// The flag or setting that sets an effort already.
    pub effort_by: Option<String>,
    /// What Enter saves when the scale is left alone, if that is anything.
    pub effort_left: Option<String>,
    pub prices: &'a PriceTable,
    /// What else to know before an answer.
    pub notes: Vec<String>,
    /// Why this chat cannot use a sidekick. One can still be marked for other chats.
    pub alone: Option<String>,
    /// Enter leaves the sidekick in the file as it is.
    pub keeps_sidekick: bool,
    /// The file Enter saves to.
    pub file: String,
    /// Esc starts the chat, as it can run without an answer. Otherwise it quits.
    pub starts: bool,
    /// No chat follows: Enter only saves, Esc saves nothing, and there is no `s`.
    pub setup: bool,
}

/// What the person confirmed. A role that was set already is `None`, and so is a saved one
/// without a pick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirstPicks {
    pub lead: Option<ModelRef>,
    /// A model or [`Choice::None`].
    pub sidekick: Option<Choice>,
    /// `None` as well when the person left it alone.
    pub critic: Option<Choice>,
    pub effort: Option<Effort>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FirstAnswer {
    Save(FirstPicks),
    /// For this run only.
    Once(FirstPicks),
    Esc,
    Interrupt,
}

pub struct FirstScreen<'a> {
    scanner: fusor_secrets::Scanner,
    models: FirstModels<'a>,
    board: Board,
}

/// The answers of [`FirstScreen::on_key`], as rows of a question.
const SAVE: usize = 0;
const ONCE: usize = 1;

/// Safe to show: a role that is set can carry a name from a folder.
fn label(model: &ModelRef) -> String {
    shown_safely(&name(model))
}

impl<'a> FirstScreen<'a> {
    pub fn new(models: FirstModels<'a>) -> Self {
        let file = models.file.clone();
        let host = if models.setup {
            Host::Setup { file }
        } else {
            let starts = models.starts;
            Host::First { file, starts }
        };
        let role = match (&models.lead, &models.sidekick) {
            (FirstRole::Set { .. }, FirstRole::Free(_)) => Role::Sidekick,
            _ => Role::Lead,
        };
        Self {
            scanner: fusor_secrets::Scanner::empty(),
            board: Board::hosted(host, role),
            models,
        }
    }

    /// Recheck combined and wrapped rows against the launch's known values.
    pub fn with_scanner(mut self, scanner: &fusor_secrets::Scanner) -> Self {
        self.scanner = scanner.clone();
        self
    }

    /// Show the prepared screen with the same reader as the other launch questions.
    pub async fn ask(self, input: &mut Input) -> io::Result<FirstAnswer> {
        let mut asking = Asking::over(self, Instant::now());
        let answer = read(&mut asking, input).await?;
        Ok(asking.into_inner().answer(answer))
    }

    fn critic(&self, lead: &Column) -> FirstCritic {
        match &lead.mark {
            Choice::Model(lead) => (self.models.critic)(lead),
            _ => FirstCritic {
                role: FirstRole::Free(Choice::None),
                refusal: None,
                notes: vec![],
            },
        }
    }

    fn usable(&self, model: &ModelRef) -> bool {
        (self.models.usable)(model).is_ok()
    }

    /// `rows` as a column. A role that is set is there to read, with its source.
    fn column(&self, role: Role, state: &FirstRole, mut rows: Vec<Row>) -> Column {
        match state {
            FirstRole::Free(first) => {
                let can = |choice: &Choice| rows.iter().any(|r| r.usable && r.choice == *choice);
                let first = match first {
                    Choice::Model(_) if !can(first) => rows
                        .iter()
                        .find(|r| r.usable)
                        .map_or(Choice::Open, |r| r.choice.clone()),
                    _ => first.clone(),
                };
                Column::new(rows, first, self.board.pick(role))
            }
            FirstRole::Saved(choice) => Column::new(rows, choice.clone(), self.board.pick(role)),
            FirstRole::Set { choice, by } => {
                let title = role.title().to_lowercase();
                let mut why = format!("{by} sets the {title}.");
                if let Choice::Model(model) = choice
                    && let Err(no) = (self.models.usable)(model)
                {
                    why.push_str(&format!(" {} {}.", label(model), no.why));
                }
                // Its mark stands for the choice, so no reason takes the price's place.
                for row in rows.iter_mut().filter(|r| r.choice == *choice) {
                    row.reason = "";
                }
                read_only(rows, choice.clone(), &why)
            }
        }
    }

    fn row(&self, model: ModelRef, extra: Option<(&'static str, String)>) -> Row {
        let (reason, detail, account) = match (extra, (self.models.usable)(&model)) {
            (Some((mark, why)), _) => (mark, why, None),
            (None, Ok(access)) => ("", String::new(), Some(sent_and_paid(&model, access))),
            (None, Err(no)) => (no.mark, format!("{} {}.", label(&model), no.why), None),
        };
        Row {
            name: label(&model),
            price: list_price(self.models.prices, &model),
            choice: Choice::Model(model),
            reason,
            detail,
            usable: account.is_some(),
            dim: account.is_none(),
            account,
        }
    }

    /// A tier's models, with the role's own first when it is from outside the tier.
    fn tier(&self, tier: Tier, role: &FirstRole) -> Vec<ModelRef> {
        let (FirstRole::Free(first)
        | FirstRole::Saved(first)
        | FirstRole::Set { choice: first, .. }) = role;
        let own = match first {
            Choice::Model(model) => vec![model],
            _ => vec![],
        };
        tier_models(tier, &own, |m| self.usable(m))
    }

    fn columns(&self) -> Columns {
        let leads = self.tier(Tier::Lead, &self.models.lead).into_iter();
        let leads = leads.map(|model| {
            let critic = (self.models.critic)(&model);
            let why = match &critic.role {
                FirstRole::Set {
                    choice: Choice::Model(critic),
                    by,
                } if same_model(critic, &model) => Some(by),
                _ => None,
            };
            // Another critic can be found for this lead unless launch would stop.
            let why = why.filter(|_| critic.refusal == Some(Refusal::Stops));
            let why = why.map(|by| {
                let is = format!("is the critic that {by} sets");
                ("critic", own_work(&label(&model), &is))
            });
            self.row(model, why)
        });
        let lead = self.column(Role::Lead, &self.models.lead, leads.collect());
        let critic = self.critic(&lead).role;
        let leader = match &lead.mark {
            Choice::Model(model) => Some(model),
            _ => None,
        };
        let sidekicks = self.tier(Tier::Sidekick, &self.models.sidekick).into_iter();
        let mut sidekicks: Vec<_> = sidekicks.map(|model| self.row(model, None)).collect();
        let alone = "The lead does all the work itself.".to_owned();
        sidekicks.push(plain_row(Choice::None, "None", alone, true));

        let models = self.tier(Tier::Lead, &critic);
        let listed = MODELS.iter().filter(|m| m.tier == Tier::Lead).count();
        let outside = models.len() - listed;
        let rows = models.into_iter().map(|model| {
            let leads = leader.is_some_and(|lead| same_model(lead, &model));
            let why = leads.then(|| {
                (
                    "lead",
                    own_work(&label(&model), "is your pick for the lead"),
                )
            });
            self.row(model, why)
        });
        let mut critics: Vec<_> = rows.collect();
        let auto = leader.and_then(|lead| (self.models.auto)(lead));
        let (name, detail) = match auto.as_ref().map(|m| (m, (self.models.usable)(m))) {
            Some((model, Ok(access))) => (
                format!("Auto ({})", label(model)),
                format!("Picks {} · {}", label(model), sent_and_paid(model, access)),
            ),
            _ => (
                "Auto".to_owned(),
                "No other lead-tier model is available.".to_owned(),
            ),
        };
        let marked = matches!(self.board.pick(Role::Critic), Some(Choice::Auto))
            || matches!(
                &critic,
                FirstRole::Saved(Choice::Auto)
                    | FirstRole::Set {
                        choice: Choice::Auto,
                        ..
                    }
            ) && self.board.pick(Role::Critic).is_none();
        let name = if marked { &name } else { "Auto" };
        critics.insert(
            outside,
            plain_row(Choice::Auto, name, detail, auto.is_some()),
        );
        let off = "The lead answers without an extra review.".to_owned();
        critics.insert(outside, plain_row(Choice::None, "None", off, true));
        let sidekick = self.column(Role::Sidekick, &self.models.sidekick, sidekicks);
        let critic = self.column(Role::Critic, &critic, critics);
        [lead, sidekick, critic]
    }

    fn scale(&self, columns: &Columns) -> Scale {
        let [lead, sidekick, _] = columns;
        let model = |column: &Column| match &column.mark {
            Choice::Model(model) => Some(model.clone()),
            _ => None,
        };
        let (lead, sidekick) = match model(lead) {
            Some(lead) => (self.models.efforts)(&lead, model(sidekick).as_ref()),
            None => (Effort::Medium, None),
        };
        let detail = match (&self.models.effort_by, &self.models.effort_left) {
            (Some(by), _) => format!("{by} sets the effort."),
            (None, Some(left)) => format!("A stop is for the lead and the sidekick. {left}"),
            (None, None) => {
                "For the lead and the sidekick. Left alone, it saves nothing.".to_owned()
            }
        };
        Scale {
            lead,
            sidekick,
            chosen: None,
            usable: self.models.effort_by.is_none(),
            detail,
        }
    }

    fn saved(&self, role: &str) -> bool {
        let role = match role {
            "lead" => &self.models.lead,
            "sidekick" => &self.models.sidekick,
            _ => return false,
        };
        matches!(role, FirstRole::Saved(_))
    }

    /// Where code goes and who pays for every model marked, a line for each payer, and what
    /// else an answer has to know.
    fn facts(&self, columns: &Columns) -> Vec<String> {
        let [lead, sidekick, critic] = columns;
        let FirstCritic { refusal, notes, .. } = self.critic(lead);
        let auto = match (&critic.mark, &lead.mark) {
            (Choice::Auto, Choice::Model(lead)) => (self.models.auto)(lead),
            _ => None,
        };
        let model = |choice: &Choice| match choice {
            Choice::Model(model) => Some(model.clone()),
            _ => None,
        };
        let roles = [
            ("lead", model(&lead.mark)),
            ("sidekick", model(&sidekick.mark)),
            (
                "critic",
                model(&critic.mark).or(auto).filter(|_| refusal.is_none()),
            ),
        ];
        let mut elsewhere = None;
        let mut sent: Vec<(String, Vec<String>)> = Vec::new();
        let mut facts = Vec::new();
        for (role, model) in roles {
            let Some(model) = model else { continue };
            let entry = format!("{role} {}", label(&model));
            match (self.models.usable)(&model) {
                Ok(access) => {
                    let to = shown_safely(&sent_and_paid(&model, access));
                    if role == "sidekick" && self.models.alone.is_some() {
                        elsewhere = Some(format!("For other chats only: {entry} · {to}"));
                        continue;
                    }
                    match sent.iter_mut().find(|(at, _)| *at == to) {
                        Some((_, entries)) => entries.push(entry),
                        None => sent.push((to, vec![entry])),
                    }
                }
                Err(no) if self.saved(role) => facts.push(format!(
                    "Your saved {role}, {}, {}. It stays unless you pick another.",
                    label(&model),
                    no.why
                )),
                // Only a role that is set can be marked and not run.
                Err(no) => facts.push(format!("Not used: {entry}, which {}.", no.why)),
            }
        }
        let sent = sent.into_iter();
        let sent = sent.map(|(to, roles)| format!("Sends code to {to}: {}", roles.join(", ")));
        facts.splice(0..0, sent);
        match &self.models.alone {
            Some(why) => {
                facts.push(why.clone());
                facts.extend(elsewhere);
            }
            None if sidekick.mark == Choice::None => {
                facts.push("No sidekick: the lead works alone.".to_owned());
            }
            None => {}
        }
        // Fusor's own mark, which Enter saves as if it were picked.
        if matches!(self.models.sidekick, FirstRole::Free(_))
            && sidekick.mark == Choice::None
            && self.board.pick(Role::Sidekick).is_none()
            && !self.models.keeps_sidekick
        {
            facts.push("Enter saves None, so new chats start without a sidekick.".to_owned());
        }
        facts.extend(notes);
        facts.extend(self.models.notes.iter().cloned());
        facts
    }

    fn wrapped(&self, columns: &Columns, width: usize) -> Vec<String> {
        let facts = self.facts(columns);
        let rows = facts.iter().flat_map(|fact| {
            let safe = crate::words::Typed::Command.show(fact, Some(&self.scanner));
            crate::words::wrap_line(&Line::from(safe), width as u16)
                .into_iter()
                .map(|row| row.to_string())
        });
        rows.collect()
    }

    /// The answer that a key of the reader gave.
    pub fn answer(&self, answer: Answer) -> FirstAnswer {
        let once = match answer {
            Answer::Esc => return FirstAnswer::Esc,
            Answer::Interrupt => return FirstAnswer::Interrupt,
            Answer::Row(row) => row == ONCE,
        };
        let [lead, sidekick, critic] = self.columns();
        let picked = |role, mark: &Choice| self.board.pick(role) == Some(mark);
        let taken = |state: &FirstRole, role, mark: &Choice| match state {
            FirstRole::Free(_) => true,
            FirstRole::Saved(_) => picked(role, mark),
            FirstRole::Set { .. } => false,
        };
        let set_critic = matches!(self.critic(&lead).role, FirstRole::Set { .. });
        let lead_taken = taken(&self.models.lead, Role::Lead, &lead.mark);
        let sidekick_taken = taken(&self.models.sidekick, Role::Sidekick, &sidekick.mark);
        let picks = FirstPicks {
            lead: match lead.mark {
                Choice::Model(model) if lead_taken => Some(model),
                _ => None,
            },
            sidekick: sidekick_taken.then_some(sidekick.mark),
            critic: Some(critic.mark).filter(|mark| !set_critic && picked(Role::Critic, mark)),
            effort: self.board.effort(),
        };
        if once {
            FirstAnswer::Once(picks)
        } else {
            FirstAnswer::Save(picks)
        }
    }
}

fn once(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('s' | 'S')) && (key.modifiers - KeyModifiers::SHIFT).is_empty()
}

fn drawn_width(width: u16) -> usize {
    usize::from(width.min(board::BOARD_WIDTH))
}

impl Ask for FirstScreen<'_> {
    fn lines(&self, width: u16, height: u16, waiting: bool) -> Vec<Line<'static>> {
        let mut columns = self.columns();
        let scale = self.scale(&columns);
        let facts = self.wrapped(&columns, drawn_width(width));
        for row in columns.iter_mut().flat_map(|c| &mut c.rows) {
            let safe = |s: &str| crate::words::Typed::Command.show(s, Some(&self.scanner));
            row.name = safe(&row.name);
            row.detail = safe(&row.detail);
        }
        let size = (usize::from(width), usize::from(height));
        let mut lines = self.board.lines(
            &columns,
            &scale,
            facts,
            size,
            Palette::terminal().act,
            Some(&self.scanner),
        );
        if waiting && let Some(keys) = lines.last_mut() {
            *keys = crate::words::menu_line(
                Line::styled("keys active in a moment", Palette::DIM),
                usize::from(width),
                Some(&self.scanner),
            );
        }
        lines
    }

    fn rows(&self, width: u16) -> u16 {
        let columns = self.columns();
        let scale = self.scale(&columns);
        let width = drawn_width(width);
        // Room for a payer more than now, so that most picks move nothing.
        let facts = self.wrapped(&columns, width).len().max(3);
        let rows = self.board.first_rows(&columns, &scale, facts, width);
        u16::try_from(rows).unwrap_or(u16::MAX)
    }

    fn least(&self, width: u16) -> u16 {
        let width = drawn_width(width);
        let facts = self.wrapped(&self.columns(), width).len();
        u16::try_from(Board::least(facts, width)).unwrap_or(u16::MAX)
    }

    fn too_small(&self, narrow: bool) -> String {
        let how = if narrow { "wider" } else { "taller" };
        let esc = match (self.models.setup, self.models.starts) {
            (true, _) => "Esc leaves your models as they are.",
            (false, true) => "Esc starts without saving.",
            (false, false) => "Esc quits.",
        };
        format!("Make the window {how} to choose models. {esc}")
    }

    fn confirms(&self, key: KeyCode) -> bool {
        key == KeyCode::Enter || !self.models.setup && matches!(key, KeyCode::Char('s' | 'S'))
    }

    fn on_key(&mut self, key: KeyEvent) -> Step {
        if key.code == KeyCode::Esc {
            return Step::Done(Answer::Esc);
        }
        let columns = self.columns();
        let scale = self.scale(&columns);
        let once = !self.models.setup && once(key);
        let key = if once {
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        } else {
            key
        };
        match self.board.on_key(key, &columns, &scale) {
            Act::Stay => Step::Redraw,
            Act::Close | Act::Apply => {
                let [lead, sidekick, _] = &columns;
                let missing = [
                    (&self.models.lead, lead, "a lead"),
                    (&self.models.sidekick, sidekick, "a sidekick, or None,"),
                ];
                let missing = missing.iter().find(|(role, column, _)| {
                    matches!(role, FirstRole::Free(_)) && column.mark == Choice::Open
                });
                if let Some((.., role)) = missing {
                    self.board.refusal = Some(format!("Pick {role} first, with Space."));
                    return Step::Redraw;
                }
                Step::Done(Answer::Row(if once { ONCE } else { SAVE }))
            }
        }
    }
}

/// Show the screen on this process's terminal until it is answered. It leaves nothing behind.
pub async fn first_models(models: FirstModels<'_>, input: &mut Input) -> io::Result<FirstAnswer> {
    FirstScreen::new(models).ask(input).await
}

#[cfg(test)]
mod tests;
