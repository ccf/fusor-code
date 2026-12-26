//! The interactive terminal UI: a chat with the lead in an inline viewport (Ruling T3).
//!
//! Finished lines go into the terminal's own scrollback; the live region below them holds
//! the streaming tail of the answer, running tool calls, the editor and the status line.

mod app;
mod approvals;
pub mod ask;
mod background;
mod banner;
mod card;
mod chat_inbox;
mod commands;
mod complete;
mod cursor;
mod delegation;
mod diff;
mod editor;
mod effort;
mod extensions;
mod highlight;
mod keys;
mod landings;
mod markdown;
mod models;
mod motion;
mod palette;
mod panel;
mod plan_prompt;
mod quit;
mod render;
pub mod resume;
mod scout;
mod sidekick;
mod slash;
mod start;
mod status;
mod tool_rows;
mod transcript;
mod tty;
mod words;

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use fusor_agent::{
    Answered, ApprovalRequest, LeadConfig, LiveEvent, Session, SessionDeps, SessionError,
    TurnInterrupt, TurnOutcome,
};
use fusor_protocol::{CacheIntent, Effort, ModelRef, ProviderId};
use fusor_provider::Provider;
use fusor_provider::pricing::PriceTable;
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::reconcile::ReconcileReport;
use fusor_supervisor::{RunEnd, RunReport, Supervisor};
use futures::{Stream, StreamExt};
use ratatui::backend::{Backend, ClearType};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::{Terminal, TerminalOptions, Viewport};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::app::App;
pub use crate::ask::{shown_rule, shown_rule_noting, shown_safely};
pub use crate::banner::{Banner, true_colour};
pub use crate::chat_inbox::{ChatInbox, Steering, UserInput};
pub use crate::commands::cost::{Charge, CostRole, ModelCost, SessionCost};
use crate::editor::{History, history_path};
pub use crate::models::{
    Choice as ModelChoice, FirstAnswer, FirstCritic, FirstModels, FirstPicks, FirstRole,
    FirstScreen, Refusal, first_models, name as model_name, sent_to,
};
use crate::panel::JournalCursor;
pub use crate::quit::PendingWork;
#[cfg(test)]
use crate::render::render;
use crate::render::{LIVE_HEIGHT, draw_lines, prompt_fits, row_lines};
pub use crate::resume::Resumed;
pub use crate::scout::QueryProgress;
pub use crate::start::{Start, StartHistory};
use crate::status::Status;
pub use extensions::SwitchExtension;

/// The approval requests the session sends, each with its answer's sender.
pub type Requests = mpsc::Receiver<(ApprovalRequest, oneshot::Sender<Answered>)>;

/// The access to name in the direct OpenAI destination group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAiLabel {
    Plain,
    Plan,
    Key,
}

/// Even a disabled critic has a source, such as a local override or a flag.
#[derive(Clone, Debug)]
pub enum CriticChoice {
    Off(String),
    Active(CriticRole),
}

impl CriticChoice {
    pub fn active(&self) -> Option<&CriticRole> {
        match self {
            Self::Off(_) => None,
            Self::Active(role) => Some(role),
        }
    }
}

/// The critic selected at launch. This description carries no provider client.
#[derive(Clone, Debug)]
pub struct CriticRole {
    pub model: ModelRef,
    pub source: String,
    pub access: fusor_protocol::Access,
    pub depth: fusor_protocol::critic::Depth,
}

/// Why a model cannot be chosen.
pub struct Unusable {
    /// A word or two for the model's row.
    pub mark: &'static str,
    /// What is missing and how to add it, to follow the model's name.
    pub why: String,
}

/// A critic checked against the lead, with its client built.
pub struct CriticPick {
    pub choice: CriticChoice,
    pub client: Option<Arc<fusor_agent::critic::Client>>,
    /// The record that `/model save` and a resume read the choice from.
    pub event: fusor_protocol::LogEvent,
    /// Why `auto` picked this model, or none.
    pub note: Option<String>,
}

/// The models this chat is using, never a change that waits.
#[derive(Clone)]
pub struct InUse {
    pub lead: ModelRef,
    /// A full reference, or `none` when the person chose that in this session. `None` when the
    /// lead works alone for another reason, which leaves a saved sidekick as it is.
    pub sidekick: Option<String>,
    /// A full reference, `auto` or `none`. `None` when nothing ever chose one.
    pub critic: Option<String>,
    /// The effort the person set for both roles in this chat, `None` when they set none.
    pub effort: Option<Effort>,
}

type Save = Box<dyn Fn() -> Result<Vec<String>, String> + Send>;

/// One place `/model save` can write to.
pub struct SaveOffer {
    pub label: &'static str,
    pub file: String,
    /// What would change, or why nothing can be saved there.
    pub lines: Result<Vec<String>, String>,
    pub save: Save,
}

/// Choosing and saving models by launch's rules. `key` says that OpenAI requests moved
/// to the person's API key during this chat.
pub trait ModelRoles: Send + Sync {
    /// Host and optional port of the provider's configured base URL.
    fn gateway(&self, _provider: ProviderId) -> Option<String> {
        None
    }

    /// The managed policy that sets the critic, which a chat cannot change.
    fn fixed(&self) -> Option<String>;
    /// The critic asked for at launch, as [`InUse::critic`] has it.
    fn chosen(&self) -> Option<String>;
    /// Who pays for the model.
    fn usable(&self, model: &ModelRef, key: bool) -> Result<fusor_protocol::Access, Unusable>;
    /// What `auto` would pick now, for `next` if that lead change waits. Never either lead.
    fn auto(&self, lead: &ModelRef, next: Option<&ModelRef>, key: bool) -> Option<ModelRef>;
    /// Resolve a name, `auto` or `none`. Contacts no provider.
    fn choose(
        &self,
        name: &str,
        lead: &ModelRef,
        next: Option<&ModelRef>,
        key: Option<Arc<dyn Provider>>,
    ) -> Result<CriticPick, String>;
    fn save(&self, models: &InUse) -> Vec<SaveOffer>;
}

/// The managed policy that sets a role or its effort, by the name to show, which a chat
/// cannot change. The critic's is [`ModelRoles::fixed`].
#[derive(Clone, Debug, Default)]
pub struct FixedRoles {
    pub lead: Option<String>,
    pub sidekick: Option<String>,
    pub lead_effort: Option<String>,
    pub sidekick_effort: Option<String>,
}

/// Text `fusor-code` formats, passed in so this crate need not depend on it.
#[derive(Clone, Copy)]
pub struct TuiText {
    /// How a session ended, in a few words.
    pub describe: fn(&TurnOutcome) -> String,
    /// Why a dollar budget stopped a lead on the plan.
    pub budget_note: fn(&TurnOutcome, bool) -> Option<&'static str>,
    /// The exit code for how the session ended and what the end of the run left, as `-p`
    /// has it: anything left for a person is `NEEDS_YOU`.
    pub exit_code: fn(&TurnOutcome, Option<&RunReport>) -> u8,
    /// `/stats`: the session's usage and cost per model, as `fusor stats` prints it.
    pub stats: fn(&SessionStore, &SessionId, &PriceTable) -> String,
    /// `/cost`: the same session records as `/stats`, split by role and model.
    pub cost: fn(
        &SessionStore,
        &SessionId,
        &PriceTable,
        fusor_protocol::Timestamp,
    ) -> Result<SessionCost, String>,
    /// Where code goes for each active role, grouped by provider as in `-p`.
    pub destinations: fn(&ModelRef, Option<&ModelRef>, OpenAiLabel, Option<&CriticRole>) -> String,
    /// What reconcile did, one line per session (Ruling T16).
    pub reconcile_notes: fn(&ReconcileReport) -> Vec<String>,
}

pub type BuildProvider = Arc<dyn Fn(ProviderId) -> Result<Arc<dyn Provider>, String> + Send + Sync>;
type CheckModel = Arc<dyn Fn(&ModelRef) -> Result<(), String> + Send + Sync>;
type KeyProvider = Arc<dyn Fn() -> Result<Arc<dyn Provider>, String> + Send + Sync>;

/// The provider clients a change of the lead may use.
#[derive(Clone)]
pub struct LeadProviders {
    pub openai_label: OpenAiLabel,
    /// Checks the launch's plan model list without another request.
    pub check_model: Option<CheckModel>,
    /// Reuse launch's client or build it once on demand.
    pub build: BuildProvider,
}

/// The trust decision for /status and the lines left by the question.
#[derive(Default)]
pub struct FirstRun {
    /// Displayed role and routing details, omitted on an unchanged clear.
    pub start: Option<Start>,
    pub after_clear: bool,
    /// Launch diagnostics independent of the recurring block.
    pub role_notes: String,
    /// Role, context and history warnings kept beside the input.
    pub session_warnings: String,
    pub trust: String,
    pub notes: Vec<String>,
    /// Indices of notices about this specific session.
    pub session_notes: std::collections::BTreeSet<usize>,
    /// The resolved, redacted setting labels from the opening block.
    pub lead_source: Option<String>,
    pub sidekick_source: Option<String>,
    /// Notices from a policy rebuild after the chat opens.
    pub told: Option<mpsc::UnboundedReceiver<String>>,
    /// The effort picked on the model screen, which `/model save` keeps as one set in chat.
    pub chosen_effort: Option<Effort>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInCause {
    NotSignedIn,
    OtherAccount,
    Refused,
    ClientDropped,
    PlanUsageWithdrawn,
    Unreadable,
}

pub use plan_hooks::PlanHooks;

// Keep the deferred builder private even from the chat's other modules.
mod plan_hooks {
    use super::{Arc, KeyProvider, SignInCause};

    /// What the chat needs to ask about plan access, built by `fusor-code`.
    /// Absent when the session did not launch on the plan.
    pub struct PlanHooks {
        pub cause: Arc<dyn Fn() -> Option<SignInCause> + Send + Sync>,
        deferred_key: Option<KeyProvider>,
    }

    impl PlanHooks {
        pub fn new(
            cause: Arc<dyn Fn() -> Option<SignInCause> + Send + Sync>,
            key: Option<KeyProvider>,
        ) -> Self {
            Self {
                cause,
                deferred_key: key,
            }
        }

        pub fn has_key(&self) -> bool {
            self.deferred_key.is_some()
        }

        /// Only the confirmed answer may obtain the builder.
        pub fn plan_limit_key_hook(&self) -> Option<&KeyProvider> {
            self.deferred_key.as_ref()
        }
    }
}

/// Everything the chat needs, built by `fusor-code`'s launch.
pub struct TuiLaunch {
    pub deps: SessionDeps,
    pub cfg: LeadConfig,
    /// Launch's alias overrides keyed by environment variable, for typed `/model` names.
    pub model_aliases: BTreeMap<String, String>,
    pub providers: LeadProviders,
    pub plan_hooks: Option<PlanHooks>,
    /// The previous chat in this process ended with the API key chosen.
    pub key_before: bool,
    /// The approval requests, the lead's and the supervisor's.
    pub requests: Option<Requests>,
    /// The supervisor, when the session delegates.
    pub sup: Option<Arc<Supervisor>>,
    /// The session's cancel token, which the signal handler cancels.
    pub cancel: CancellationToken,
    /// The sidekick of a test chat that has no supervisor to ask.
    #[cfg(test)]
    pub(crate) stand_in: Option<ModelRef>,
    /// Independent of the sidekick, including in a solo chat.
    pub critic: CriticChoice,
    pub roles: Arc<dyn ModelRoles>,
    pub fixed: FixedRoles,
    /// The profile and level of a lead alone, as in the headless JSON result.
    pub solo: SoloOf,
    /// What a sidekick chosen in chat runs with, for its lead.
    pub pair: PairOf,
    pub text: TuiText,
    /// The cache intent a model gets, as launch resolves it; a `/model` switch takes the new
    /// model's.
    pub cache_intent: TierChoice,
    /// The automatic compaction threshold for a model selected with `/model`.
    pub compact_at: CompactAt,
    /// Whether automatic compaction is on. A change to a model with no known window then
    /// says that compaction is off, as launch does.
    pub auto_compact: bool,
    /// A startup note when a named cache tier is unavailable on a chosen model.
    pub cache_note: Option<String>,
    /// Why the lead works alone, for `/status`.
    pub delegation_off: Option<String>,
    /// It works alone because the person chose None in an earlier run of this session.
    pub none_chosen: bool,
    /// The session to continue, which `deps.session` holds reopened; `None` starts one.
    pub resume: Option<Resumed>,
    /// A release notice to show when the status area has room.
    pub update_notice: Option<String>,
    /// The fusor-code package version shown in the launch banner.
    pub version: &'static str,
    /// The first chat may show the logo. A changed clear can reuse its heading.
    pub banner: Option<Banner>,
    /// Also applies in chats with no logo, and on plain terminals.
    pub motion: bool,
    /// Start on a clear screen, at the top: set for the first chat of this process.
    pub fresh_screen: bool,
    pub first_run: FirstRun,
    /// Saves the person's switch of a skill or command.
    pub switch_extension: SwitchExtension,
}

/// What launch's settings give a sidekick beside a lead.
#[derive(Clone, Debug)]
pub struct PairProfile {
    /// The pair's profile and level, as in the headless JSON result.
    pub label: String,
    /// An effort the person set, else the profile's.
    pub sidekick_effort: Effort,
    pub cache_intent: CacheIntent,
}

/// The profile and level of a lead that works alone.
pub type SoloOf = Arc<dyn Fn(&ModelRef) -> String + Send + Sync>;
/// The profile of a lead, given first, and a sidekick.
pub type PairOf = Arc<dyn Fn(&ModelRef, &ModelRef) -> PairProfile + Send + Sync>;

/// Resolves a model's cache intent from the settings, as launch does.
pub type TierChoice = Arc<dyn Fn(&ModelRef) -> CacheIntent + Send + Sync>;

/// Resolves a model's compaction threshold from its window and the launch settings.
pub type CompactAt = Arc<dyn Fn(&ModelRef) -> Option<u64> + Send + Sync>;

/// How the chat ended, for `fusor`.
pub struct ChatEnd {
    /// The exit code.
    pub code: u8,
    /// What the supervisor left after pending landings settled. `fusor` reports it once
    /// the terminal is back.
    pub report: Option<RunReport>,
    /// `/clear` ended it: `fusor` starts a new session (Ruling T12).
    pub clear: bool,
    /// The person asked for `/resume`: `fusor` opens the picker next.
    pub resume: bool,
    /// The person chose the API key in this chat.
    pub key_chosen: bool,
}

/// One input queue for the process, shared by every chat and the session picker.
/// Start reading only after the first inline viewport has been placed.
#[derive(Default)]
pub struct Input {
    events: Option<mpsc::Receiver<Stamped>>,
    /// All screens share crossterm's queue, including any outstanding cursor replies.
    cursor: Arc<tty::Cursor>,
    /// Carries both typed-ahead input and a possible split reply into the first turn.
    reports: cursor::Reports,
    /// Which reader's turn it is. Each chat or picker takes the next number, and an
    /// event read during an earlier turn is dropped, not handed to the next reader.
    turn: u64,
}

/// The turn and time an input event was read, before it waited in the queue.
type Stamped = (u64, Instant, std::io::Result<Event>);
type Timed = (Instant, std::io::Result<Event>);

fn read_stamped(
    turn: u64,
    read: impl FnOnce(Duration) -> std::io::Result<Option<Event>>,
) -> Option<Stamped> {
    let event = read(Duration::ZERO).transpose()?;
    Some((turn, Instant::now(), event))
}

/// A chat or picker's turn to read. Dropping it also covers a picker
/// interrupted by a signal, before the terminal returns to cooked mode.
struct Events<'a> {
    rx: &'a mut mpsc::Receiver<Stamped>,
    turn: u64,
    hangup: tokio::time::Interval,
    cursor: &'a tty::Cursor,
    reports: &'a mut cursor::Reports,
}

impl Stream for Events<'_> {
    type Item = std::io::Result<Event>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.get_mut()
            .poll_timed(cx)
            .map(|opt| opt.map(|(_, event)| event))
    }
}

impl Events<'_> {
    fn poll_timed(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Timed>> {
        let events = self;
        // A malformed sequence can strand crossterm inside poll. A hangup
        // must still reach the chat or picker even if the reader can't send.
        // Poll through to Pending to register the next wakeup on an idle tty.
        while events.hangup.poll_tick(cx).is_ready() {
            if fusor_tools::poll_input(&std::io::stdin(), Duration::ZERO).is_err() {
                return std::task::Poll::Ready(None);
            }
        }
        loop {
            if let Some(event) = events.reports.pop() {
                return std::task::Poll::Ready(Some(event));
            }
            match events.rx.poll_recv(cx) {
                std::task::Poll::Ready(Some((turn, read, next))) => {
                    // A reply can start behind the old turn's `/clear`.
                    let old = turn != events.turn && next.is_ok();
                    events.reports.push(events.cursor, read, next);
                    if old {
                        events.reports.discard_typing();
                    }
                }
                std::task::Poll::Ready(None) => {
                    events.reports.release();
                    return std::task::Poll::Ready(events.reports.pop());
                }
                // Read already queued keys before checking the wall clock.
                std::task::Poll::Pending if events.reports.expired(cx) => events.reports.release(),
                std::task::Poll::Pending => return std::task::Poll::Pending,
            }
        }
    }
}

/// How long a chat that is letting go of input waits for the reader to leave its read. A
/// reader that is only slow needs a few milliseconds; on a starved machine a 100 ms bound
/// was not enough and a typed line was read after the chat had let go. A reader stuck in
/// a read delays quit by this much, once.
const READER_WAIT: Duration = Duration::from_millis(250);
/// How many draws may fail one after another before the loop stops trying on its own.
const DRAW_RETRIES: u8 = 5;
/// How long the size has to stay the same before the chat draws at it. A terminal moves its
/// rows when its size changes and tells the program afterwards, and tmux holds back a change
/// that follows another for up to 250 ms. A frame drawn in between goes to rows that have
/// moved, and can erase finished ones.
const STILL: Duration = Duration::from_millis(300);

impl Drop for Events<'_> {
    fn drop(&mut self) {
        self.reports.discard_typing();
        self.cursor.active.store(0, Ordering::Release);
        // Wait out a read that passed the pause check. A malformed sequence
        // can block crossterm indefinitely, so quit must be able to give up. The
        // bound also ends the wait for a reader that is only slow (descheduled, or
        // behind crossterm's own lock): it may then still read what is typed next.
        let start = Instant::now();
        while let Err(TryLockError::WouldBlock) = self.cursor.reading.try_lock() {
            if start.elapsed() >= READER_WAIT {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Input {
    fn events(&mut self) -> Events<'_> {
        if let Some(reports) = self.cursor.startup.lock().unwrap().take() {
            self.reports = reports;
        }
        self.turn += 1;
        let turn = self.turn;
        self.cursor.active.store(turn, Ordering::Release);
        let rx = self.events.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel(64);
            let cursor = self.cursor.clone();
            // Crossterm's poll itself reads bytes. Don't leave it waiting for
            // the next key across a pause. An input sequence crossterm can't
            // parse can leave the reader blocked inside a read. If the chat
            // then ends without another key (for example, on a signal), the
            // next bytes typed are consumed and lost. Never join this thread
            // on exit.
            std::thread::spawn(move || {
                const IDLE: Duration = Duration::from_millis(15);
                let stdin = std::io::stdin();
                let mut wait = Duration::ZERO;
                let mut pending = Vec::new();
                #[cfg(all(feature = "test-rig", debug_assertions))]
                let stall = std::env::var("FUSOR_RIG_STALL_READER")
                    .ok()
                    .and_then(|ms| ms.parse().ok());
                while !tx.is_closed() {
                    if cursor.active.load(Ordering::Acquire) == 0 {
                        std::thread::sleep(IDLE);
                        continue;
                    }
                    // Wait outside crossterm so a hangup closes the channel
                    // without entering its read loop on an EOF-ready tty.
                    if fusor_tools::poll_input(&stdin, wait).is_err() {
                        break;
                    }
                    let mut guard = cursor.reading.lock().unwrap();
                    // Capture the turn before reading: an event read in one turn and sent
                    // after the next has started still belongs to the old one.
                    let turn = cursor.active.load(Ordering::Acquire);
                    if turn == 0 || tx.is_closed() {
                        continue;
                    }
                    #[cfg(all(feature = "test-rig", debug_assertions))]
                    if let Some(ms) = stall {
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                    // Allow a full crossterm tty buffer (1024 bytes) of keys
                    // on this turn, but yield the lock under continuous input.
                    wait = IDLE;
                    let mut failed = false;
                    for _ in 0..1024 {
                        let Some(next) = guard
                            .pop_front()
                            .or_else(|| read_stamped(turn, background::read_event))
                        else {
                            break;
                        };
                        wait = Duration::ZERO;
                        failed = next.2.is_err();
                        // Deliver in order before another poll can stall. With the
                        // channel full, stop reading: the event is sent once the lock
                        // is released, so a later read that blocks cannot strand it.
                        match tx.try_reserve() {
                            Ok(slot) => slot.send(next),
                            Err(_) => {
                                pending.push(next);
                                break;
                            }
                        }
                        if failed {
                            break;
                        }
                    }
                    drop(guard);
                    for next in pending.drain(..) {
                        if tx.blocking_send(next).is_err() {
                            return;
                        }
                    }
                    if failed {
                        break;
                    }
                }
            });
            rx
        });
        let mut hangup = tokio::time::interval(Duration::from_millis(100));
        hangup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Events {
            rx,
            turn,
            cursor: &self.cursor,
            reports: &mut self.reports,
            hangup,
        }
    }
}

// Stand in for a slow landing or launch so the rig can type in the gap.
#[cfg(all(feature = "test-rig", debug_assertions))]
async fn rig_wait(stage: &str) {
    if std::env::var("FUSOR_RIG_WAIT").as_deref() == Ok(stage) {
        eprintln!("[rig {stage}]");
        // Don't let a slow rig type after the gap has closed.
        assert!(fusor_tools::poll_input(&std::io::stdin(), Duration::from_secs(60)).unwrap());
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
}

/// Hold a screen that is opening until the rig sends a line.
#[cfg(all(feature = "test-rig", debug_assertions))]
fn rig_hold(stage: &str) {
    if std::env::var("FUSOR_RIG_HOLD_SCREEN").as_deref() == Ok(stage) {
        eprintln!("[rig {stage}]");
        // A signal cuts a poll short.
        let end = Instant::now() + Duration::from_secs(60);
        while !fusor_tools::poll_input(&std::io::stdin(), Duration::from_secs(1)).unwrap() {
            assert!(Instant::now() < end, "no line to let the screen open");
        }
    }
}

/// Runs the chat on this process's terminal until the person quits or the session ends,
/// and returns how it ended. The terminal is restored on every way out, a panic included.
pub async fn run(
    launch: TuiLaunch,
    updates: watch::Receiver<Option<String>>,
    input: &mut Input,
    pending: &mut PendingWork,
    starts: &mut StartHistory,
) -> ChatEnd {
    let text = launch.text;
    let store = launch.deps.store.clone();
    let failed = |code| ChatEnd {
        code,
        report: None,
        clear: false,
        resume: false,
        key_chosen: false,
    };
    // From here the terminal may be gone: a hangup ends the chat, and `eprintln!` panics
    // when the error output cannot be written. Each line is written with its failure
    // ignored instead.
    let mut err = std::io::stderr();
    if let Err(e) = enter() {
        let _ = writeln!(err, "fusor: cannot set up the terminal: {e}");
        restore_terminal();
        return failed(1);
    }
    let stdout = std::io::stdout();
    let mut backend = input.backend(&stdout);
    if launch.fresh_screen {
        clear_screen(&mut backend);
    }
    let mut chat = match Chat::start(launch, backend, true, updates, starts) {
        Ok(c) => c,
        Err((code, msg)) => {
            restore_terminal();
            let _ = writeln!(err, "fusor: {msg}");
            return failed(code);
        }
    };
    // After a timeout in an earlier chat, cursor placement uses a
    // fallback and no longer measures a real round trip.
    if chat.term.backend().timed_out() {
        chat.bar = motion::Bar::default();
    }
    pending.show(chat.id, &mut chat.app);
    let mut events = input.events();
    let ended = chat
        .run_with_history(
            futures::stream::poll_fn(move |cx| events.poll_timed(cx)),
            starts,
        )
        .await;
    leave(false);
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if ended.cleared {
        rig_wait("between").await;
    }
    pending.remember(ended.id, store, ended.report.as_ref());
    ended.write_end(text, err)
}

/// The terminal's settings from before a screen turned raw mode on, while it is on. Every
/// change to the terminal's settings takes this lock.
static RAW: Mutex<Option<Termios>> = Mutex::new(None);

/// The right to change the terminal's settings, one holder at a time. A signal that ends the
/// process holds it until the process is gone, so other threads stop at their next change
/// instead of undoing the restore. The panic hook takes it too: do nothing that can panic,
/// such as `eprintln!`, while holding it.
pub struct Modes(MutexGuard<'static, Option<Termios>>);

pub fn modes() -> Modes {
    Modes(RAW.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Whether the shell has the terminal and this process is one of its background jobs. A change
/// to the terminal's settings then stops the process, or undoes the shell's own, so a way out
/// leaves them alone. Safe to call in a signal handler.
pub fn in_background() -> bool {
    rustix::termios::tcgetpgrp(std::io::stdin())
        .is_ok_and(|front| front != rustix::process::getpgrp())
}

impl Modes {
    /// [`restore_terminal`] for a signal that ends the process, which keeps the lock after
    /// this. Crossterm is not told: when it takes raw mode to be off, its cursor query turns
    /// it on for as long as the terminal takes to answer, and it knows nothing of the lock.
    pub fn restore_to_end(&mut self) {
        if let Some(found) = self.0.take() {
            let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, &found);
            close_screen(true);
        }
    }
}

/// Puts the terminal back as it was: cooked mode, the cursor shown, on a fresh line. Safe to
/// call more than once, from anywhere that does not hold [`Modes`]; it does nothing unless a
/// screen set the terminal up. For the panic hook and for a chat that could not start.
pub fn restore_terminal() {
    leave(true);
}

/// Moves what is on the screen up into the terminal's scrollback and puts the cursor at the
/// top left, so the chat starts on a clear screen and nothing the shell showed is lost.
/// Line feeds scroll the screen in every terminal; an erase would discard it in some.
fn clear_screen(backend: &mut impl Backend) {
    let Ok((_, rows)) = crossterm::terminal::size() else {
        return;
    };
    let _ = std::io::stdout().write_all("\n".repeat(rows as usize).as_bytes());
    let _ = backend.set_cursor_position(Position::ORIGIN);
}

pub(crate) fn enter() -> std::io::Result<()> {
    #[cfg(all(feature = "test-rig", debug_assertions))]
    rig_hold("before raw mode");
    let mut modes = modes();
    let found = tcgetattr(std::io::stdin())?;
    crossterm::terminal::enable_raw_mode()?;
    *modes.0 = Some(found);
    // A paste arrives as one event, so its newlines do not each send a message. Under the
    // lock as well, or this could follow a signal's restore.
    paste_mode(&mut std::io::stdout(), true)?;
    drop(modes);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev(info);
    }));
    Ok(())
}

pub(crate) fn leave(newline: bool) {
    let mut modes = modes();
    if modes.0.take().is_some() && !in_background() {
        let _ = crossterm::terminal::disable_raw_mode();
        // Free before the writes: a terminal that takes no output must not keep a second
        // signal from ending the process.
        drop(modes);
        close_screen(newline);
    }
}

fn close_screen(newline: bool) {
    let mut out = std::io::stdout();
    let _ = paste_mode(&mut out, false);
    let _ = crossterm::execute!(out, EndSynchronizedUpdate, crossterm::cursor::Show);
    if newline {
        let _ = write!(out, "\r\n");
    }
    let _ = out.flush();
}

/// Turns the terminal's bracketed paste on or off.
fn paste_mode(out: &mut impl Write, on: bool) -> std::io::Result<()> {
    use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
    if on {
        crossterm::execute!(out, EnableBracketedPaste)
    } else {
        crossterm::execute!(out, DisableBracketedPaste)
    }
}

/// How the chat ended.
struct Ended {
    id: SessionId,
    /// Resolves that finished after the chat stopped reading keys, for the restored terminal.
    landing_outcomes: Vec<String>,
    /// `None` when the person quit before sending anything.
    outcome: Option<TurnOutcome>,
    code: u8,
    /// The person quit after interrupting the lead: the session's last turn was interrupted,
    /// but the session ended as they asked.
    quit: bool,
    /// What the supervisor left after pending landings settled.
    report: Option<RunReport>,
    /// `/clear` ended the session.
    cleared: bool,
    /// The person asked for `/resume`.
    resume: bool,
    on_plan: bool,
    key_chosen: bool,
}

impl Ended {
    fn write_end(self, text: TuiText, mut err: impl Write) -> ChatEnd {
        for line in self.landing_outcomes {
            let _ = writeln!(err, "{line}");
        }
        if let Some(o) = &self.outcome
            && !matches!(o, TurnOutcome::Completed { .. })
            && !self.quit
            && !self.cleared
        {
            let _ = writeln!(err, "fusor: session {}: {}", self.id, (text.describe)(o));
            // The budget check can precede the lead installing the chosen key.
            if !self.key_chosen
                && let Some(note) = (text.budget_note)(o, self.on_plan)
            {
                let _ = writeln!(err, "fusor: {note}");
            }
        }
        ChatEnd {
            code: self.code,
            report: self.report,
            clear: self.cleared,
            resume: self.resume,
            key_chosen: self.key_chosen,
        }
    }
}

fn live_height(rows: u16, app: &App) -> u16 {
    let tasks = app.panel.height();
    // On a short screen use the spare streaming rows for the opening.
    // Keep the editor at the same height when the first key restores them.
    if app.start_rows > 0 && tasks == 0 && rows >= render::START_FOOTER + 2 {
        return rows
            .saturating_sub(app.start_rows)
            .clamp(render::START_FOOTER, LIVE_HEIGHT);
    }
    let mut height = LIVE_HEIGHT + tasks + u16::from(tasks > 0);
    // Lend a streaming answer all three extra rows together, even
    // between lines. A task changing state does not resize the area.
    if tasks > 0 && app.transcript.streaming() {
        height += 3;
    }
    // Keep the 16-row cap on 18- and 19-row screens.
    let full = LIVE_HEIGHT + panel::MAX_ROWS as u16;
    height = height.min(full + u16::from(rows >= full + 4));
    // A single row above the viewport isn't a valid terminal scroll region.
    height + u16::from(rows == height + 1)
}

fn inline_terminal<B: Backend>(backend: B, height: u16) -> Result<Terminal<B>, B::Error> {
    Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )
}

/// With no room above the viewport, ratatui's insert_before still tries to
/// scroll just the top row. Instead paint the finished rows over the live
/// frame and scroll them off the screen with line feeds at the bottom.
fn scroll_lines<B: Backend>(
    term: &mut Terminal<B>,
    lines: &[ratatui::text::Line<'_>],
) -> Result<(), B::Error> {
    let area = term.get_frame().area();
    for chunk in lines.chunks(usize::from(area.height.max(1))) {
        draw_lines(chunk, term.current_buffer_mut());
        term.flush()?;
        term.set_cursor_position((0, area.bottom().saturating_sub(1)))?;
        term.backend_mut().append_lines(chunk.len() as u16)?;
        // The screen is blank again. Start the next diff with two empty buffers.
        term.current_buffer_mut().reset();
        term.swap_buffers();
    }
    Ok(())
}

/// Writes whole rows in place, from row `y` down.
fn paint_rows<B: Backend>(
    term: &mut Terminal<B>,
    lines: &[ratatui::text::Line<'_>],
    y: u16,
) -> Result<(), B::Error> {
    let area = Rect::new(0, y, term.get_frame().area().width, lines.len() as u16);
    let blank = Buffer::empty(area);
    let mut rows = blank.clone();
    draw_lines(lines, &mut rows);
    for y in area.rows().map(|row| row.y) {
        term.set_cursor_position(Position::new(0, y))?;
        term.backend_mut().clear_region(ClearType::CurrentLine)?;
    }
    term.backend_mut().draw(blank.diff_iter(&rows))
}

/// Rows laid out for a wider window, wrapped again where they no longer fit.
fn narrowed(
    lines: Vec<ratatui::text::Line<'static>>,
    width: u16,
) -> Vec<ratatui::text::Line<'static>> {
    let fits = |line: &_| words::line_width(line) <= usize::from(width);
    if lines.iter().all(fits) {
        return lines;
    }
    lines
        .iter()
        .flat_map(|line| words::wrap_line(line, width))
        .collect()
}

/// Finished rows that the slash menu took the place of. A terminal cannot pull rows back
/// out of its history, so the menu does not push them there: it covers them, and they go
/// back when it closes.
struct Covered {
    lines: Vec<ratatui::text::Line<'static>>,
    /// How many of the last ones are painted above the area meanwhile.
    shown: u16,
}

/// A running chat: the app, its terminal and the session task.
struct Chat<B: Backend> {
    app: App,
    term: Terminal<B>,
    /// The height passed to ratatui, which it keeps across resizes.
    height: u16,
    banner: Option<banner::Opening>,
    bar: motion::Bar,
    activity: motion::Activity,
    /// The cost as last polled. A critic can add to it with no change to a task.
    cost: (String, bool),
    /// Finished rows kept unwrapped so a resize can replay the tail at the new width.
    recent: Vec<transcript::Row>,
    /// The rows last written right above the area, at most a screen of them. Empty when a
    /// change of width may have wrapped or cut them.
    above: Vec<ratatui::text::Line<'static>>,
    covered: Option<Covered>,
    last_size: ratatui::layout::Size,
    /// The size last seen, and from when it can be drawn at.
    seen: (ratatui::layout::Size, Instant),
    /// The size has changed since the last draw, if only to come back, and the narrowest it
    /// was. The terminal has moved its rows and the cursor with them.
    moved: Option<u16>,
    /// The terminal's cursor as the last draw left it, in rows below the area's top.
    cursor_row: u16,
    /// Replay after a width change or a change in the opening order.
    replay_at: Option<Instant>,
    /// Journal notices waiting for earlier live events, when the session delegates.
    journal: Option<JournalCursor>,
    /// The supervisor, which ends the run when the session ends.
    sup: Option<Arc<Supervisor>>,
    /// A switch from Park to Cancel can outlast the merge queue Park is waiting on.
    cancelling: Option<JoinHandle<()>>,
    /// The person's resolves of held landings, when the session delegates.
    landings: Option<landings::Driver>,
    live: mpsc::UnboundedReceiver<LiveEvent>,
    /// Text that may belong to a turn already in the channel.
    queued_text: Vec<LiveEvent>,
    /// Queue lengths when we read the first fragment. A later task
    /// notice may belong after a prompt outside this batch.
    text_lookahead: usize,
    text_notices: usize,
    told: Option<mpsc::UnboundedReceiver<String>>,
    /// Replaces the initial notice if the release check finishes during chat.
    updates: watch::Receiver<Option<String>>,
    /// The approval requests, shown as prompts.
    requests: Option<Requests>,
    session: JoinHandle<Option<TurnOutcome>>,
    cancel: CancellationToken,
    /// Draw inside synchronized output: on a real terminal, not on a test backend.
    sync: bool,
    id: SessionId,
    text: TuiText,
}

impl<B: Backend + Clone> Chat<B> {
    /// Creates the session and starts its task, which waits for the person's first message.
    /// An error is the exit code and what to print.
    fn start(
        launch: TuiLaunch,
        backend: B,
        sync: bool,
        updates: watch::Receiver<Option<String>>,
        starts: &mut StartHistory,
    ) -> Result<Self, (u8, String)> {
        let TuiLaunch {
            mut deps,
            cfg,
            model_aliases,
            providers,
            plan_hooks,
            key_before,
            requests,
            sup,
            cancel,
            #[cfg(test)]
            stand_in,
            critic,
            roles,
            fixed,
            solo,
            pair,
            text,
            cache_intent,
            compact_at,
            auto_compact,
            cache_note,
            delegation_off,
            none_chosen,
            resume,
            update_notice,
            version,
            banner,
            motion,
            fresh_screen: _,
            mut first_run,
            switch_extension,
        } = launch;
        let (tx, live) = mpsc::unbounded_channel();
        deps.live = Some(tx.clone());
        let delegating = sup.is_some();
        let lead_id = deps.session.as_ref().map(|s| *s.id());
        let mut journal = lead_id
            .filter(|_| delegating)
            .map(|id| JournalCursor::new(deps.store.clone(), id));
        let (inbox, user) = ChatInbox::new(deps.inbox.take(), sup.clone());
        let inbox = Arc::new(inbox.with_live(Some(tx)));
        deps.inbox = Some(inbox.clone());
        let interrupt = Arc::new(TurnInterrupt::new());
        deps.interrupt = Some(interrupt.clone());
        let history = History::load(Some(history_path(
            &deps.policy.fusor_dir,
            &deps.project_root,
        )));
        let plan_provider =
            (deps.provider.access() == fusor_provider::Access::Plan).then_some(cfg.model.provider);
        let status = Status {
            model: cfg.model.model.clone(),
            effort: None,
            window: deps
                .prices
                .lookup_ref(&cfg.model)
                .and_then(|p| p.context_window),
            context: None,
            meter: Some(deps.meter.clone()),
            mode: deps.policy.mode,
            delegating,
        };
        // What the commands act on besides the session, kept before the session takes them.
        let (policy, overlay, store) = (
            deps.policy.clone(),
            deps.overlay.clone(),
            deps.store.clone(),
        );
        let model = cfg.model.clone();
        let app = App::new(
            status,
            deps.scanner.clone(),
            user,
            deps.cwd.clone(),
            inbox.steering(),
            interrupt,
            history,
        );
        let mut app = app;
        app.motion = motion;
        if !motion {
            app.spark = banner::RESTING_SPARK;
        }
        app.plan_prompt.go = inbox.plan_go();
        app.delegating = delegating;
        app.update_notice = update_notice;
        // A resumed session's earlier conversation goes into the scrollback first.
        let resumed = resume.is_some();
        let banner = banner.map(|mode| {
            banner::Opening::new(
                mode,
                version,
                &deps.cwd,
                &deps.policy.home,
                deps.scanner.as_deref(),
            )
        });
        let cannot_draw = |e: B::Error| (1, format!("cannot draw on the terminal: {e}"));
        let size = backend.size().map_err(cannot_draw)?;
        let mut last_sidekick = None;
        let recoverable = resume.as_ref().and_then(|r| r.recoverable.clone());
        let resume_notes = if let (Some(r), Some(created)) = (resume, &deps.session) {
            let id = *created.id();
            let mut log = deps
                .store
                .read_log(&id)
                .map_err(|e| (1, format!("session {id}: {e}")))?;
            last_sidekick = resume::last_sidekick(&log);
            if let Some((records, _)) = created.preloaded_log_start() {
                // Compare the destination against the last run, not the
                // resume marker already written by the supervisor.
                log.truncate(records);
            }
            let scanner = deps
                .scanner
                .as_deref()
                .cloned()
                .unwrap_or_else(fusor_secrets::Scanner::empty);
            let colours = app.palette();
            // The replay and the first live poll share a cursor. Keep the
            // current-state reminders when their events fell outside the tail.
            let mut reminders = Vec::new();
            let notes = if let (Some(sup), Some(cursor)) = (&sup, &mut journal) {
                let rows = sup.task_rows();
                if let Some(reason) = sup.last_stop_reason() {
                    reminders.push(delegation::Notice::stopped(&reason));
                }
                reminders.extend(rows.iter().filter_map(|row| resume::task_note(sup, row)));
                app.panel.restore(rows, cursor, &log)
            } else {
                JournalCursor::new(store.clone(), id).replay()
            };
            let tail = resume::replay(&log, &deps.cwd, &scanner, &colours, notes);
            let reminders: Vec<_> = reminders
                .iter()
                .map(|n| n.draw(&colours, Some(&scanner)))
                .filter(|row| resume::needs_reminder(row, &tail))
                .collect();
            app.transcript.block(tail);
            let cwd = resume::cwd_note(&created.meta().cwd, &deps.cwd, &scanner);
            Some((r, id, reminders, cwd))
        } else {
            None
        };
        let made = if resumed {
            Session::resume(deps, cfg)
        } else {
            Session::new(deps, cfg)
        };
        let mut session = made.map_err(|e| {
            let code = match e {
                SessionError::Price(_) | SessionError::DestinationMismatch { .. } => 2,
                SessionError::Store(_) => 1,
            };
            (code, e.to_string())
        })?;
        let extensions = session.extensions();
        if resumed && let (Some(start), Some(ext)) = (&mut first_run.start, &extensions) {
            start.set_extensions(&ext.view());
        }
        let startup_warnings = first_run.begin(starts, first_run.after_clear);
        app.show_start(&first_run, banner.as_ref(), cache_note.as_deref());
        if let Some((r, id, reminders, cwd)) = resume_notes {
            for line in resume::resume_notes(&id, r.reconciled, text.reconcile_notes, delegating) {
                app.start_note(&line);
            }
            if let Some(line) = &r.unfinished {
                app.start_note(line);
            }
            if let Some(sup) = &sup {
                app.status.delegating = sup.accepting_tasks();
                app.transcript.block(reminders);
                app.landings.restore(sup, &id);
                if let Some(note) = app.landings.resume_note() {
                    app.start_note(&note);
                }
            } else {
                for line in landings::held_notes(&store, &id) {
                    app.start_note(&line);
                }
            }
            app.start_note(&format!(
                "resumed session {} · the lead has its full history",
                id.tag()
            ));
            if let Some(note) = cwd {
                app.start_note(&note);
            }
        }
        let banner = banner.filter(|_| !first_run.after_clear);
        for notice in session.reviews().interruption_notices() {
            app.start_note(&notice);
        }
        // The resumed session has rebuilt its prefix and repaired unanswered calls.
        app.status.context = session.context();
        app.status.effort = Some(session.effort_switch());
        app.has_answered = session.has_answered();
        let id = *session.id();
        if plan_hooks.is_some() && (key_before || resumed && plan_prompt::moved_before(&store, &id))
        {
            app.start_note(
                "This session was moved to your OpenAI API key before; this launch uses your ChatGPT plan again.",
            );
        }
        app.ctl = Some(commands::Controls {
            first_lead: Some(model.clone()),
            first_lead_source: first_run.lead_source,
            sidekick_source: first_run.sidekick_source,
            model,
            model_aliases,
            plan_provider,
            plan_hooks,
            switch: session.model_switch(),
            effort: session.effort_switch(),
            chosen_effort: first_run.chosen_effort,
            access: session.access_switch(),
            openai_key: None,
            providers,
            tool_cwd: session.tool_cwd(),
            sup: sup.clone(),
            policy,
            overlay,
            store,
            lock: session.lock().clone(),
            #[cfg(test)]
            stand_in,
            critic,
            critic_choice: roles.chosen(),
            critic_switch: session.critic_switch(),
            roles,
            fixed,
            delegation_off,
            none_chosen,
            last_sidekick,
            recoverable,
            solo,
            pair,
            text,
            cache_intent,
            compact_at,
            auto_compact,
            trust: first_run.trust,
            startup_warnings,
            extensions,
            switch_extension,
        });
        let c = cancel.clone();
        let session = tokio::spawn(async move {
            let mut first = inbox.first_message(&c).await?;
            while !session.accept_prompt(&first, &c).await {
                first = inbox.next_first(&c).await?;
            }
            Some(session.run(first, c).await)
        });
        app.set_rows(size.height);
        if first_run.start.is_some() {
            let lines = row_lines(app.transcript.pending(), size.width, &app);
            app.start_rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        }
        let height = live_height(size.height, &app);
        let banner = if let Some(mut opening) = banner
            && size.width >= banner::MIN_WIDTH
            && size.height >= banner::MIN_HEIGHT
        {
            // Only animate when the whole banner can be repainted above the live region.
            if !motion || size.height < height + banner::HEIGHT {
                opening.finish();
            }
            Some(opening)
        } else {
            None
        };
        let query = Instant::now();
        let term = inline_terminal(backend, height).map_err(cannot_draw)?;
        let bar = motion::Bar::new(motion, sync && motion::remote(), query.elapsed());
        Ok(Self {
            app,
            term,
            height,
            banner,
            bar,
            activity: motion::Activity::default(),
            cost: Default::default(),
            recent: Vec::new(),
            above: Vec::new(),
            covered: None,
            last_size: size,
            seen: (size, Instant::now()),
            moved: None,
            cursor_row: 0,
            replay_at: None,
            journal,
            landings: sup.clone().map(landings::Driver::new),
            sup,
            cancelling: None,
            live,
            queued_text: Vec::new(),
            text_lookahead: 0,
            text_notices: 0,
            told: first_run.told,
            updates,
            requests,
            session,
            cancel,
            sync,
            id,
            text,
        })
    }

    /// Reads the supervisor's task rows and its journal's new entries into the app.
    fn poll_tasks(&mut self) -> bool {
        self.poll_tasks_with(landings::Driver::list_for_chat)
    }

    fn poll_tasks_with(
        &mut self,
        list: impl FnOnce(&landings::Driver) -> landings::DisplayList,
    ) -> bool {
        let mut changed = false;
        let pending = self.app.transcript.pending_len();
        // The supervisor journals a hold before publishing it. Read in reverse order
        // so a prompt's first hold note is seen before an apply can suppress a repeat.
        if let Some(d) = &self.landings {
            let snapshot = list(d);
            changed = self.app.landings.changed(&snapshot.0, &snapshot.1);
            self.show_landings(snapshot);
        }
        // A plan stop closes delegation. Read first, its prompt never shows beside a status
        // that still has delegation open.
        let stops = self.sup.as_ref().map(|sup| sup.plan_stops());
        if let (Some(sup), Some(journal)) = (&self.sup, &mut self.journal) {
            let failed = journal.read_failed;
            journal.collect(&mut self.app.landings, Some(sup));
            changed |= failed && !journal.read_failed && self.app.transcript.has_evidence();
            // Check after reading. A live event may have arrived during the poll.
            let notes = if self.live.is_empty() {
                journal.through(None)
            } else {
                Vec::new()
            };
            let scouts = journal.progress.queries.active();
            let delegating = sup.accepting_tasks();
            let rows = sup.task_rows();
            changed |= self.app.panel.scouts != scouts
                || self.app.status.delegating != delegating
                || self.app.panel.changed(&rows)
                || journal.timeline.len() > 0;
            self.app.panel.scouts = scouts;
            self.app.status.delegating = delegating;
            self.app.on_tasks(rows, notes);
            let cost = self.app.status.cost();
            changed |= self.cost != cost;
            self.cost = cost;
        }
        if let Some(stops) = stops {
            self.app.on_plan_stops(stops);
        }
        changed || self.app.transcript.pending_len() != pending
    }

    fn show_landings(&mut self, (list, files): landings::DisplayList) {
        let view = &mut self.app.landings;
        if let Some(l) = view.current()
            && view.files.get(&l.id) != files.get(&l.id)
        {
            view.draw_failed();
        }
        view.files = files;
        self.app.on_landings(list);
    }

    fn final_poll(&mut self) {
        self.poll_tasks();
        if let Some(journal) = &mut self.journal {
            self.app.task_notes(journal.finish());
        }
        self.app.close_if_idle(&self.live);
    }

    /// A resolve of a held landing finished: its outcome, then the landings as they are now.
    fn on_resolved(&mut self, done: landings::Resolved) {
        self.poll_tasks();
        // The journal has accounted for the outcome. Show any earlier
        // queued replies so its line is visible on the very next draw.
        self.drain_before_prompt(Self::on_live);
        self.app.on_resolved(&done);
    }

    fn on_live(&mut self, ev: LiveEvent) {
        if matches!(ev, LiveEvent::Resumed) {
            self.poll_tasks();
        }
        if let Some(journal) = &mut self.journal {
            if let Some(ts) = ev.record_time() {
                journal.collect(&mut self.app.landings, None);
                self.app.task_notes(journal.through(Some(ts)));
            } else if matches!(ev, LiveEvent::TextDelta(_))
                || !self.queued_text.is_empty()
                    && matches!(
                        ev,
                        LiveEvent::BlockDone | LiveEvent::Context(_) | LiveEvent::SpendChanged
                    )
            {
                // A queued reply belongs at its turn's time. New arrivals
                // cannot extend the search for that turn.
                if self.queued_text.is_empty() {
                    self.text_lookahead = self.live.len();
                    self.text_notices = journal.timeline.len();
                }
                if self.queued_text.len() < self.text_lookahead {
                    self.queued_text.push(ev);
                    return;
                }
                self.app
                    .task_notes(journal.take_until(None, self.text_notices));
            }
            self.flush_text();
        }
        self.app.on_live(ev);
        // Only events actually in the queue can hold a notice, even if a
        // failed write ended the session before a sent message was echoed.
        if let Some(journal) = &mut self.journal
            && self.live.is_empty()
        {
            self.app.task_notes(journal.through(None));
        }
    }

    fn flush_text(&mut self) {
        for part in self.queued_text.drain(..) {
            self.app.on_live(part);
        }
    }

    fn on_request(&mut self, req: ApprovalRequest, tx: oneshot::Sender<Answered>) {
        self.drain_before_prompt(Self::on_live);
        self.finish_banner();
        self.app.on_request(req, tx);
    }

    fn drain_before_prompt(&mut self, mut apply: impl FnMut(&mut Self, LiveEvent)) {
        // Requests travel on a separate channel. Catch up on already queued
        // calls and results without letting new events delay the prompt.
        for _ in 0..self.live.len() {
            let Ok(ev) = self.live.try_recv() else { break };
            apply(self, ev);
        }
        // The drain can have an earlier cutoff than its first fragment.
        if !self.queued_text.is_empty()
            && let Some(journal) = &mut self.journal
        {
            self.app
                .task_notes(journal.take_until(None, self.text_notices));
            self.flush_text();
        }
    }

    #[cfg(test)]
    fn on_event(&mut self, ev: Event) {
        self.on_event_at(ev, Instant::now());
    }

    fn on_event_at(&mut self, ev: Event, read: Instant) {
        if matches!(ev, Event::Key(_) | Event::Paste(_)) {
            self.bar.finish();
            self.app.start_rows = 0;
        }
        self.app.close_if_idle(&self.live);
        self.finish_banner();
        match ev {
            Event::Key(k) => {
                // A switch or undo may already be in the channel when a person
                // chooses again. Compare destinations after those events.
                if (self.app.picker.is_some()
                    || self.app.menu.is_some()
                    || self.app.warning.is_some()
                    || self.app.slash.selecting_model()
                    || self.app.editor.text().trim_start().starts_with("/model"))
                    && matches!(
                        k.code,
                        event::KeyCode::Enter | event::KeyCode::Char('s' | 'c' | 'C')
                    )
                {
                    self.drain_before_prompt(Self::on_live);
                }
                // A merge can join the queue between the last poll and an
                // answer. Refresh the open card before testing its draw time.
                if self.app.landings.open()
                    && let Some(d) = &self.landings
                    && let Some(current) = self.app.landings.current()
                {
                    let snapshot = d.list_for_chat();
                    if snapshot.0.contains(current) {
                        self.show_landings(snapshot);
                    }
                }
                self.app.on_key_at(k, read);
                // A second Ctrl+C while the run ends after Park: the tasks are cancelled
                // instead, and the merge queue the end waits on empties (Ruling T13).
                if self.app.take_cancel_asked()
                    && self.app.ending
                    && let Some(sup) = self.sup.clone()
                {
                    self.cancelling = Some(tokio::spawn(async move { sup.cancel_tasks().await }));
                }
                if let Some(d) = &mut self.landings
                    && let Some(r) = self.app.landings.take_shown_request()
                {
                    d.start(r);
                }
            }
            Event::Paste(text) => self.app.on_paste_at(&text, read),
            Event::Resize(cols, rows) => {
                self.size_changed(ratatui::layout::Size::new(cols, rows));
                self.app.disarm();
            }
            _ => {}
        }
    }

    fn finish_banner(&mut self) {
        if let Some(banner) = &mut self.banner {
            banner.finish();
        }
    }

    /// Writes the finished rows above the live region, then draws it, after the bell when a
    /// prompt asks for it.
    fn draw(&mut self) -> std::io::Result<()> {
        // Keep a hold or handoff with the frame that first shows it, even
        // when the timer won the race with the lead's channel.
        if self.journal.as_ref().is_some_and(|j| j.timeline.len() > 0) {
            self.drain_before_prompt(Self::on_live);
        }
        self.app.close_if_idle(&self.live);
        let visible = std::mem::take(&mut self.app.plan_prompt.confirm_drawn);
        if let Some(warning) = &self.app.warning {
            warning.before_draw();
        }
        let result = self.draw_frame();
        if result.is_err() {
            self.app.slash.disarm();
            self.bar.finish();
            self.app.card_draw_failed();
        } else {
            let area = self.term.get_frame().area();
            if !render::can_draw(area) {
                self.bar.finish();
                // A blank frame clears the landing but doesn't reveal the draft.
                self.app.slash.disarm();
                self.app.approvals.hidden();
                self.app.landings.drawn();
            } else {
                self.app.frame_drawn();
            }
        }
        // Include the synchronized flush. Start the same quiet second as the
        // model warning when the question first appears or returns after resize.
        if result.is_ok()
            && self.app.plan_prompt.confirming()
            && render::confirm_fits(&self.app, self.term.get_frame().area())
        {
            self.app.plan_prompt.confirm_drawn = true;
            if !visible {
                self.app.warning_visible();
            }
        }
        if let Some(warning) = &mut self.app.warning {
            if result.is_err() {
                // What the draw wrote above the area may not have reached the screen.
                warning.reset();
            } else if !warning.answerable() {
                // This frame did not hold the question, or not with where it sends the
                // conversation: an approval prompt took its place, the area was too small
                // to draw in, or too small for the `Sent to` row. What was written above
                // stays written.
                warning.drawn = false;
            } else if !warning.drawn {
                warning.drawn = true;
                self.app.warning_visible();
            }
        }
        result
    }

    fn draw_frame(&mut self) -> std::io::Result<()> {
        if self.sync && std::mem::take(&mut self.app.bell) {
            let mut out = std::io::stdout();
            out.write_all(b"\x07")?;
            out.flush()?;
        }
        if self.sync {
            crossterm::execute!(std::io::stdout(), BeginSynchronizedUpdate)?;
        }
        let r = self.draw_inner();
        if self.sync {
            crossterm::execute!(std::io::stdout(), EndSynchronizedUpdate)?;
        }
        r
    }

    /// Draws, and says whether a redraw stays pending. A draw that failed is tried again on
    /// the next tick: an idle chat has no other event to draw on. After [`DRAW_RETRIES`]
    /// failures in a row it waits for the next event, so a terminal that never answers does
    /// not keep the loop asking. A window that is changing size is not drawn in.
    fn redraw(&mut self, failed: &mut u8) -> bool {
        let resizing = self.resizing();
        if !matches!(resizing, Ok(false)) {
            self.app.disarm();
        }
        let drawn = match resizing {
            Ok(true) => {
                self.app.hold_answers();
                return true;
            }
            Ok(false) => {
                // Only the frame scheduler can start a bar. A standalone
                // draw has no next tick to complete it.
                self.bar.prepare(&mut self.app);
                self.draw()
            }
            Err(e) => Err(e),
        };
        if drawn.is_ok() {
            *failed = 0;
            // Keys wait for the frame that shows what they answer, or for a
            // pause. Draw them as working once they do, with no other event.
            self.activity.refresh_at(self.app.repeat_ends());
            return self.app.dims_a_working_key();
        }
        self.bar.finish();
        *failed = failed.saturating_add(1);
        *failed < DRAW_RETRIES
    }

    /// Whether the window may still be changing size, see [`STILL`].
    fn resizing(&mut self) -> std::io::Result<bool> {
        let size = self
            .term
            .size()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        if size != self.seen.0 {
            self.size_changed(size);
        }
        Ok(Instant::now() < self.seen.1)
    }

    fn size_changed(&mut self, size: ratatui::layout::Size) {
        self.bar.finish();
        self.seen = (size, Instant::now() + STILL);
        let narrowest = self.moved.unwrap_or(self.last_size.width);
        self.moved = Some(narrowest.min(size.width));
    }

    fn replay_due(&self) -> bool {
        self.replay_at.is_some_and(|at| Instant::now() >= at)
    }

    fn wanted_height(&self, rows: u16) -> u16 {
        let area = Rect::new(0, 0, self.last_size.width, rows);
        if let Some(height) = render::approval_height(&self.app, area) {
            return height + u16::from(rows == height + 1);
        }
        let Some(height) = self.app.overlay_rows() else {
            // As with the ordinary chat, cap the request when making the viewport.
            let height = render::slash_height(&self.app, area).max(live_height(rows, &self.app));
            return height + u16::from(rows.saturating_sub(height) == 1);
        };
        // A short /model warning must keep the chat's space around the task list.
        let height = models::board_rows(&self.app, area.width).unwrap_or(height);
        let mut height = height.saturating_add(self.app.panel.height());
        if self.app.warning.is_some() {
            height = height.max(live_height(rows, &self.app));
        }
        let height = height.min(rows);
        height + u16::from(rows == height + 1)
    }

    fn remake(&mut self, given: u16, top: Position) -> Result<(), B::Error> {
        self.term.set_cursor_position(top)?;
        // The cursor is on the area's top row now, and stays there if the next step fails:
        // a retry must not count the editor's rows from it again.
        self.cursor_row = 0;
        // Making the new terminal asks where the cursor is, which can fail. Nothing is
        // cleared before it exists, so a failure leaves the old area as it was drawn.
        let mut term = inline_terminal(self.term.backend().clone(), given)?;
        // It starts with blank buffers, even when the old area was taller. Making it may
        // have scrolled the old area up, and its own top went up with it.
        let top = term.get_frame().area().as_position();
        // Row by row: tmux takes an erase to the end of the screen from its top-left for
        // a clear, saves the rows into its history and stops pulling history back.
        let rows = term.size()?.height;
        for y in top.y..rows {
            term.set_cursor_position(Position::new(0, y))?;
            term.backend_mut().clear_region(ClearType::CurrentLine)?;
        }
        term.set_cursor_position(top)?;
        self.term = term;
        self.height = given;
        Ok(())
    }

    /// Gives the slash menu an area `given` rows high, over the finished rows above it where
    /// it needs their room, or gives them back what a smaller menu leaves.
    fn cover(&mut self, given: u16) -> Result<(), B::Error> {
        let rows = self.last_size.height;
        let top = self.term.get_frame().area().y;
        let (n, shown) = match &self.covered {
            Some(c) => (c.lines.len(), c.shown),
            None => {
                let n = self.above.len().min(usize::from(top));
                (n, n as u16)
            }
        };
        let first = top.saturating_sub(shown);
        // Under all of the rows, or as far up as the menu needs.
        let under = usize::from(first) + n;
        let start = under.min(usize::from(rows.saturating_sub(given))) as u16;
        if let Err(e) = self.remake(given, Position::new(0, start.max(first))) {
            // The area is where it was. A resize counts its top from the cursor.
            let _ = self.term.set_cursor_position(Position::new(0, top));
            return Err(e);
        }
        let mut covered = self.covered.take().unwrap_or_else(|| Covered {
            lines: self.above.split_off(self.above.len() - n),
            shown,
        });
        covered.shown = start.saturating_sub(first);
        let painted = self.paint_covered(&covered);
        if usize::from(covered.shown) < n {
            self.covered = Some(covered);
        } else {
            self.above = covered.lines;
        }
        painted
    }

    /// The last of the covered rows, right above the area.
    fn paint_covered(&mut self, covered: &Covered) -> Result<(), B::Error> {
        let top = self.term.get_frame().area().as_position();
        let from = covered.lines.len() - usize::from(covered.shown);
        let y = top.y - covered.shown;
        paint_rows(&mut self.term, &covered.lines[from..], y)?;
        self.term.set_cursor_position(top)?;
        self.cursor_row = 0;
        Ok(())
    }

    /// Puts all of the covered rows back above the area, in their order. It asks the
    /// terminal nothing, so it also works while the chat leaves.
    fn uncover(&mut self) -> Result<(), B::Error> {
        let Some(Covered { lines, shown }) = self.covered.take() else {
            return Ok(());
        };
        let area = self.term.get_frame().area();
        let (top, lines) = (area.y, narrowed(lines, area.width));
        let (first, rest) = lines.split_at(usize::from(shown.min(top)));
        paint_rows(&mut self.term, first, top - first.len() as u16)?;
        self.write_above(rest)?;
        self.above = lines;
        self.park()
    }

    /// Gives the rows under the slash menu back while the area's top is at row `top`. They go
    /// over their painted copies, in an area of the chat's own height: a taller one would
    /// scroll the copies into the history first.
    fn give_back(&mut self, size: ratatui::layout::Size, top: u16) -> Result<(), B::Error> {
        let Some(shown) = self.covered.as_ref().map(|c| c.shown) else {
            return Ok(());
        };
        let own = live_height(size.height, &self.app).min(size.height);
        if let Err(e) = self.remake(own, Position::new(0, top.saturating_sub(shown))) {
            // The area is where it was. A retry counts its top from the cursor.
            let _ = self.term.set_cursor_position(Position::new(0, top));
            return Err(e);
        }
        self.last_size = size;
        if let Some(covered) = &mut self.covered {
            // The area is where they began now.
            covered.shown = 0;
        }
        self.uncover()
    }

    fn draw_inner(&mut self) -> std::io::Result<()> {
        let io = |e: B::Error| std::io::Error::other(e.to_string());
        let size = self.term.size().map_err(io)?;
        let old = self.last_size;
        if old != size || self.moved.is_some() {
            self.finish_banner();
            self.bar.finish();
            self.app.set_rows(size.height);
            // ratatui's resize scrolls by the old height, which puts the top rows of an
            // area that no longer fits into the scrollback. Make the shorter area from
            // the old one's top instead, so only the rows above it scroll. The terminal
            // may have moved its rows, so the top is counted from where the cursor is.
            // Shrink the opening's input area before the old height scrolls the roles away.
            let given = self.wanted_height(size.height).min(size.height);
            let shrink_start = self.app.start_rows > 0 && given < self.height;
            let top = if (size.height < self.height || shrink_start) && old.width == size.width {
                let at = self.term.get_cursor_position().map_err(io)?;
                let row = at.y.checked_sub(self.cursor_row);
                if shrink_start {
                    // If the opening filled the new screen, append from its last row.
                    row.map(|y| y.min(size.height.saturating_sub(1)))
                } else {
                    row.filter(|&y| y < size.height)
                }
            } else {
                None
            };
            // Rows under the slash menu go back first. A menu that is still open covers them
            // again below. The terminal may have moved painted copies into its history when
            // the window got shorter: those rows are there again, out of their order.
            match top {
                Some(row) if self.covered.is_some() => self.give_back(size, row).map_err(io)?,
                Some(row) => self.remake(given, Position::new(0, row)).map_err(io)?,
                None => {
                    // insert_before needs the new viewport before draw's automatic resize,
                    // which does nothing for a size that changed and came back.
                    self.term.resize(size.into()).map_err(io)?;
                    let row = self.term.get_frame().area().y;
                    self.give_back(size, row).map_err(io)?;
                }
            }
            self.last_size = size;
            if self.app.start_rows > 0 && old.width != size.width {
                let opening = match self.recent.as_slice() {
                    [] => self.app.transcript.pending(),
                    rows => rows,
                };
                let lines = row_lines(opening, size.width, &self.app);
                self.app.start_rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
            }
            let narrowest = self.moved.take().unwrap_or(size.width);
            if old.width != size.width || narrowest < size.width {
                self.above.clear();
            }
            // A taller window leaves the rows as they are. Another copy would only repeat them.
            let reorder = size.height < old.height
                && self
                    .app
                    .roles_would_leave(&self.recent, self.term.get_frame().area());
            // Back at the old width, only rows that did not fit in between are replayed: some
            // terminals cut them.
            let cut = || {
                row_lines(&self.recent, size.width, &self.app)
                    .iter()
                    .any(|line| words::line_width(line) > usize::from(narrowest))
            };
            if (!self.recent.is_empty() && (old.width != size.width || reorder || cut()))
                || self.replay_at.is_some()
            {
                self.replay_at = Some(Instant::now() + Duration::from_millis(100));
            }
        }
        // Asking for more rows than fit scrolls blank lines into the history.
        let given = self.wanted_height(size.height).min(size.height);
        // The menu's area is made after the finished rows are written, so it can cover them.
        let menu = render::slash_height(&self.app, self.term.get_frame().area()) > 0;
        let mut made = Ok(());
        if !menu {
            let top = self.term.get_frame().area().y;
            made = self.give_back(size, top);
            if made.is_ok() && given != self.height {
                let top = self.term.get_frame().area().as_position();
                made = self.remake(given, top);
            }
        }
        if let Err(e) = made {
            // The picker is not left open over an area that was never made for it. The
            // area is as it was, so this draw goes on in it and shows why the picker closed.
            if !self.app.list_open() {
                return Err(io(e));
            }
            self.app.close_overlay();
            self.app.notice = Some(format!("the picker closed: {e}"));
        }
        let area = self.term.get_frame().area();
        if self.app.showing_card() {
            if render::can_draw(area) {
                self.app.prepare_preview();
                self.app
                    .announce_prompt(area.width, !prompt_fits(&self.app, area));
            }
        } else {
            models::announce(&mut self.app, area);
        }
        if self.app.plan_prompt.confirming() {
            if !plan_prompt::offers_key(&self.app) {
                plan_prompt::lost_offer(&mut self.app);
            } else if !render::confirm_fits(&self.app, area) {
                plan_prompt::withdraw_confirm(&mut self.app);
            }
        }
        // Check just before committing rows. This draw itself may have
        // scheduled a resize replay, even before the next timer poll.
        if (self.app.transcript.has_evidence()
            || self.replay_at.is_some() && self.recent.iter().any(transcript::Row::is_evidence))
            && let Some(journal) = &mut self.journal
        {
            journal.collect(&mut self.app.landings, None);
            if self.live.is_empty() {
                self.app.task_notes(journal.through(None));
            }
        }
        self.flush_transcript(area.width)?;
        if menu && given != self.height {
            self.cover(given).map_err(io)?;
        }
        let app = &self.app;
        let mut placed = None;
        self.term
            .draw(|f| placed = render::live_frame(app, f, &mut self.bar, &mut self.activity))
            .map_err(io)?;
        let top = self.term.get_frame().area().as_position();
        if placed.is_none() {
            // A frame that places no cursor leaves the terminal's where the last write
            // ended, which after rows were written above is outside the area. A resize
            // places the area from that row, so park the hidden cursor inside it.
            self.term.set_cursor_position(top).map_err(io)?;
        }
        self.cursor_row = placed.map_or(0, |row| row.saturating_sub(top.y));
        Ok(())
    }

    /// All paths into scrollback go through this check, including shutdown
    /// after a missed resize. Only a normal draw can replay earlier rows.
    fn take_lines(&mut self, width: u16, replay: bool) -> Vec<ratatui::text::Line<'static>> {
        use transcript::Kind;

        // A key can finish the banner before the opening reaches scrollback.
        let first_draw = self.recent.is_empty();
        // The first finished rows at the new width consume the replay.
        // Old and new evidence then wait for the same journal check.
        if replay
            && self.replay_at.is_some()
            && (self.replay_due() || self.app.transcript.pending_len() > 0)
        {
            self.replay_at = None;
            self.app.transcript.prepend(&mut self.recent);
        }
        let checked = self.journal.as_ref().is_none_or(|j| !j.read_failed);
        let mut pending = if checked {
            self.app.transcript.take_pending()
        } else {
            self.app.transcript.take_without_evidence()
        };
        // A withdrawal can arrive after a report was queued for display.
        // Drop its rows from both the next frame and future resize replays.
        if let Some(journal) = &self.journal {
            let withdrawn = &journal.progress.queries.withdrawn;
            if !withdrawn.is_empty() {
                let keep = |row: &transcript::Row| {
                    !matches!(row.kind, Kind::Delegation(delegation::NoticeKind::Evidence(id))
                        if withdrawn.contains(&id))
                };
                pending.retain(keep);
                self.recent.retain(keep);
            }
        }
        if pending.is_empty() {
            return Vec::new();
        }
        if first_draw || self.app.start_rows > 0 {
            self.app.put_roles_last(&mut pending, width);
        }
        let lines = row_lines(&pending, width, &self.app);
        self.recent.extend(pending);
        resume::retain_tail(&mut self.recent);
        lines
    }

    fn flush_transcript(&mut self, width: u16) -> std::io::Result<()> {
        let full_height = self.term.get_frame().area().height == self.last_size.height;
        // This includes a resumed session's replay, already waiting on the first draw.
        if let Some(banner) = &mut self.banner {
            if !full_height
                && banner
                    .draw(&mut self.term)
                    .map_err(|e| std::io::Error::other(e.to_string()))?
            {
                return self
                    .park()
                    .map_err(|e| std::io::Error::other(e.to_string()));
            }
            if !full_height && width >= banner::MIN_WIDTH {
                self.above = banner.settled(width);
            }
            self.banner = None;
            if width >= banner::MIN_WIDTH {
                self.app.transcript.after_scrollback();
            }
        }
        let lines = self.take_lines(width, true);
        if !lines.is_empty() {
            let io = |e: B::Error| std::io::Error::other(e.to_string());
            if let Some(mut covered) = self.covered.take() {
                // Under the menu too, until it closes.
                covered.lines.extend(lines);
                let painted = self.paint_covered(&covered);
                self.covered = Some(covered);
                return painted.map_err(io);
            }
            self.write_above(&lines).map_err(io)?;
            self.above.extend(lines);
            let rows = usize::from(self.last_size.height);
            self.above.drain(..self.above.len().saturating_sub(rows));
            self.park().map_err(io)?;
        }
        Ok(())
    }

    fn write_above(&mut self, lines: &[ratatui::text::Line<'_>]) -> Result<(), B::Error> {
        let area = self.term.get_frame().area();
        if area.height == self.last_size.height {
            return scroll_lines(&mut self.term, lines);
        }
        // Each insertion has a u16 height and allocates a cell for
        // every column of every row. Bound both, even on a wide tty.
        let batch = (usize::from(u16::MAX) / usize::from(area.width.max(1))).max(1);
        for rows in lines.chunks(batch) {
            self.term
                .insert_before(rows.len() as u16, |buf| draw_lines(rows, buf))?;
        }
        Ok(())
    }

    /// Takes the cursor back from the rows just written above the area to where the last frame
    /// left it. The window can change before the next frame, and a resize places the area
    /// from the cursor.
    fn park(&mut self) -> Result<(), B::Error> {
        let mut at = self.term.get_frame().area().as_position();
        at.y += self.cursor_row;
        self.term.set_cursor_position(at)
    }

    /// Reads keys from `events` and the session's live events, drawing at most 60 frames a
    /// second, until the session ends.
    async fn run_with_history<S>(mut self, mut events: S, starts: &mut StartHistory) -> Ended
    where
        S: Stream<Item = Timed> + Unpin,
    {
        let opened = self.app.live_start();
        let mut tick = tokio::time::interval(Duration::from_millis(1000 / 60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // How often a prompt is checked for an asker that stopped waiting.
        let mut withdrawn = tokio::time::interval(Duration::from_millis(100));
        let mut tasks = tokio::time::interval(panel::POLL);
        tasks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pulse = None;
        let mut dirty = true;
        // Draws that failed one after another.
        let mut failed = 0;
        let mut keys_open = true;
        let mut checking = true;
        // The session's end, kept while the supervisor ends the run.
        let mut joined = None;
        let mut ending: Option<JoinHandle<RunReport>> = None;
        let steer = self.app.steer.clone();
        let (joined, report) = loop {
            let retry = failed < DRAW_RETRIES;
            let scheduled = self.replay_at.is_some() || self.banner.is_some() || self.bar.active();
            if dirty || (self.activity.spark && retry) {
                sync_pulse(&mut pulse, &mut self.app, tokio::time::Instant::now());
            } else {
                pulse = None;
            }
            tokio::select! {
                ev = events.next(), if keys_open => match ev {
                    Some((read, Ok(ev))) => { self.on_event_at(ev, read); dirty = true; }
                    // The terminal is gone: nobody can type, so the session ends.
                    Some((_, Err(_))) | None => { keys_open = false; self.cancel.cancel(); }
                },
                Some(ev) = self.live.recv() => {
                    self.on_live(ev);
                    dirty = true;
                }
                () = steer.became_idle() => dirty |= self.app.close_if_idle(&self.live),
                () = receive_note(&mut self.told, &mut self.app.transcript) => dirty = true,
                Some((req, tx)) = recv(&mut self.requests) => {
                    self.on_request(req, tx);
                    dirty = true;
                }
                changed = self.updates.changed(), if checking => {
                    checking = changed.is_ok();
                    if checking {
                        self.app.update_notice = self.updates.borrow_and_update().clone();
                        dirty = true;
                    }
                }
                _ = self.app.files.receive(&mut self.app.editor) => dirty = true,
                Some(result) = self.app.costs.join_next() => {
                    commands::cost::finish(&mut self.app, result);
                    dirty = true;
                }
                _ = withdrawn.tick(), if !self.app.approvals.is_empty()
                    || self.app.warning.is_some() || self.app.plan_prompt.in_front() => {
                    dirty |= self.app.withdraw();
                    dirty |= self.app.lift_guard(std::time::Instant::now());
                    dirty |= self.app.settle(std::time::Instant::now());
                }
                elapsed = async {
                    let (start, timer) = pulse.as_mut().expect("guarded");
                    timer.tick().await;
                    start.elapsed()
                }, if pulse.is_some() => {
                    self.app.spark = banner::spark(elapsed);
                    dirty = true;
                }
                _ = async {
                    tokio::time::sleep_until(self.activity.clock.expect("guarded").into()).await;
                }, if !dirty && retry && self.activity.clock.is_some() => dirty = true,
                Some(done) = next_resolved(&mut self.landings) => {
                    self.on_resolved(done);
                    dirty = true;
                }
                _ = tasks.tick(), if self.journal.is_some() => {
                    dirty |= self.poll_tasks();
                }
                r = &mut self.session, if joined.is_none() => match self.end_run(&r) {
                    // Prompts and the panel stay live while the run ends: a merge may ask.
                    Some(h) => {
                        ending = Some(h);
                        joined = Some(r);
                        dirty = true;
                    }
                    None => break (r, None),
                },
                rep = async { ending.as_mut().expect("guarded").await }, if ending.is_some() => {
                    break (joined.take().expect("set with ending"), rep.ok());
                }
                _ = tick.tick(), if dirty || retry && scheduled => {
                    if dirty || self.replay_due() || self.banner.as_ref().is_some_and(banner::Opening::due)
                        || self.bar.due(Instant::now()) {
                        dirty = self.redraw(&mut failed);
                    }
                }
            }
        };
        // Pause before waiting for in-flight landings. Leave typeahead in
        // the tty for the shell or the next chat or picker.
        drop(events);
        let panicked = joined.is_err();
        let end = self.finish(joined.ok().flatten(), panicked, report).await;
        if end.cleared && self.app.live_start() != opened {
            starts.forget_block();
        }
        end
    }

    /// Starts the supervisor's end of the run, as `-p` ends one. A quit ends it as the
    /// person chose in the quit dialog (Ruling T13): parked, or cancelled; a quit with
    /// nothing live leaves the run as it is, unless a task started since, which is parked.
    /// `None` without delegation, or when nothing is left to end.
    fn end_run(
        &mut self,
        joined: &Result<Option<TurnOutcome>, tokio::task::JoinError>,
    ) -> Option<JoinHandle<RunReport>> {
        // Nothing typed from here on reaches anyone (it stays in the editor).
        self.app.ending = true;
        self.app.close_overlay();
        let sup = self.sup.clone()?;
        let why = match joined {
            _ if self.cancel.is_cancelled() => RunEnd::Interrupted,
            _ if self.app.quitting => match self.app.end_choice {
                Some(why) => why,
                None => {
                    self.poll_tasks();
                    if self.app.panel.live() == 0 {
                        return None;
                    }
                    self.app.end_choice = Some(RunEnd::Quit);
                    RunEnd::Quit
                }
            },
            Ok(Some(o)) => RunEnd::of(o),
            // No message was sent: only a signal or a lost terminal ends it so.
            Ok(None) => RunEnd::Interrupted,
            // The session task panicked: as at a limit, live work is stopped.
            Err(_) => RunEnd::Limit,
        };
        let note = match why {
            RunEnd::Quit => "parking the live tasks; a merge in progress finishes first",
            RunEnd::Interrupted if self.app.quitting && !self.cancel.is_cancelled() => {
                "cancelling the live tasks"
            }
            _ => "the session ended; stopping its tasks and finishing their merges",
        };
        // The session is ending, which the log records: close the open run first, so the
        // calls it counted sit above this note.
        self.app.transcript.note(note);
        Some(tokio::spawn(async move { sup.end_run(why).await }))
    }

    /// Writes the last finished rows and takes the live area off the screen.
    fn leave_area(&mut self) {
        let width = self.term.get_frame().area().width;
        let _ = self.uncover();
        let _ = self.flush_transcript(width);
        // The live region is cleared from its top, where the shell's prompt then appears. Not
        // `Terminal::clear`, which asks the terminal where its cursor is.
        let top = self.term.get_frame().area().as_position();
        let _ = self.term.set_cursor_position(top);
        let _ = self.term.backend_mut().clear_region(ClearType::AfterCursor);
        let _ = self.term.backend_mut().flush();
    }

    /// A missed resize rules out querying the cursor to rebuild the viewport.
    fn shutdown_rows(&mut self, width: u16) -> Buffer {
        let covered = self.covered.take().map_or(Vec::new(), |c| c.lines);
        let mut lines = narrowed(covered, width);
        lines.extend(self.take_lines(width, false));
        let height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let mut rows = Buffer::empty(Rect::new(0, 0, width, height));
        draw_lines(&lines, &mut rows);
        rows
    }

    /// Shows what is left of the session's events, then clears the live region, leaving the
    /// transcript in the scrollback.
    async fn finish(
        &mut self,
        outcome: Option<TurnOutcome>,
        panicked: bool,
        mut report: Option<RunReport>,
    ) -> Ended {
        #[cfg(all(feature = "test-rig", debug_assertions))]
        rig_wait("finish").await;
        while let Ok(ev) = self.live.try_recv() {
            self.on_live(ev);
        }
        if let Some(told) = &mut self.told {
            while let Ok(line) = told.try_recv() {
                self.app.transcript.note(&line);
            }
        }
        if let Some(cancelling) = &mut self.cancelling {
            let _ = cancelling.await;
        }
        self.final_poll();
        self.app.approvals.clear();
        let mut landing_outcomes = Vec::new();
        if let Some(driver) = &mut self.landings {
            while let Some(done) = driver.next().await {
                let line = self.app.landings.resolved(&done);
                if !self.app.landings.already_reported(&done) {
                    landing_outcomes.push(delegation::redacted(&line, self.app.scanner.as_deref()));
                }
            }
        }
        // A quit with only a resolve in flight skipped end_run. The landing may still
        // be held. A late switch from Park to Cancel can also change the reported tasks.
        if let Some(sup) = &self.sup {
            let now = sup.run_report();
            match &mut report {
                None => report = now.needs_you().then_some(now),
                Some(r) if self.cancelling.is_some() => *r = now,
                Some(r) => {
                    r.held = now.held;
                    r.tree_moved = now.tree_moved;
                }
            }
        } else if let Some(ctl) = &self.app.ctl {
            report = match landings::outstanding(&ctl.store, &self.id) {
                Ok(Some(work)) if work.report.needs_you() => Some(work.report),
                Ok(_) => None,
                Err(_) => Some(RunReport {
                    journal_unreadable: true,
                    ..RunReport::default()
                }),
            };
        }
        self.app.finish_costs().await;
        self.app.transcript.unfinished(&mut self.app.tools);
        let quit = self.app.quitting
            && !self.cancel.is_cancelled()
            && outcome == Some(TurnOutcome::Interrupted);
        // The exit code follows what the end of the run left, as `-p`'s does: a quit that
        // parked tasks or left landings held exits `NEEDS_YOU`.
        let done = TurnOutcome::Completed {
            text: String::new(),
        };
        let code = match &outcome {
            _ if panicked => {
                self.app.transcript.note("the session stopped unexpectedly");
                1
            }
            // A signal before the first message.
            None if self.cancel.is_cancelled() => 130,
            _ if quit => (self.text.exit_code)(&done, report.as_ref()),
            None => (self.text.exit_code)(&done, report.as_ref()),
            // `run` prints how it ended, with the session id, once the terminal is back.
            Some(o) => (self.text.exit_code)(o, report.as_ref()),
        };
        // Use the existing viewport. Drawing it again after a missed resize would
        // ask for the cursor position just as we are trying to leave.
        self.finish_banner();
        let missed = self.moved.is_some() || self.term.size().is_ok_and(|s| s != self.last_size);
        if self.sync && missed {
            let width = self.term.size().map_or(self.last_size.width, |s| s.width);
            let painted = self.covered.as_ref().map_or(0, |c| c.shown);
            let rows = self.shutdown_rows(width);
            let _ = tty::replace_area(std::io::stdout(), self.cursor_row + painted, &rows);
        } else {
            self.leave_area();
        }
        Ended {
            id: self.id,
            landing_outcomes,
            outcome,
            code,
            quit,
            report,
            cleared: self.app.cleared,
            resume: self.app.resume,
            on_plan: self
                .app
                .ctl
                .as_ref()
                .is_some_and(|ctl| ctl.access.on_plan()),
            key_chosen: self.app.plan_prompt.key_chosen(),
        }
    }
}

/// Start the clock once per busy stretch. Drop the interval on idle so it
/// cannot wake the loop, even if the lead stops between two frames.
fn sync_pulse(
    pulse: &mut Option<(tokio::time::Instant, tokio::time::Interval)>,
    app: &mut App,
    now: tokio::time::Instant,
) {
    if app.motion
        && !app.ending
        && (app.shows_spark()
            || (app.tools.is_running() && !app.showing_card())
            || app.task_pulsing())
    {
        pulse.get_or_insert_with(|| {
            app.spark = banner::spark(Duration::ZERO);
            let step = banner::SPARK_STEP;
            let mut timer = tokio::time::interval_at(now + step, step);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            (now, timer)
        });
    } else {
        *pulse = None;
    }
}

/// The next resolve of a held landing to finish, or never without delegation.
async fn next_resolved(d: &mut Option<landings::Driver>) -> Option<landings::Resolved> {
    match d {
        Some(d) => d.next().await,
        None => std::future::pending().await,
    }
}

async fn receive_note(
    told: &mut Option<mpsc::UnboundedReceiver<String>>,
    transcript: &mut transcript::Transcript,
) {
    if let Some(rx) = told {
        if let Some(line) = rx.recv().await {
            transcript.note(&line);
            return;
        }
        *told = None;
    }
    std::future::pending().await
}

/// The next approval request, or never when there are none to come.
async fn recv(
    requests: &mut Option<Requests>,
) -> Option<(ApprovalRequest, oneshot::Sender<Answered>)> {
    let Some(r) = requests else {
        return std::future::pending().await;
    };
    let next = r.recv().await;
    if next.is_none() {
        *requests = None;
    }
    next
}

#[cfg(test)]
mod tests;
