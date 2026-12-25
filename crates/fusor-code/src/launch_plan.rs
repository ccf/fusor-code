//! What the keys and the selected models allow at launch. Planning makes no requests.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_config::{MergedSettings, Scope};
use fusor_protocol::{AgentRole, Effort, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::models::parse_model_ref;
use fusor_provider::pairing::{PlanModels, SIDEKICK, pairings, suggest};
use fusor_provider::pricing::PriceTable;
use fusor_supervisor::profile::LevelName;
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{FirstAnswer, FirstModels, model_name, sent_to};

use crate::access::{Access, Selection, SignIn, Stop};
use crate::headless::{
    CriticArgs, ModelChoices, ModelError, ModelSource, Models, OwnChoice, ProviderKeys,
    ResolvedModel, RoleChoice, Skipped, built, has_price,
};
use crate::held::{Answered, Held, sidekick_name};
use crate::setup::{self, KeyOutcome, KeyStatus, KeyStep};
use crate::{credentials, exit, launch};

pub(crate) enum Plan {
    Run(Models),
    NoKey,
    Cannot(Cannot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Lead,
    Sidekick,
    NoFusion,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Why {
    NoKey(ProviderId),
    NoPrice,
    NotBuilt,
    NotListed,
    Invalid,
}

pub(crate) struct Cannot {
    pub which: Which,
    pub model: Option<ModelRef>,
    pub why: Why,
    /// The file that supplied the name, unless it was the user's Fusor settings.
    pub source: Option<PathBuf>,
    /// The ordinary diagnostic, before the plan-only advice in `remedy`.
    today: String,
    /// A working choice to keep when offering replacements in chat.
    kept: Option<RoleChoice>,
    /// A replacement lead is still useful when the configured scout cannot run.
    scout_failure: Option<String>,
}

/// `prices` is the table as it loaded. A table that cannot be read is reported only once
/// a key is present and a lead is chosen, so no key at all is said first.
pub(crate) fn plan(
    ctx: &Interactive<'_>,
    available: &BTreeSet<ProviderId>,
    skipped: &mut Skipped,
    check_key: impl Fn(ProviderId) -> Result<(), String>,
) -> Result<Plan, String> {
    let mut plan = plan_roles(ctx, available, skipped, check_key)?;
    // A lead failure can precede sidekick resolution. Check the other role
    // before reporting skips, even when the person might decline the question.
    if ctx.draws
        && !available.is_empty()
        && let Plan::Cannot(stop) = &mut plan
    {
        stop.kept = match ctx.other_role(stop.which, available, skipped) {
            // A sidekick override cannot block the question that repairs a lead.
            Err(reason) if ctx.scout_only && stop.which != Which::Sidekick => {
                stop.scout_failure = Some(reason);
                None
            }
            other => other?,
        };
    }
    Ok(plan)
}

fn plan_roles(
    ctx: &Interactive<'_>,
    available: &BTreeSet<ProviderId>,
    skipped: &mut Skipped,
    check_key: impl Fn(ProviderId) -> Result<(), String>,
) -> Result<Plan, String> {
    let Interactive {
        launch,
        settings,
        prices,
        may_delegate,
        selection,
        ..
    } = *ctx;
    let choices = ModelChoices {
        session_sidekick: ctx.recorded_sidekick,
        resuming: ctx.recorded.is_some(),
        flags: ctx.flags,
        settings,
        env: &launch.env,
        available,
    };
    let check_folder = |m: &ModelRef| ctx.check_folder(m, available);
    let cannot = |which, model: &ModelRef, why, today, source: &ModelSource| {
        Plan::Cannot(Cannot {
            kept: None,
            scout_failure: None,
            which,
            model: Some(model.clone()),
            why,
            source: source
                .file()
                .filter(|p| *p != launch.paths.fusor_dir.join("settings.json"))
                .map(PathBuf::from),
            today,
        })
    };
    // An invalid sidekick must not mask the diagnostic for a named lead.
    let chosen = choices.choose_models(false, Some(&check_folder), skipped);
    if available.is_empty() {
        // With no key only a named lead resolves. Ask for the key that would run it,
        // when its provider is one a key can open; otherwise say no key was found.
        if let Ok(models) = &chosen
            && built(&models.lead.model).is_ok()
            && let Err(e) = check_key(models.lead.model.provider)
        {
            let model = &models.lead.model;
            let why = Why::NoKey(model.provider);
            return Ok(cannot(Which::Lead, model, why, e, &models.lead_source));
        }
        return Ok(Plan::NoKey);
    }
    // A required sidekick may only be replaced by the person's answer.
    let invalid = |role, error: String| {
        if !ctx.draws || (role == AgentRole::Lead && ctx.has_model_override(role)) {
            return Err(error);
        }
        let (which, subject) = match role {
            AgentRole::Lead => (Which::Lead, "Your default lead"),
            AgentRole::Sidekick => (Which::Sidekick, "The requested sidekick"),
        };
        Ok(Plan::Cannot(Cannot {
            kept: None,
            scout_failure: None,
            which,
            model: None,
            why: Why::Invalid,
            source: None,
            today: format!("{subject} cannot run: {error}"),
        }))
    };
    let mut models = match chosen {
        Ok(models) => models,
        Err(ModelError::NoPairing(e)) => {
            // Without its list, nothing is known about what the plan can run.
            if matches!(selection.plan_models(), PlanModels::Failed) {
                selection.check_role("lead", &solo_model())?;
            }
            return Ok(Plan::Cannot(Cannot {
                kept: None,
                scout_failure: None,
                which: Which::NoFusion,
                model: None,
                why: Why::NoKey(ProviderId::Anthropic),
                source: None,
                today: e.to_string(),
            }));
        }
        Err(e) => return invalid(AgentRole::Lead, e.to_string()),
    };
    let prices = prices.as_ref().map_err(String::clone)?;

    let check = |which, role, model: &ModelRef, source: &ModelSource| {
        let (why, today) = if let Err(e) = built(model) {
            (Why::NotBuilt, e.to_string())
        } else if let Err(e) = selection.check_role(role, model) {
            if !selection.plan_omits(model)
                || !(matches!(source, ModelSource::File(Scope::FusorUser | Scope::User, _))
                    || (which == Which::Lead && ctx.draws && ctx.recorded == Some(model))
                    || (which == Which::Sidekick && ctx.draws))
            {
                return Err(e);
            }
            (Why::NotListed, e)
        } else if let Err(e) = prices.require_ref(model) {
            let text = if which == Which::Sidekick {
                format!("the sidekick model: {e}")
            } else {
                e.to_string()
            };
            (Why::NoPrice, text)
        } else if !selection.uses_plan(model.provider)
            && let Err(e) = check_key(model.provider)
        {
            (Why::NoKey(model.provider), e)
        } else {
            return Ok(None);
        };
        if matches!(source, ModelSource::File(Scope::Managed, _))
            && !(which == Which::Sidekick && ctx.draws)
        {
            return Err(format!(
                "{role} {model} from managed policy cannot run: {today}"
            ));
        }
        Ok(Some(cannot(which, model, why, today, source)))
    };
    if let Some(stop) = check(Which::Lead, "lead", &models.lead.model, &models.lead_source)? {
        return Ok(stop);
    }
    if may_delegate {
        if let Some(reason) = ctx.sidekick_refusal {
            if !ctx.optional_sidekick() {
                return invalid(AgentRole::Sidekick, reason.to_owned());
            }
            models.without_scout(reason.to_owned());
            return Ok(Plan::Run(models));
        }
        match choices.add_sidekick(&mut models, Some(&check_folder), skipped) {
            Ok(()) => {}
            Err(ModelError::NoSidekick { .. }) if ctx.optional_sidekick() => {
                models.without_scout("no default sidekick is available with this access".into());
            }
            Err(e) if ctx.optional_sidekick() => models.without_scout(e.to_string()),
            Err(ModelError::NoSidekick { lead }) if selection.uses_plan(lead.provider) => {
                return invalid(
                    AgentRole::Sidekick,
                    format!(
                        "{lead} leads, but no default sidekick is available. Name one with --sidekick-model, or pass --no-delegate to run the lead alone."
                    ),
                );
            }
            Err(e) => return invalid(AgentRole::Sidekick, e.to_string()),
        }
        if let Some(m) = &models.sidekick {
            match check(Which::Sidekick, "sidekick", m, &models.sidekick_source) {
                Ok(None) => {}
                Ok(Some(Plan::Cannot(c))) if ctx.optional_sidekick() => {
                    models.without_scout(c.today)
                }
                Err(e) if ctx.optional_sidekick() => models.without_scout(e),
                Ok(Some(stop)) => return Ok(stop),
                Err(e) => return invalid(AgentRole::Sidekick, e),
            }
        }
    }
    Ok(Plan::Run(models))
}

/// Check a repository model before deciding whether to use it or fall back.
/// The plan, where selected, counts as access here until its exact list is checked.
pub(crate) fn check_candidate(
    model: &ModelRef,
    prices: &Result<PriceTable, String>,
    available: &BTreeSet<ProviderId>,
) -> Result<(), String> {
    if built(model).is_err() {
        return Err("requires a provider outside this build".into());
    }
    if !has_price(prices, model) {
        return Err("has no price".into());
    }
    if !available.contains(&model.provider) {
        return Err(format!(
            "cannot run because no {} API key was found",
            setup::display_name(model.provider)
        ));
    }
    Ok(())
}

/// Needs the plan's own list, which launch has read by now.
pub(crate) fn check_plan(selection: &Selection, model: &ModelRef) -> Result<(), String> {
    if selection.plan_omits(model) {
        return Err("is absent from your plan".into());
    }
    selection
        .check_role("model", model)
        .map_err(|reason| format!("cannot run: {}", reason.trim_end_matches('.')))
}

/// The terminal and provider operations that tests script.
pub(crate) trait Prompts {
    async fn question(&mut self, question: Question) -> Answer;
    /// The model screen. No key prompt follows it, so typing is not hidden.
    async fn pick_models(&mut self, models: FirstModels<'_>) -> FirstAnswer;
    /// What the run holds for its new chats.
    fn models(&self) -> &Held;
    async fn keys(
        &mut self,
        dir: &Path,
        settings: &MergedSettings,
        step: KeyStep,
    ) -> Result<KeyOutcome, u8>;
    /// Called after a question whose answer leads to no key prompt.
    fn show_typing(&mut self) {}
    fn say(&mut self, line: &str) {
        eprintln!("{line}");
    }
}

impl Prompts for crate::prechat::Asker<'_> {
    async fn question(&mut self, question: Question) -> Answer {
        // One row may ask for a key. Echo goes off before the question's raw mode begins,
        // so it is still off when that mode ends, with no gap before the key prompt.
        if let Err(e) = self.pre.hide_typing() {
            eprintln!("fusor: cannot hide key input: {e}");
            return Answer::Interrupt;
        }
        self.pre.ask(question, self.input).await
    }

    async fn pick_models(&mut self, models: FirstModels<'_>) -> FirstAnswer {
        let answer = fusor_tui::first_models(models, self.input).await;
        answer.unwrap_or_else(|e| {
            eprintln!("fusor: cannot show the models: {e}");
            FirstAnswer::Interrupt
        })
    }

    fn show_typing(&mut self) {
        self.pre.show_typing();
    }

    fn models(&self) -> &Held {
        &self.pre.models
    }

    async fn keys(
        &mut self,
        dir: &Path,
        settings: &MergedSettings,
        step: KeyStep,
    ) -> Result<KeyOutcome, u8> {
        let dir = dir.to_owned();
        // These accessors only honour endpoints and ZDR from the person's Fusor settings.
        let settings = settings.clone();
        // The rig waits here, where the launch question has ended and no prompt is up.
        #[cfg(all(feature = "test-rig", debug_assertions))]
        crate::prechat::rig_wait("FUSOR_RIG_HOLD_BEFORE_KEYS", "before keys");
        // Echo stays off from here until `cooked` returns: at each prompt, during each
        // key's check and between one prompt and the next.
        if let Err(e) = self.pre.hide_typing() {
            eprintln!("fusor: cannot hide key input: {e}");
            return Err(exit::FAILED);
        }
        let outcome = self
            .pre
            .cooked(move || {
                let mut io = setup::SetupIo {
                    setup_runtime: None,
                    terminal: None,
                    settings: &settings,
                    stopped: None,
                };
                // Only missing keys reach this prompt. Never retest an existing one.
                setup::key_step(
                    &mut io,
                    (&Default::default(), &Default::default()),
                    step,
                    &dir,
                    false,
                    false,
                    true,
                )
            })
            .await;
        match outcome.stopped {
            Some(code) => Err(code),
            None => Ok(outcome),
        }
    }
}

pub(crate) enum Start {
    ChatGpt { reconsent: bool },
    Key(ProviderId),
}

fn start_question(selection: &Selection, paths: &fusor_config::ConfigPaths) -> Question {
    let mut text = Vec::new();
    let snapshot = &selection.snapshot;
    if snapshot.state == SignIn::Ended
        || (snapshot.state == SignIn::SignedIn && !snapshot.usable_client)
    {
        text.push("Your ChatGPT sign-in ended.".into());
    } else if snapshot.state == SignIn::SignedIn && !snapshot.plan_usage {
        text.push("ChatGPT hasn't granted plan usage. Continue with ChatGPT to ask again.".into());
    }
    text.push("How would you like to start?".into());
    let mut rows = vec![Row {
        label: "Continue with ChatGPT".into(),
        detail: None,
        not_offered: if selection.settings_warning(paths).is_some() {
            Some("Fix your Fusor settings before signing in.".into())
        } else if selection.access == Some(Access::ApiKey) {
            Some("Your providers.openai.auth setting requires an API key.".into())
        } else if selection.base_url_set {
            Some("Remove providers.openai.baseUrl to use a ChatGPT plan.".into())
        } else {
            None
        },
    }];
    rows.extend(setup::PROVIDERS.map(|p| {
        Row {
            label: format!("{} API key", setup::display_name(p)),
            detail: None,
            not_offered: selection
                .uses_plan(p)
                .then(|| "ChatGPT takes precedence. Run fusor setup to add a backup key.".into()),
        }
    }));
    Question {
        text,
        rows,
        marked: Some(0),
        footer: "↑ ↓ or 1–4 · Enter selects · Esc quits".into(),
    }
}

/// Offer one way in before planning. Only a key choice keeps echo off.
pub(crate) async fn start(
    io: &mut impl Prompts,
    launch: &crate::Launch,
    settings: &MergedSettings,
    selection: &Selection,
) -> Result<Start, u8> {
    check_credentials(io, launch)?;
    let question = start_question(selection, &launch.paths);
    match io.question(question).await {
        Answer::Row(0) => {
            io.show_typing();
            Ok(Start::ChatGpt {
                reconsent: matches!(selection.local_stop(), Some(Stop::NoUsage)),
            })
        }
        Answer::Row(i) if i <= setup::PROVIDERS.len() => {
            let p = setup::PROVIDERS[i - 1];
            enter_keys(io, launch, settings, KeyStep::Start(p)).await?;
            Ok(Start::Key(p))
        }
        _ => {
            io.show_typing();
            Err(exit::USAGE)
        }
    }
}

const PLAN_ALONE: &str = "With a ChatGPT plan alone, no default fusion can run.";
const PLAN_LISTS_NONE: &str = "Your ChatGPT plan lists no model Fusor can use.";

impl Cannot {
    /// The answer that the person gave to this in an earlier chat of the run, if it can run.
    /// Only a model from managed policy gets here again: an answer comes before any other. A
    /// resumed session goes on with its own sidekick or None, if it has one. Beside a lead, the
    /// sidekick is the one that planning kept.
    fn answered(
        &self,
        held: &Answered,
        ctx: &Interactive<'_>,
        available: &BTreeSet<ProviderId>,
    ) -> Option<Pair> {
        let runs = |m: &ModelRef| ctx.check_folder(m, available).is_ok();
        let kept = self.kept.as_ref();
        let own = kept.and_then(|k| Some(k.model.as_ref()?.model.clone()));
        if self.which == Which::Sidekick {
            let recorded = ctx.recorded_sidekick.filter(|own| own.first);
            let sidekick = match recorded.map(|own| own.name) {
                None => held.sidekick.clone(),
                Some("none") => Some(None),
                Some(name) => parse_model_ref(name, &|_| None).ok().map(Some),
            };
            let sidekick = sidekick.filter(|pick| pick.as_ref().is_none_or(runs))?;
            let lead = own?;
            return Some(Pair { lead, sidekick });
        }
        Some(Pair {
            lead: held.lead.clone().filter(runs)?,
            sidekick: own.filter(runs),
        })
    }

    pub fn remedy(self, selection: &Selection, no_delegate: bool) -> String {
        if self.which != Which::NoFusion || !selection.uses_plan(ProviderId::OpenAi) {
            return self.today;
        }
        // Name only a lead the plan lists, with Luna first as the cheapest.
        let Some(solo) = [SIDEKICK, "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra"]
            .map(openai)
            .into_iter()
            .find(|m| selection.check_role("lead", m).is_ok())
        else {
            return format!("{PLAN_LISTS_NONE} Add an Anthropic key.");
        };
        let flag = if no_delegate {
            ""
        } else {
            " and pass --no-delegate"
        };
        format!("{PLAN_ALONE} Name a lead with --model {solo}{flag}, or add an Anthropic key.")
    }
}

fn openai(id: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::OpenAi,
        model: id.into(),
    }
}

fn solo_model() -> ModelRef {
    openai(SIDEKICK)
}

/// Claude would lead with Luna on the plan, but the plan's list leaves Luna out.
pub(crate) fn plan_lacks_luna(selection: &Selection, available: &BTreeSet<ProviderId>) -> bool {
    available.contains(&ProviderId::Anthropic) && selection.plan_omits(&solo_model())
}

/// Why the plan changes what a question offers.
pub(crate) fn plan_note(selection: &Selection, available: &BTreeSet<ProviderId>) -> Option<String> {
    if matches!(selection.plan_models(), PlanModels::Failed) {
        return selection.blocked_reason();
    }
    plan_lacks_luna(selection, available).then(|| {
        format!(
            "Your ChatGPT plan does not list {}.",
            model_name(&solo_model())
        )
    })
}

pub(crate) type DelegationNote = (&'static str, &'static str);

pub(crate) fn shown_path(path: &Path, home: &Path) -> String {
    let path = path
        .strip_prefix(home)
        .map_or_else(|_| path.to_owned(), |rest| Path::new("~").join(rest));
    fusor_tui::shown_safely(&path.to_string_lossy())
}

/// What the model screen needs besides [`Interactive`].
#[derive(Clone, Copy)]
pub(crate) struct First<'a> {
    /// This launch may offer defaults to save.
    pub chat: bool,
    pub critic: &'a CriticArgs,
    /// Why a critic's name cannot be used, when the importer refused its alias.
    pub refused_alias: &'a dyn Fn(&str) -> Option<String>,
    pub effort: Option<Effort>,
    pub level: Option<LevelName>,
    pub no_delegate: bool,
}

/// The models a chat starts with, and what the person chose beside them.
pub(crate) struct Settled {
    pub models: Models,
    pub note: Option<DelegationNote>,
    /// Lines the chat has to repeat, as it clears what was printed before it.
    pub said: Vec<String>,
    /// As the settings spell it.
    pub critic: Option<String>,
    pub effort: Option<Effort>,
    /// The sidekick, or None, that a new session starts on because the person chose it in this
    /// run. Its log gets one that no file has. It can differ from `models`, as where this chat
    /// cannot delegate.
    pub picked_sidekick: Option<Option<ModelRef>>,
    /// The person answered in this launch, so it asks for no other models.
    pub answered: bool,
}

impl Settled {
    fn new(
        ctx: &Interactive<'_>,
        models: Models,
        note: Option<DelegationNote>,
        picks: Answered,
    ) -> Self {
        Self {
            models,
            note,
            said: vec![],
            critic: picks.critic,
            effort: picks.effort,
            picked_sidekick: picks.sidekick.filter(|_| ctx.recorded.is_none()),
            answered: false,
        }
    }
}

/// Offer the model screen only after the key step and any choice of a replacement model.
pub(crate) async fn with_defaults(
    io: &mut impl Prompts,
    ctx: Interactive<'_>,
    access: &mut (ProviderKeys, Arc<fusor_secrets::Scanner>),
    plan_for: impl FnMut(&Interactive<'_>, &ProviderKeys) -> Result<Plan, u8>,
    first: First<'_>,
) -> Result<Settled, u8> {
    let settled = settle(io, ctx, access, plan_for, first).await?;
    let models = &settled.models;
    let available = ctx.selection.available(&access.0);
    // The lead starts alone when the plan cannot run its default sidekick.
    let no_default_sidekick = models.scout_failure.is_some()
        && ctx.flags.1.is_none()
        && ctx.settings.sidekick_choice().is_none();
    let settings = ctx.settings;
    let chosen = ctx.flags != (None, None)
        || settings
            .sidekick_choice()
            .is_some_and(|s| s.value == "none")
        || (settings
            .personal_lead_choice()
            .is_some_and(|s| s.scope == Scope::FusorUser)
            && settings.personal_sidekick_choice().is_some())
        || [settings.lead_choice(), settings.sidekick_choice()]
            .into_iter()
            .flatten()
            .any(|s| {
                matches!(
                    s.scope,
                    Scope::Managed | Scope::Flag | Scope::FusorLocal | Scope::FusorProject
                )
            });
    let can_choose = models.scout_failure.is_none()
        || no_default_sidekick && plan_lacks_luna(ctx.selection, &available);
    if first.chat
        && ctx.draws
        && ctx.recorded.is_none()
        && !chosen
        && can_choose
        && !settled.answered
    {
        let picked =
            crate::defaults::ask_models(io, &ctx, &first, Some(models), &available, &access.1);
        return Ok(picked.await?.unwrap_or(settled));
    }
    if first.chat
        && no_default_sidekick
        && let Some(why) = plan_note(ctx.selection, &available)
    {
        let line = format!("{why} {} works alone.", model_name(&models.lead.model));
        io.say(&fusor_tui::shown_safely(&access.1.redact(&line).text));
    }
    Ok(settled)
}

/// Settle the interactive launch before any chat client or session is built.
async fn settle(
    io: &mut impl Prompts,
    ctx: Interactive<'_>,
    access: &mut (ProviderKeys, Arc<fusor_secrets::Scanner>),
    mut plan_for: impl FnMut(&Interactive<'_>, &ProviderKeys) -> Result<Plan, u8>,
    first: First<'_>,
) -> Result<Settled, u8> {
    let launch = ctx.launch;
    let dir = &launch.paths.fusor_dir;
    let picks = io.models().picks(&ctx);
    let asked = ctx;
    loop {
        let available = asked.selection.available(&access.0);
        // A pick is planned like a model that a flag names. Only a picked sidekick that cannot
        // run does not stop the lead.
        let (lead, mut sidekick) = picks.flags();
        let mut lost = None;
        if let Some(Some(model)) = &picks.sidekick
            && let Err(why) = asked.check_folder(model, &available)
        {
            lost = Some(format!("{model} {why}"));
            sidekick = Some(sidekick_name(&None));
        }
        let ctx = Interactive {
            flags: (
                lead.as_deref().or(asked.flags.0),
                sidekick.as_deref().or(asked.flags.1),
            ),
            ..asked
        };
        let lost = lost.filter(|_| ctx.may_delegate);
        let planned = plan_for(&ctx, &access.0)?;
        let before = match &planned {
            Plan::Cannot(c) => c.answered(&io.models().for_launch(&ctx), &ctx, &available),
            _ => None,
        };
        let step = match planned {
            Plan::Run(mut models) => {
                let note = credit(&picks, &ctx, &mut models);
                if let Some(why) = lost {
                    models.without_scout(why);
                    return Ok(Settled::new(&ctx, models, None, picks));
                }
                return Ok(Settled::new(&ctx, models, note, picks));
            }
            // The question cannot be drawn here, so the launch stops as one that cannot
            // ask does, with the same line.
            Plan::Cannot(c) if !available.is_empty() && !ctx.draws => {
                io.say(&format!("fusor: {}", c.remedy(ctx.selection, false)));
                return Err(exit::USAGE);
            }
            // Nothing can start until the person picks a lead. A resumed session has had one,
            // and its history limits the choice, so the question below asks.
            Plan::Cannot(c)
                if c.which == Which::NoFusion
                    && before.is_none()
                    && ctx.recorded.is_none()
                    && crate::defaults::any_model(&asked, &available) =>
            {
                let picked =
                    crate::defaults::ask_models(io, &asked, &first, None, &available, &access.1);
                return picked.await?.ok_or(exit::USAGE);
            }
            Plan::Cannot(mut c) if !available.is_empty() => {
                let prices = ctx.prices.as_ref().map_err(|e| {
                    io.say(&format!("fusor: {e}"));
                    exit::USAGE
                })?;
                // A key that could not be saved is not asked for, so its row is not offered.
                let can_save = credentials::load(dir).is_ok();
                let failed = c.which;
                let kept = c.kept.take();
                let mut scout_failure = c.scout_failure.clone();
                let replayed = before.is_some();
                if replayed && failed != Which::Sidekick && ctx.may_delegate {
                    let missing = || {
                        let none = "no default sidekick is available with this access";
                        kept.is_none().then(|| none.to_owned())
                    };
                    let why = ctx.no_sidekick(&available).or_else(missing);
                    scout_failure = scout_failure.or(why);
                }
                let choice = if let Some(row) = before {
                    Some(Choice::Run(row))
                } else {
                    let (mut q, choices) =
                        launch_question(&ctx, c, &available, prices, can_save, kept.as_ref());
                    for line in &mut q.text {
                        *line = access.1.redact(line).text;
                    }
                    match io.question(q).await {
                        Answer::Row(index) => choices.into_iter().nth(index),
                        _ => None,
                    }
                };
                if !matches!(choice, Some(Choice::Key(_))) {
                    io.show_typing();
                }
                match choice {
                    Some(Choice::Run(row)) => {
                        let (mut models, mut note) = row.selected(&ctx);
                        let mut picks = picks.clone();
                        // A role that the question kept is no new pick.
                        let kept_lead = kept.as_ref().filter(|_| failed == Which::Sidekick);
                        let kept_lead = kept_lead.and_then(|k| {
                            Some((k.model.clone().filter(|m| m.model == row.lead)?, &k.source))
                        });
                        match kept_lead {
                            Some((lead, source)) => {
                                models.lead = lead;
                                models.lead_source = source.clone();
                            }
                            None => picks.lead = Some(row.lead.clone()),
                        }
                        let kept_sidekick = kept.as_ref().filter(|k| {
                            failed != Which::Sidekick
                                && (replayed || !matches!(k.source, ModelSource::Default))
                        });
                        match kept_sidekick {
                            Some(kept) => models.sidekick_source = kept.source.clone(),
                            None if ctx.may_delegate && scout_failure.is_none() => {
                                picks.sidekick = Some(row.sidekick.clone());
                            }
                            None => {}
                        }
                        credit(&picks, &ctx, &mut models);
                        // Not where the answer has just replaced it.
                        let lost = lost.filter(|_| kept_sidekick.is_some());
                        if let Some(reason) = scout_failure.or(lost) {
                            models.without_scout(reason);
                            note = None;
                        }
                        if note.is_none() {
                            io.say(&format!(
                                "Using {} for this session.",
                                fusor_tui::shown_safely(&row.name())
                            ));
                        }
                        // An earlier answer is held as it was given.
                        if !replayed {
                            io.models().answer(&ctx, picks.clone());
                        }
                        return Ok(Settled {
                            answered: true,
                            ..Settled::new(&ctx, models, note, picks)
                        });
                    }
                    Some(Choice::Key(p)) => KeyStep::One(p),
                    _ => return Err(exit::USAGE),
                }
            }
            // With no keys a named lead gives the provider-specific stop for -p.
            // The interactive launch still offers all three keys.
            Plan::NoKey | Plan::Cannot(_) => KeyStep::All,
        };
        enter_keys(io, launch, ctx.settings, step).await?;
        launch::reload_keys(launch, access, None)?;
    }
}

/// Names the session, not a flag, as the source of what the person picked. The note is for a
/// chat that works alone because they picked that.
fn credit(picks: &Answered, ctx: &Interactive<'_>, models: &mut Models) -> Option<DelegationNote> {
    if picks.lead.as_ref() == Some(&models.lead.model) {
        models.lead_source = ModelSource::Session;
    }
    let sidekick = picks.sidekick.as_ref()?;
    models.sidekick_source = ModelSource::Session;
    (ctx.may_delegate && sidekick.is_none()).then_some(ALONE)
}

// A file that cannot be read cannot be added to. Launch already reported the remedy.
fn check_credentials(io: &mut impl Prompts, launch: &crate::Launch) -> Result<(), u8> {
    let dir = &launch.paths.fusor_dir;
    if credentials::load(dir).is_err() {
        io.show_typing();
        io.say(&format!(
            "Fusor did not ask for a key, because it could not save one in {}. Fix \
             that file as said above, then run fusor again.",
            shown_path(&credentials::path(dir), &launch.paths.home)
        ));
        return Err(exit::FAILED);
    }
    Ok(())
}

pub(crate) async fn enter_keys(
    io: &mut impl Prompts,
    launch: &crate::Launch,
    settings: &MergedSettings,
    step: KeyStep,
) -> Result<(), u8> {
    let dir = &launch.paths.fusor_dir;
    check_credentials(io, launch)?;
    if matches!(step, KeyStep::All) {
        let path = shown_path(&credentials::path(dir), &launch.paths.home);
        io.say(&format!(
            "Fusor needs a key from a model provider. None was found in the environment\n\
            or in {path}. An Anthropic key alone is enough to start.\n\
            Keys you type are saved to {path}, readable only by you."
        ));
    }
    let outcome = io.keys(dir, settings, step).await?;
    if outcome.save_failed {
        return Err(exit::FAILED);
    }
    let statuses = outcome.providers.values();
    let proceed = match step {
        KeyStep::One(_) => true, // Even a skip returns to the missing-model question.
        KeyStep::All => statuses.clone().any(|s| matches!(s, KeyStatus::Usable(_))),
        KeyStep::Start(p) => matches!(outcome.providers.get(&p), Some(KeyStatus::Usable(_))),
    };
    if proceed {
        return Ok(());
    }
    let reason = if statuses
        .clone()
        .any(|s| matches!(s, KeyStatus::Unreachable))
    {
        "The key could not be tested because its provider could not be reached, so Fusor did not start. Nothing was saved. Run fusor again when the network is back."
    } else if statuses.clone().any(|s| matches!(s, KeyStatus::Refused(_))) {
        "The key was refused, so Fusor did not start. Nothing was saved. Check the key and run fusor again."
    } else {
        "No key entered, so Fusor did not start. Run fusor again when you have one."
    };
    io.say(reason);
    Err(exit::USAGE)
}

/// Inputs held fixed while a question or key prompt is on screen.
#[derive(Clone, Copy)]
pub(crate) struct Interactive<'a> {
    pub selection: &'a Selection,
    pub launch: &'a crate::Launch,
    pub settings: &'a MergedSettings,
    pub flags: (Option<&'a str>, Option<&'a str>),
    pub prices: &'a Result<PriceTable, String>,
    pub may_delegate: bool,
    /// The active sidekick name depends on an alias the importer refused.
    pub sidekick_refusal: Option<&'a str>,
    /// In a folder without a private copy a working lead must be able to
    /// start even if the optional scout cannot.
    pub scout_only: bool,
    pub recorded: Option<&'a ModelRef>,
    /// The sidekick, or `none`, that the session being resumed last chose in chat.
    pub recorded_sidekick: Option<OwnChoice<'a>>,
    /// Whether this terminal can draw a question (`first_run::can_ask`). Where it cannot,
    /// neither the launch question nor the model screen is shown. The key step
    /// draws nothing and is still offered.
    pub draws: bool,
}

impl Interactive<'_> {
    /// The session's own last sidekick, or its None, when nothing comes before it.
    pub(crate) fn session_sidekick(&self) -> Option<Option<ModelRef>> {
        let own = self.recorded_sidekick?;
        let scope = self.settings.sidekick_choice().map(|s| s.scope);
        let outranked = scope == Some(Scope::Managed)
            || !own.first && (self.flags.1.is_some() || scope == Some(Scope::Flag));
        if outranked {
            return None;
        }
        if own.name == "none" {
            return Some(None);
        }
        parse_model_ref(own.name, &|_| None).ok().map(Some)
    }

    /// Only a command-line or managed sidekick, or the one a resumed session chose, is
    /// required in a supported repository. A saved default never prevents a working lead
    /// from starting.
    pub(crate) fn optional_sidekick(&self) -> bool {
        self.scout_only
            || (self.flags.1.is_none()
                && self.session_sidekick().is_none()
                && self
                    .settings
                    .sidekick_choice()
                    .is_none_or(|s| s.scope != Scope::Managed))
    }

    /// Why the sidekick that a flag or a file sets cannot run.
    pub(crate) fn no_sidekick(&self, available: &BTreeSet<ProviderId>) -> Option<String> {
        if let Some(why) = self.sidekick_refusal {
            return Some(why.to_owned());
        }
        let check = |m: &ModelRef| self.check_folder(m, available);
        let choices = ModelChoices {
            session_sidekick: self.recorded_sidekick,
            resuming: self.recorded.is_some(),
            flags: self.flags,
            settings: self.settings,
            env: &self.launch.env,
            available,
        };
        match choices.choose_role(AgentRole::Sidekick, Some(&check), &mut vec![]) {
            Ok(choice) => {
                let set = choice
                    .model
                    .filter(|_| choice.source != ModelSource::Default)?;
                let why = check(&set.model).err()?;
                Some(format!("{} {why}", model_name(&set.model)))
            }
            Err(ModelError::NoPairing(_) | ModelError::NoSidekick { .. }) => None,
            Err(e) => Some(e.to_string()),
        }
    }

    pub(crate) fn check_folder(
        &self,
        model: &ModelRef,
        available: &BTreeSet<ProviderId>,
    ) -> Result<(), String> {
        check_candidate(model, self.prices, available)?;
        check_plan(self.selection, model)
    }

    /// Offer a session replacement for this role alone, leaving the confirmed
    /// lead, sidekick and effort requests intact.
    pub(crate) async fn replace_critic(
        &self,
        io: &mut impl Prompts,
        reason: String,
        models: Vec<ModelRef>,
    ) -> Result<Option<ModelRef>, String> {
        let mut rows = Vec::new();
        for model in &models {
            let destination = sent_to(&Destination::of(model));
            let payer = if self.selection.uses_plan(model.provider) {
                "ChatGPT plan"
            } else {
                "API key"
            };
            let detail = self
                .prices
                .as_ref()
                .ok()
                .and_then(|p| list_rates(p, model))
                .map(|rates| {
                    format!("{destination} · {payer} · {rates} per million tokens, list rates")
                });
            rows.push(Row {
                label: format!("Use {} for this session", model_name(model)),
                detail,
                not_offered: None,
            });
        }
        for label in ["None for this session", "Quit"] {
            rows.push(Row {
                label: label.into(),
                detail: None,
                not_offered: None,
            });
        }
        let question = Question {
            text: vec![reason],
            footer: format!(
                "No row is marked. Press ↑ ↓ or 1 to {}, then Enter.",
                rows.len()
            ),
            rows,
            marked: None,
        };
        let answer = io.question(question).await;
        io.show_typing();
        match answer {
            Answer::Row(i) if i == models.len() => Ok(None),
            Answer::Row(i) if i < models.len() => Ok(Some(models[i].clone())),
            _ => Err("No replacement critic chosen.".into()),
        }
    }

    /// A malformed name has no resolved source. Check the same precedence
    /// for the failing role and for the role we would keep in a replacement.
    fn has_model_override(&self, role: AgentRole) -> bool {
        let flag = match role {
            AgentRole::Lead => self.flags.0,
            AgentRole::Sidekick => self.flags.1,
        };
        flag.is_some()
            || self
                .settings
                .model_choices(role)
                .next()
                .is_some_and(|s| matches!(s.scope, Scope::Managed | Scope::Flag))
    }

    /// When one role cannot run, keep a working explicit choice for the
    /// other role on every row, including a deliberate solo choice.
    fn other_role(
        &self,
        failed: Which,
        available: &BTreeSet<ProviderId>,
        skipped: &mut Skipped,
    ) -> Result<Option<RoleChoice>, String> {
        let (role, reasons) = match failed {
            Which::Sidekick => (AgentRole::Lead, &mut skipped.lead),
            _ if self.may_delegate => (AgentRole::Sidekick, &mut skipped.sidekick),
            _ => return Ok(None),
        };
        let choices = ModelChoices {
            session_sidekick: self.recorded_sidekick,
            resuming: self.recorded.is_some(),
            flags: self.flags,
            settings: self.settings,
            env: &self.launch.env,
            available,
        };
        let check = |m: &ModelRef| self.check_folder(m, available);
        reasons.clear();
        let retained = match choices.choose_role(role, Some(&check), reasons) {
            Ok(choice) => choice,
            Err(ModelError::NoPairing(_)) => return Ok(None),
            Err(ModelError::Ref(_)) if !self.scout_only && !self.has_model_override(role) => {
                return Ok(None);
            }
            Err(e) => return Err(e.to_string()),
        };
        if let Some(m) = &retained.model
            && let Err(reason) = check(&m.model)
        {
            if self.scout_only
                || matches!(
                    retained.source,
                    ModelSource::Flag(_) | ModelSource::File(Scope::Managed | Scope::Flag, _)
                )
            {
                return Err(format!("{} {reason}", m.model));
            }
            return Ok(None);
        }
        Ok(Some(retained))
    }
}

const ALONE: DelegationNote = (
    "lead alone for this session",
    "the lead works alone for this session.",
);

/// The actual models offered in one row.
#[derive(Clone, PartialEq)]
pub(crate) struct Pair {
    pub lead: ModelRef,
    pub sidekick: Option<ModelRef>,
}

enum Choice {
    Run(Pair),
    Key(ProviderId),
    Quit,
}

impl Pair {
    fn name(&self) -> String {
        let lead = model_name(&self.lead);
        match &self.sidekick {
            Some(m) => format!("{lead} ✦ {}", model_name(m)),
            None => format!("{lead} alone"),
        }
    }

    pub fn selected(&self, ctx: &Interactive<'_>) -> (Models, Option<DelegationNote>) {
        let sidekick = self.sidekick.clone().filter(|_| ctx.may_delegate);
        let note = (ctx.may_delegate && sidekick.is_none()).then_some(ALONE);
        (
            Models {
                lead: ResolvedModel {
                    model: self.lead.clone(),
                    one_m: false,
                    unsupported: None,
                },
                sidekick,
                label: None,
                lead_source: ModelSource::Session,
                sidekick_source: ModelSource::Session,
                scout_failure: None,
            },
            note,
        )
    }

    fn detail(&self, prices: &PriceTable, selection: &Selection) -> Option<String> {
        let mut places = Vec::new();
        let mut rates = Vec::new();
        for m in std::iter::once(&self.lead).chain(&self.sidekick) {
            selection.check_role("model", m).ok()?;
            let place = if selection.uses_plan(m.provider) {
                "OpenAI · ChatGPT plan".into()
            } else {
                sent_to(&Destination::of(m))
            };
            if !places.contains(&place) {
                places.push(place);
            }
            rates.push(list_rates(prices, m)?);
        }
        Some(format!(
            "sent to {} · {} per million tokens, list rates",
            places.join(", "),
            rates.join(" ✦ ")
        ))
    }
}

pub(crate) fn list_rates(prices: &PriceTable, model: &ModelRef) -> Option<String> {
    fn rate(value: rust_decimal::Decimal) -> String {
        let value = value.normalize();
        if value.scale() == 1 {
            format!("${value:.2}")
        } else {
            format!("${value}")
        }
    }
    let base = &prices.lookup_ref(model)?.base;
    Some(format!("{}/{}", rate(base.input), rate(base.output)))
}

fn launch_question(
    ctx: &Interactive<'_>,
    stop: Cannot,
    available: &BTreeSet<ProviderId>,
    prices: &PriceTable,
    can_save: bool,
    kept: Option<&RoleChoice>,
) -> (Question, Vec<Choice>) {
    let note = plan_note(ctx.selection, available)
        .filter(|_| stop.why != Why::NotListed || stop.model != Some(solo_model()));
    let text = if let Some(model) = &stop.model {
        let named = if stop.which == Which::Lead {
            ctx.flags.0
        } else {
            ctx.flags.1
        };
        let subject = if stop.which == Which::Lead && ctx.recorded == Some(model) {
            "This session's lead".to_owned()
        } else if stop.which == Which::Sidekick
            && ctx.session_sidekick().flatten().as_ref() == Some(model)
        {
            "This session's sidekick".to_owned()
        } else if named.is_some() {
            "The model you named".to_owned()
        } else if let Some(path) = &stop.source {
            format!("The model in {}", shown_path(path, &ctx.launch.paths.home))
        } else if stop.which == Which::Lead {
            "Your default lead".into()
        } else {
            "Your default sidekick".into()
        };
        let reason = match stop.why {
            Why::NoKey(p) => format!("no {} key was found", setup::display_name(p)),
            Why::NoPrice => "it has no price row, so Fusor cannot price its turns".into(),
            Why::NotListed => "your ChatGPT plan does not list it".into(),
            Why::NotBuilt => "its provider is not in this build".into(),
            Why::Invalid => stop.today.clone(),
        };
        format!(
            "{subject} is {} ({model}), but {reason}.",
            model_name(model)
        )
    } else if stop.why == Why::Invalid {
        stop.today
    } else if ctx.selection.uses_plan(ProviderId::OpenAi) {
        format!("{PLAN_ALONE} Choose what to use.")
    } else {
        "With an OpenAI key alone, no default fusion can run. Choose what to use.".into()
    };

    let mut rows = Vec::new();
    let mut choices = Vec::new();
    let mut add = |label: String, detail, choice| {
        rows.push(Row {
            label: fusor_tui::shown_safely(&label),
            detail,
            not_offered: None,
        });
        choices.push(choice);
    };
    let mut candidates = Vec::new();
    let own = kept.and_then(|k| k.model.as_ref()).map(|m| &m.model);
    let fixed = kept.is_some_and(|k| !matches!(k.source, ModelSource::Default));
    let mut offer = |mut candidate: Pair| {
        if fixed {
            if stop.which == Which::Sidekick {
                if let Some(lead) = own {
                    candidate.lead = lead.clone();
                }
            } else {
                candidate.sidekick = own.cloned();
            }
        }
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };
    let suggested = suggest(available, ctx.selection.plan_models(), prices);
    let nothing_runs = suggested.is_none();
    let suggested = suggested.map(|s| (s.lead, s.sidekick));
    let mut pairs: Vec<_> = pairings(available)
        .into_iter()
        .map(|p| (p.lead, Some(p.sidekick)))
        .collect();
    if stop.which == Which::Sidekick {
        if let Some(lead) = own {
            pairs.push((lead.clone(), None));
        }
        // The lead already runs. Its usual replacements come before a new suggestion.
        pairs.extend(suggested.filter(|(_, sidekick)| !fixed || sidekick.as_ref() != own));
    } else {
        // No pair leads from OpenAI, and a resumed history there cannot leave it.
        let resumed_there = ctx
            .recorded
            .is_some_and(|m| m.provider == ProviderId::OpenAi);
        if available.contains(&ProviderId::OpenAi) && (available.len() == 1 || resumed_there) {
            pairs.push((solo_model(), None));
        }
        pairs.splice(0..0, suggested);
    }
    for (lead, sidekick) in pairs {
        let sidekick = sidekick.filter(|_| ctx.may_delegate && stop.scout_failure.is_none());
        offer(Pair { lead, sidekick });
    }
    // An answer without the session's own sidekick holds only until it can run.
    let lost = ctx
        .session_sidekick()
        .flatten()
        .filter(|m| ctx.may_delegate && ctx.check_folder(m, available).is_err());
    for candidate in candidates {
        // A history cannot be replayed at another destination: `/model` compares the
        // provider and, on OpenRouter, the upstream vendor, and so does this.
        if ctx
            .recorded
            .is_some_and(|m| Destination::of(m) != Destination::of(&candidate.lead))
        {
            continue;
        }
        if let Some(mut detail) = candidate.detail(prices, ctx.selection) {
            if candidate.sidekick.is_none()
                && let Some(m) = &lost
            {
                detail.push_str(&format!(
                    ". {} comes back on a resume where it can run. To keep None, use /model \
                     sidekick none in the chat.",
                    model_name(m)
                ));
            }
            add(
                format!("Use {} for this session", candidate.name()),
                Some(fusor_tui::shown_safely(&detail)),
                Choice::Run(candidate),
            );
        }
    }
    let mut text = vec![fusor_tui::shown_safely(&text)];
    text.extend(note.map(|note| fusor_tui::shown_safely(&note)));
    if stop.which == Which::NoFusion && ctx.selection.uses_plan(ProviderId::OpenAi) && nothing_runs
    {
        text.push(PLAN_LISTS_NONE.into());
    }
    if let Why::NoKey(_) = stop.why
        && !can_save
    {
        let path = credentials::path(&ctx.launch.paths.fusor_dir);
        text.push(fusor_tui::shown_safely(&format!(
            "No key can be entered now, because it could not be saved in {}. That file's \
             fix is said above.",
            shown_path(&path, &ctx.launch.paths.home)
        )));
    } else if let Why::NoKey(p) = stop.why {
        add(
            format!("Enter an {} key", setup::display_name(p)),
            None,
            Choice::Key(p),
        );
    }
    add("Quit".into(), None, Choice::Quit);
    let digits = if rows.len() == 1 {
        "1".to_owned()
    } else {
        format!("1 to {}", rows.len())
    };
    let footer = format!("No row is marked. Press ↑ ↓ or {digits}, then Enter.");
    (
        Question {
            text,
            rows,
            marked: None,
            footer,
        },
        choices,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};
    use fusor_protocol::ProviderId::{Anthropic, OpenAi};
    use serde_json::{Value, json};

    use super::*;

    fn with_keys(keys: &[ProviderId], file: &str, value: Value, delegate: bool) -> Plan {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let file = home.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, value.to_string()).unwrap();
        let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, &home.join("repo"), &fs);
        paths.managed_dir = None;
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let prices = crate::stats::prices(&paths.fusor_dir);
        plan(
            &Interactive {
                launch: &crate::Launch { env, paths, fs },
                settings: &settings,
                flags: (None, None),
                selection: &access::tests::scripted(
                    Snapshot::missing(),
                    keys.contains(&OpenAi),
                    &[],
                ),
                prices: &prices,
                may_delegate: delegate,
                sidekick_refusal: None,
                scout_only: false,
                recorded: None,
                recorded_sidekick: None,
                draws: false,
            },
            &keys.iter().copied().collect(),
            &mut Skipped::default(),
            |p| {
                keys.contains(&p)
                    .then_some(())
                    .ok_or_else(|| format!("missing {p}"))
            },
        )
        .unwrap()
    }

    const SAVED: &str = ".fusor/settings.json";

    #[test]
    fn no_key_comes_before_every_model_check() {
        // A lead that names no provider with a key of its own gets the general stop.
        for model in ["unknown:x", "local:llama-3", "default"] {
            let saved = json!({"lead": {"model": model}, "sidekick": {"model": "unknown:x"}});
            assert!(matches!(with_keys(&[], SAVED, saved, true), Plan::NoKey));
        }
        assert!(matches!(
            with_keys(&[], SAVED, json!({}), true),
            Plan::NoKey
        ));
        // One that does is asked for that key, before its price or the sidekick is looked at.
        for model in ["claude-unpriced-9", "fable"] {
            let saved = json!({"lead": {"model": model}, "sidekick": {"model": "unknown:x"}});
            let Plan::Cannot(c) = with_keys(&[], SAVED, saved, true) else {
                panic!("{model}: the key of the lead's provider is missing");
            };
            assert_eq!((c.which, c.why), (Which::Lead, Why::NoKey(Anthropic)));
            assert_eq!(c.today, "missing anthropic");
        }
    }

    #[test]
    fn with_no_key_a_named_lead_is_asked_for_its_providers_key() {
        for delegate in [false, true] {
            let saved = json!({"lead": {"model": "openai:gpt-6-luna"}});
            let Plan::Cannot(c) = with_keys(&[], SAVED, saved, delegate) else {
                panic!("the OpenAI key is missing");
            };
            assert_eq!((c.which, c.why), (Which::Lead, Why::NoKey(OpenAi)));
            assert_eq!(c.model.unwrap().to_string(), "openai:gpt-6-luna");
            assert_eq!(c.today, "missing openai");
            assert_eq!(c.source, None);

            let Plan::Cannot(c) = with_keys(&[], SAVED, json!({"model": "fable"}), delegate) else {
                panic!("the Anthropic key is missing");
            };
            assert_eq!((c.which, c.why), (Which::Lead, Why::NoKey(Anthropic)));
            assert_eq!(c.today, "missing anthropic");
            assert_eq!(c.source, None);
            assert!(matches!(
                with_keys(
                    &[],
                    ".claude/settings.json",
                    json!({"model": "fable"}),
                    delegate
                ),
                Plan::NoKey
            ));

            let saved = json!({"lead": {"model": "unknown:x"}});
            assert!(matches!(
                with_keys(&[], SAVED, saved, delegate),
                Plan::NoKey
            ));
        }
    }

    #[test]
    fn a_lead_that_can_run_with_no_sidekick_is_lead_alone() {
        let saved = json!({"lead": {"model": "openai:gpt-6-luna"}});
        let Plan::Run(models) = with_keys(&[OpenAi], SAVED, saved, true) else {
            panic!("the named lead can run");
        };
        assert_eq!(models.lead.model.to_string(), "openai:gpt-6-luna");
        assert!(models.sidekick.is_none());
    }

    #[test]
    fn a_saved_lead_without_its_key_cannot_run() {
        let saved = json!({"lead": {"model": "openai:gpt-6-luna"}});
        let Plan::Cannot(c) = with_keys(&[Anthropic], SAVED, saved, true) else {
            panic!("missing OpenAI key");
        };
        assert_eq!(c.which, Which::Lead);
        assert_eq!(c.why, Why::NoKey(OpenAi));
        assert_eq!(c.model.unwrap().to_string(), "openai:gpt-6-luna");
        assert_eq!(c.source, None);
        assert_eq!(c.today, "missing openai");

        // A missing lead key also takes precedence over the lack of a default sidekick.
        let Plan::Cannot(c) = with_keys(&[OpenAi], SAVED, json!({"model":"fable"}), true) else {
            panic!("missing Anthropic key");
        };
        assert_eq!(c.which, Which::Lead);
        assert_eq!(c.why, Why::NoKey(Anthropic));
        assert_eq!(c.source, None);
    }

    #[test]
    fn a_saved_sidekick_without_its_key_cannot_run() {
        let saved = json!({"sidekick": {"model": "openai:gpt-6-luna"}});
        let Plan::Run(models) = with_keys(&[Anthropic], SAVED, saved, true) else {
            panic!("a missing sidekick key must not stop the lead");
        };
        assert!(models.sidekick.is_none());
        assert_eq!(models.scout_failure.as_deref(), Some("missing openai"));
    }

    #[test]
    fn an_openai_key_alone_with_nothing_named_gives_no_fusion() {
        let Plan::Cannot(c) = with_keys(&[OpenAi], SAVED, json!({}), true) else {
            panic!("no pairing");
        };
        assert_eq!(c.which, Which::NoFusion);
        assert_eq!(c.why, Why::NoKey(Anthropic));
        assert!(c.model.is_none() && c.source.is_none());
        assert!(c.today.starts_with("an OpenAI key alone"));
    }

    #[test]
    fn a_session_that_cannot_delegate_checks_no_sidekick() {
        for model in [
            "unknown:x",
            "local:llama-3",
            "claude-unpriced-9",
            "openai:gpt-6-luna",
        ] {
            let saved = json!({"sidekick": {"model": model}});
            let Plan::Run(models) = with_keys(&[Anthropic], SAVED, saved, false) else {
                panic!("unused sidekick {model} stopped the run");
            };
            assert_eq!(models.lead.model.provider, Anthropic);
            assert!(models.sidekick.is_none());
        }
    }

    use crate::credentials::{self, Keys};
    use crate::launch::keys_and_scanner;
    use crate::setup::{self, KeyCheck, KeyIo, KeyOutcome};
    use fusor_protocol::ErrorClass;
    use std::path::Path;

    use fusor_tui::ask::{Answer, Asking, Question};
    use std::time::Instant;

    const KEY: &str = "sk-ant-test-key";
    const FIRST: &str = "Anthropic API key (Enter to skip): ";

    #[derive(Default)]
    struct Script {
        typed: std::collections::VecDeque<&'static str>,
        prompts: Vec<String>,
        checks: Vec<ProviderId>,
        reports: Vec<String>,
        lines: Vec<String>,
        questions: Vec<Question>,
        answer: Option<Answer>,
        /// The answer to the model screen, as `defaults::tests::pressed` takes it.
        keys: Option<&'static str>,
        screens: Vec<String>,
        models: Held,
    }

    impl KeyIo for Script {
        fn ask(&mut self, prompt: &str) -> Option<String> {
            self.prompts.push(prompt.to_string());
            self.typed
                .pop_front()
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
        }

        fn check(&mut self, p: ProviderId, key: &str) -> KeyCheck {
            self.checks.push(p);
            match key {
                "test-refused" => Err(("auth".into(), Some(ErrorClass::Auth))),
                "test-unreachable" => Err(("dropped".into(), Some(ErrorClass::Dropped))),
                _ => Ok(None),
            }
        }

        fn report(&mut self, line: &str) {
            self.reports.push(line.to_owned());
        }
    }

    impl Prompts for Script {
        async fn question(&mut self, q: Question) -> Answer {
            self.questions.push(q);
            self.answer.take().expect("unexpected question")
        }

        async fn pick_models(&mut self, models: FirstModels<'_>) -> FirstAnswer {
            let keys = self.keys.take().expect("unexpected screen");
            let (screen, answer) = crate::defaults::tests::pressed(models, keys);
            self.screens.push(screen);
            answer
        }

        fn models(&self) -> &Held {
            &self.models
        }

        async fn keys(
            &mut self,
            dir: &Path,
            _: &MergedSettings,
            step: KeyStep,
        ) -> Result<KeyOutcome, u8> {
            Ok(setup::key_step(
                self,
                (&BTreeMap::new(), &Keys::default()),
                step,
                dir,
                false,
                false,
                true,
            ))
        }

        fn say(&mut self, line: &str) {
            self.lines.push(line.into());
        }
    }

    fn picked(lead: ModelRef, sidekick: Option<ModelRef>) -> Answered {
        Answered {
            lead: Some(lead),
            sidekick: Some(sidekick),
            ..Answered::default()
        }
    }

    struct Chat {
        _home: tempfile::TempDir,
        launch: crate::Launch,
        io: Script,
        access: (ProviderKeys, Arc<fusor_secrets::Scanner>),
        lead: Option<&'static str>,
        sidekick: Option<&'static str>,
        recorded: Option<ModelRef>,
        recorded_sidekick: Option<&'static str>,
        prices: Result<PriceTable, String>,
        draws: bool,
        selection: Selection,
        delegate: bool,
        scout_only: bool,
        first_chat: bool,
    }

    impl Chat {
        fn new(keys: &[ProviderId], typed: &[&'static str]) -> Self {
            let home = tempfile::tempdir().unwrap();
            let mut env = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
            for &p in keys {
                env.insert(
                    crate::headless::key_var(p).0.into(),
                    format!("{p}-test-key"),
                );
            }
            let fs = StdFs::new(&env);
            let repo = home.path().join("repo");
            fs::create_dir(&repo).unwrap();
            let mut paths = ConfigPaths::from_env(&env, &repo, &fs);
            paths.managed_dir = None;
            let launch = crate::Launch { env, fs, paths };
            Self {
                _home: home,
                prices: crate::stats::prices(&launch.paths.fusor_dir),
                access: keys_and_scanner(&launch),
                launch,
                io: Script {
                    typed: typed.iter().copied().collect(),
                    ..Script::default()
                },
                lead: None,
                sidekick: None,
                recorded: None,
                recorded_sidekick: None,
                draws: true,
                selection: access::tests::scripted(
                    Snapshot::missing(),
                    keys.contains(&OpenAi),
                    &[],
                ),
                delegate: true,
                scout_only: false,
                first_chat: false,
            }
        }

        fn file(&self, name: &str, value: Value) {
            let path = self.launch.paths.home.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value.to_string()).unwrap();
        }

        async fn run(&mut self) -> Result<(Models, Option<DelegationNote>), u8> {
            self.run_with_settings(None).await
        }

        async fn run_with_settings(
            &mut self,
            flag_file: Option<&Path>,
        ) -> Result<(Models, Option<DelegationNote>), u8> {
            let launch = &self.launch;
            let (settings, _) =
                load_settings(&launch.paths, &launch.fs, TrustState::Trusted, flag_file);
            let prices = &self.prices;
            let flags = (self.lead, self.sidekick);
            let ctx = Interactive {
                launch,
                settings: &settings,
                flags,
                prices,
                may_delegate: self.delegate,
                sidekick_refusal: None,
                scout_only: self.scout_only,
                selection: &self.selection,
                recorded: self.recorded.as_ref(),
                recorded_sidekick: self
                    .recorded_sidekick
                    .map(|name| self.io.models.own_sidekick(name)),
                draws: self.draws,
            };
            let critic = CriticArgs::default();
            let mut stop = None;
            let settled = with_defaults(
                &mut self.io,
                ctx,
                &mut self.access,
                |ctx, keys| {
                    plan(
                        ctx,
                        &ctx.selection.available(keys),
                        &mut Skipped::default(),
                        |p| {
                            keys.get(p)
                                .map(|_| ())
                                .ok_or_else(|| format!("missing {p}"))
                        },
                    )
                    .map_err(|e| {
                        stop = Some(format!("fusor: {e}"));
                        2
                    })
                },
                First {
                    chat: self.first_chat,
                    critic: &critic,
                    refused_alias: &|_| None,
                    effort: None,
                    level: None,
                    no_delegate: false,
                },
            )
            .await;
            self.io.lines.extend(stop);
            settled.map(|settled| (settled.models, settled.note))
        }

        /// The model screen of a launch that cannot start without an answer.
        async fn screen(mut self) -> String {
            self.io.keys = Some("x");
            assert_eq!(self.run().await.err(), Some(2));
            assert!(self.io.questions.is_empty());
            self.io.screens.remove(0)
        }

        async fn stopped(&mut self, last: &str) {
            assert_eq!(self.run().await.err(), Some(2));
            assert_eq!(self.io.lines.last().unwrap(), last);
            assert!(!credentials::path(&self.launch.paths.fusor_dir).exists());
        }

        async fn start(&mut self, row: usize) -> Result<Start, u8> {
            self.io.answer = Some(Answer::Row(row));
            let launch = &self.launch;
            let (settings, _) = load_settings(&launch.paths, &launch.fs, TrustState::Trusted, None);
            start(&mut self.io, launch, &settings, &self.selection).await
        }
    }

    #[test]
    fn start_marks_chatgpt_only_when_offered() {
        use crossterm::event::{
            Event,
            KeyCode::{Char, Enter},
            KeyEvent, KeyModifiers,
        };
        use fusor_tui::ask::Step::{Done, Redraw, Wait};
        use std::time::Duration;

        let mut chat = Chat::new(&[], &[]);
        let now = Instant::now();
        let press = |reader: &mut Asking, code, ms| {
            let t = now + Duration::from_millis(ms);
            let key = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(reader.on_event(&key, t), Wait);
            reader.on_tick(t + Duration::from_millis(50))
        };
        let question = || start_question(&chat.selection, &chat.launch.paths);
        let mut reader = Asking::new(question(), now);
        assert!(reader.fits(40, 10));
        assert_eq!(
            reader
                .lines(true)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "How would you like to start?",
                "",
                "❯ 1. Continue with ChatGPT",
                "  2. Anthropic API key",
                "  3. OpenAI API key",
                "  4. OpenRouter API key",
                "",
                "↑ ↓ or 1–4 · Enter selects · Esc quits",
            ]
        );
        assert_eq!(press(&mut reader, Enter, 1100), Done(Answer::Row(0)));
        let mut reader = Asking::new(question(), now);
        assert_eq!(press(&mut reader, Char('4'), 1100), Redraw);
        assert_eq!(press(&mut reader, Enter, 1200), Done(Answer::Row(3)));

        chat.selection.base_url_set = true;
        let q = start_question(&chat.selection, &chat.launch.paths);
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("Remove providers.openai.baseUrl to use a ChatGPT plan.")
        );
        let mut reader = Asking::new(q, now);
        assert!(
            reader
                .lines(true)
                .iter()
                .all(|line| !line.to_string().contains('❯'))
        );
        assert_eq!(press(&mut reader, Enter, 1100), Wait);
        assert_eq!(press(&mut reader, Char('1'), 1200), Wait);
        assert_eq!(press(&mut reader, Char('2'), 1300), Redraw);
        assert_eq!(press(&mut reader, Enter, 1400), Done(Answer::Row(1)));
    }

    #[tokio::test]
    async fn a_repair_keeps_plan_precedence_and_requests_only_missing_consent() {
        for missing in ["grant", "client", "usage"] {
            let mut snapshot = signed_in();
            match missing {
                "grant" => snapshot.state = SignIn::Ended,
                "client" => snapshot.usable_client = false,
                _ => snapshot.plan_usage = false,
            }
            let mut chat = on_plan(&[], snapshot, &[]);
            let Ok(Start::ChatGpt { reconsent }) = chat.start(0).await else {
                panic!("repair must return to sign-in");
            };
            assert_eq!(reconsent, missing == "usage");
            let rows = &chat.io.questions[0].rows;
            assert!(rows[0].not_offered.is_none());
            assert_eq!(
                rows[2].not_offered.as_deref(),
                Some("ChatGPT takes precedence. Run fusor setup to add a backup key.")
            );
            assert!(chat.io.prompts.is_empty());
        }
    }

    #[tokio::test]
    async fn a_start_key_checks_and_saves_only_its_provider() {
        for (row, provider, prompt, var) in [
            (1, Anthropic, FIRST, "ANTHROPIC_API_KEY"),
            (
                2,
                OpenAi,
                "OpenAI API key (Enter to skip): ",
                "OPENAI_API_KEY",
            ),
            (
                3,
                OpenRouter,
                "OpenRouter API key (Enter to skip): ",
                "OPENROUTER_API_KEY",
            ),
        ] {
            let mut chat = Chat::new(&[], &[KEY]);
            assert!(matches!(chat.start(row).await, Ok(Start::Key(p)) if p == provider));
            assert_eq!(chat.io.prompts, [prompt]);
            assert_eq!(chat.io.checks, [provider]);
            assert_eq!(
                chat.io.reports,
                [format!("Saved. You can also set {var} in your shell.")]
            );
            assert!(chat.io.lines.is_empty());
            let saved = credentials::load(&chat.launch.paths.fusor_dir).unwrap();
            assert_eq!(saved.0, BTreeMap::from([(provider, KEY.into())]));
            let scanner = chat.access.1.clone();
            launch::reload_keys(&chat.launch, &mut chat.access, Some(provider)).unwrap();
            assert_eq!(chat.access.0.get(provider), Some(KEY));
            assert_eq!(scanner.known_hits(KEY)[0].kind, var);
        }

        let mut chat = Chat::new(&[], &["test-refused", KEY]);
        assert!(matches!(chat.start(1).await, Ok(Start::Key(Anthropic))));
        assert_eq!(chat.io.prompts, [FIRST; 2]);
        assert_eq!(chat.io.checks, [Anthropic; 2]);
        assert_eq!(
            chat.io.reports,
            ["Saved. You can also set ANTHROPIC_API_KEY in your shell."]
        );
        assert_eq!(keys_and_scanner(&chat.launch).0.get(Anthropic), Some(KEY));
        for (key, prompts, reason) in [
            ("", 1, "No key entered"),
            ("test-refused", 2, "The key was refused"),
            ("test-unreachable", 1, "The key could not be tested"),
        ] {
            let mut chat = Chat::new(&[], &[key, ""]);
            assert_eq!(chat.start(1).await.err(), Some(2));
            assert_eq!(chat.io.prompts, vec![FIRST; prompts]);
            assert!(chat.io.lines.last().unwrap().starts_with(reason));
            assert!(chat.io.reports.is_empty());
            assert!(!credentials::path(&chat.launch.paths.fusor_dir).exists());
        }
        let mut chat = Chat::new(&[], &[KEY]);
        chat.file(".fusor/credentials.json", json!(false));
        assert_eq!(chat.start(1).await.err(), Some(1));
        assert!(chat.io.questions.is_empty() && chat.io.prompts.is_empty());
        assert!(chat.io.checks.is_empty() && chat.io.reports.is_empty());

        // Leave the credentials file readable, but obstruct its temporary sibling.
        let mut chat = Chat::new(&[], &[KEY]);
        let tmp = format!(".credentials.json.{}", std::process::id());
        fs::create_dir_all(chat.launch.paths.fusor_dir.join(tmp)).unwrap();
        assert_eq!(chat.start(1).await.err(), Some(1));
        assert_eq!(chat.io.checks, [Anthropic]);
        assert!(chat.io.reports.is_empty());
        assert!(!credentials::path(&chat.launch.paths.fusor_dir).exists());
    }

    #[tokio::test]
    async fn key_only_scanners_keep_both_key_sources() {
        let mut chat = Chat::new(&[Anthropic], &["fake-key-entered"]);
        let stored = "fake-shadowed-key";
        fs::create_dir_all(&chat.launch.paths.fusor_dir).unwrap();
        credentials::store(
            &chat.launch.paths.fusor_dir,
            &Keys([(Anthropic, stored.into())].into()),
        )
        .unwrap();
        chat.access = keys_and_scanner(&chat.launch);
        let scanner = chat.access.1.clone();
        let winner = &chat.launch.env["ANTHROPIC_API_KEY"];
        assert_eq!(chat.access.0.get(Anthropic), Some(winner.as_str()));
        for value in [winner.as_str(), stored] {
            assert!(!chat.access.1.known_hits(value).is_empty());
        }
        chat.lead = Some(LUNA);
        chat.io.answer = Some(Answer::Row(1));
        chat.run().await.unwrap();
        assert!(Arc::ptr_eq(&scanner, &chat.access.1));
        assert_eq!(chat.access.0.get(OpenAi), Some("fake-key-entered"));
        for (_, value) in chat.access.0.secrets() {
            assert!(!chat.access.1.redact(value).text.contains(value));
        }
    }

    #[tokio::test]
    async fn with_no_key_the_key_step_runs_and_the_launch_goes_on() {
        for named in [false, true] {
            let mut chat = Chat::new(&[], &[KEY, "", ""]);
            if named {
                chat.file(SAVED, json!({"model":"fable"}));
            }
            assert!(chat.access.1.known_hits(KEY).is_empty());
            let (models, _) = chat.run().await.unwrap();
            assert_eq!(
                models.lead.model.model,
                if named {
                    "claude-fable-5-2"
                } else {
                    "claude-opus-5-5"
                }
            );
            assert_eq!(chat.io.prompts.len(), 3);
            assert_eq!(chat.access.0.get(Anthropic), Some(KEY));
            assert_eq!(chat.access.1.known_hits(KEY)[0].kind, "ANTHROPIC_API_KEY");
        }
    }

    // TERM unset, empty or `dumb`: the launch question cannot be drawn, so the launch
    // stops with the line it prints when it cannot ask. The key step draws nothing.
    #[tokio::test]
    async fn a_terminal_that_cannot_draw_is_not_asked_the_launch_question() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.file(SAVED, json!({"lead":{"model":"openai:gpt-6-luna"}}));
        chat.draws = false;
        chat.stopped("fusor: missing openai").await;
        assert!(chat.io.questions.is_empty());

        let mut chat = Chat::new(&[], &[KEY, "", ""]);
        chat.draws = false;
        assert!(chat.run().await.is_ok());
        assert_eq!(chat.io.prompts.len(), 3);
    }

    #[tokio::test]
    async fn declining_every_key_exits_2_with_one_line() {
        let mut chat = Chat::new(&[], &["", "", ""]);
        chat.stopped("No key entered, so Fusor did not start. Run fusor again when you have one.")
            .await;
        assert_eq!(chat.io.prompts.len(), 3);
    }

    #[tokio::test]
    async fn a_refused_key_is_asked_for_again() {
        let mut chat = Chat::new(&[], &["test-refused", "test-refused", KEY, "", ""]);
        assert!(chat.run().await.is_ok());
        assert_eq!(chat.io.prompts[..3], [FIRST; 3]);
        let saved = credentials::load(&chat.launch.paths.fusor_dir).unwrap();
        assert_eq!(saved.0, BTreeMap::from([(Anthropic, KEY.into())]));

        let mut chat = Chat::new(&[], &["test-refused", "", "", ""]);
        chat.stopped("The key was refused, so Fusor did not start. Nothing was saved. Check the key and run fusor again.").await;
        assert_eq!(chat.io.prompts[..2], [FIRST; 2]);
    }

    #[tokio::test]
    async fn an_unreachable_provider_says_so_and_saves_nothing() {
        let mut chat = Chat::new(&[], &["test-unreachable", "test-refused", "", ""]);
        chat.stopped("The key could not be tested because its provider could not be reached, so Fusor did not start. Nothing was saved. Run fusor again when the network is back.").await;
        assert_eq!(chat.io.prompts.iter().filter(|p| *p == FIRST).count(), 1);
    }

    #[tokio::test]
    async fn a_named_lead_with_no_sidekick_starts_alone_and_says_so() {
        let mut chat = Chat::new(&[OpenAi], &[]);
        chat.lead = Some("openai:gpt-6-luna");
        let paths = &chat.launch.paths;
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "first",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&paths.cwd)
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .env("HOME", &paths.home)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        assert!(fusor_git::UserRepo::discover(&paths.cwd).is_ok());
        let (models, _) = chat.run().await.unwrap();
        assert!(models.sidekick.is_none());
        assert_eq!(models.lead.model.to_string(), "openai:gpt-6-luna");
        assert_eq!(
            models.scout_failure.as_deref(),
            Some("no default sidekick is available with this access")
        );
    }

    #[test]
    fn setup_never_asks_again() {
        let mut chat = Chat::new(&[], &["test-refused", "", ""]);
        setup::key_step(
            &mut chat.io,
            (&chat.launch.env, &Keys::default()),
            KeyStep::All,
            &chat.launch.paths.fusor_dir,
            false,
            false,
            false,
        );
        assert_eq!(chat.io.prompts.len(), 3);
        assert_eq!(chat.io.prompts[1], "OpenAI API key (Enter to skip): ");
    }

    const LUNA: &str = "openai:gpt-6-luna";

    impl Chat {
        async fn question(mut self) -> Question {
            self.io.answer = Some(Answer::Esc);
            assert_eq!(self.run().await.err(), Some(2));
            self.io.questions.pop().expect("a launch question")
        }
    }

    #[tokio::test]
    async fn a_saved_lead_without_its_key_asks_and_never_switches_by_itself() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.file(SAVED, json!({"lead":{"model":LUNA}}));
        chat.io.answer = Some(Answer::Row(2));
        assert_eq!(chat.run().await.err(), Some(2));
        let q = chat.io.questions.pop().unwrap();
        assert_eq!(
            q.text,
            ["Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."]
        );
        let lines = Asking::new(q, Instant::now()).lines(true);
        assert_eq!(
            lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found.",
                "",
                "  1. Use Opus 5.5 ✦ Haiku 5.5 for this session",
                "     sent to Anthropic · $4/$20 ✦ $0.10/$0.50 per million tokens, list rates",
                "  2. Enter an OpenAI key",
                "  3. Quit",
                "",
                "No row is marked. Press ↑ ↓ or 1 to 3, then Enter.",
            ]
        );
    }

    #[tokio::test]
    async fn an_explicit_sidekick_without_its_key_asks() {
        for row in 0..2 {
            let mut chat = Chat::new(&[Anthropic], &[]);
            chat.sidekick = Some(LUNA);
            chat.file("repo/.fusor/settings.json", json!({"model":"sonnet"}));
            chat.io.answer = Some(Answer::Row(row));
            let (models, _) = chat.run().await.unwrap();
            let q = &chat.io.questions[0];
            assert!(q.text[0].starts_with("The model you named is GPT-6 Luna"));
            assert_eq!(q.rows.len(), 4);
            assert_eq!(
                q.rows[0].label,
                "Use Sonnet 5.5 ✦ Haiku 5.5 for this session"
            );
            assert_eq!(q.rows[1].label, "Use Sonnet 5.5 alone for this session");
            assert_eq!(models.lead.model.model, "claude-sonnet-5-5");
            assert_eq!(models.lead_source.folder(), Some(".fusor/settings.json"));
            assert_eq!(
                models.sidekick.map(|m| m.model),
                (row == 0).then(|| "claude-haiku-5-5".into())
            );
        }
    }

    #[tokio::test]
    async fn openai_alone_uses_nothing_without_an_answer_and_keeps_the_one_it_gets() {
        for plan in [false, true] {
            let open = || {
                if plan {
                    let list = ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", SIDEKICK];
                    on_plan(&[], signed_in(), &list)
                } else {
                    Chat::new(&[OpenAi], &[])
                }
            };
            assert!(open().screen().await.contains("Esc quit"));
            for (keys, sidekick) in [("s", Some("gpt-6.1-terra")), (">vvv s", None)] {
                let mut chat = open();
                chat.io.keys = Some(keys);
                let first = chat.run().await.unwrap().0;
                assert!(!chat.launch.paths.home.join(SAVED).exists());
                for models in [first, chat.run().await.unwrap().0] {
                    assert_eq!(models.lead.model.model, "gpt-6.3-astra");
                    assert_eq!(models.sidekick.map(|m| m.model).as_deref(), sidekick);
                }
            }
        }
    }

    #[tokio::test]
    async fn a_saved_role_or_a_solo_folder_changes_only_the_other_part_of_the_suggestion() {
        for (saved, delegate, sent) in [
            (
                json!({"sidekick":{"model":LUNA}}),
                true,
                "lead GPT-6.3 Astra, sidekick GPT-6 Luna",
            ),
            (
                json!({"sidekick":{"model":"none"}}),
                true,
                "lead GPT-6.3 Astra\nNo sidekick: the lead works alone.",
            ),
            (
                json!({}),
                false,
                "lead GPT-6.3 Astra\nThis folder runs the lead alone.",
            ),
        ] {
            let mut chat = Chat::new(&[OpenAi], &[]);
            chat.delegate = delegate;
            chat.file(SAVED, saved);
            let screen = chat.screen().await;
            assert!(screen.contains(sent), "{screen}");
        }
        // A saved lead that cannot run is replaced for this session.
        let chat = Chat::new(&[OpenAi], &[]);
        chat.file(SAVED, json!({"lead":{"model":"fable"}}));
        assert_eq!(
            chat.question().await.rows[0].label,
            "Use GPT-6.3 Astra ✦ GPT-6.1 Terra for this session"
        );
        // Only the sidekick failed, so the lead stays.
        let mut chat = Chat::new(&[OpenAi], &[]);
        chat.file(SAVED, json!({"lead":{"model":"sol"}}));
        chat.sidekick = Some("local:llama-3");
        let q = chat.question().await;
        let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Use GPT-6.2 Sol alone for this session",
                "Use GPT-6.2 Sol ✦ GPT-6.1 Terra for this session",
                "Quit"
            ]
        );
        // The suggested sidekick would be the lead itself, so only the solo row is left.
        let mut chat = Chat::new(&[OpenAi], &[]);
        chat.file(SAVED, json!({"lead":{"model":"terra"}}));
        chat.sidekick = Some("local:llama-3");
        let q = chat.question().await;
        let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Use GPT-6.1 Terra alone for this session", "Quit"]);
    }

    #[tokio::test]
    async fn a_plan_with_astra_and_no_luna_reaches_the_screen() {
        let mut chat = on_plan(&[OpenAi], signed_in(), &["gpt-6.3-astra"]);
        chat.draws = false;
        chat.stopped("fusor: With a ChatGPT plan alone, no default fusion can run. Name a lead with --model openai:gpt-6.3-astra and pass --no-delegate, or add an Anthropic key.").await;
        let chat = on_plan(&[OpenAi], signed_in(), &["gpt-6.3-astra"]);
        let screen = chat.screen().await;
        assert!(
            screen.contains("your ChatGPT plan: lead GPT-6.3 Astra\nNo sidekick:"),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn a_failed_plan_check_is_told_apart_from_a_short_list() {
        // The spare key would run both models. It is never used in their place.
        const NONE: &str = "Your ChatGPT plan lists no model Fusor can use.";
        for list in [&[][..], &["other"]] {
            let q = on_plan(&[OpenAi], signed_in(), list).question().await;
            assert_eq!(q.text[1], NONE);
            let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(labels, ["Enter an Anthropic key", "Quit"]);
            let mut chat = on_plan(&[OpenAi], signed_in(), list);
            chat.draws = false;
            chat.stopped(&format!("fusor: {NONE} Add an Anthropic key."))
                .await;
        }
        let mut chat = Chat::new(&[OpenAi], &[]);
        chat.selection = access::tests::failed(signed_in(), true);
        assert_eq!(chat.run().await.err(), Some(2));
        assert!(chat.io.questions.is_empty());

        // With another lead to offer, the question gives the failure and no plan row.
        let mut chat = Chat::new(&[Anthropic, OpenAi], &[]);
        chat.selection = access::tests::failed(signed_in(), true);
        chat.lead = Some("local:llama-3");
        let q = chat.question().await;
        assert!(q.text[1].starts_with("Could not check the ChatGPT plan model list."));
        let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Use Opus 5.5 ✦ Haiku 5.5 for this session", "Quit"]
        );
    }

    #[tokio::test]
    async fn a_replacement_offers_terra_when_the_plan_lacks_luna() {
        for (list, label) in [
            (
                &["gpt-6.1-terra"][..],
                "Use Opus 5.5 ✦ GPT-6.1 Terra for this session",
            ),
            (&["other"], "Use Opus 5.5 alone for this session"),
        ] {
            let mut chat = on_plan(&[Anthropic, OpenRouter], signed_in(), list);
            chat.lead = Some("local:llama-3");
            let q = chat.question().await;
            assert_eq!(q.text[1], "Your ChatGPT plan does not list GPT-6 Luna.");
            assert_eq!(q.rows[0].label, label);
        }
    }

    #[tokio::test]
    async fn the_launch_question_shows_list_rates_and_marks_no_row() {
        let mut chat = Chat::new(&[Anthropic, OpenAi], &[]);
        chat.lead = Some("local:llama-3");
        let row = chat.prices.as_mut().unwrap().models.get_mut(LUNA).unwrap();
        row.base.input = "1.200".parse().unwrap();
        row.base.output = "3.125".parse().unwrap();
        let q = chat.question().await;
        assert_eq!(q.marked, None);
        assert_eq!(
            q.text,
            [
                "The model you named is llama-3 (local:llama-3), but its provider is not in this build."
            ]
        );
        assert_eq!(
            q.rows[0].detail.as_deref(),
            Some(
                "sent to Anthropic, OpenAI · $4/$20 ✦ $1.20/$3.125 per million tokens, list rates"
            )
        );
    }

    #[tokio::test]
    async fn the_launch_question_fits_80_columns_by_24_rows() {
        let mut chat = Chat::new(&[Anthropic, OpenAi, ProviderId::OpenRouter], &[]);
        chat.sidekick = Some("local:llama-3");
        let q = chat.question().await;
        assert_eq!(q.rows.len(), 5);
        assert!(
            q.rows[1]
                .detail
                .as_ref()
                .unwrap()
                .contains("Anthropic through OpenRouter, OpenAI through OpenRouter")
        );
        let asking = Asking::new(q, Instant::now());
        assert!(asking.fits(80, 24));
        assert!(asking.lines(true).iter().all(|line| line.width() <= 80));
    }

    #[tokio::test]
    async fn the_model_screen_ignores_claude_models_outside_the_import() {
        let chat = Chat::new(&[OpenAi], &[]);
        chat.file(".claude/settings.json", json!({"model":"fable"}));
        chat.file("repo/.claude/settings.json", json!({"model":"sonnet"}));
        assert!(chat.screen().await.contains("❯✓ GPT-6.3 Astra"));
    }

    #[tokio::test]
    async fn a_lead_with_no_price_row_offers_no_key_row() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.file(SAVED, json!({"lead":{"model":"claude-unpriced-9"}}));
        chat.prices
            .as_mut()
            .unwrap()
            .models
            .remove("claude-haiku-5-5");
        let q = chat.question().await;
        assert!(q.text[0].ends_with("but it has no price row, so Fusor cannot price its turns."));
        assert_eq!(q.rows.len(), 1);
        assert_eq!(q.rows[0].label, "Quit");
    }

    #[tokio::test]
    async fn the_key_row_asks_for_one_key_and_plans_again() {
        let mut chat = Chat::new(&[Anthropic], &["openai-test-key"]);
        chat.file(SAVED, json!({"lead":{"model":LUNA}}));
        chat.io.answer = Some(Answer::Row(1));
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(chat.io.prompts, ["OpenAI API key (Enter to skip): "]);
        assert_eq!(models.lead.model.to_string(), LUNA);
        assert_eq!(
            chat.access.1.known_hits("openai-test-key")[0].kind,
            "OPENAI_API_KEY"
        );
    }

    #[tokio::test]
    async fn a_folder_cannot_change_the_launch_questions_reason_or_source() {
        for model in ["fable", "claude-unpriced-9"] {
            let plain = Chat::new(&[OpenAi], &[]);
            let folder = Chat::new(&[OpenAi], &[]);
            for chat in [&plain, &folder] {
                chat.file(SAVED, json!({"model":model}));
            }
            folder.file("repo/.claude/settings.json", json!({"model":"sonnet"}));
            let (a, b) = (plain.question().await, folder.question().await);
            assert_eq!(a.text, b.text);
            assert_eq!(a.rows.len(), b.rows.len());
        }
    }

    #[tokio::test]
    async fn a_resume_only_offers_models_at_the_recorded_provider() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.lead = Some(LUNA);
        chat.recorded = Some(ModelRef {
            provider: OpenAi,
            model: SIDEKICK.into(),
        });
        let q = chat.question().await;
        assert_eq!(q.rows.len(), 2);
        assert_eq!(q.rows[0].label, "Enter an OpenAI key");
    }

    #[tokio::test]
    async fn a_resume_is_never_offered_another_upstream_vendor() {
        let mut chat = Chat::new(&[ProviderId::OpenRouter], &[]);
        chat.sidekick = Some(LUNA);
        chat.lead = Some("openrouter:openai/gpt-6-luna");
        chat.recorded = Some(ModelRef {
            provider: ProviderId::OpenRouter,
            model: "openai/gpt-6-luna".into(),
        });
        let q = chat.question().await;
        let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Use GPT-6 Luna ✦ GPT-6 Luna for this session",
                "Use GPT-6 Luna alone for this session",
                "Enter an OpenAI key",
                "Quit"
            ]
        );
    }

    #[tokio::test]
    async fn an_unusable_credentials_file_stops_before_any_key_is_asked_for() {
        use std::os::unix::fs::PermissionsExt;
        for (text, mode) in [("{}", 0o644), ("not json", 0o600)] {
            let mut chat = Chat::new(&[], &[KEY, "", ""]);
            let path = credentials::path(&chat.launch.paths.fusor_dir);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(chat.run().await.err(), Some(1));
            assert!(chat.io.prompts.is_empty(), "{:?}", chat.io.prompts);
            // The file's error and its fix were said once, when the keys were read.
            assert_eq!(
                chat.io.lines,
                [
                    "Fusor did not ask for a key, because it could not save one in \
                  ~/.fusor/credentials.json. Fix that file as said above, then run fusor again."
                ]
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), text);

            // With a key in the environment the launch question offers no key row.
            let chat = Chat::new(&[Anthropic], &["openai-test-key"]);
            chat.file(SAVED, json!({"lead":{"model":LUNA}}));
            let path = credentials::path(&chat.launch.paths.fusor_dir);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let q = chat.question().await;
            assert_eq!(
                q.text,
                [
                    "Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found.",
                    "No key can be entered now, because it could not be saved in \
                     ~/.fusor/credentials.json. That file's fix is said above.",
                ]
            );
            let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(
                labels,
                ["Use Opus 5.5 ✦ Haiku 5.5 for this session", "Quit"]
            );
            assert_eq!(
                q.footer,
                "No row is marked. Press ↑ ↓ or 1 to 2, then Enter."
            );
            assert!(Asking::new(q, Instant::now()).fits(80, 24));
        }
    }

    #[test]
    fn a_read_cut_short_by_a_signal_is_asked_again_and_ctrl_c_is_not_a_skip() {
        use std::io::{Error, ErrorKind};
        let eintr = || Error::from_raw_os_error(4);
        assert_eq!(eintr().kind(), ErrorKind::Interrupted);
        // Stopped from outside and continued, twice: the third read is the answer.
        let mut reads = vec![
            Ok(" sk-ant-test-key \n".to_owned()),
            Err(eintr()),
            Err(eintr()),
        ];
        assert_eq!(
            setup::read_at_launch(|| reads.pop().unwrap()),
            Ok(Some("sk-ant-test-key".into()))
        );
        assert!(reads.is_empty());
        // The hidden reader's own Ctrl+C carries no system error.
        let ctrl_c = || Err(Error::new(ErrorKind::Interrupted, "interrupted"));
        assert_eq!(setup::read_at_launch(ctrl_c), Err(130));
        let end = || Err(Error::new(ErrorKind::UnexpectedEof, "end"));
        assert_eq!(setup::read_at_launch(end), Ok(None));
        assert_eq!(setup::read_at_launch(|| Ok("\n".into())), Ok(None));
        let broken = || Err(Error::from_raw_os_error(5));
        assert_eq!(setup::read_at_launch(broken), Err(2));
    }

    fn luna() -> ModelRef {
        ModelRef {
            provider: OpenAi,
            model: SIDEKICK.into(),
        }
    }

    use crate::access::{self, SignIn, Snapshot, tests::signed_in};
    use fusor_protocol::ProviderId::OpenRouter;

    fn on_plan(keys: &[ProviderId], snapshot: Snapshot, list: &[&str]) -> Chat {
        let mut chat = Chat::new(keys, &[KEY]);
        chat.selection = access::tests::scripted(snapshot, keys.contains(&OpenAi), list);
        chat
    }

    impl Chat {
        async fn critic(
            &mut self,
            lead: &str,
            flags: &[&str],
        ) -> Result<crate::critic::Choice, String> {
            use clap::Parser;
            let args =
                crate::Cli::parse_from(std::iter::once("fusor").chain(flags.iter().copied()))
                    .run
                    .critic;
            let lead = fusor_provider::models::parse_model_ref(lead, &|_| None).unwrap();
            let (settings, _) = load_settings(
                &self.launch.paths,
                &self.launch.fs,
                TrustState::Trusted,
                None,
            );
            let ctx = Interactive {
                launch: &self.launch,
                settings: &settings,
                selection: &self.selection,
                flags: (None, None),
                prices: &self.prices,
                may_delegate: false,
                sidekick_refusal: None,
                scout_only: false,
                recorded: None,
                recorded_sidekick: None,
                draws: self.draws,
            };
            let (mut skipped, mut notes) = (vec![], vec![]);
            let result = ctx
                .critic(
                    &lead,
                    (&args, None),
                    (&self.access.0, &self.access.1),
                    |_| None,
                    Some(&mut self.io),
                    (&mut skipped, &mut notes),
                )
                .await;
            self.io.lines.extend(skipped);
            self.io.lines.extend(notes);
            result
        }
    }

    const AUTO_CRITIC: &[&str] = &["--critic-model", "auto"];
    const ROUTED_OPUS: &str = "openrouter:anthropic/claude-opus-5.5";

    #[tokio::test]
    async fn an_automatic_critic_records_the_choice_and_actual_plan_model_separately() {
        use fusor_protocol::{Access, LogEvent, critic::Depth};
        let mut chat = on_plan(&[Anthropic, OpenAi], signed_in(), &["gpt-6.2-sol"]);
        let choice = chat.critic("opus", AUTO_CRITIC).await.unwrap();
        let event = choice.event(&chat.launch.paths, &chat.access.1).unwrap();
        assert!(matches!(event, LogEvent::CriticChanged {
            choice, source, depth: Depth::Context, model: Some(model), destination: Some(to), payer: Some(Access::Plan)
        } if choice == "auto" && source == "--critic-model" && model.model == "gpt-6.2-sol" && to == "OpenAI"));
    }

    #[tokio::test]
    async fn critic_auto_keeps_the_checked_payer_and_only_uses_listed_models() {
        let mut chat = on_plan(&[Anthropic, OpenAi], signed_in(), &["gpt-6.2-sol"]);
        let choice = chat
            .critic("opus", AUTO_CRITIC)
            .await
            .unwrap()
            .selected
            .unwrap();
        assert_eq!(choice.resolved.model.model, "gpt-6.2-sol");
        assert_eq!(choice.access, fusor_protocol::Access::Plan);
        let err = chat
            .critic("opus", &["--critic-model", "astra"])
            .await
            .unwrap_err();
        assert!(err.contains("absent from your plan"), "{err}");
        chat.file(
            "repo/.fusor/settings.json",
            json!({"critic":{"model":"astra"}}),
        );
        chat.file(SAVED, json!({"critic":{"model":"sol"}}));
        let choice = chat.critic("opus", &[]).await.unwrap();
        assert!(
            chat.io
                .lines
                .iter()
                .any(|line| line
                    .contains("Astra from .fusor/settings.json is absent from your plan"))
        );
        assert!(matches!(
            choice.source,
            ModelSource::File(Scope::FusorUser, _)
        ));
        assert_eq!(
            choice.selected.unwrap().access,
            fusor_protocol::Access::Plan
        );
        assert!(chat.io.questions.is_empty());
    }

    #[tokio::test]
    async fn critic_auto_runs_out_of_alternatives_and_never_uses_a_sidekick_tier_row() {
        for listed in [&["gpt-6.2-sol"][..], &["gpt-6.2-sol", SIDEKICK]] {
            let mut chat = on_plan(&[OpenAi], signed_in(), listed);
            let choice = chat.critic("sol", AUTO_CRITIC).await.unwrap();
            assert!(choice.selected.is_none());
            assert!(matches!(
                choice.event(&chat.launch.paths, &chat.access.1),
                Some(fusor_protocol::LogEvent::CriticChanged {
                    choice, model: None, payer: None, destination: None, ..
                }) if choice == "auto"
            ));
            assert_eq!(
                chat.io.lines,
                ["Critic off. No other lead-tier model is available."]
            );
            assert!(chat.io.questions.is_empty());
        }
    }

    #[tokio::test]
    async fn critic_prefers_direct_within_a_row_and_excludes_the_routed_lead() {
        use ProviderId::OpenRouter;
        let mut chat = Chat::new(&[Anthropic, OpenRouter], &[]);
        let direct = chat
            .critic("fable", AUTO_CRITIC)
            .await
            .unwrap()
            .selected
            .unwrap();
        assert_eq!(
            direct.resolved.model.to_string(),
            "anthropic:claude-opus-5-5"
        );
        let mut chat = Chat::new(&[OpenAi, OpenRouter], &[]);
        let routed = chat
            .critic("sol", AUTO_CRITIC)
            .await
            .unwrap()
            .selected
            .unwrap();
        assert_eq!(routed.resolved.model.to_string(), ROUTED_OPUS);
        assert_eq!(routed.access, fusor_protocol::Access::Metered);
        let chosen = chat
            .critic(ROUTED_OPUS, AUTO_CRITIC)
            .await
            .unwrap()
            .selected
            .unwrap();
        assert_eq!(chosen.resolved.model.model, "gpt-6.3-astra");
        assert!(
            chat.io
                .lines
                .last()
                .unwrap()
                .contains("your lead uses Anthropic")
        );
        let err = chat
            .critic(ROUTED_OPUS, &["--critic-model", "best[1m]"])
            .await
            .unwrap_err();
        assert!(err.contains("different from the lead"));
    }

    #[tokio::test]
    async fn critic_auto_excludes_a_routed_lead_with_a_dashed_version() {
        let mut chat = Chat::new(&[OpenRouter], &[]);
        let lead = "openrouter:anthropic/claude-opus-5-5";
        let prices = chat.prices.as_mut().unwrap();
        let price = prices.lookup(ROUTED_OPUS).unwrap().clone();
        prices.models.insert(lead.into(), price);
        assert!(
            chat.critic(lead, AUTO_CRITIC)
                .await
                .unwrap()
                .selected
                .is_none()
        );
    }

    #[tokio::test]
    async fn critic_accepts_a_priced_custom_alias_and_keeps_its_window_request() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        let prices = chat.prices.as_mut().unwrap();
        let price = prices.lookup("claude-opus-5-5").unwrap().clone();
        prices.models.insert("anthropic:custom-id".into(), price);
        chat.file(
            SAVED,
            json!({"modelAliases":{"opus":"custom-id"},"critic":{"model":"best[1M]"}}),
        );
        let choice = chat.critic("fable", &[]).await.unwrap();
        assert!(
            matches!(choice.event(&chat.launch.paths, &chat.access.1), Some(fusor_protocol::LogEvent::CriticChanged {
            choice, .. }) if choice == "anthropic:custom-id[1m]")
        );
        let selected = choice.selected.unwrap();
        assert_eq!(selected.resolved.model.to_string(), "anthropic:custom-id");
        assert!(selected.resolved.one_m);
        assert_eq!(choice.controls.depth, crate::headless::CriticDepth::Context);
        assert!(chat.io.questions.is_empty());
    }

    #[tokio::test]
    async fn a_bad_personal_critic_offers_a_deliberate_replacement_in_chat_only() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.file(SAVED, json!({"critic":{"model":"claude-unpriced"}}));
        chat.io.answer = Some(Answer::Row(0));
        let choice = chat.critic("opus", &[]).await.unwrap();
        assert_eq!(choice.model().unwrap().model, "claude-fable-5-2");
        assert!(matches!(choice.source, ModelSource::Session));
        let q = &chat.io.questions[0];
        assert!(q.text[0].contains("no price"));
        assert_eq!(q.marked, None);
        assert!(q.rows[0].label.contains("Fable"));
        assert!(q.rows[1].label.contains("None"));
        chat.io.answer = Some(Answer::Row(1));
        assert!(chat.critic("opus", &[]).await.unwrap().selected.is_none());
        chat.io.answer = Some(Answer::Esc);
        assert!(chat.critic("opus", &[]).await.is_err());
        assert!(
            chat.critic("opus", &["--critic-model", "astra"])
                .await
                .is_err()
        );
        chat.draws = false;
        assert!(chat.critic("opus", &[]).await.is_err());
        assert_eq!(chat.io.questions.len(), 3);
    }

    #[tokio::test]
    async fn a_later_key_entry_keeps_the_checked_scanner() {
        let mut chat = on_plan(&[], signed_in(), &["other"]);
        chat.io.typed = [KEY].into();
        let scanner = chat.access.1.clone();
        scanner.learn("chatgpt refresh token", "fake-old-refresh");
        chat.io.answer = Some(Answer::Row(0));
        chat.run().await.unwrap();
        assert!(Arc::ptr_eq(&scanner, &chat.access.1));
        for value in [KEY, "fake-old-refresh"] {
            assert!(!scanner.known_hits(value).is_empty());
        }
    }

    #[tokio::test]
    async fn a_blocked_plan_prevents_the_role_from_running_and_never_uses_the_key() {
        for ended in [false, true] {
            for lead in [false, true] {
                for restored in [false, true] {
                    let mut snapshot = signed_in();
                    if ended {
                        snapshot.state = SignIn::Ended;
                    } else {
                        snapshot.plan_usage = false;
                    }
                    let mut chat = on_plan(&[Anthropic, OpenAi, OpenRouter], snapshot, &[SIDEKICK]);
                    if lead {
                        chat.lead = Some(LUNA);
                    }
                    if restored {
                        chat.io.models.fill(picked(
                            if lead {
                                luna()
                            } else {
                                ModelRef {
                                    provider: Anthropic,
                                    model: "claude-opus-5-5".into(),
                                }
                            },
                            (!lead).then(luna),
                        ));
                    }
                    let result = chat.run().await;
                    if lead {
                        assert_eq!(result.err(), Some(2));
                    } else {
                        let (models, _) = result.unwrap();
                        assert_eq!(models.lead.model.provider, Anthropic);
                        assert!(models.sidekick.is_none() && models.scout_failure.is_some());
                    }
                    assert!(chat.io.questions.is_empty() && chat.io.prompts.is_empty());
                    assert_eq!(!chat.io.models.is_empty(), restored);
                }
            }
        }
    }

    #[tokio::test]
    async fn blocked_solo_and_first_chat_stop_before_any_question() {
        for named in [false, true] {
            let keys: &[_] = if named { &[Anthropic] } else { &[] };
            let mut s = signed_in();
            s.state = SignIn::Ended;
            let mut chat = on_plan(keys, s, &[SIDEKICK]);
            chat.delegate = false;
            chat.first_chat = true;
            if named {
                chat.file(SAVED, json!({"lead":{"model":LUNA}}));
            }
            assert_eq!(chat.run().await.err(), Some(2));
            assert!(chat.io.questions.is_empty() && chat.io.prompts.is_empty());
        }
    }

    #[tokio::test]
    async fn a_restored_plan_lead_needs_no_key_and_cannot_be_replaced() {
        for usable in [true, false] {
            let mut s = signed_in();
            s.plan_usage = usable;
            let mut chat = on_plan(&[Anthropic], s, &[SIDEKICK]);
            chat.delegate = false;
            chat.io.models.fill(picked(luna(), None));
            if usable {
                assert_eq!(chat.run().await.unwrap().0.lead.model, luna());
            } else {
                let reason = access::stop_text(access::Stop::NoUsage, false);
                chat.stopped(&format!("fusor: {reason}")).await;
            }
        }
    }

    #[tokio::test]
    async fn a_last_lead_the_plan_dropped_asks_in_chat_and_stops_in_print() {
        const ASTRA: &str = "openai:gpt-6.3-astra";
        // An earlier answer in this chat does not take the question away.
        for (draws, answered) in [(true, false), (true, true), (false, false)] {
            let mut chat = on_plan(&[Anthropic], signed_in(), &[SIDEKICK]);
            chat.delegate = false;
            chat.draws = draws;
            chat.lead = Some(ASTRA);
            chat.recorded = Some(ModelRef {
                provider: OpenAi,
                model: "gpt-6.3-astra".into(),
            });
            if answered {
                chat.io.models.fill(picked(luna(), None));
            }
            chat.io.answer = Some(Answer::Row(0));
            let result = chat.run().await;
            if !draws {
                assert_eq!(result.err(), Some(2));
                assert!(chat.io.questions.is_empty());
                continue;
            }
            let q = &chat.io.questions[0];
            assert_eq!(
                q.text,
                [
                    "This session's lead is GPT-6.3 Astra (openai:gpt-6.3-astra), but your ChatGPT plan does not list it."
                ]
            );
            // Anthropic has a key, but the history has never been there.
            let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(labels, ["Use GPT-6 Luna alone for this session", "Quit"]);
            assert_eq!(result.unwrap().0.lead.model, luna());
        }
    }

    #[tokio::test]
    async fn the_launch_question_omits_unlisted_plan_models() {
        for listed in [true, false] {
            let mut chat = on_plan(
                &[Anthropic],
                signed_in(),
                if listed { &[SIDEKICK] } else { &[] },
            );
            chat.lead = Some("local:unknown");
            let q = chat.question().await;
            assert_eq!(q.rows.iter().any(|r| r.label.contains("Luna")), listed);
            assert!(q.rows.iter().any(|r| r.label.contains("Haiku")));
        }
    }

    #[tokio::test]
    async fn claude_by_key_pairs_with_a_plan_sidekick() {
        for (keys, lead, sidekick, name) in [
            (&[Anthropic][..], Anthropic, OpenAi, "opus-luna"),
            (&[Anthropic, OpenRouter], Anthropic, OpenAi, "opus-luna"),
            (
                &[OpenRouter],
                OpenRouter,
                OpenRouter,
                "opus-luna-openrouter",
            ),
        ] {
            let mut chat = on_plan(keys, signed_in(), &[SIDEKICK]);
            let (m, _) = chat.run().await.unwrap();
            assert_eq!(m.lead.model.provider, lead);
            assert_eq!(m.sidekick.unwrap().provider, sidekick);
            assert!(chat.access.0.get(OpenAi).is_none());
            let launch = &chat.launch;
            let settings = load_settings(&launch.paths, &launch.fs, TrustState::Trusted, None).0;
            let available = chat.selection.available(&chat.access.0);
            let (p, _) =
                crate::headless::run_profile(None, &settings, &m.lead.model, None, &available);
            assert_eq!(p.name, name);
        }
        let mut chat = on_plan(&[Anthropic], signed_in(), &[]);
        chat.delegate = false;
        assert!(chat.run().await.unwrap().0.sidekick.is_none());
    }

    #[tokio::test]
    async fn a_sign_in_alone_gets_the_screen_without_a_key_prompt() {
        for first_chat in [true, false] {
            let mut chat = on_plan(&[], signed_in(), &[SIDEKICK]);
            chat.first_chat = first_chat;
            chat.io.keys = Some("s");
            assert_eq!(chat.run().await.unwrap().0.lead.model, luna());
            assert!(chat.io.screens[0].contains("OpenAI, your ChatGPT plan: lead GPT-6 Luna"));
            assert!(!chat.launch.paths.home.join(SAVED).exists());
            assert!(chat.io.prompts.is_empty() && chat.io.questions.is_empty());
        }
        let mut chat = on_plan(&[], signed_in(), &[SIDEKICK]);
        chat.draws = false;
        chat.stopped("fusor: With a ChatGPT plan alone, no default fusion can run. Name a lead with --model openai:gpt-6-luna and pass --no-delegate, or add an Anthropic key.").await;
        chat.lead = Some(LUNA);
        assert_eq!(
            chat.run().await.unwrap().0.scout_failure.as_deref(),
            Some("no default sidekick is available with this access")
        );
    }

    #[tokio::test]
    async fn a_folder_can_replace_luna_when_the_plan_lists_astra() {
        let mut chat = on_plan(&[], signed_in(), &[SIDEKICK, "gpt-6.3-astra"]);
        chat.file(SAVED, json!({"model":LUNA}));
        chat.file("repo/.fusor/settings.json", json!({"model":"astra"}));
        let models = chat.run().await.unwrap().0;
        assert_eq!(models.lead.model.model, "gpt-6.3-astra");
        assert_eq!(models.lead_source.folder(), Some(".fusor/settings.json"));
    }

    #[tokio::test]
    async fn a_previous_answer_cannot_override_a_new_managed_choice() {
        let mut chat = answered(0).await;
        chat.launch.paths.managed_dir = Some(chat.launch.paths.home.join("managed"));
        chat.file(
            "managed/managed-settings.json",
            json!({"lead":{"model":"sonnet"},"sidekick":{"model":"none"}}),
        );
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(models.lead.model.model, "claude-sonnet-5-5");
        assert!(models.sidekick.is_none());
        assert!(matches!(
            models.lead_source,
            ModelSource::File(Scope::Managed, _)
        ));
    }

    /// Policy decides its own role only, also when it comes while the run holds picks.
    #[tokio::test]
    async fn a_managed_lead_leaves_the_picked_sidekick() {
        for (sidekick, resumed) in [(None, false), (None, true), (Some(luna()), false)] {
            let mut chat = Chat::new(&[Anthropic, OpenAi], &[]);
            chat.io.models.fill(picked(luna(), sidekick.clone()));
            chat.launch.paths.managed_dir = Some(chat.launch.paths.home.join("managed"));
            let policy = json!({"lead":{"model":"sonnet"}});
            chat.file("managed/managed-settings.json", policy);
            if resumed {
                chat.lead = Some("anthropic:claude-opus-5-5");
                chat.recorded = Some(ModelRef {
                    provider: Anthropic,
                    model: "claude-opus-5-5".into(),
                });
            }
            let (models, _) = chat.run().await.unwrap();
            assert_eq!(models.lead.model.model, "claude-sonnet-5-5");
            assert_eq!(models.sidekick, sidekick);
        }
    }

    #[tokio::test]
    async fn an_unreadable_personal_fallback_offers_a_replacement_in_chat() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.file(
            SAVED,
            json!({"lead":{"model":"missing:alias"},"sidekick":{"model":"none"}}),
        );
        chat.file("repo/.fusor/settings.json", json!({"model":"astra"}));
        chat.io.answer = Some(Answer::Row(0));
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(models.lead.model.model, "claude-opus-5-5");
        assert!(models.sidekick.is_none());
        assert!(chat.io.questions[0].text[0].contains("unknown provider"));
    }

    #[tokio::test]
    async fn a_malformed_personal_role_does_not_hide_the_replacement_pair() {
        for (lead, sidekick, problem) in [
            ("unknown:x", "astra", "unknown provider"),
            ("astra", "unknown:x", "no OpenAI key"),
            ("unknown:x", "unknown:y", "unknown provider"),
            ("claude-unpriced", "unknown:x", "no price row"),
        ] {
            let mut chat = Chat::new(&[Anthropic], &[]);
            let saved = json!({"lead":{"model":lead},"sidekick":{"model":sidekick}});
            chat.file(SAVED, saved.clone());
            chat.io.answer = Some(Answer::Row(0));
            let (models, _) = chat
                .run()
                .await
                .unwrap_or_else(|code| panic!("{saved} stopped with {code}"));
            assert_eq!(chat.io.questions.len(), 1);
            let q = &chat.io.questions[0];
            assert!(q.text[0].contains(problem), "{:?}", q.text);
            assert_eq!(q.rows[0].label, "Use Opus 5.5 ✦ Haiku 5.5 for this session");
            assert_eq!(models.lead.model.model, "claude-opus-5-5");
            assert_eq!(models.sidekick.unwrap().model, "claude-haiku-5-5");
            assert!(chat.io.prompts.is_empty());
        }
    }

    #[tokio::test]
    async fn scout_only_repairing_a_lead_never_substitutes_another_sidekick() {
        let mut chat = Chat::new(&[Anthropic], &[]);
        chat.scout_only = true;
        chat.file(SAVED, json!({"lead":{"model":"astra"}}));
        chat.sidekick = Some("luna");
        chat.io.answer = Some(Answer::Row(0));
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(models.lead.model.provider, Anthropic);
        assert_eq!(
            chat.io.questions[0].rows[0].label,
            "Use Opus 5.5 alone for this session"
        );
        assert!(models.sidekick.is_none());
        assert!(models.scout_failure.unwrap().contains("no OpenAI API key"));
    }

    #[tokio::test]
    async fn an_unusable_sidekick_override_still_stops_the_replacement_question() {
        for name in ["unknown:x", "luna"] {
            for source in ["--sidekick-model", "--settings", "managed"] {
                let mut chat = Chat::new(&[Anthropic], &[]);
                chat.file(SAVED, json!({"lead":{"model":"astra"}}));
                let choice = json!({"sidekick":{"model":name}});
                let mut file = None;
                match source {
                    "--sidekick-model" => chat.sidekick = Some(name),
                    "--settings" => {
                        chat.file("override.json", choice);
                        file = Some(chat.launch.paths.home.join("override.json"));
                    }
                    _ => {
                        chat.launch.paths.managed_dir =
                            Some(chat.launch.paths.home.join("managed"));
                        chat.file("managed/managed-settings.json", choice);
                    }
                }
                assert_eq!(
                    chat.run_with_settings(file.as_deref()).await.err(),
                    Some(2),
                    "{source} {name}"
                );
                assert!(chat.io.questions.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn replacing_an_unavailable_personal_role_keeps_the_other_policy_choice() {
        for (policy, personal, lead, sidekick, kept_lead) in [
            (
                json!({"lead":{"model":"sonnet"}}),
                json!({"sidekick":{"model":"luna"}}),
                "claude-sonnet-5-5",
                None::<&str>,
                true,
            ),
            (
                json!({"sidekick":{"model":"none"}}),
                json!({"lead":{"model":"astra"}}),
                "claude-opus-5-5",
                None,
                false,
            ),
        ] {
            let mut chat = Chat::new(&[Anthropic], &[]);
            chat.launch.paths.managed_dir = Some(chat.launch.paths.home.join("managed"));
            chat.file("managed/managed-settings.json", policy);
            chat.file(SAVED, personal);
            chat.io.answer = Some(Answer::Row(0));
            let (models, _) = chat.run().await.unwrap();
            assert_eq!(models.lead.model.model, lead);
            assert_eq!(models.sidekick.as_ref().map(|m| m.model.as_str()), sidekick);
            let kept = if kept_lead {
                assert!(models.scout_failure.is_some() && chat.io.questions.is_empty());
                models.lead_source
            } else {
                models.sidekick_source
            };
            assert!(matches!(kept, ModelSource::File(Scope::Managed, _)));
        }
    }

    #[tokio::test]
    async fn a_personal_unlisted_plan_model_can_be_replaced_in_chat() {
        let mut chat = on_plan(&[Anthropic, OpenAi], signed_in(), &[SIDEKICK]);
        chat.file(
            SAVED,
            json!({"lead":{"model":"astra"},"sidekick":{"model":"luna"}}),
        );
        chat.file(
            "repo/.fusor/settings.json",
            json!({"lead":{"model":"terra"}}),
        );
        chat.io.answer = Some(Answer::Row(0));
        let (models, _) = chat.run().await.unwrap();
        assert!(chat.io.questions[0].text[0].contains("plan does not list it"));
        assert_eq!(models.lead.model.provider, Anthropic);
        assert_eq!(models.sidekick, Some(luna()));
        assert!(matches!(
            models.sidekick_source,
            ModelSource::File(Scope::FusorUser, _)
        ));
    }

    #[tokio::test]
    async fn scout_only_rechecks_a_previous_answer_without_changing_the_lead_or_payer() {
        let mut chat = on_plan(&[Anthropic, OpenAi], signed_in(), &["other"]);
        chat.scout_only = true;
        let lead = ModelRef {
            provider: Anthropic,
            model: "claude-sonnet-5-5".into(),
        };
        chat.io.models.fill(picked(lead.clone(), Some(luna())));
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(models.lead.model, lead);
        assert!(models.sidekick.is_none());
        assert!(
            models
                .scout_failure
                .unwrap()
                .contains("absent from your plan")
        );
        assert!(chat.io.questions.is_empty() && chat.io.prompts.is_empty());
    }

    #[tokio::test]
    async fn a_model_the_plan_does_not_list_stops_launch_with_the_list() {
        for saved in [
            json!({}),
            json!({"lead":{"model":LUNA}}),
            json!({"sidekick":{"model":LUNA}}),
        ] {
            let mut chat = on_plan(&[Anthropic, OpenRouter, OpenAi], signed_in(), &["other"]);
            let unlisted_lead = saved.get("lead").is_some();
            chat.file(SAVED, saved);
            chat.draws = false;
            for flag in [None, Some(LUNA)] {
                chat.lead = flag;
                let result = chat.run().await;
                if unlisted_lead || flag.is_some() {
                    assert_eq!(result.err(), Some(2));
                } else {
                    let (models, _) = result.unwrap();
                    assert!(models.sidekick.is_none());
                    assert!(
                        models
                            .scout_failure
                            .unwrap()
                            .contains("does not list sidekick")
                    );
                }
            }
        }
        let mut chat = on_plan(&[Anthropic], signed_in(), &[SIDEKICK]);
        chat.io.models.fill(picked(luna(), None));
        chat.prices.as_mut().unwrap().models.remove(LUNA);
        chat.io.answer = Some(Answer::Esc);
        assert_eq!(chat.run().await.err(), Some(2));
        let text = &chat.io.questions[0].text[0];
        assert!(text.contains("it has no price row"), "{text}");
        let mut chat = on_plan(&[], signed_in(), &[SIDEKICK]);
        let prices = &mut chat.prices.as_mut().unwrap().models;
        prices.insert("openai:other".into(), prices[LUNA].clone());
        let folder = "repo/.fusor/settings.json";
        chat.file(SAVED, json!({"model":LUNA}));
        chat.file(folder, json!({"model":"openai:other"}));
        let models = chat.run().await.unwrap().0;
        assert_eq!(models.lead.model, luna());
        assert_eq!(models.lead_source.folder(), None);
        chat.file(SAVED, json!({"model":"openai:other"}));
        chat.file(folder, json!({"model":LUNA}));
        assert_eq!(chat.run().await.unwrap().0.lead.model, luna());
    }

    #[tokio::test]
    async fn without_a_screen_openai_alone_stops_with_its_reason() {
        let mut chat = Chat::new(&[OpenAi], &[]);
        chat.draws = false;
        assert_eq!(chat.run().await.err(), Some(2));
        assert!(chat.io.lines[0].starts_with("fusor: an OpenAI key alone cannot run the lead:"));
    }

    /// An Anthropic key, a sidekick that cannot run, and the row at `index` chosen.
    async fn answered(index: usize) -> Chat {
        let mut chat = Chat::new(&[Anthropic], &["openai-test-key"]);
        chat.sidekick = Some(LUNA);
        chat.io.answer = Some(Answer::Row(index));
        chat.run().await.unwrap();
        chat.sidekick = None;
        assert_eq!(chat.io.questions.len(), 1);
        chat
    }

    #[tokio::test]
    async fn an_earlier_answer_is_checked_again_when_a_resume_brings_another_lead() {
        // Row 0 is the pair, row 1 the lead alone.
        for (row, sidekick, note) in [
            (0, Some("claude-haiku-5-5"), None),
            (1, None, Some("lead alone for this session")),
        ] {
            let mut chat = answered(row).await;
            // /resume of an earlier OpenAI session: its lead has no key.
            chat.recorded = Some(luna());
            chat.lead = Some(LUNA);
            chat.io.answer = Some(Answer::Row(0));
            let (models, said) = chat.run().await.unwrap();
            let q = &chat.io.questions[1];
            assert_eq!(
                q.text,
                [
                    "This session's lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."
                ]
            );
            let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(labels, ["Enter an OpenAI key", "Quit"]);
            assert_eq!(chat.io.prompts, ["OpenAI API key (Enter to skip): "]);
            // The key given, the history's lead runs with what was chosen before.
            assert_eq!(models.lead.model, luna());
            assert_eq!(models.sidekick.map(|m| m.model).as_deref(), sidekick);
            assert_eq!(said.map(|(reason, _)| reason), note);

            // /clear after it: the first answer still stands, and nothing is asked.
            chat.recorded = None;
            chat.lead = None;
            let (models, _) = chat.run().await.unwrap();
            assert_eq!(models.lead.model.model, "claude-opus-5-5");
            assert_eq!(models.sidekick.map(|m| m.model).as_deref(), sidekick);
            assert_eq!(chat.io.questions.len(), 2);
        }
    }

    #[tokio::test]
    async fn an_earlier_answer_is_not_used_for_a_resume_at_another_destination() {
        // `--model` names a lead with no key, so the history's lead is not taken, and
        // the answer's lead is at Anthropic while the session was at OpenRouter.
        let mut chat = answered(0).await;
        chat.lead = Some(LUNA);
        chat.recorded = Some(ModelRef {
            provider: ProviderId::OpenRouter,
            model: "openai/gpt-6-luna".into(),
        });
        chat.io.answer = Some(Answer::Esc);
        assert_eq!(chat.run().await.err(), Some(2));
        let q = &chat.io.questions[1];
        assert!(q.text[0].starts_with("The model you named is GPT-6 Luna"));
        let labels: Vec<_> = q.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Enter an OpenAI key", "Quit"]);
    }

    #[tokio::test]
    async fn a_replacement_for_a_sidekick_flag_survives_resume_and_clear() {
        for (row, sidekick) in [(0, Some("claude-haiku-5-5")), (1, None)] {
            let mut chat = Chat::new(&[Anthropic], &[]);
            chat.sidekick = Some(LUNA);
            chat.io.answer = Some(Answer::Row(row));
            let (first, _) = chat.run().await.unwrap();
            assert_eq!(first.sidekick.as_ref().map(|m| m.model.as_str()), sidekick);

            // /resume restores the recorded lead. /clear uses the earlier
            // answer's lead again. Both keep the sidekick or solo decision.
            chat.recorded = Some(ModelRef {
                provider: Anthropic,
                model: "claude-fable-5-2".into(),
            });
            chat.lead = Some("anthropic:claude-fable-5-2");
            let (resumed, _) = chat.run().await.unwrap();
            assert_eq!(Some(resumed.lead.model), chat.recorded);
            assert_eq!(resumed.sidekick, first.sidekick);

            chat.recorded = None;
            chat.lead = None;
            let (cleared, _) = chat.run().await.unwrap();
            assert_eq!(cleared.lead.model, first.lead.model);
            assert_eq!(cleared.sidekick, first.sidekick);
            assert_eq!(chat.io.questions.len(), 1);
            assert!(chat.io.prompts.is_empty());
        }
    }

    #[tokio::test]
    async fn a_managed_lead_replaces_the_last_lead_and_an_earlier_answer() {
        let mut chat = answered(1).await;
        chat.launch.paths.managed_dir = Some(chat.launch.paths.home.join("managed"));
        chat.file("managed/managed-settings.json", json!({"model":"sonnet"}));
        chat.lead = Some("anthropic:claude-opus-5-5");
        chat.recorded = Some(ModelRef {
            provider: Anthropic,
            model: "claude-opus-5-5".into(),
        });
        let (models, _) = chat.run().await.unwrap();
        assert_eq!(models.lead.model.model, "claude-sonnet-5-5");
        assert_eq!(chat.io.questions.len(), 1);
    }

    /// Policy that names no model leaves a resume without a lead of its own to start on.
    #[tokio::test]
    async fn a_resume_never_opens_the_model_screen() {
        for first_chat in [true, false] {
            let mut chat = on_plan(&[], signed_in(), &[SIDEKICK]);
            chat.first_chat = first_chat;
            chat.launch.paths.managed_dir = Some(chat.launch.paths.home.join("managed"));
            chat.file("managed/managed-settings.json", json!({"model":"default"}));
            chat.lead = Some(LUNA);
            chat.recorded = Some(luna());
            chat.io.keys = Some("x");
            chat.io.answer = Some(Answer::Esc);
            assert_eq!(chat.run().await.err(), Some(2));
            assert!(chat.io.screens.is_empty());
            let [question] = &chat.io.questions[..] else {
                panic!("{} questions", chat.io.questions.len());
            };
            assert_eq!(
                question.rows[0].label,
                "Use GPT-6 Luna alone for this session"
            );
            let text = question.text.join("\n");
            assert!(!text.contains(PLAN_LISTS_NONE), "{text}");
        }
    }

    /// The history says what that session used, whatever an earlier chat was answered.
    #[tokio::test]
    async fn a_resumed_sessions_own_sidekick_replaces_an_earlier_answer() {
        const HAIKU: &str = "anthropic:claude-haiku-5-5";
        for (row, last) in [(0, "none"), (1, HAIKU)] {
            let mut chat = answered(row).await;
            chat.lead = Some("anthropic:claude-opus-5-5");
            chat.recorded = Some(ModelRef {
                provider: Anthropic,
                model: "claude-opus-5-5".into(),
            });
            chat.recorded_sidekick = Some(last);
            let (models, _) = chat.run().await.unwrap();
            let sidekick = models.sidekick.map_or("none".into(), |m| m.to_string());
            assert_eq!(sidekick, last);
            assert_eq!(chat.io.questions.len(), 1);
            // One that cannot run is asked about, not dropped for the answer.
            chat.recorded_sidekick = Some(LUNA);
            chat.io.answer = Some(Answer::Row(0));
            chat.run().await.unwrap();
            assert_eq!(chat.io.questions.len(), 2);
            assert_eq!(
                chat.io.questions[1].text,
                [
                    "This session's sidekick is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."
                ]
            );
            // /clear starts a session without a choice of its own.
            chat.recorded = None;
            chat.recorded_sidekick = None;
            chat.lead = None;
            chat.run().await.unwrap();
            assert_eq!(chat.io.questions.len(), 2);
        }
    }

    /// Under a plan as for a lead: chat asks, and a launch that cannot ask stops.
    #[tokio::test]
    async fn a_last_sidekick_the_plan_dropped_or_no_price_names_asks_or_stops() {
        for (last, reason) in [
            (
                "openai:gpt-6.3-astra",
                "your ChatGPT plan does not list it.",
            ),
            (
                "anthropic:claude-unpriced-9",
                "it has no price row, so Fusor cannot price its turns.",
            ),
        ] {
            for draws in [true, false] {
                let mut chat = on_plan(&[Anthropic], signed_in(), &[SIDEKICK]);
                chat.draws = draws;
                chat.lead = Some("anthropic:claude-opus-5-5");
                chat.recorded = Some(ModelRef {
                    provider: Anthropic,
                    model: "claude-opus-5-5".into(),
                });
                chat.recorded_sidekick = Some(last);
                chat.io.answer = Some(Answer::Esc);
                assert_eq!(chat.run().await.err(), Some(2));
                assert_eq!(chat.io.questions.len(), usize::from(draws));
                if let Some(q) = chat.io.questions.first() {
                    assert!(
                        q.text[0].starts_with("This session's sidekick is "),
                        "{:?}",
                        q.text
                    );
                    assert!(q.text[0].ends_with(reason), "{:?}", q.text);
                }
            }
        }
    }

    #[tokio::test]
    async fn an_earlier_answer_is_reused_by_clear_and_by_a_resume_it_fits() {
        let mut chat = answered(1).await;
        for recorded in [None, Some("claude-opus-5-5"), Some("claude-fable-5-2")] {
            let recorded = recorded.map(|model| ModelRef {
                provider: Anthropic,
                model: model.into(),
            });
            let named = recorded.as_ref().map(ToString::to_string);
            chat.lead = named.map(|name| &*name.leak());
            chat.recorded = recorded.clone();
            let (models, note) = chat.run().await.unwrap();
            let lead = recorded.map_or("claude-opus-5-5".into(), |m| m.model);
            assert_eq!(models.lead.model.model, lead);
            assert!(models.sidekick.is_none());
            assert_eq!(note.unwrap().0, "lead alone for this session");
        }
        assert_eq!(chat.io.questions.len(), 1);
        assert!(chat.io.prompts.is_empty());
    }
}
