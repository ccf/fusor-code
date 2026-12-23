//! The model screen in `fusor setup`: the one a new chat opens with, over the models that
//! this setup has just checked. Enter only saves, and no chat follows. What is saved already
//! is marked and stays unless the person picks another.

use fusor_config::{Scope, Setting};
use fusor_protocol::Access;
use fusor_protocol::critic::Depth;
use fusor_provider::catalogue::Tier;
use fusor_tui::{
    CriticRole, FirstAnswer, FirstCritic, FirstModels, FirstPicks, FirstRole, Input, ModelChoice,
    Unusable, model_name, shown_safely,
};

use super::*;
use crate::critic::{self, chat};
use crate::defaults::{Personal, efforts, tier};
use crate::headless::CriticArgs;
use crate::launch_plan::{Prompts, plan_note, shown_path};
use crate::prechat::{Asker, Prechat};

/// Whether this terminal can show the screen, by the rule that a launch goes by.
pub(super) fn draws(launch: &Launch) -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && crate::first_run::can_ask(launch.env.get("TERM").map(String::as_str))
}

/// One role as it is saved, and what the screen marks for it.
struct Role {
    saved: Option<Saved>,
    screen: FirstRole,
}

impl Role {
    /// The model marked when the screen opened.
    fn marked(&self) -> Option<&ModelRef> {
        match &self.screen {
            FirstRole::Free(choice) | FirstRole::Saved(choice) | FirstRole::Set { choice, .. } => {
                match choice {
                    ModelChoice::Model(model) => Some(model),
                    _ => None,
                }
            }
        }
    }
}

/// Why this alias names no model.
type Refusal = dyn Fn(&str) -> Option<String>;

pub(super) struct Screen<'a> {
    launch: &'a Launch,
    settings: &'a MergedSettings,
    prices: &'a Result<PriceTable, String>,
    providers: &'a BTreeMap<ProviderId, KeyStatus>,
    reach: Reach,
    proposal: Proposal,
    /// The person did not save the settings from Claude Code that are not models.
    declined: bool,
    critic_args: CriticArgs,
    refused_alias: Box<Refusal>,
    lead: Role,
    sidekick: Role,
    notes: Vec<String>,
}

fn copy(role: &FirstRole) -> FirstRole {
    match role {
        FirstRole::Free(choice) => FirstRole::Free(choice.clone()),
        FirstRole::Saved(choice) => FirstRole::Saved(choice.clone()),
        FirstRole::Set { choice, by } => FirstRole::Set {
            choice: choice.clone(),
            by: by.clone(),
        },
    }
}

fn managed<T>(setting: Option<Setting<'_, T>>) -> bool {
    setting.is_some_and(|s| s.scope == Scope::Managed)
}

const POLICY: &str = "managed policy";

impl<'a> Screen<'a> {
    pub fn new(
        launch: &'a Launch,
        settings: &'a MergedSettings,
        prices: &'a Result<PriceTable, String>,
        providers: &'a BTreeMap<ProviderId, KeyStatus>,
        reach: Reach,
        proposal: Proposal,
    ) -> Self {
        let empty = || Role {
            saved: None,
            screen: FirstRole::Free(ModelChoice::Open),
        };
        let mut screen = Self {
            launch,
            settings,
            prices,
            providers,
            reach,
            refused_alias: Box::new(proposal.refusals()),
            proposal,
            declined: false,
            critic_args: CriticArgs::default(),
            lead: empty(),
            sidekick: empty(),
            notes: vec![],
        };
        screen.open();
        screen
    }

    /// Whether any row could be picked. Without one the screen has nothing to offer.
    pub fn any_model(&self) -> bool {
        let mut all = [Tier::Lead, Tier::Sidekick].into_iter().flat_map(tier);
        all.any(|m| self.usable(&m).is_ok())
    }

    pub fn into_proposal(self) -> Proposal {
        self.proposal
    }

    fn safe(&self, text: &str) -> String {
        shown_safely(&self.reach.scanner.redact(text).text)
    }

    fn file(&self) -> String {
        let paths = &self.launch.paths;
        shown_path(&paths.fusor_dir.join("settings.json"), &paths.home)
    }

    fn choices(&self) -> ModelChoices<'_> {
        ModelChoices {
            session_sidekick: None,
            // The aliases as they are after the review.
            settings: if self.declined {
                self.settings
            } else {
                self.proposal.settings()
            },
            env: &self.launch.env,
            flags: (None, None),
            resuming: false,
            available: &self.reach.available,
        }
    }

    /// Who pays for a model, or why it cannot run. A key's own model list counts as well as
    /// the plan's, and a check that got no answer rules out no saved model.
    fn usable(&self, model: &ModelRef) -> Result<Access, Unusable> {
        let name = display_name(model.provider);
        let selection = &self.reach.selection;
        let no = |mark, why| Unusable { mark, why };
        let status = self
            .providers
            .get(&model.provider)
            .filter(|_| !selection.uses_plan(model.provider));
        let unchecked = |role: &Role| matches!(&role.saved, Some(Saved { state: State::Runs { model: m, unchecked: true }, .. }) if m == model);
        match chat::usable(model, self.prices, &self.reach.available, selection, false) {
            Ok(access) => match status {
                Some(KeyStatus::Usable(Some(list))) if !list.contains(&model.model) => {
                    let new = retired_replacement(&model.model, list);
                    let new = new.map(|new| format!(" and is retired; try {new}"));
                    let why = format!("is not offered to this {name} key");
                    Err(no("not offered", why + &new.unwrap_or_default()))
                }
                _ => Ok(access),
            },
            Err(why) if why.mark != "no key" => Err(why),
            Err(_) => match status {
                Some(KeyStatus::Unreachable)
                    if unchecked(&self.lead) || unchecked(&self.sidekick) =>
                {
                    Ok(selection.payer(model.provider))
                }
                Some(KeyStatus::Unreachable) => Err(no(
                    "not checked",
                    format!("cannot be picked because {name} could not be reached"),
                )),
                Some(KeyStatus::Refused(_)) => Err(no(
                    "key refused",
                    format!("cannot run because your {name} key was refused"),
                )),
                _ => Err(no(
                    "no key",
                    format!("cannot run because no {name} API key was found"),
                )),
            },
        }
        .map_err(|no| Unusable {
            why: self.safe(&no.why),
            ..no
        })
    }

    fn runs(&self, model: &ModelRef) -> bool {
        self.usable(model).is_ok()
    }

    /// Decide what each role opens with, and what to say about it.
    fn open(&mut self) {
        let mut notes: Vec<String> = Vec::new();
        notes.extend(plan_note(&self.reach.selection, &self.reach.available));
        let [lead, sidekick] = saved_roles(
            self.settings,
            &self.choices(),
            self.providers,
            self.prices,
            &self.refused_alias,
        );
        // `usable` asks these whether a model was saved.
        self.lead.saved = lead;
        self.sidekick.saved = sidekick;
        for saved in [&self.lead.saved, &self.sidekick.saved]
            .into_iter()
            .flatten()
        {
            if let State::Runs {
                model,
                unchecked: true,
            } = &saved.state
            {
                notes.push(not_checked(saved.role, model));
            }
        }

        let pair = default_pairing(&self.reach.available).ok();
        let stands_for = |pick: fn(&fusor_provider::pairing::Pairing) -> &ModelRef| {
            let model = pair.as_ref().map(pick).filter(|m| self.runs(m));
            model.map_or(ModelChoice::Open, |m| ModelChoice::Model(m.clone()))
        };
        let suggested = self.prices.as_ref().ok().and_then(|prices| {
            let plan = self.reach.selection.plan_models();
            suggest(&self.reach.available, plan, prices)
        });

        // Without a default pairing only a saved lead can start a chat.
        let keeps_default = self.proposal.keeps_default();
        let unset = keeps_default && pair.is_some();
        let claude = self.proposal.source();
        let imported = self.proposal.lead().cloned();
        let mut offered = Vec::new();
        if let Some(model) = &imported {
            match self.usable(model) {
                Ok(_) => offered.push(format!("lead {}", model_name(model))),
                Err(no) => notes.push(format!(
                    "Claude Code suggests the lead {} from {}, which {}. It is not marked.",
                    model_name(model),
                    claude.as_deref().unwrap_or_default(),
                    no.why
                )),
            }
        }
        if let Some(effort) = self.proposal.effort() {
            offered.push(format!("effort {effort} for the lead alone"));
        }
        if let Some(file) = &claude
            && !offered.is_empty()
        {
            let offered = offered.join(", ");
            notes.push(format!("Suggested by Claude Code, from {file}: {offered}."));
        }
        notes.extend(self.proposal.unavailable().map(str::to_owned));
        let notices = &self.proposal.diagnostics.notices;
        notes.extend(notices.iter().cloned());
        let free = |role: AgentRole, saved: &Role| {
            let policy = self.settings.model_choices(role).next();
            saved.saved.is_none() && policy.is_none_or(|s| s.scope != Scope::Managed)
        };
        let free = (
            free(AgentRole::Lead, &self.lead),
            free(AgentRole::Sidekick, &self.sidekick),
        );
        let roles = match free {
            (true, true) => Some("a lead or a sidekick"),
            (true, false) => Some("a lead"),
            (false, true) => Some("a sidekick"),
            (false, false) => None,
        };
        if let Some(roles) = roles.filter(|_| unset) {
            notes.push(format!("Only a pick saves {roles}."));
        }

        let mut policy = |role, title: &str| {
            let set = self.settings.model_choices(role).next();
            let set = set.filter(|s| s.scope == Scope::Managed)?;
            let source = ModelSource::File(set.scope, set.file.into());
            let choice = match (role, set.value) {
                (AgentRole::Sidekick, "none") => ModelChoice::None,
                (_, name) => match (self.refused_alias)(name) {
                    Some(why) => {
                        notes.push(format!(
                            "The {title} {name} that {POLICY} sets cannot run: Fusor {why}"
                        ));
                        ModelChoice::Open
                    }
                    None => self
                        .choices()
                        .resolve(role, Some(name), source)
                        .ok()
                        .and_then(|choice| choice.model)
                        .map_or(ModelChoice::Open, |m| ModelChoice::Model(m.model)),
                },
            };
            let by = POLICY.to_owned();
            Some(FirstRole::Set { choice, by })
        };
        let lead_set = policy(AgentRole::Lead, "lead");
        let sidekick_set = policy(AgentRole::Sidekick, "sidekick");

        let mut kept = |saved: &Saved, stands_for: ModelChoice| {
            let (role, stored) = (saved.role, &saved.stored);
            let choice = match &saved.state {
                State::Solo => ModelChoice::None,
                State::Runs { model, .. }
                | State::Cannot {
                    model: Some(model), ..
                } => ModelChoice::Model(model.clone()),
                State::Cannot { why, place, .. } => {
                    let named = matches!(place, Place::AsRecommended);
                    notes.push(match (named, &stands_for) {
                        (true, ModelChoice::Model(m)) => format!(
                            "Your saved {role} is {stored}, which is {} with these keys. It stays \
                             unless you pick a model.",
                            model_name(m)
                        ),
                        _ => format!(
                            "Your saved {role} {stored} cannot run: {}. It stays unless you pick \
                             another.",
                            why.trim_end_matches('.')
                        ),
                    });
                    if named { stands_for } else { ModelChoice::Open }
                }
            };
            FirstRole::Saved(choice)
        };
        let lead = match (lead_set, &self.lead.saved) {
            (Some(set), _) => set,
            (None, Some(saved)) => kept(saved, stands_for(|p| &p.lead)),
            (None, None) if unset => FirstRole::Saved(stands_for(|p| &p.lead)),
            (None, None) => {
                let own = suggested.iter().map(|s| s.lead.clone());
                let own = own.chain(pair.iter().map(|p| p.lead.clone()));
                let own = || own.clone().find(|m| self.runs(m)).map(|m| self.quiet(m));
                let first = imported.filter(|m| self.runs(m)).or_else(own);
                FirstRole::Free(first.map_or(ModelChoice::Open, ModelChoice::Model))
            }
        };
        let sidekick = match (sidekick_set, &self.sidekick.saved) {
            (Some(set), _) => set,
            (None, Some(saved)) => kept(saved, stands_for(|p| &p.sidekick)),
            (None, None) if unset => FirstRole::Saved(stands_for(|p| &p.sidekick)),
            (None, None) => FirstRole::Free(match &suggested {
                Some(s) => match &s.sidekick {
                    Some(m) if matches!(&lead, FirstRole::Free(ModelChoice::Model(l)) | FirstRole::Saved(ModelChoice::Model(l)) if l == m) => {
                        ModelChoice::None
                    }
                    Some(m) if self.runs(m) => ModelChoice::Model(m.clone()),
                    Some(_) => ModelChoice::Open,
                    None => ModelChoice::None,
                },
                None => ModelChoice::Open,
            }),
        };
        if keeps_default && !unset && matches!(lead, FirstRole::Free(ModelChoice::Model(_))) {
            notes.push(format!(
                "{NO_DEFAULT_PAIRING} Enter saves the models marked here."
            ));
        }
        self.notes = notes.iter().map(|note| self.safe(note)).collect();
        self.lead.screen = lead;
        self.sidekick.screen = sidekick;
    }

    /// `lead`, or another when it is the saved critic too: beside its own critic a lead would
    /// have Fusor ask for another at each launch.
    fn quiet(&self, lead: ModelRef) -> ModelRef {
        let quiet = |m: &ModelRef| self.critic(m).refusal.is_none();
        if quiet(&lead) {
            return lead;
        }
        let others: Vec<_> = tier(Tier::Lead)
            .filter(|m| self.runs(m) && quiet(m))
            .collect();
        // One that is the saved sidekick as well comes last.
        let sidekick = self.sidekick.saved.as_ref().map(|s| &s.state);
        let twice =
            |m: &ModelRef| matches!(sidekick, Some(State::Runs { model, .. }) if model == m);
        let found = others.iter().find(|m| !twice(m)).or(others.first());
        found.cloned().unwrap_or(lead)
    }

    /// The effort that Claude Code's settings suggest, for the lead alone.
    fn suggested_effort(&self) -> Option<Effort> {
        serde_json::from_value(self.proposal.effort()?.into()).ok()
    }

    /// The critic as it is saved. Only managed policy fixes it.
    fn critic(&self, lead: &ModelRef) -> FirstCritic {
        let mut skipped = vec![];
        let chosen = self.choices().choose_critic(
            lead,
            self.critic_args.choices(self.settings, None),
            |m| self.usable(m).map(drop).map_err(|no| no.why),
            &self.refused_alias,
            &mut skipped,
        );
        let (paths, scanner) = (&self.launch.paths, &self.reach.scanner);
        let mut critic = critic::beside(lead, chosen, &skipped, "at each launch", paths, scanner);
        if !managed(self.settings.critic_choices().next())
            && let FirstRole::Set { choice, .. } = critic.role
        {
            critic.role = FirstRole::Saved(choice);
        }
        critic
    }

    fn auto(&self, lead: &ModelRef) -> Option<ModelRef> {
        let check = |m: &ModelRef| self.usable(m).map(drop).map_err(|no| no.why);
        critic::alternatives(lead, &check).next()
    }

    /// `None` without a price table, which the screen needs.
    pub fn models(&self) -> Option<FirstModels<'_>> {
        let settings = self.settings;
        let effort = self.suggested_effort();
        let fixed = managed(settings.lead_effort()) || managed(settings.sidekick_effort());
        let saved = settings.lead_effort().is_some();
        Some(FirstModels {
            lead: copy(&self.lead.screen),
            sidekick: copy(&self.sidekick.screen),
            critic: Box::new(|lead| self.critic(lead)),
            usable: Box::new(|model| self.usable(model)),
            auto: Box::new(|lead| self.auto(lead)),
            efforts: Box::new(efforts(settings, None, effort, &self.reach.available)),
            effort_by: fixed.then(|| POLICY.to_owned()),
            effort_left: match effort {
                Some(effort) => Some(format!(
                    "Left alone, Enter saves Claude Code's {} for the lead alone.",
                    effort.as_str()
                )),
                None => saved.then(|| "Left alone, your saved effort stays.".to_owned()),
            },
            prices: self.prices.as_ref().ok()?,
            notes: self.notes.clone(),
            alone: None,
            keeps_sidekick: false,
            file: self.file(),
            starts: false,
            setup: true,
        })
    }

    /// The settings from Claude Code that the screen does not ask about. They are answered
    /// before it opens, so that no key on it loses them.
    fn review_others(&mut self) -> Result<(), NotSaved> {
        let others = self.proposal.others();
        if others.is_empty() {
            return Ok(());
        }
        for line in others {
            println!("{}", self.safe(&line));
        }
        self.others(confirm("Save these settings? [y/N] "))
    }

    fn others(&mut self, yes: bool) -> Result<(), NotSaved> {
        if yes {
            self.proposal.save_others()?;
            println!("Saved to {}.", self.file());
        } else {
            self.proposal.leave_others().inspect_err(|_| {
                eprintln!(
                    "Could not record your No, so the next chat may still carry these settings over."
                );
            })?;
            self.declined = true;
            self.open();
            println!("Not saved. fusor setup shows them again.");
        }
        Ok(())
    }

    /// Review, screen and save. Returns the exit code.
    pub fn run(mut self, rt: &tokio::runtime::Runtime) -> u8 {
        if let Err(e) = self.review_others() {
            return save_failed(e);
        }
        let Some(models) = self.models() else {
            return exit::FAILED;
        };
        let answer = rt.block_on(async {
            // A signal at the screen gives the terminal back before it ends setup.
            let mut pre = match Prechat::new() {
                Ok(pre) => pre,
                Err(e) => {
                    eprintln!("fusor: cannot set up the terminal or listen for signals: {e}");
                    return None;
                }
            };
            let mut input = Input::default();
            let mut asker = Asker {
                pre: &mut pre,
                input: &mut input,
            };
            Some(asker.pick_models(models).await)
        });
        let Some(answer) = answer else {
            return exit::FAILED;
        };
        let (lines, code) = self.answer(answer);
        for line in lines {
            println!("{line}");
        }
        code
    }

    /// What the answer does, the lines that say so and the exit code.
    fn answer(self, answer: FirstAnswer) -> (Vec<String>, u8) {
        match answer {
            FirstAnswer::Interrupt => (vec![], exit::INTERRUPTED),
            FirstAnswer::Esc => self.leave(),
            FirstAnswer::Save(picks) | FirstAnswer::Once(picks) => self.save(picks),
        }
    }

    /// Why a saved role that stays cannot run.
    fn broken(&self, role: &Role) -> Option<String> {
        let saved = role.saved.as_ref()?;
        let why = match (&role.screen, role.marked(), &saved.state) {
            (FirstRole::Saved(_), Some(model), _) => self.usable(model).err()?.why,
            (FirstRole::Saved(_), None, State::Cannot { why, .. }) => format!("cannot run: {why}"),
            _ => return None,
        };
        Some(self.safe(&format!(
            "Kept your saved {} {}, which {}. Run fusor setup again to pick another.",
            saved.role,
            saved.stored,
            why.trim_end_matches('.')
        )))
    }

    /// The saved roles that stay: the ones that run under this verb, then the ones that
    /// cannot run with the reason.
    fn staying(&self, verb: &str, stays: [bool; 2]) -> (Vec<String>, Vec<String>) {
        let (mut kept, mut broken) = (vec![], vec![]);
        for (role, _) in [&self.lead, &self.sidekick]
            .into_iter()
            .zip(stays)
            .filter(|r| r.1)
        {
            if let Some(line) = self.broken(role) {
                broken.push(line);
            } else if let Some(saved) = role.saved.as_ref().filter(|s| s.kept()) {
                let line = format!("{verb} {}: {}.", saved.role, saved.shown());
                kept.push(self.safe(&line));
            }
        }
        (kept, broken)
    }

    /// What to say when neither a saved lead, one from policy nor the default pairing starts a
    /// chat. `lead` is the one in force.
    fn no_lead(&self, lead: Option<&ModelRef>) -> Option<&'static str> {
        if lead.is_some_and(|m| self.runs(m)) {
            return None;
        }
        Some(match &self.lead.screen {
            FirstRole::Set { .. } => "The lead that managed policy sets cannot run.",
            _ => "No lead is saved. A new chat asks for one.",
        })
    }

    fn leave(self) -> (Vec<String>, u8) {
        let mut lines = vec!["Your models stay as they are.".to_owned()];
        let (kept, broken) = self.staying("Saved", [true, true]);
        lines.extend(kept);
        // A mark that was only suggested is not in force.
        let marked = self.lead.marked();
        let marked = marked.filter(|_| !matches!(self.lead.screen, FirstRole::Free(_)));
        let no_lead = self.no_lead(marked);
        let code = if no_lead.is_none() && broken.is_empty() {
            exit::OK
        } else {
            exit::FAILED
        };
        // A saved lead that cannot run says so itself.
        let no_lead = no_lead.filter(|_| self.broken(&self.lead).is_none());
        lines.extend(no_lead.map(str::to_owned));
        lines.extend(broken);
        let source = self.proposal.source();
        match (self.proposal.leave(), source) {
            (Ok(true), source) => lines.push(format!(
                "What {} suggests was not saved. fusor setup shows it again.",
                source.as_deref().unwrap_or("Claude Code")
            )),
            (Ok(false), _) => {}
            (Err(e), _) => {
                lines.push(not_saved(e));
                return (lines, exit::FAILED);
            }
        }
        (lines, code)
    }

    fn save(self, picks: FirstPicks) -> (Vec<String>, u8) {
        // A pick of what is saved already leaves the file's own spelling.
        let same = |role: &Role, pick: &ModelChoice| match (&role.saved, pick) {
            (Some(saved), pick) => match (&saved.state, pick) {
                (State::Runs { model, .. }, ModelChoice::Model(m)) => model == m,
                (State::Solo, ModelChoice::None) => true,
                _ => false,
            },
            (None, _) => false,
        };
        let lead = picks
            .lead
            .filter(|m| !same(&self.lead, &ModelChoice::Model(m.clone())));
        let sidekick = picks.sidekick.filter(|c| !same(&self.sidekick, c));
        let lead_now = lead.as_ref().or(self.lead.marked()).cloned();
        let sidekick_now = match &sidekick {
            Some(ModelChoice::Model(model)) => Some(model.clone()),
            Some(_) => None,
            None => self.sidekick.marked().cloned(),
        };
        let beside = lead_now.as_ref().map(|lead| self.critic(lead));
        let own = beside.as_ref().map(|critic| match &critic.role {
            FirstRole::Free(choice) | FirstRole::Saved(choice) | FirstRole::Set { choice, .. } => {
                choice
            }
        });
        let critic = picks.critic.filter(|pick| Some(pick) != own);
        let critic_now = match critic.as_ref().or(own) {
            _ if critic.is_none() && beside.as_ref().is_some_and(|c| c.refusal.is_some()) => None,
            Some(ModelChoice::Model(model)) => Some(model.clone()),
            Some(ModelChoice::Auto) => lead_now.as_ref().and_then(|lead| self.auto(lead)),
            _ => None,
        };

        let sidekick = sidekick.as_ref().and_then(ModelChoice::typed);
        let critic = critic.as_ref().and_then(ModelChoice::typed);
        let personal = Personal {
            lead: lead.as_ref(),
            sidekick: sidekick.as_deref(),
            critic: critic.as_deref(),
            pair_effort: picks.effort,
        };
        let stays = [lead.is_none(), sidekick.is_none()];
        let (mut after, broken) = self.staying("Keeping your saved", stays);
        let no_lead = self.no_lead(lead_now.as_ref());
        let code = if no_lead.is_none() && broken.is_empty() {
            exit::OK
        } else {
            exit::FAILED
        };
        let no_lead = no_lead.filter(|_| lead.is_some() || self.broken(&self.lead).is_none());
        after.extend(no_lead.map(str::to_owned));
        after.extend(broken);
        let reached = |m: &Option<ModelRef>| {
            let model = m.clone()?;
            Some((self.usable(&model).ok()?, model))
        };
        if let Some((_, lead)) = reached(&lead_now) {
            let sidekick = reached(&sidekick_now).map(|(_, m)| m);
            let critic = reached(&critic_now).map(|(access, model)| CriticRole {
                source: if personal.critic.is_none()
                    && managed(self.settings.critic_choices().next())
                {
                    POLICY.to_owned()
                } else {
                    self.file()
                },
                model,
                access,
                depth: Depth::default(),
            });
            let label = self.reach.selection.label();
            let to = destinations(&lead, sidekick.as_ref(), label, critic.as_ref());
            after.push(self.safe(&format!("Code goes to: {to}")));
            let dir = &self.launch.paths.fusor_dir;
            after.extend(price_lines(self.prices, &lead, sidekick.as_ref(), dir));
        }

        let path = self.file();
        let named = personal.named();
        let safe = |text: &str| shown_safely(&self.reach.scanner.redact(text).text);
        match self.proposal.save_picks(&personal) {
            Ok((saved, _)) if saved.is_empty() => {
                after.insert(0, "Nothing to save: no model was changed.".to_owned());
            }
            Ok((saved, record)) => {
                let line = format!("Saved to {path}: {}.", saved.join(", "));
                after.insert(0, safe(&line));
                if let Some(e) = record {
                    after.insert(1, safe(&not_saved(e)));
                    return (after, exit::FAILED);
                }
            }
            Err(e) => {
                let mut lines = vec![safe(&not_saved(e))];
                if !named.is_empty() {
                    lines.push(safe(&format!(
                        "Your picks were not saved: {named}. Run fusor setup again to pick them."
                    )));
                }
                return (lines, exit::FAILED);
            }
        }
        (after, code)
    }
}

#[cfg(test)]
mod tests;
