//! Slash commands, the popup that completes them, and Shift+Tab's switch of the permission
//! mode (Ruling T11). A command never reaches the lead: what it says goes into the
//! transcript, and why it did nothing into the notice.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_agent::critic::{CriticRefused, CriticSwitch};
use fusor_agent::{AccessSwitch, ModelSwitch, SwitchRequest};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::critic::Depth;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{Access, LogEvent, ModelRef, ProviderId};
use fusor_provider::models::{parse_model_ref, same_model};
use fusor_provider::{Destination, Provider};
use fusor_store::{LiveLock, SessionStore};
use fusor_supervisor::{ModeSwitch, Supervisor};

use crate::app::App;
use crate::models::{CriticChange, Menu, PICKER_FLOOR, Picker, RoleChanges, Warning};
use crate::status::SANDBOX;
use crate::{CriticChoice, CriticPick, CriticRole, InUse, ModelRoles, OpenAiLabel, TuiText};

pub type ToolCwd = Arc<dyn Fn() -> PathBuf + Send + Sync>;

/// What the commands act on, set once the session exists.
pub struct Controls {
    /// The lead's model in use.
    pub model: ModelRef,
    pub model_aliases: BTreeMap<String, String>,
    /// Launch caches one client per provider. Keep its access across switches and undos.
    pub plan_provider: Option<ProviderId>,
    pub plan_hooks: Option<crate::PlanHooks>,
    pub switch: ModelSwitch,
    pub access: AccessSwitch,
    pub openai_key: Option<Arc<dyn Provider>>,
    pub providers: crate::LeadProviders,
    pub tool_cwd: ToolCwd,
    /// The supervisor, which switches the mode for the lead and later tasks and journals it.
    pub sup: Option<Arc<Supervisor>>,
    /// The lead's own policy and overlay, through which the mode switches without one.
    pub policy: Policy,
    pub overlay: Arc<PolicyOverlay>,
    pub store: Arc<SessionStore>,
    pub lock: Arc<LiveLock>,
    /// The sidekicks' model, when the session delegates.
    pub sidekick: Option<ModelRef>,
    pub critic: CriticChoice,
    /// What was asked for, for `/model save`: a full reference, `auto` or `none`.
    pub critic_choice: Option<String>,
    pub critic_switch: CriticSwitch,
    pub roles: Arc<dyn ModelRoles>,
    pub delegation_off: Option<String>,
    pub profile: String,
    pub text: TuiText,
    pub cache_intent: crate::TierChoice,
    pub compact_at: crate::CompactAt,
    /// Whether the session compacts at a threshold when the model's window is known.
    pub auto_compact: bool,
    pub trust: String,
}

impl Controls {
    /// The confirmed session key overrides the launch choice, just as in `lead_provider`.
    pub(crate) fn openai_label(&self) -> OpenAiLabel {
        if self.openai_key.is_some() {
            OpenAiLabel::Key
        } else {
            self.providers.openai_label
        }
    }

    /// Who pays for a model launch allows. The person's answer to the plan prompt
    /// moved every direct OpenAI role.
    pub(crate) fn access_for(&self, model: &ModelRef) -> Access {
        if model.provider == ProviderId::OpenAi && self.openai_label() == OpenAiLabel::Plan {
            Access::Plan
        } else {
            Access::Metered
        }
    }

    fn lead_provider(&self, p: ProviderId) -> Result<Arc<dyn Provider>, String> {
        if p == ProviderId::OpenAi
            && let Some(key) = &self.openai_key
        {
            return Ok(key.clone());
        }
        (self.providers.build)(p)
    }

    pub fn record(&self, e: &JournalEntry) -> Result<(), String> {
        let Some(sup) = &self.sup else {
            let saved = self.store.journal_append(&self.lock, e);
            return saved.map(|_| ()).map_err(|e| e.to_string());
        };
        match e {
            JournalEntry::PlanAccessStopped { cause, .. } => sup.record_lead_plan_stop(*cause),
            JournalEntry::PlanAccessAnswer { cause, answer } => {
                sup.record_plan_answer(*cause, *answer)
            }
            _ => Err("expected a plan stop or answer".into()),
        }
    }

    /// The change the session has yet to make, read from the session each time: a copy
    /// kept here could disagree with it for good. A request for the model in use is none.
    pub fn waiting(&self) -> Option<ModelRef> {
        self.switch.waiting().filter(|w| *w != self.model)
    }

    /// Only for listing the choices. Launch's builder decides whether a change can run.
    pub fn usable(&self, provider: ProviderId) -> bool {
        provider == self.model.provider || self.providers.keyed.contains(&provider)
    }

    pub fn change_time(&self, model: &ModelRef) -> &'static str {
        change_time(&self.model, model)
    }
}

/// When a change of the lead from `lead` to `model` takes effect, as every line that
/// names one says it: a change to another destination waits for the next turn.
pub(crate) fn change_time(lead: &ModelRef, model: &ModelRef) -> &'static str {
    if Destination::of(model) != Destination::of(lead) {
        "next turn"
    } else {
        "next request"
    }
}

/// The commands, each with what it does, as `/help` and the popup list them.
pub const COMMANDS: [(&str, &str); 13] = [
    ("/help", "list the commands"),
    (
        "/model",
        "[name] choose the lead's model from a list, or switch to NAME: at once inside its \
         destination, from the next turn at another. /model critic [name] chooses the critic, \
         and /model save keeps your models for new sessions",
    ),
    (
        "/permissions",
        "[mode] show the mode, or switch it: default, acceptEdits or plan (Shift+Tab cycles)",
    ),
    ("/cost", "what the session has spent so far, per model"),
    ("/stats", "this session's usage and cost per model"),
    (
        "/status",
        "model, critic, context, spend, mode and where code goes",
    ),
    ("/sidekick", "bring back the ChatGPT plan prompt"),
    ("/land", "list the landings, and why any is held"),
    ("/clear", "end this session and start a new one"),
    ("/resume", "end this session and pick one to continue"),
    ("/compact", "not available in this build"),
    ("/sandbox", "not available in this build"),
    ("/quit", "end the session (also /exit or Ctrl+D)"),
];

/// The modes Shift+Tab and `/permissions` switch between; the rest come only from the
/// command line (Ruling T11).
const CYCLE: [PermissionMode; 3] = [
    PermissionMode::Default,
    PermissionMode::AcceptEdits,
    PermissionMode::Plan,
];

fn has_plan_hooks(app: &App) -> bool {
    app.ctl.as_ref().is_some_and(|c| c.plan_hooks.is_some())
}

fn listed(app: &App) -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMANDS
        .into_iter()
        .filter(move |(name, _)| *name != "/sidekick" || has_plan_hooks(app))
}

/// The commands whose names start with what is typed, while it is a command name.
pub fn popup(app: &App) -> Vec<(&'static str, &'static str)> {
    let text = app.editor.text();
    if !text.starts_with('/') || text.contains(char::is_whitespace) {
        return Vec::new();
    }
    listed(app)
        .filter(|(name, _)| name.starts_with(text))
        .collect()
}

/// Tab on a command name being typed: the one command it names with a space after it, or as
/// far as the names it may be agree. `None` when that adds nothing.
pub fn complete(app: &App) -> Option<String> {
    let names: Vec<&str> = popup(app).into_iter().map(|(n, _)| n).collect();
    let first = *names.first()?;
    if names.len() == 1 {
        return Some(format!("{first} "));
    }
    let common = names.iter().fold(first.len(), |n, name| {
        first
            .chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .count()
            .min(n)
    });
    (common > app.editor.text().len()).then(|| first[..common].to_owned())
}

/// Runs the command line `line`, which starts with `/`.
pub fn run(app: &mut App, line: &str) {
    let (name, arg) = match line.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (line, ""),
    };
    // A mode switch, like Shift+Tab, dismisses only its own journal warning.
    if name != "/permissions" || arg.is_empty() {
        app.notice = None;
    }
    match name {
        "/quit" | "/exit" => crate::quit::request(app, crate::quit::After::Quit),
        "/help" => help(app),
        "/model" => model(app, arg),
        "/permissions" => permissions(app, arg),
        "/cost" => cost(app),
        "/stats" => stats(app),
        "/status" => status(app),
        "/sidekick" if has_plan_hooks(app) => crate::plan_prompt::bring_back(app),
        "/land" => land(app),
        "/clear" => clear(app),
        "/resume" => resume(app),
        "/compact" => app.transcript.aside_note(
            "/compact is not available in this build: the conversation compacts by itself \
             when its context nears the model's window",
        ),
        "/sandbox" => app.transcript.aside_note(
            "/sandbox is not available: the sandbox is not available in this build, and \
             settings that turn it on (sandbox.enabled: true) are refused at launch",
        ),
        _ => {
            app.notice = Some(format!(
                "unknown command {name}; /help lists the commands. Nothing was sent"
            ));
        }
    }
}

fn notes(app: &mut App, lines: &[String]) {
    app.transcript.aside_note(&lines.join("\n"));
}

fn help(app: &mut App) {
    let mut lines = vec!["commands:".to_owned()];
    lines.extend(listed(app).map(|(name, what)| format!("  {name:<13} {what}")));
    lines.push(
        "keys: Enter sends · Ctrl+J new line · Esc interrupts · Shift+Tab switches the mode · \
         Ctrl+O shows tool output"
            .into(),
    );
    notes(app, &lines);
}

/// The commands that need a session say so without one.
fn no_session(app: &mut App) {
    app.notice = Some("not available: the session has not started".into());
}

fn model(app: &mut App, arg: &str) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    // No request follows, so a change would wait for nothing and its warning ask for nothing.
    if app.quitting || app.ending {
        app.notice = Some("not available: the session is ending".into());
        return;
    }
    if arg.is_empty() {
        if app.rows < PICKER_FLOOR {
            app.note_picker_floor();
        } else {
            app.plan_prompt.leave_front();
            app.picker = Some(Picker::open(ctl));
            app.wait_out_enter();
        }
        return;
    }
    let (word, rest) = arg
        .split_once(char::is_whitespace)
        .map_or((arg, ""), |(word, rest)| (word, rest.trim()));
    match word {
        "critic" => return critic(app, rest),
        "save" if rest.is_empty() => return save(app),
        "save" => {
            app.notice = Some("nothing saved: type /model save, then choose where".into());
            return;
        }
        _ => {}
    }
    let parsed = parse_model_ref(arg, &|var| ctl.model_aliases.get(var).cloned());
    // A plus joins two models in a later form, unless it is in the id of a priced model.
    let priced = |m: &ModelRef| ctl.switch.prices().lookup_ref(m).is_some();
    let pair = arg.contains('+') && !parsed.as_ref().is_ok_and(priced);
    if matches!(arg.split_whitespace().next(), Some("sidekick")) || pair {
        app.notice = Some("not available in this build".into());
        return;
    }
    let next = match parsed {
        Ok(m) => m,
        Err(e) => {
            app.notice = Some(format!("not switched: {e}"));
            return;
        }
    };
    change_model(app, next);
}

fn open_menu(app: &mut App, menu: Menu) {
    app.plan_prompt.leave_front();
    app.menu = Some(menu);
    app.wait_out_enter();
}

/// Works without delegation: the critic also reviews the lead's own work.
fn critic(app: &mut App, name: &str) {
    if !name.is_empty() {
        return change_critic(app, name);
    }
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    if let Some(source) = ctl.roles.fixed() {
        return refuse_critic(app, fixed_by(&source));
    }
    if app.rows < PICKER_FLOOR {
        return app.note_menu_floor("/model critic NAME");
    }
    let menu = Menu::critic(ctl);
    open_menu(app, menu);
}

fn fixed_by(source: &str) -> String {
    format!("{source} sets it for this session")
}

fn refuse_critic(app: &mut App, why: impl std::fmt::Display) {
    let text = format!("critic not changed: {why}");
    match &mut app.menu {
        Some(menu) => menu.refusal = Some(text),
        None => app.notice = Some(text),
    }
}

/// The same change for a typed name and a pick. One that would send code somewhere new
/// is asked about first.
pub(crate) fn change_critic(app: &mut App, name: &str) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let pick = match ctl.pick_critic(name, None) {
        Ok(pick) => pick,
        Err(why) => return refuse_critic(app, why),
    };
    if let Some(role) = pick.choice.active()
        && ctl.critic_moves(&role.model)
    {
        let critic = CriticChange {
            choice: name.to_owned(),
            role: role.clone(),
        };
        return ask(
            app,
            RoleChanges {
                critic: Some(critic),
                ..Default::default()
            },
        );
    }
    if let Err(why) = use_critic(app, pick) {
        refuse_critic(app, why);
    }
}

fn ask(app: &mut App, changes: RoleChanges) {
    app.plan_prompt.leave_front();
    app.warning = Some(Warning::new(changes));
    app.wait_out_enter();
}

/// Applies the changes a question asked about, the critic's before the lead's. A refusal
/// stops there and says what did change.
pub(crate) fn answer(app: &mut App, mut changes: RoleChanges, answer: Change) {
    let mut done = String::new();
    if let Some(asked) = &mut changes.critic {
        let Some(ctl) = &app.ctl else {
            return no_session(app);
        };
        // A key, a plan or the lead can have changed since the question was asked.
        let pick = match ctl.pick_critic(&asked.choice, changes.lead.as_ref()) {
            Ok(pick) => pick,
            Err(why) => {
                app.warning = None;
                return refuse_critic(app, why);
            }
        };
        let Some(role) = pick.choice.active() else {
            // `auto` found one when it was asked about, and none now.
            app.warning = None;
            return refuse_critic(app, "no model can be the critic now");
        };
        let now = (&role.model, role.access, role.depth);
        if now != (&asked.role.model, asked.role.access, asked.role.depth) {
            // The answer was to another question.
            asked.role = role.clone();
            return ask(app, changes);
        }
        let critic = crate::model_name(&role.model);
        if let Err(why) = use_critic(app, pick) {
            app.warning = None;
            return refuse_critic(app, why);
        }
        done = format!(". The critic did change, to {critic}");
    }
    if let Some(next) = changes.lead
        && let Err(why) = try_change(app, next, answer)
    {
        refuse(app, format!("{why}{done}"));
    }
}

/// Use a critic that was checked and, where it had to be, confirmed.
pub(crate) fn use_critic(app: &mut App, pick: CriticPick) -> Result<(), String> {
    let open = app.request_open();
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    let model = pick.choice.active().map(|c| c.model.clone());
    let LogEvent::CriticChanged { choice, .. } = &pick.event else {
        return Err("the choice could not be recorded".into());
    };
    let choice = choice.clone();
    let before = ctl.critic_switch.model();
    if ctl.critic_choice.as_ref() == Some(&choice)
        && before == model
        && ctl.critic_switch.access() == pick.choice.active().map(|c| c.access)
        && ctl.critic_switch.stopped().is_none()
    {
        let now = model.as_ref().map_or("off".into(), crate::model_name);
        app.transcript.aside_note(&format!("critic: already {now}"));
        app.close_overlay();
        return Ok(());
    }
    // Read first: from here on, a new request takes up the choice.
    let later = ctl.reviews_later(open);
    if let Err(refused) = ctl.critic_switch.set(pick.client, pick.event) {
        return Err(match refused {
            CriticRefused::IsLead => format!(
                "{} is the lead, and a model cannot review its own work",
                model.as_ref().map_or_else(String::new, crate::model_name)
            ),
            CriticRefused::Store(e) => format!("the choice could not be recorded: {e}"),
        });
    }
    ctl.critic = pick.choice;
    ctl.critic_choice = Some(choice);
    let mut lines: Vec<String> = pick.note.into_iter().collect();
    lines.push(match &ctl.critic {
        CriticChoice::Off(source) => format!("Critic    None  {source}"),
        CriticChoice::Active(role) => role.row(),
    });
    lines.push(format!("sending code to {}", ctl.destinations(&ctl.model)));
    // A task's review can be on its way while the lead is idle.
    for sent in ctl.critic_switch.in_flight() {
        if Some(&sent) != model.as_ref() {
            lines.push(format!(
                "A review already sent finishes on {}.",
                crate::model_name(&sent)
            ));
        }
    }
    if model.is_some() {
        lines.extend(later.map(str::to_owned));
    }
    app.transcript.aside_note(&lines.join("\n"));
    app.close_overlay();
    Ok(())
}

/// The session found the critic's model leading, after a switch or an undo.
pub(crate) fn critic_cleared(app: &mut App, critic: &ModelRef, lead: &ModelRef) {
    let Some(ctl) = &mut app.ctl else { return };
    let mut line = format!(
        "Critic off. {} is the lead now, and a model cannot review its own work.",
        crate::model_name(lead)
    );
    // Another critic may have been chosen before this was read.
    if let Some(model) = ctl.critic_switch.model() {
        line = format!(
            "{} was turned off as the critic when it became the lead. The critic is {}.",
            crate::model_name(critic),
            crate::model_name(&model)
        );
    } else {
        ctl.critic = CriticChoice::Off("lead change".into());
        ctl.critic_choice = Some("none".into());
        line.push_str(&match ctl.roles.fixed() {
            Some(source) => format!(" {source} set it, so it stays off for this session."),
            None => " Choose another with /model critic.".into(),
        });
    }
    app.transcript.aside_note(&line);
}

/// Shows every change before asking where to write it.
fn save(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    if app.rows < PICKER_FLOOR {
        return app.note_menu_floor("fusor setup or fusor init");
    }
    let offers = ctl.roles.save(&InUse {
        lead: ctl.model.clone(),
        sidekick: ctl.sidekick.clone(),
        critic: ctl.critic_choice.clone(),
    });
    let mut lines = Vec::new();
    for offer in &offers {
        if let Ok(changes) = &offer.lines {
            lines.push(format!("{} · {}", offer.label, offer.file));
            lines.extend(changes.iter().map(|line| format!("  {line}")));
        }
    }
    if let Some(next) = ctl.waiting() {
        lines.push(format!(
            "The change to {} has not happened yet, so it is not included.",
            crate::model_name(&next)
        ));
    }
    if !lines.is_empty() {
        app.transcript.aside_note(&lines.join("\n"));
    }
    open_menu(app, Menu::save(offers));
}

/// Why a change was not asked for. An open picker shows it itself, on its detail line,
/// and the chat's notice stays the session's; a typed command has only the notice.
fn refuse(app: &mut App, why: impl std::fmt::Display) {
    let text = format!("not switched: {why}");
    match &mut app.picker {
        Some(picker) => picker.refusal = Some(text),
        None => app.notice = Some(text),
    }
}

/// Apply the same session change for a typed name and a pick. A refusal leaves the
/// picker open. Only a successful request writes a note and closes it.
///
/// Every producer of a change request goes through here: this is where a change to
/// another destination is asked about, and the session drops one that was not.
pub(crate) fn change_model(app: &mut App, next: ModelRef) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    if next == ctl.model {
        return request_change(app, next, Change::Skipped);
    }
    if next.provider == ProviderId::Local {
        let e = fusor_provider::MissingProvider {
            provider: next.provider,
        };
        return refuse(app, e);
    }
    if next.provider == ProviderId::OpenAi
        && !app.plan_prompt.key_chosen()
        && let Some(check) = &ctl.providers.check_model
        && let Err(why) = check(&next)
    {
        return refuse(app, why);
    }
    if ctl.switch.prices().lookup_ref(&next).is_none() {
        return request_change(app, next, Change::Skipped);
    }
    let crosses = Destination::of(&next) != Destination::of(&ctl.model);
    if crosses || (app.has_answered && ctl.switch.size() >= 20_000) {
        // Refuse before asking. Launch retains the client for the answer.
        if let Err(e) = ctl.lead_provider(next.provider) {
            return refuse(app, e);
        }
        return ask(
            app,
            RoleChanges {
                lead: Some(next),
                ..Default::default()
            },
        );
    }
    request_change(app, next, Change::Skipped);
}

pub(crate) enum Change {
    Skipped,
    Enter(Option<rust_decimal::Decimal>),
    Compact,
}

fn request_change(app: &mut App, next: ModelRef, answer: Change) {
    if let Err(why) = try_change(app, next, answer) {
        refuse(app, why);
    }
}

fn try_change(app: &mut App, next: ModelRef, answer: Change) -> Result<(), String> {
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    // Only an unpriced request, which the handle refuses, goes without a client.
    let provider = if ctl.switch.prices().lookup_ref(&next).is_none() {
        None
    } else {
        match ctl.lead_provider(next.provider) {
            Ok(client) => {
                if client.access() == fusor_provider::Access::Plan {
                    ctl.plan_provider = Some(next.provider);
                }
                Some(client)
            }
            Err(e) => {
                app.warning = None;
                return Err(e);
            }
        }
    };
    let replaced = ctl.waiting();
    let request = SwitchRequest {
        provider,
        compact_first: true,
        // Also where the conversation is too large now: it may fit by the time of the
        // change, and the note below has said it is compacted.
        compact_always: matches!(answer, Change::Compact),
        confirmed: !matches!(answer, Change::Skipped),
        estimate_usd: match answer {
            Change::Enter(amount) => amount,
            _ => None,
        },
        profile: Some(ctl.profile.clone()),
        ..SwitchRequest::new(
            next.clone(),
            (ctl.cache_intent)(&next),
            (ctl.compact_at)(&next),
        )
    };
    ctl.switch.request(request).map_err(|e| e.to_string())?;
    let when = ctl.change_time(&next);
    // The model on screen is requested too, never only cancelled: the session drops the
    // request when it is on that model. When a change took effect before its event was
    // shown, the session goes back to the model on screen inside the destination, and
    // drops a request that would cross back, which no warning was answered for.
    let destination = Destination::of(&next);
    let note = if destination != Destination::of(&ctl.model) {
        let sent = crate::models::sent_to(&destination);
        if matches!(answer, Change::Compact) {
            format!(
                "model: {next} from the {when}, after the conversation is compacted on {}. \
                From then it is sent to {sent}.",
                ctl.model
            )
        } else {
            format!(
                "model: {next} from the {when}. From then this conversation, and the code in it, \
                is sent to {sent}. It may have nothing cached there, so its first request may \
                re-read the whole conversation."
            )
        }
    } else if next != ctl.model && matches!(answer, Change::Compact) {
        format!(
            "model: {next} from the {when}, after the conversation is compacted on {}.",
            ctl.model
        )
    } else if next != ctl.model {
        format!(
            "model: {next} from the {when}. It may have nothing cached here, so its \
             first request may re-read the whole conversation."
        )
    } else if let Some(other) = replaced {
        format!("model: staying on {next}; the change to {other} is cancelled")
    } else {
        format!("model: already {next}")
    };
    let note = match ctl.critic_switch.model() {
        Some(critic) if next != ctl.model && same_model(&critic, &next) => {
            format!("{note} It is also your critic, so the critic turns off then.")
        }
        _ => note,
    };
    app.transcript.aside_note(&note);
    app.close_overlay();
    Ok(())
}

fn permissions(app: &mut App, arg: &str) {
    if arg.is_empty() {
        let line = format!(
            "mode: {} · /permissions default, acceptEdits or plan switches it (Shift+Tab \
             cycles them)",
            app.status.mode.name()
        );
        app.transcript.aside_note(&line);
        return;
    }
    match PermissionMode::parse(arg) {
        Some(m) if CYCLE.contains(&m) => set_mode(app, m),
        Some(m) => {
            app.notice = Some(format!(
                "not switched: {} can be set only on the command line (--permission-mode); \
                 here use default, acceptEdits or plan",
                m.name()
            ));
        }
        None => {
            app.notice = Some(format!(
                "not switched: unknown mode {arg:?}; use default, acceptEdits or plan"
            ));
        }
    }
}

/// Shift+Tab: the next of `default`, `acceptEdits` and `plan`; from a mode outside them,
/// `default`.
pub fn cycle_mode(app: &mut App) {
    let at = CYCLE.iter().position(|m| *m == app.status.mode);
    let next = at.map_or(PermissionMode::Default, |i| CYCLE[(i + 1) % CYCLE.len()]);
    set_mode(app, next);
}

impl Controls {
    /// Try to record the switch before applying it, even when the lead runs alone.
    fn switch_mode(&mut self, mode: PermissionMode) -> ModeSwitch {
        if let Some(sup) = &self.sup {
            return sup.set_mode(mode);
        }
        let entry = JournalEntry::ModeChanged {
            mode: mode.name().to_owned(),
        };
        let saved = self.store.journal_append(&self.lock, &entry).is_ok();
        ModeSwitch::apply(&mut self.policy, &self.overlay, mode, saved)
    }
}

fn set_mode(app: &mut App, mode: PermissionMode) {
    const UNSAVED: &str = "Mode applied but not saved to the journal. The next resume may \
                           restore a different mode.";
    const REFUSED: &str = "Could not save the permission mode to the journal. Mode unchanged.";

    let Some(ctl) = &mut app.ctl else {
        return no_session(app);
    };
    match ctl.switch_mode(mode) {
        ModeSwitch::Saved => {
            if matches!(app.notice.as_deref(), Some(UNSAVED | REFUSED)) {
                app.notice = None;
            }
        }
        ModeSwitch::Unsaved => app.notice = Some(UNSAVED.into()),
        ModeSwitch::Refused => {
            app.notice = Some(REFUSED.into());
            return;
        }
    }
    app.status.mode = mode;
    app.transcript.aside_note(&format!("mode: {}", mode.name()));
}

fn cost(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let lines = vec![
        format!("spend so far: {}", app.status.spend()),
        format!("profile: {}", ctl.profile),
        (ctl.text.cost)(&ctl.store, ctl.lock.id(), ctl.switch.prices()),
        "an answer you interrupt is not counted: the provider reports a request's cost only \
         when its answer finishes"
            .into(),
    ];
    notes(app, &lines);
}

fn stats(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let text = (ctl.text.stats)(&ctl.store, ctl.lock.id(), ctl.switch.prices());
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    notes(app, &lines);
}

pub(crate) fn payer(access: Access) -> &'static str {
    match access {
        Access::Metered => "API key",
        Access::Plan => "ChatGPT plan",
    }
}

impl CriticRole {
    /// As the opening chat's row has it.
    fn row(&self) -> String {
        let name = crate::model_name(&self.model);
        let destination = crate::sent_to(&Destination::of(&self.model));
        let payer = payer(self.access);
        format!("Critic    {name}  {}  {destination} {payer}", self.source)
    }

    fn status(&self) -> String {
        let name = crate::model_name(&self.model);
        let destination = crate::sent_to(&Destination::of(&self.model));
        let payer = payer(self.access);
        let depth = match self.depth {
            Depth::Context => "context",
            Depth::Diff => "diff",
        };
        format!("Critic: {name} · {destination} {payer} · {depth}")
    }
}

impl Controls {
    /// Resolve a critic by launch's rules and build its client, sending nothing. `next` is
    /// a lead chosen with it, ahead of one that waits.
    fn pick_critic(&self, name: &str, next: Option<&ModelRef>) -> Result<CriticPick, String> {
        if let Some(source) = self.roles.fixed() {
            return Err(fixed_by(&source));
        }
        let next = next.cloned().or_else(|| self.waiting());
        let key = self.openai_key.clone();
        let pick = self.roles.choose(name, &self.model, next.as_ref(), key)?;
        if let (Some(role), Some(next)) = (pick.choice.active(), next)
            && same_model(&role.model, &next)
        {
            return Err(format!(
                "{} becomes the lead from the {}, and a model cannot review its own work",
                crate::model_name(&role.model),
                self.change_time(&next)
            ));
        }
        Ok(pick)
    }

    /// Whether a critic would send code somewhere the one in use does not, or the lead
    /// when there is none. A sidekick gets only briefs and the files they name, so its
    /// destination does not count.
    pub(crate) fn critic_moves(&self, model: &ModelRef) -> bool {
        let critic = self.critic.active().map(|role| &role.model);
        Destination::of(critic.unwrap_or(&self.model)) != Destination::of(model)
    }

    /// The critic with the payer its next review would use.
    pub(crate) fn critic_role(&self) -> Option<CriticRole> {
        let mut role = self.critic.active()?.clone();
        if let Some(access) = self.critic_switch.access() {
            role.access = access;
        }
        Some(role)
    }

    /// Move a direct OpenAI critic to the key as well. The choice and its source stay,
    /// so a resume or `/model save` sees no new choice. Returns a line to show when this
    /// starts a critic that had stopped on the plan. `open` is [`App::request_open`].
    pub(crate) fn critic_to_key(
        &self,
        key: Arc<dyn Provider>,
        open: bool,
    ) -> Result<Option<String>, String> {
        let (Some(role), Some(choice)) = (self.critic.active(), &self.critic_choice) else {
            return Ok(None);
        };
        let stopped = self.critic_switch.stopped().is_some();
        let later = self.reviews_later(open);
        let event = LogEvent::CriticChanged {
            choice: choice.clone(),
            source: role.source.clone(),
            model: Some(role.model.clone()),
            depth: role.depth,
            destination: Some(crate::sent_to(&Destination::of(&role.model))),
            payer: Some(key.access()),
        };
        let moved = self.critic_switch.use_key(key, event);
        let moved = moved.map_err(|e| e.to_string())?;
        Ok((moved && stopped).then(|| {
            let name = crate::model_name(&role.model);
            let mut line = format!("The critic is on again: {name} · OpenAI API key.");
            if let Some(later) = later {
                line.push('\n');
                line.push_str(later);
            }
            line
        }))
    }

    /// What to say when a critic turned on now cannot review the request in progress.
    fn reviews_later(&self, open: bool) -> Option<&'static str> {
        (open && !self.critic_switch.covers_request()).then_some(
            "The critic reviews the lead's own work from your next request, so it sees \
             every change.",
        )
    }

    fn destinations(&self, lead: &ModelRef) -> String {
        // Nothing goes to a critic that has stopped for this run.
        let critic = self
            .critic_role()
            .filter(|_| self.critic_switch.stopped().is_none());
        (self.text.destinations)(
            lead,
            self.sidekick.as_ref(),
            self.openai_label(),
            critic.as_ref(),
        )
    }
}

fn status(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let s = &app.status;
    let window = s
        .window
        .map_or_else(String::new, |w| format!(" of {w} tokens"));
    let mut lines = vec![
        format!("session: {}", ctl.lock.id()),
        format!("model: {} · effort {}", ctl.model, s.effort),
    ];
    let waiting = ctl.waiting();
    if let Some(next) = &waiting {
        lines.push(format!("next: {next}, from the {}", ctl.change_time(next)));
    }
    lines.extend([
        format!("profile: {}", ctl.profile),
        format!("{}{window}", s.context_use()),
        format!("spend so far: {}", s.spend()),
        format!("mode: {}", s.mode.name()),
        format!("trust: {}", ctl.trust),
    ]);
    if s.mode == PermissionMode::Auto {
        lines.push("auto reviewer: not available, asks come to you".into());
    }
    lines.push(match (s.delegating, &ctl.delegation_off) {
        (true, _) => "delegation: on".into(),
        (false, Some(reason)) => format!("delegation: off ({reason})"),
        (false, None) => "delegation: off".into(),
    });
    if app.panel.scouts > 0 {
        lines.push(format!("active scouts: {}", app.panel.scouts));
    }
    lines.push(match (ctl.critic_role(), ctl.critic_switch.stopped()) {
        (None, _) => "Critic: Off".into(),
        (Some(_), Some(why)) => format!("Critic: Off ({why})"),
        (Some(role), None) => role.status(),
    });
    lines.push(SANDBOX.into());
    lines.push(format!("code goes to: {}", ctl.destinations(&ctl.model)));
    if let Some(next) = waiting.filter(|m| Destination::of(m) != Destination::of(&ctl.model)) {
        lines.push(format!("code will go to: {}", ctl.destinations(&next)));
    }
    lines.extend(crate::plan_prompt::status_lines(app));
    notes(app, &lines);
}

/// `/land`: every landing with its state and the reasons it is held; rows put off with `l`
/// come back.
fn land(app: &mut App) {
    let lines = if app.delegating {
        app.landings.list_lines()
    } else {
        // A session resumed without delegation still has the landings of its earlier run.
        app.ctl
            .as_ref()
            .and_then(|c| crate::landings::journal_lines(&c.store, c.lock.id()))
            .unwrap_or_else(|| vec!["delegation is off: this session has no landings".into()])
    };
    notes(app, &lines);
}

/// Ends this session as `/quit` would, asking first about live work, and has `fusor` start
/// a new one (Rulings T12 and T13).
fn clear(app: &mut App) {
    crate::quit::request(app, crate::quit::After::Clear);
}

/// Ends this session as `/quit` would, asking first about live work, and has `fusor` open
/// the session picker next.
fn resume(app: &mut App) {
    crate::quit::request(app, crate::quit::After::Resume);
}

/// Ending the session leaves its held landings held: says so, and where they are found
/// after it.
pub(crate) fn stays_held(app: &mut App) {
    for id in app.landings.held_ids() {
        app.transcript.aside_note(&app.landings.held_on_exit(id));
    }
    // A session resumed without delegation: the landings its journal holds, which the
    // resume note said to land from the shell once the session has ended.
    if !app.delegating
        && let Some(ctl) = &app.ctl
    {
        for line in crate::landings::stays_held_notes(&ctl.store, ctl.lock.id()) {
            app.transcript.aside_note(&line);
        }
    }
}

#[cfg(test)]
mod tests;
