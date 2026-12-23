//! Slash commands, the popup that completes them, and Shift+Tab's switch of the permission
//! mode (Ruling T11). A command never reaches the lead: what it says goes into the
//! transcript, and why it did nothing into the notice.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_agent::critic::{CriticRefused, CriticSwitch};
use fusor_agent::extensions::{Extensions, Typable, View, typed_command};
use fusor_agent::{AccessSwitch, EffortSwitch, ModelSwitch, SwitchRequest};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::critic::Depth;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{Access, Effort, LogEvent, ModelRef, ProviderId};
use fusor_provider::models::{parse_model_ref, same_model};
use fusor_provider::{Destination, Provider};
use fusor_store::{LiveLock, SessionStore};
use fusor_supervisor::{ModeSwitch, Supervisor};

use crate::app::App;
use crate::effort::{self, use_effort};
use crate::models::{
    Board, CriticChange, Focus, Menu, PICKER_FLOOR, Role, RoleChanges, Warning, shorten,
};
use crate::resume::LastSidekick;
use crate::sidekick::{Made, SidekickTo, keep_sidekick, use_no_sidekick, use_sidekick};
use crate::status::SANDBOX;
use crate::{
    CriticChoice, CriticPick, CriticRole, FixedRoles, InUse, ModelRoles, OpenAiLabel, TuiText,
};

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
    /// What the lead's next request asks for.
    pub effort: EffortSwitch,
    /// The effort the person set in this chat. A sidekick chosen later keeps it, and
    /// `/model save` saves it.
    pub chosen_effort: Option<Effort>,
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
    /// The sidekick of a test chat that has no supervisor to ask.
    #[cfg(test)]
    pub stand_in: Option<ModelRef>,
    pub critic: CriticChoice,
    /// What was asked for, for `/model save`: a full reference, `auto` or `none`.
    pub critic_choice: Option<String>,
    pub critic_switch: CriticSwitch,
    pub roles: Arc<dyn ModelRoles>,
    pub fixed: FixedRoles,
    pub delegation_off: Option<String>,
    /// The person chose None in this session, which has no supervisor now.
    pub none_chosen: bool,
    /// The session's last recorded choice of sidekick, which a resume starts on.
    pub(crate) last_sidekick: Option<LastSidekick>,
    /// Why None is not kept for a resume, in a chat without a supervisor for the tasks an
    /// earlier run left.
    pub(crate) recoverable: Option<String>,
    pub solo: crate::SoloOf,
    pub pair: crate::PairOf,
    pub text: TuiText,
    pub cache_intent: crate::TierChoice,
    pub compact_at: crate::CompactAt,
    /// Whether the session compacts at a threshold when the model's window is known.
    pub auto_compact: bool,
    pub trust: String,
    /// The session's skills and commands.
    pub extensions: Option<Extensions>,
    pub switch_extension: crate::SwitchExtension,
}

impl Controls {
    /// The confirmed session key overrides the launch choice, just as in `client`.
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

    /// The client a role chosen in chat uses: a key the person moved OpenAI to, else launch's.
    pub(crate) fn client(&self, p: ProviderId) -> Result<Arc<dyn Provider>, String> {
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

    pub(crate) fn priced(&self, model: &ModelRef) -> bool {
        self.switch.prices().lookup_ref(model).is_some()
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
pub const COMMANDS: [(&str, &str); 15] = [
    ("/help", "list the commands"),
    (
        "/model",
        "[name] choose the lead, sidekick and critic on one screen, or switch the lead to \
         NAME: at once inside its destination, from the next turn at another. /model A+B sets \
         the lead and sidekick, /model sidekick [name] and /model critic [name] choose one \
         role, none leaves out a sidekick or critic, and /model save keeps your models for new \
         sessions",
    ),
    (
        "/effort",
        "[low, medium or high] choose one effort for the lead and sidekick in this chat, on \
         the model screen or by name",
    ),
    (
        "/permissions",
        "[mode] show the mode, or switch it: default, acceptEdits or plan (Shift+Tab cycles)",
    ),
    ("/cost", "what the session has spent so far, per model"),
    ("/stats", "this session's usage and cost per model"),
    (
        "/status",
        "models, context, spend, mode and where code goes",
    ),
    ("/sidekick", "bring back the ChatGPT plan prompt"),
    ("/land", "list the landings, and why any is held"),
    (
        "/extensions",
        "see your skills and commands, turn them on or off, or look for new ones",
    ),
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

fn view(app: &App) -> Option<Arc<View>> {
    Some(app.ctl.as_ref()?.extensions.as_ref()?.view())
}

/// The skills and commands whose names start with what is typed: the first `most`, and the
/// count of all.
pub fn popup_extensions(app: &App, most: usize) -> (Vec<Typable>, usize) {
    let text = app.editor.text();
    let (Some(typed), Some(view)) = (text.strip_prefix('/'), view(app)) else {
        return (Vec::new(), 0);
    };
    if typed.contains(char::is_whitespace) {
        return (Vec::new(), 0);
    }
    let found = || view.typable.iter().filter(|t| t.name.starts_with(typed));
    (found().take(most).cloned().collect(), found().count())
}

/// Whether `line` names a skill or command that the person can run.
pub fn runs_extension(app: &App, line: &str) -> bool {
    let Some((name, _)) = typed_command(line) else {
        return false;
    };
    // The catalog holds none with a built-in command's name.
    view(app).is_some_and(|v| v.typable.iter().any(|t| t.name == name))
}

/// Why a line that is no command does nothing, with the nearest name.
fn unknown(app: &App, name: &str) -> String {
    let typed = name.trim_start_matches('/');
    let shared = app.ctl.as_ref().and_then(|c| c.extensions.as_ref());
    if let Some(why) = shared.and_then(|s| s.why_not(typed)) {
        return format!("{name} did not run: {why}. Nothing was sent");
    }
    let near = typed_command(name).and_then(|(typed, _)| {
        let view = view(app);
        let own = view.iter().flat_map(|v| &v.typable).map(|t| t.name.clone());
        let known = listed(app).map(|(n, _)| n[1..].to_owned()).chain(own);
        let near = known.map(|n| (distance(typed, &n), n));
        let most = if typed.len() < 5 { 1 } else { 2 };
        near.filter(|(d, _)| *d <= most).min_by_key(|(d, _)| *d)
    });
    let hint = near.map_or_else(String::new, |(_, n)| format!(" did you mean /{n}?"));
    format!("unknown command {name};{hint} /help lists the commands. Nothing was sent")
}

/// The letters to add, drop or change to get from one name to the other.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (corner + usize::from(x != *y))
                .min(above + 1)
                .min(row[j] + 1);
            corner = above;
        }
    }
    row[b.len()]
}

/// Tab on a command name being typed: the one command it names with a space after it, or as
/// far as the names it may be agree. `None` when that adds nothing.
pub fn complete(app: &App) -> Option<String> {
    let own = popup(app).into_iter().map(|(n, _)| n.to_owned());
    let more = popup_extensions(app, usize::MAX).0;
    let more = more.into_iter().map(|t| format!("/{}", t.name));
    let names: Vec<String> = own.chain(more).collect();
    let first = names.first()?;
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
        "/effort" => effort(app, arg),
        "/permissions" => permissions(app, arg),
        "/cost" => cost(app),
        "/stats" => stats(app),
        "/status" => status(app),
        "/sidekick" if has_plan_hooks(app) => crate::plan_prompt::bring_back(app),
        "/land" => land(app),
        "/extensions" => extensions(app),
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
            app.notice = Some(unknown(app, name));
        }
    }
}

fn notes(app: &mut App, lines: &[String]) {
    app.transcript.aside_note(&lines.join("\n"));
}

const HELP_ROWS: usize = 40;
const HELP_WIDTH: usize = 120;

fn help(app: &mut App) {
    let mut lines = vec!["commands:".to_owned()];
    lines.extend(listed(app).map(|(name, what)| format!("  {name:<13} {what}")));
    if let Some(view) = view(app).filter(|v| !v.typable.is_empty()) {
        lines.push("skills and commands:".to_owned());
        for t in view.typable.iter().take(HELP_ROWS) {
            let name = format!("/{}", t.name);
            let hint = t.hint.iter().map(|h| format!(" {h}")).collect::<String>();
            let row = format!("  {name:<13}{hint} {}", t.description);
            lines.push(shorten(&row, HELP_WIDTH));
        }
        if let Some(more) = view.typable.len().checked_sub(HELP_ROWS).filter(|n| *n > 0) {
            lines.push(format!("  {more} more: /extensions lists them all"));
        }
    }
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

/// No request follows, so a change would wait for nothing and its warning ask for nothing.
fn over(app: &mut App) -> bool {
    let over = app.quitting || app.ending;
    if over {
        app.notice = Some("not available: the session is ending".into());
    }
    over
}

fn effort(app: &mut App, arg: &str) {
    if app.ctl.is_none() {
        return no_session(app);
    }
    if over(app) {
        return;
    }
    if arg.is_empty() {
        return open_board(app, Focus::Effort);
    }
    match effort::named(arg) {
        Ok(effort) => change(
            app,
            Picks {
                effort: Some(effort),
                ..Picks::default()
            },
        ),
        Err(why) => refuse_effort(app, why),
    }
}

fn model(app: &mut App, arg: &str) {
    if app.ctl.is_some() && over(app) {
        return;
    }
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    if arg.is_empty() {
        return open_board(app, Role::Lead);
    }
    let (word, rest) = arg
        .split_once(char::is_whitespace)
        .map_or((arg, ""), |(word, rest)| (word, rest.trim()));
    match word {
        "critic" if rest.is_empty() => return open_board(app, Role::Critic),
        "critic" => {
            let critic = Some(rest.to_owned());
            return change(
                app,
                Picks {
                    critic,
                    ..Picks::default()
                },
            );
        }
        "sidekick" if rest.is_empty() => return open_board(app, Role::Sidekick),
        "sidekick" => {
            return match ctl.named_sidekick(rest) {
                Ok(model) => change(
                    app,
                    Picks {
                        sidekick: Some(model),
                        ..Picks::default()
                    },
                ),
                Err(why) => refuse_sidekick(app, why),
            };
        }
        "save" if rest.is_empty() => return save(app),
        "save" => {
            app.notice = Some("nothing saved: type /model save, then choose where".into());
            return;
        }
        _ => {}
    }
    let parsed = ctl.named(arg);
    // A plus joins a lead and a sidekick, unless it is in the id of a priced model.
    let priced = |m: &ModelRef| ctl.priced(m);
    if arg.contains('+') && !parsed.as_ref().is_ok_and(priced) {
        return match ctl.named_pair(arg) {
            Ok((lead, sidekick)) => change(
                app,
                Picks {
                    lead: Some(lead),
                    sidekick: Some(sidekick),
                    ..Picks::default()
                },
            ),
            Err(why) => app.notice = Some(format!("nothing changed: {why}")),
        };
    }
    let next = match parsed {
        Ok(m) => m,
        Err(e) => {
            app.notice = Some(format!("not switched: {e}"));
            return;
        }
    };
    let lead = Some(next);
    change(
        app,
        Picks {
            lead,
            ..Picks::default()
        },
    );
}

fn extensions(app: &mut App) {
    if app.ctl.as_ref().is_none_or(|c| c.extensions.is_none()) {
        return no_session(app);
    }
    if over(app) {
        return;
    }
    if app.rows < PICKER_FLOOR {
        return app.note_menu_floor(crate::extensions::ELSEWHERE);
    }
    app.plan_prompt.leave_front();
    app.extensions = Some(crate::extensions::Screen::default());
    app.wait_out_enter();
}

/// Opens the model screen on this column or the scale, or says what to type in a window too
/// short for it.
fn open_board(app: &mut App, focus: impl Into<Focus>) {
    let focus = focus.into();
    if app.rows < PICKER_FLOOR {
        return app.note_board_floor(focus);
    }
    app.plan_prompt.leave_front();
    app.picker = Some(Board::open(focus));
    app.wait_out_enter();
}

pub(crate) fn fixed_by(source: &str) -> String {
    format!("{source} sets it for this session")
}

fn refuse_sidekick(app: &mut App, why: impl std::fmt::Display) {
    show_refusal(app, format!("sidekick not changed: {why}"));
}

fn refuse_effort(app: &mut App, why: impl std::fmt::Display) {
    show_refusal(app, format!("effort not changed: {why}"));
}

fn refuse_critic(app: &mut App, why: impl std::fmt::Display) {
    let text = format!("critic not changed: {why}");
    show_refusal(app, text);
}

/// An open screen shows it itself, on its detail line, and the chat's notice stays the
/// session's. A typed command has only the notice.
fn show_refusal(app: &mut App, text: String) {
    match &mut app.picker {
        Some(board) => board.refusal = Some(text),
        None => app.notice = Some(text),
    }
}

/// What a person chose, typed or on the screen.
#[derive(Default)]
pub(crate) struct Picks {
    pub(crate) lead: Option<ModelRef>,
    /// `Some(None)` is no sidekick.
    pub(crate) sidekick: Option<Option<ModelRef>>,
    /// A name, `auto` or `none`.
    pub(crate) critic: Option<String>,
    /// For the lead and the sidekick at once.
    pub(crate) effort: Option<Effort>,
}

impl Controls {
    fn named(&self, text: &str) -> Result<ModelRef, String> {
        let parsed = parse_model_ref(text, &|var| self.model_aliases.get(var).cloned());
        parsed.map_err(|e| e.to_string())
    }

    /// A sidekick's name, or `none`.
    fn named_sidekick(&self, text: &str) -> Result<Option<ModelRef>, String> {
        let named = match text {
            "none" => Ok(None),
            _ => self.named(text).map(Some),
        };
        match self.sidekick_stays() {
            // The one in use is no change, so nothing refuses it.
            Some(why) => {
                let in_use = named.ok().filter(|m| *m == self.sidekick());
                in_use.ok_or(why)
            }
            None => named,
        }
    }

    /// The lead and sidekick of `A+B`. The id of a priced model can hold a plus too, so the
    /// names are split at the first one that leaves two of those, or else at the first. `B`
    /// may be `none`.
    fn named_pair(&self, text: &str) -> Result<(ModelRef, Option<ModelRef>), String> {
        let split = |at: usize| {
            let lead = self.named(text[..at].trim())?;
            Ok((lead, self.named_sidekick(text[at + 1..].trim())?))
        };
        let mut first = None;
        for (at, _) in text.match_indices('+') {
            let pair = split(at);
            if let Ok((lead, sidekick)) = &pair
                && self.priced(lead)
                && sidekick.as_ref().is_none_or(|m| self.priced(m))
            {
                return pair;
            }
            first.get_or_insert(pair);
        }
        first.unwrap_or_else(|| Err("type two models as LEAD+SIDEKICK".into()))
    }
}

/// The same change for typed names and for picks. A refusal leaves the screen open and
/// changes nothing. When one role has to be asked about, the question holds them all, so
/// one answer decides.
///
/// Every producer of a change request goes through here: this is where a change to
/// another destination is asked about, and the session drops one that was not.
pub(crate) fn change(app: &mut App, mut picks: Picks) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let several = [
        picks.lead.is_some(),
        picks.sidekick.is_some(),
        picks.critic.is_some(),
        picks.effort.is_some(),
    ];
    let several = several.into_iter().filter(|p| *p).count() > 1;
    // Only a choice of one role is told that it is in use already.
    let keep = picks.sidekick == Some(ctl.sidekick());
    if keep {
        let sidekick = picks.sidekick.take();
        let lead = picks.lead.take_if(|_| picks.critic.is_none());
        let chosen = ctl.waiting().unwrap_or_else(|| ctl.model.clone());
        let note = match (lead, sidekick) {
            (Some(lead), _) if lead != chosen => {
                picks.lead = Some(lead);
                None
            }
            (Some(lead), Some(Some(sidekick))) => Some(format!(
                "models: already {lead} with the sidekick {sidekick}"
            )),
            (Some(lead), Some(None)) => Some(format!("models: already {lead} with no sidekick")),
            (None, Some(sidekick)) if !several => {
                let now = sidekick.map_or("None".to_owned(), |m| m.to_string());
                Some(format!("sidekick: already {now}"))
            }
            _ => None,
        };
        if let Some(mut note) = note {
            match keep_sidekick(app) {
                Ok(None) => {}
                Ok(Some(kept)) => note.push_str(&format!(". {kept}")),
                Err(why) => return refuse_sidekick(app, why),
            }
            app.transcript.aside_note(&note);
            app.close_overlay();
            return;
        }
    }
    if picks.effort.is_some()
        && let Some(why) = ctl.effort_stays()
    {
        return refuse_effort(app, why);
    }
    // The lead in use is no change either, so managed policy has nothing to refuse.
    if several && picks.lead.as_ref() == Some(&ctl.model) && ctl.waiting().is_none() {
        picks.lead = None;
    }
    let mut asks = false;
    if let Some(next) = &picks.lead {
        let checked = lead_asks(app, ctl, next).and_then(|asks| {
            // The other roles are applied first, so nothing is left for the lead to refuse.
            if several && *next != ctl.model {
                let prices = ctl.switch.prices();
                prices.require_ref(next).map_err(|e| e.to_string())?;
                ctl.client(next.provider)?;
            }
            Ok(asks)
        });
        match checked {
            Ok(ask) => asks = ask,
            Err(why) if several => {
                let role = match ctl.fixed.lead {
                    Some(_) => "the lead stays: ",
                    None => "",
                };
                return show_refusal(app, format!("nothing changed: {role}{why}"));
            }
            Err(why) => return refuse(app, why),
        }
    }
    let sidekick = match &picks.sidekick {
        None => None,
        Some(choice) => match ctl.pick_sidekick(choice.as_ref(), picks.lead.as_ref()) {
            Ok(pick) => {
                asks |= pick.asks();
                Some(pick)
            }
            Err(why) if several => return show_refusal(app, format!("nothing changed: {why}")),
            Err(why) => return refuse_sidekick(app, why),
        },
    };
    // A lead that already waits was asked about then.
    if sidekick.is_some() && picks.lead.is_some() {
        let chosen = ctl.waiting().unwrap_or_else(|| ctl.model.clone());
        if picks.lead.as_ref() == Some(&chosen) {
            picks.lead = None;
            asks = sidekick.as_ref().is_some_and(SidekickTo::asks);
        }
    }
    let lead = picks.lead;
    let critic = match picks
        .critic
        .map(|choice| (ctl.pick_critic(&choice, lead.as_ref()), choice))
    {
        None => None,
        Some((Err(why), _)) => return refuse_critic(app, why),
        Some((Ok(pick), choice)) => {
            let role = pick.choice.active().cloned();
            asks |= role.as_ref().is_some_and(|r| ctl.critic_moves(&r.model));
            Some(CriticChange { choice, role })
        }
    };
    let changes = RoleChanges {
        lead,
        sidekick,
        keep,
        critic,
        effort: picks.effort,
    };
    if asks {
        ask(app, changes);
    } else {
        answer(app, changes, Change::Skipped);
    }
}

/// What a question can change, with what it changed to.
type Done = (Focus, String);

/// What became of the rest of a question whose `refused` role did not change. `done` holds
/// what did change.
fn others(changes: &RoleChanges, refused: Focus, done: &[Done]) -> String {
    let word = |what: Focus| match what {
        Focus::Column(role) => role.title().to_lowercase(),
        Focus::Effort => "effort".to_owned(),
    };
    let mut said: Vec<_> = done
        .iter()
        .map(|(what, name)| format!("The {} did change, to {name}.", word(*what)))
        .collect();
    let left: Vec<_> = [
        (Role::Sidekick.into(), changes.sidekick.is_some()),
        (Focus::Effort, changes.effort.is_some()),
        (Role::Critic.into(), changes.critic.is_some()),
        (Role::Lead.into(), changes.lead.is_some()),
    ]
    .into_iter()
    .filter(|(what, asked)| *asked && *what != refused && done.iter().all(|(d, _)| d != what))
    .map(|(what, _)| word(what))
    .collect();
    if !left.is_empty() {
        said.push(format!("The {} did not change.", left.join(" and the ")));
    }
    said.join(" ")
}

/// Closes the question on a refusal that accounts for each of its roles.
fn refuse_role(
    app: &mut App,
    changes: &RoleChanges,
    role: impl Into<Focus>,
    done: &[Done],
    why: impl std::fmt::Display,
) {
    let role = role.into();
    app.warning = None;
    let mut why = why.to_string();
    let others = others(changes, role, done);
    if !others.is_empty() {
        why = format!("{}. {others}", why.trim_end_matches('.'));
    }
    match role {
        Focus::Column(Role::Lead) => refuse(app, why),
        Focus::Column(Role::Sidekick) => refuse_sidekick(app, why),
        Focus::Column(Role::Critic) => refuse_critic(app, why),
        Focus::Effort => refuse_effort(app, why),
    }
}

fn ask(app: &mut App, changes: RoleChanges) {
    app.plan_prompt.leave_front();
    let in_use = app.ctl.as_ref().map(|ctl| &ctl.model);
    let stays = changes.lead.is_some() && changes.lead.as_ref() == in_use;
    app.warning = Some(Warning::new(changes, stays));
    app.wait_out_enter();
}

/// Applies the changes, asked about where they had to be: the sidekick's, the effort, the
/// critic's, then the lead's. All are checked again before the first. A refusal stops there
/// and says what did change.
pub(crate) fn answer(app: &mut App, mut changes: RoleChanges, answer: Change) {
    let asked_first = !matches!(answer, Change::Skipped);
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    // The answer was to another question when one of these has changed since.
    let mut again = false;
    if let Some(asked) = &mut changes.sidekick {
        let now = match ctl.pick_sidekick(asked.model(), asked.lead()) {
            Ok(now) => now,
            Err(why) => return refuse_role(app, &changes, Role::Sidekick, &[], why),
        };
        again = if asked_first {
            now.exceeds(asked)
        } else {
            now.asks()
        };
        *asked = now;
    }
    let mut critic = None;
    if let Some(asked) = &mut changes.critic {
        // A key, a plan or the lead can have changed since the question was asked.
        let pick = match ctl.pick_critic(&asked.choice, changes.lead.as_ref()) {
            Ok(pick) => pick,
            Err(why) => return refuse_role(app, &changes, Role::Critic, &[], why),
        };
        let role = pick.choice.active();
        if role.is_none() && asked.role.is_some() {
            // `auto` found one when it was asked about, and none now.
            let why = "no model can be the critic now";
            return refuse_role(app, &changes, Role::Critic, &[], why);
        }
        let facts = |role: &CriticRole| (role.model.clone(), role.access, role.depth);
        again |= role.map(facts) != asked.role.as_ref().map(facts);
        asked.role = role.cloned();
        critic = Some(pick);
    }
    if again {
        return ask(app, changes);
    }

    // Kept through None, so a change from it to another effort is told apart too.
    let last = ctl.sup.as_ref().map(|sup| sup.sidekick_effort());
    let sidekick_was = ctl.sidekick_effort().or(last);
    let mut done: Vec<Done> = Vec::new();
    if changes.keep {
        match keep_sidekick(app) {
            Ok(None) => {}
            Ok(Some(kept)) => app
                .transcript
                .aside_note(&format!("sidekick: no change. {kept}")),
            Err(why) => return refuse_role(app, &changes, Role::Sidekick, &[], why),
        }
    }
    if let Some(to) = &changes.sidekick {
        let made = match to {
            SidekickTo::Model(pick) => use_sidekick(app, pick, changes.effort, asked_first),
            SidekickTo::None { .. } => use_no_sidekick(app),
        };
        match made {
            Ok(Made::Changed) => {
                let name = to.model().map_or("None".into(), crate::model_name);
                done.push((Role::Sidekick.into(), name));
            }
            Ok(Made::Stopped) => {
                let left = others(&changes, Role::Sidekick.into(), &[]);
                if !left.is_empty() {
                    app.transcript.aside_note(&left);
                }
                return;
            }
            Err(why) => return refuse_role(app, &changes, Role::Sidekick, &[], why),
        }
    }
    if let Some(effort) = changes.effort {
        if let Err(why) = use_effort(app, effort, sidekick_was) {
            return refuse_role(app, &changes, Focus::Effort, &done, why);
        }
        done.push((Focus::Effort, effort.as_str().to_owned()));
    }
    if let Some(pick) = critic {
        let name = pick.choice.active().map(|role| role.model.clone());
        let name = name.map_or("None".into(), |model| crate::model_name(&model));
        if let Err(why) = use_critic(app, pick) {
            return refuse_role(app, &changes, Role::Critic, &done, why);
        }
        done.push((Role::Critic.into(), name));
    }
    if let Some(next) = changes.lead.clone()
        && let Err(why) = try_change(app, next, answer)
    {
        refuse_role(app, &changes, Role::Lead, &done, why);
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

/// What saves models without the list, for a window too short to show it.
pub(crate) const SAVE_ELSEWHERE: &str = "fusor setup or fusor init";

/// For a chat without a sidekick where the person did not choose that. The setting can be None
/// already.
const SIDEKICK_NOT_SAVED: &str =
    "The sidekick setting stays as it is. To save None, first type /model sidekick none.";

/// Shows every change before asking where to write it.
fn save(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    if app.rows < PICKER_FLOOR {
        return app.note_menu_floor(SAVE_ELSEWHERE);
    }
    let offers = ctl.roles.save(&InUse {
        lead: ctl.model.clone(),
        sidekick: ctl.sidekick_choice(),
        critic: ctl.critic_choice.clone(),
        effort: ctl.chosen_effort,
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
    // Under managed policy None cannot be chosen here, and saving it would change nothing.
    if ctl.sidekick_choice().is_none() && ctl.fixed.sidekick.is_none() {
        lines.push(SIDEKICK_NOT_SAVED.into());
    }
    if !lines.is_empty() {
        app.transcript.aside_note(&lines.join("\n"));
    }
    app.plan_prompt.leave_front();
    app.menu = Some(Menu::save(offers));
    app.wait_out_enter();
}

fn refuse(app: &mut App, why: impl std::fmt::Display) {
    show_refusal(app, format!("not switched: {why}"));
}

/// Whether a change of the lead is asked about first, or why it is refused.
fn lead_asks(app: &App, ctl: &Controls, next: &ModelRef) -> Result<bool, String> {
    if let Some(source) = &ctl.fixed.lead {
        return Err(fixed_by(source));
    }
    if *next == ctl.model {
        return Ok(false);
    }
    if next.provider == ProviderId::Local {
        let provider = next.provider;
        return Err(fusor_provider::MissingProvider { provider }.to_string());
    }
    if next.provider == ProviderId::OpenAi
        && !app.plan_prompt.key_chosen()
        && let Some(check) = &ctl.providers.check_model
    {
        check(next)?;
    }
    // The session refuses a model without a price.
    if !ctl.priced(next) {
        return Ok(false);
    }
    let crosses = Destination::of(next) != Destination::of(&ctl.model);
    if crosses || (app.has_answered && ctl.switch.size() >= 20_000) {
        // Refuse before asking. Launch retains the client for the answer.
        ctl.client(next.provider)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) enum Change {
    Skipped,
    Enter(Option<rust_decimal::Decimal>),
    Compact,
}

fn try_change(app: &mut App, next: ModelRef, answer: Change) -> Result<(), String> {
    let ctl = app.ctl.as_mut().ok_or("the session has not started")?;
    // Only an unpriced request, which the handle refuses, goes without a client.
    let provider = if !ctl.priced(&next) {
        None
    } else {
        match ctl.client(next.provider) {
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
        profile: Some(ctl.profile_with(&next)),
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
    let mut lines = vec![
        format!("spend so far: {}", app.status.spend()),
        format!("profile: {}", ctl.profile()),
    ];
    lines.extend(ctl.sup.as_deref().map(sidekick_line));
    lines.extend([
        (ctl.text.cost)(&ctl.store, ctl.lock.id(), ctl.switch.prices()),
        "an answer you interrupt is not counted: the provider reports a request's cost only \
         when its answer finishes"
            .into(),
    ]);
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
            self.sidekick().as_ref(),
            self.openai_label(),
            critic.as_ref(),
        )
    }
}

/// The sidekick the next attempt runs on, for `/status` and `/cost`.
fn sidekick_line(sup: &Supervisor) -> String {
    let Some(model) = sup.sidekick() else {
        return "sidekick: None".to_owned();
    };
    format!(
        "sidekick: {model} · effort {}",
        sup.sidekick_effort().as_str()
    )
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
        format!(
            "model: {} · effort {}",
            ctl.model,
            ctl.effort.get().as_str()
        ),
    ];
    let waiting = ctl.waiting();
    if let Some(next) = &waiting {
        lines.push(format!("next: {next}, from the {}", ctl.change_time(next)));
    }
    if let Some(sup) = &ctl.sup {
        lines.push(sidekick_line(sup));
    }
    lines.extend([
        format!("profile: {}", ctl.profile()),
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
        _ if ctl.dropped_sidekick() => {
            "delegation: off (you chose no sidekick; /model sidekick NAME turns it on)".into()
        }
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
    let left = ctl.left_behind();
    if !left.is_empty() {
        let left = left.join(", ");
        lines.push(format!("tasks in progress still send code to: {left}"));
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
