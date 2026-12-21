//! Slash commands, the popup that completes them, and Shift+Tab's switch of the permission
//! mode (Ruling T11). A command never reaches the lead: what it says goes into the
//! transcript, and why it did nothing into the notice.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_agent::{AccessSwitch, ModelSwitch, SwitchRequest};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::critic::Depth;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{Access, ModelRef, ProviderId};
use fusor_provider::models::parse_model_ref;
use fusor_provider::{Destination, Provider};
use fusor_store::{LiveLock, SessionStore};
use fusor_supervisor::{ModeSwitch, Supervisor};

use crate::app::App;
use crate::models::{PICKER_FLOOR, Picker, Warning};
use crate::status::SANDBOX;
use crate::{CriticChoice, CriticRole, OpenAiLabel, TuiText};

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
         destination, from the next turn at another",
    ),
    (
        "/permissions",
        "[mode] show the mode, or switch it: default, acceptEdits or plan (Shift+Tab cycles)",
    ),
    ("/cost", "what the session has spent so far, per model"),
    ("/stats", "this session's usage and cost per model"),
    ("/status", "model, context, spend, mode and where code goes"),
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
    let parsed = parse_model_ref(arg, &|var| ctl.model_aliases.get(var).cloned());
    // A plus joins two models in a later form, unless it is in the id of a priced model.
    let priced = |m: &ModelRef| ctl.switch.prices().lookup_ref(m).is_some();
    let pair = arg.contains('+') && !parsed.as_ref().is_ok_and(priced);
    if matches!(arg.split_whitespace().next(), Some("save" | "sidekick")) || pair {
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
        app.plan_prompt.leave_front();
        app.warning = Some(Warning::new(next));
        app.wait_out_enter();
        return;
    }
    request_change(app, next, Change::Skipped);
}

pub(crate) enum Change {
    Skipped,
    Enter(Option<rust_decimal::Decimal>),
    Compact,
}

pub(crate) fn request_change(app: &mut App, next: ModelRef, answer: Change) {
    let Some(ctl) = &mut app.ctl else {
        return no_session(app);
    };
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
                return refuse(app, e);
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
    if let Err(e) = ctl.switch.request(request) {
        return refuse(app, e);
    }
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
    app.transcript.aside_note(&note);
    app.close_overlay();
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

impl CriticRole {
    fn status(&self) -> String {
        let name = crate::model_name(&self.model);
        let destination = crate::sent_to(&Destination::of(&self.model));
        let payer = match self.access {
            Access::Metered => "API key",
            Access::Plan => "ChatGPT plan",
        };
        let depth = match self.depth {
            Depth::Context => "context",
            Depth::Diff => "diff",
        };
        format!("Critic: {name} · {destination} {payer} · {depth}")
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
    let label = ctl.openai_label();
    let critic = match &ctl.critic {
        CriticChoice::Off(source) => {
            lines.push(format!("Critic    None      {source}"));
            None
        }
        CriticChoice::Active(role) => {
            let mut role = role.clone();
            // Confirming a plan-to-key switch changes every direct OpenAI role.
            if role.model.provider == ProviderId::OpenAi {
                role.access = match label {
                    OpenAiLabel::Plan => Access::Plan,
                    OpenAiLabel::Key | OpenAiLabel::Plain => Access::Metered,
                };
            }
            lines.push(role.status());
            Some(role)
        }
    };
    lines.push(SANDBOX.into());
    let destinations = |lead: &ModelRef| {
        (ctl.text.destinations)(lead, ctl.sidekick.as_ref(), label, critic.as_ref())
    };
    lines.push(format!("code goes to: {}", destinations(&ctl.model)));
    if let Some(next) = waiting.filter(|m| Destination::of(m) != Destination::of(&ctl.model)) {
        lines.push(format!("code will go to: {}", destinations(&next)));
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
