//! The chat's state: the transcript, the editor and the status, changed by keys and by the
//! session's live events.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fusor_agent::extensions::typed_command;
use fusor_agent::{
    Answer, Answered, ApprovalRequest, LiveEvent, Pause, SwitchDrop, TurnInterrupt, check_input,
};
use fusor_protocol::{CompactionReason, Decision, ErrorClass, ModelRef, Timestamp};
use fusor_provider::Destination;
use fusor_secrets::Scanner;
use ratatui::style::Color;
use tokio::sync::{mpsc, oneshot};

use crate::approvals::{
    ApprovalQueue, PAUSE, QueueChange, quiet_long_enough, scope_for, subject, typing,
};
use crate::banner;
use crate::chat_inbox::{Steering, UserInput};
use crate::commands::{self, Controls};
use crate::complete::Files;
use crate::editor::{Editor, History};
use crate::models;
use crate::palette::{Background, Palette};
use crate::plan_prompt;
use crate::status::{Hint, Status};
use crate::tool_rows::ToolRows;
use crate::transcript::{Kind, Row, Transcript};
use crate::words::Typed;

/// How far the person is in answering the prompt on screen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PromptInput {
    /// Nothing chosen yet.
    #[default]
    Choosing,
    /// No, with a comment being typed.
    Comment(Editor),
    /// A task's "don't ask again" is chosen: Enter sends it, Tab switches its scope between
    /// the task and every task of the session (`session`, Ruling T10).
    Lasting { session: bool },
}

/// A key read behind a card may arrive after the next draw.
enum AfterAnswer {
    None,
    WaitingForFrame,
    Drawn(Instant),
}

impl AfterAnswer {
    fn blocks(&self, read: Instant) -> bool {
        match self {
            Self::None => false,
            Self::WaitingForFrame => true,
            Self::Drawn(at) => read < *at,
        }
    }

    fn drawn(&mut self) {
        if matches!(self, Self::WaitingForFrame) {
            *self = Self::Drawn(Instant::now());
        }
    }
}

/// The chat's state.
pub struct App {
    pub transcript: Transcript,
    /// The tool calls running, and the output the last one left out.
    pub tools: ToolRows,
    pub editor: Editor,
    pub files: Files,
    pub(crate) slash: crate::slash::Slash,
    /// Session reads belong to this chat and finish before it hands off the terminal.
    pub costs: tokio::task::JoinSet<Result<Vec<Row>, String>>,
    /// A one-line message under the transcript, such as why a message was not sent.
    pub notice: Option<String>,
    /// Optional release notice, below the other status facts.
    pub update_notice: Option<String>,
    /// Whether the lead is working on a message.
    pub busy: bool,
    /// A turn can span several model responses, tool calls and a review.
    /// Keep their record times even if the event queue falls behind.
    turn_started: Option<Timestamp>,
    last_response: Option<Timestamp>,
    /// The current pulse frame, shared by status layout and drawing.
    pub spark: (char, Color),
    pub motion: bool,
    pub true_colour: bool,
    pub colour_enabled: bool,
    pub light_background: bool,
    pub background: Background,
    /// Messages sent while the lead works, which it takes at its next tool boundary or when
    /// it stops; shown in the transcript then, so they never split its answer.
    pub(crate) steer: Arc<Steering>,
    /// Ends the lead's turn in progress (Ruling T6).
    interrupt: Arc<TurnInterrupt>,
    /// An interrupt was asked for and the lead has not stopped yet.
    pub interrupting: bool,
    /// A message to send once the interrupt lands: Ctrl+X Ctrl+S while the lead works.
    send_after: Option<String>,
    /// Ctrl+X was pressed: Ctrl+S next sends now.
    chord: bool,
    /// The first message was sent: it is the session's prompt.
    started: bool,
    /// Ctrl+C was pressed with an empty or hidden draft while idle.
    quit_armed: bool,
    /// The messages sent in this repo, for Up and Down.
    history: History,
    /// A quit was sent: the session ends at its next stop.
    pub quitting: bool,
    /// The quit was `/resume`: the picker opens once the session has ended.
    pub resume: bool,
    /// The status line's facts: model, context, spend, mode, delegation and sandbox.
    pub status: Status,
    /// Whether the lead has answered an ordinary request, including before a resume.
    pub has_answered: bool,
    /// A fresh chat can lend spare live rows to the opening until the first input.
    pub start_rows: u16,
    /// What the slash commands act on, once the session exists.
    pub ctl: Option<Controls>,
    pub picker: Option<models::Board>,
    pub warning: Option<models::Warning>,
    /// The places `/model save` can write to.
    pub menu: Option<models::Menu>,
    /// The `/extensions` screen.
    pub(crate) extensions: Option<crate::extensions::Screen>,
    /// The key that opened or closed the picker or warning: its repeat within [`PAUSE`]
    /// does nothing. A held Esc or a doubled Ctrl+C does not also interrupt the lead or arm
    /// the quit, and a doubled Enter neither chooses the row the picker opens on nor sends
    /// the draft after a pick.
    closed_by: Option<(Instant, KeyCode, bool)>,
    /// The keys that the last frame's status row dims because they do not work yet.
    pub(crate) dimmed: RefCell<Vec<&'static str>>,
    /// Terminal rows, including the space above the live area.
    pub rows: u16,
    /// `/clear` ended the session: `fusor` starts a new one (Ruling T12).
    pub cleared: bool,
    /// The quit dialog, while it asks what to do with live work (Ruling T13).
    pub quit_dialog: Option<crate::quit::QuitDialog>,
    /// How the supervisor ends the run after the person quit: Park (`Quit`) or Cancel
    /// (`Interrupted`); `None` when nothing was live.
    pub end_choice: Option<fusor_supervisor::RunEnd>,
    /// A second Ctrl+C asked to cancel the tasks while the run ends after Park.
    pub cancel_asked: bool,
    /// The session has ended and the supervisor is ending the run: nothing typed reaches
    /// anyone now.
    pub ending: bool,
    /// The approval prompts, the oldest on screen.
    pub approvals: ApprovalQueue,
    /// How the person is answering the prompt on screen.
    pub prompt: PromptInput,
    /// A scope can be confirmed only after its whole label reached the terminal.
    scope_from: Option<Instant>,
    /// Esc must show the changed answer choices before they take keys.
    callers_changed_in_comment: bool,
    after_answer: AfterAnswer,
    /// A folder question hides the draft from every edit, including paste.
    after_folder: AfterAnswer,
    /// A draft that came back by itself is on the screen before a key sends it.
    after_return: AfterAnswer,
    /// When the person last pressed a key.
    last_key: Option<Instant>,
    /// Set when a prompt appears while the person types: until they pause for [`PAUSE`]
    /// after this instant, their keys go to the draft and answer nothing.
    guard: Option<Instant>,
    /// When a prompt over the warning last gave the keys back to it.
    keys_back: Option<Instant>,
    /// The warning or plan prompt was last drawn with keys waiting.
    settling: bool,
    /// Ring the terminal's bell at the next draw.
    pub bell: bool,
    /// Whether the session delegates: messages then go through the supervisor (Ruling T5).
    pub delegating: bool,
    /// The delegated tasks, one row each.
    pub panel: crate::panel::Panel,
    /// The session's landings, a held one as a prompt row.
    pub landings: crate::landings::LandingView,
    pub plan_prompt: crate::plan_prompt::PlanPrompt,
    pub(crate) scanner: Option<Arc<Scanner>>,
    user: mpsc::UnboundedSender<UserInput>,
    cwd: PathBuf,
}

impl App {
    pub fn new(
        status: Status,
        scanner: Option<Arc<Scanner>>,
        user: mpsc::UnboundedSender<UserInput>,
        cwd: PathBuf,
        steer: Arc<Steering>,
        interrupt: Arc<TurnInterrupt>,
        history: History,
    ) -> Self {
        let (enabled, true_colour, light) = (
            banner::colour_enabled(),
            banner::true_colour(),
            banner::light_background(),
        );
        let spark = banner::spark(Duration::ZERO);
        let background = crate::background::current();
        let colours = Palette::new(enabled, true_colour, light, background, spark.1);
        Self {
            transcript: Transcript::with_scanner(colours, scanner.as_deref()),
            tools: ToolRows::new(colours, scanner.as_deref()),
            editor: Editor::default(),
            files: Files::default(),
            slash: Default::default(),
            costs: Default::default(),
            notice: None,
            update_notice: None,
            busy: false,
            turn_started: None,
            last_response: None,
            spark,
            motion: true,
            true_colour,
            colour_enabled: enabled,
            light_background: light,
            background,
            steer,
            interrupt,
            interrupting: false,
            send_after: None,
            chord: false,
            started: false,
            quit_armed: false,
            history,
            quitting: false,
            resume: false,
            status,
            has_answered: false,
            start_rows: 0,
            ctl: None,
            picker: None,
            warning: None,
            menu: None,
            extensions: None,
            closed_by: None,
            dimmed: RefCell::default(),
            rows: u16::MAX,
            cleared: false,
            quit_dialog: None,
            end_choice: None,
            cancel_asked: false,
            ending: false,
            approvals: ApprovalQueue::default(),
            prompt: PromptInput::default(),
            scope_from: None,
            callers_changed_in_comment: false,
            after_answer: AfterAnswer::None,
            after_folder: AfterAnswer::None,
            after_return: AfterAnswer::None,
            last_key: None,
            guard: None,
            keys_back: None,
            settling: false,
            bell: false,
            delegating: false,
            panel: crate::panel::Panel::default(),
            landings: crate::landings::LandingView::new(scanner.as_deref()),
            plan_prompt: Default::default(),
            scanner,
            user,
            cwd,
        }
    }

    fn overlay_open(&self) -> bool {
        self.has_overlay() && !self.plan_prompt.in_front()
    }

    pub(crate) fn has_overlay(&self) -> bool {
        self.list_open() || self.warning.is_some()
    }

    /// A screen with a list, which needs its own rows.
    pub fn list_open(&self) -> bool {
        self.picker.is_some() || self.menu.is_some() || self.extensions.is_some()
    }

    pub fn overlay_rows(&self) -> Option<u16> {
        // A plan prompt raised over the screen is answered in the chat's own rows.
        if self.plan_prompt.in_front() {
            None
        } else if let Some(menu) = &self.menu {
            Some(menu.rows_wanted())
        } else if let Some(screen) = &self.extensions {
            Some(screen.rows_wanted())
        } else if self.picker.is_some() {
            Some(models::PICKER_CAP)
        } else {
            self.warning.as_ref().map(models::Warning::rows_wanted)
        }
    }

    pub fn close_overlay(&mut self) {
        self.warning = None;
        self.picker = None;
        self.menu = None;
        self.extensions = None;
    }

    /// Whether the warning's answer keys still wait: Enter or `c` answers it only when no
    /// key at all came within [`PAUSE`] before it, and no prompt gave the keys back within
    /// it. Every key restarts the wait, a swallowed one too, so neither a held key nor a
    /// line typed on confirms a cost. Esc and Ctrl+C never wait: they only decline.
    pub fn answers_wait(&self, now: Instant) -> bool {
        typing(self.last_key.max(self.keys_back), now)
    }

    /// Keys queued behind a slow draw must not answer a newly visible question.
    pub fn warning_visible(&mut self) {
        self.keys_back = Some(Instant::now());
        self.settling = true;
    }

    /// Redraw once when the warning or the plan prompt starts taking keys.
    pub fn settle(&mut self, now: Instant) -> bool {
        let waits =
            (self.warning.is_some() || self.plan_prompt.in_front()) && self.answers_wait(now);
        std::mem::replace(&mut self.settling, waits) && !waits
    }

    /// A held Enter must not choose a row on the next screen.
    pub fn wait_out_enter(&mut self) {
        self.closed_by = Some((Instant::now(), KeyCode::Enter, false));
    }

    pub fn close_overlay_by(&mut self, key: KeyEvent) {
        self.close_overlay();
        self.wait_out(key);
    }

    pub fn wait_out(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        self.closed_by = Some((Instant::now(), key.code, ctrl));
    }

    pub(crate) fn repeat_blocked(&self, key: KeyCode, ctrl: bool, now: Instant) -> bool {
        self.closed_by
            .is_some_and(|(at, code, c)| (code, c) == (key, ctrl) && typing(Some(at), now))
    }

    /// When the wait of a dimmed key ends by itself.
    pub(crate) fn repeat_ends(&self) -> Option<Instant> {
        let (at, code, ctrl) = self.closed_by?;
        let key = match code {
            KeyCode::Esc => "Esc",
            KeyCode::Enter => "Enter",
            _ => return None,
        };
        let dimmed = !ctrl && self.dimmed.borrow().contains(&key);
        // One already over must not wake the chat again for a key that waits
        // for something else.
        Some(at + PAUSE).filter(|end| dimmed && *end > Instant::now())
    }

    pub fn set_rows(&mut self, rows: u16) {
        self.rows = rows;
        if rows >= models::PICKER_FLOOR {
            return;
        }
        if let Some(board) = &self.picker {
            let focus = board.focus();
            self.close_overlay();
            self.note_board_floor(focus);
        } else if self.menu.is_some() {
            self.close_overlay();
            self.note_menu_floor(commands::SAVE_ELSEWHERE);
        } else if self.extensions.is_some() {
            self.close_overlay();
            self.note_menu_floor(crate::extensions::ELSEWHERE);
        }
    }

    pub fn note_board_floor(&mut self, focus: models::Focus) {
        let role = match focus {
            models::Focus::Column(role) => role,
            models::Focus::Effort => {
                let stays = self.ctl.as_ref().and_then(|ctl| ctl.effort_stays());
                return match stays {
                    Some(why) => self.transcript.aside_note(&why),
                    None => self.note_menu_floor("/effort low, medium or high"),
                };
            }
        };
        match role {
            models::Role::Lead => self.note_menu_floor("/model NAME"),
            models::Role::Sidekick => {
                let stays = self.ctl.as_ref().and_then(|ctl| ctl.sidekick_stays());
                match stays {
                    // No typed form changes it either.
                    Some(why) => self.transcript.aside_note(&why),
                    None => self.note_menu_floor("/model sidekick NAME"),
                }
            }
            models::Role::Critic => self.note_menu_floor("/model critic NAME"),
        }
    }

    pub fn note_menu_floor(&mut self, instead: &str) {
        self.transcript.aside_note(&format!(
            "The picker needs {} rows; this terminal has {}. Use {instead}.",
            models::PICKER_FLOOR,
            self.rows
        ));
    }

    #[cfg(test)]
    pub fn on_key(&mut self, key: KeyEvent) {
        self.on_key_at(key, Instant::now());
    }

    pub(crate) fn on_key_at(&mut self, key: KeyEvent, read: Instant) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let now = Instant::now();
        // Read before this key counts as one.
        let quiet = !self.answers_wait(now);
        self.last_key = Some(now);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let withdrawn =
            !(ctrl && key.code == KeyCode::Char('c')) && self.withdrawn_input(read, now);
        // Any other key ends the wait: the same key after it is meant.
        if self.repeat_blocked(key.code, ctrl, now) {
            self.plan_prompt.leave_front();
            return;
        }
        self.closed_by = None;
        let chord = std::mem::take(&mut self.chord);
        let armed = std::mem::take(&mut self.quit_armed);
        if withdrawn || (key.code == KeyCode::Enter && self.approval_enter_blocked(read)) {
            return;
        }
        if ctrl
            || self.quit_dialog.is_some()
            || self.approvals.current().is_some()
            || self.overlay_open()
        {
            self.plan_prompt.leave_front();
        }
        // After Park, a second Ctrl+C cancels the tasks instead, and stops the lead's turn so
        // the session ends now (Ruling T13).
        if ctrl && key.code == KeyCode::Char('c') && crate::quit::cancel_instead(self) {
            self.interrupt();
            return;
        }
        // A visible quit dialog owns Ctrl+C and Esc even while the lead works.
        if self.quit_dialog.is_some() && self.approvals.current().is_none() {
            crate::quit::on_key(self, key, ctrl);
            return;
        }
        if ctrl && key.code == KeyCode::Char('c') && self.overlay_open() {
            self.close_overlay_by(key);
            return;
        }
        if self.busy && ctrl && key.code == KeyCode::Char('c') {
            self.interrupt();
            return;
        }
        if self.guarded(read) && self.approvals.current().is_some() {
            // Keys read while switching scopes never belong to the hidden draft.
            if matches!(self.prompt, PromptInput::Lasting { .. }) {
                return;
            }
            // A key for the picker or the previous folder card is not draft text.
            self.guard = Some(now);
            if self.overlay_open() || self.after_folder.blocks(read) {
                return;
            }
            self.files.close();
            let before = self.editor.text().len();
            match key.code {
                KeyCode::Char(c) if !ctrl => self.editor.insert(c),
                KeyCode::Backspace => self.editor.backspace(),
                _ => {}
            }
            if self.editor.text().len() != before {
                self.slash = Default::default();
            }
            return;
        }
        if self.approvals.current().is_some() {
            self.prompt_key(key, ctrl, read);
            return;
        }
        if self.overlay_open() {
            models::on_key(self, key, quiet);
            return;
        }
        // The command or file popup comes before a held landing.
        if !ctrl && self.files.key(&mut self.editor, key.code) {
            self.plan_prompt.leave_front();
            return;
        }
        if ctrl || !matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
            self.files.close();
        }
        let completing = key.code == KeyCode::Tab && self.editor.text().starts_with('/');
        if !ctrl
            && !self.landings.confirming_revert()
            && self.plan_prompt.takes_key(&key, completing)
        {
            let offer = plan_prompt::offers_key(self);
            if self.plan_prompt.confirming() && !offer {
                return plan_prompt::lost_offer(self);
            }
            let (took, act) = self.plan_prompt.on_key(key, quiet, offer);
            if let Some(act) = act {
                plan_prompt::run(self, act);
            }
            if took {
                self.landings.clear_focus();
                return;
            }
        }
        self.plan_prompt.leave_front();
        if self.overlay_open() {
            // The key only sent the plan prompt back, and what it covered returns.
            return;
        }
        if self.notice.as_deref() == Some(QUIT_AGAIN) {
            self.notice = None;
        }
        if !ctrl && !completing && self.landings.takes_key(&key, now) {
            let (took, lines) = self.landings.on_key_at(key, read);
            if !lines.is_empty() {
                self.transcript.aside_note(&lines.join("\n"));
            }
            if took {
                return;
            }
        }
        let hidden = self.landings.open() || self.after_folder.blocks(read);
        // Both send-now shortcuts must use the same marked name as Enter.
        let slash_key = if ctrl && chord && key.code == KeyCode::Char('s') {
            KeyCode::Enter
        } else {
            key.code
        };
        if slash_key == KeyCode::Enter && self.after_return.blocks(read) {
            return;
        }
        if !hidden && self.slash_key(slash_key, read) {
            return;
        }
        let before = self.editor.text().len();
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if !hidden && !self.editor.is_empty() {
                    self.slash = Default::default();
                    self.editor.take();
                    self.notice = None;
                } else if armed {
                    crate::quit::request(self, crate::quit::After::Quit);
                } else {
                    self.quit_armed = true;
                    self.notice = Some(QUIT_AGAIN.into());
                }
                return;
            }
            KeyCode::BackTab => {
                self.landings.clear_focus();
                commands::cycle_mode(self);
            }
            _ if hidden => return,
            KeyCode::Char('d') if ctrl => {
                if self.editor.is_empty() {
                    crate::quit::request(self, crate::quit::After::Quit);
                }
            }
            KeyCode::Char('x') if ctrl => self.chord = true,
            KeyCode::Char('s') if ctrl && chord => self.submit(true),
            // A terminal in raw mode reports Ctrl+J as itself, not as Enter.
            KeyCode::Char('j') if ctrl => self.editor.insert('\n'),
            KeyCode::Char('a') if ctrl => self.editor.home(),
            KeyCode::Char('e') if ctrl => self.editor.end(),
            KeyCode::Char('u') if ctrl => self.editor.clear_to_start(),
            KeyCode::Char('o') if ctrl => self.transcript.toggle(&mut self.tools),
            KeyCode::Char(c) if !ctrl => self.editor.insert(c),
            KeyCode::Tab => {
                if let Some(t) = commands::complete(self) {
                    self.editor.set(&t);
                }
            }
            // Where the terminal reports it.
            KeyCode::Enter => self.submit(ctrl),
            KeyCode::Esc if self.busy => self.interrupt(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Up if self.editor.on_first_line() => self.history.prev(&mut self.editor),
            KeyCode::Up => self.editor.up(),
            KeyCode::Down if self.editor.on_last_line() => self.history.next(&mut self.editor),
            KeyCode::Down => self.editor.down(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            _ => {}
        }
        // A history walk stays a walk even when it recalls a command.
        // All other editor keys insert or remove text, or leave it alone.
        if matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.slash.dismiss();
        } else if self.editor.text().len() != before {
            self.slash = Default::default();
        }
        self.files.edit(
            &self.editor,
            self.ctl.as_ref(),
            key.code == KeyCode::Char('@') && !ctrl,
        );
    }

    /// Stops the lead's turn in progress; the session goes on (Ruling T6).
    fn interrupt(&mut self) {
        if self.busy {
            self.interrupting = true;
            self.interrupt.fire();
        }
    }

    /// The messages sent while the lead works that it has not taken yet.
    pub fn queued(&self) -> Vec<String> {
        self.steer.pending()
    }

    pub(crate) fn queued_row(&self, text: &str) -> Row {
        let shown = Typed::Queued.show(text, self.scanner.as_deref());
        Row::note(format!("queued: {shown}"))
    }

    fn show_sent(&mut self, text: &str) {
        self.transcript
            .user(&Typed::Sent.show(text, self.scanner.as_deref()));
    }

    /// Sends `text` to the idle lead. The first message, the session's prompt, shows at once;
    /// every later one shows when the request that carries it is built.
    fn send(&mut self, text: String) -> bool {
        let sent = Timestamp::now();
        if self.user.send(UserInput::Message(text.clone())).is_err() {
            self.notice = Some("the session has ended".into());
            return false;
        }
        // The initial plain prompt has no HumanSent echo.
        self.turn_started = Some(sent);
        self.last_response = None;
        // A skill or command can still be refused. Wait for its sent echo.
        if !std::mem::replace(&mut self.started, true) && typed_command(&text).is_none() {
            self.show_sent(&text);
        }
        self.busy = true;
        true
    }

    /// The supervisor's task rows and the labelled rows its journal gave since the last
    /// poll. The bell rings when a task ends or is parked while the person is away from the
    /// keys.
    pub fn on_tasks(
        &mut self,
        rows: Vec<fusor_supervisor::TaskRow>,
        notes: Vec<crate::delegation::Notice>,
    ) {
        self.task_notes(notes);
        if self.panel.update(rows, std::time::SystemTime::now())
            && quiet_long_enough(self.last_key, Instant::now())
        {
            self.bell = true;
        }
    }

    pub fn task_notes(&mut self, notes: Vec<crate::delegation::Notice>) {
        for mut note in notes {
            if !note.register(&mut self.landings) {
                continue;
            }
            self.transcript
                .block([note.draw(&self.palette(), self.scanner.as_deref())]);
        }
    }

    /// The session's landings as they are now. The bell rings when a held one's row appears
    /// while the person is away from the keys.
    pub fn on_landings(&mut self, list: Vec<fusor_supervisor::landing::LandingInfo>) {
        if self.landings.update(list, self.last_key)
            && quiet_long_enough(self.last_key, Instant::now())
        {
            self.bell = true;
        }
    }

    fn lead_stopped(&mut self, class: ErrorClass) {
        use fusor_protocol::journal::{JournalEntry, PlanCause};
        let Some(cause) = PlanCause::of(&class) else {
            return;
        };
        let why = self.sign_in_cause(cause == PlanCause::SignInEnded);
        if let Some(raised) = self.plan_prompt.on_lead_stop(cause, why) {
            self.plan_note(raised);
        }
        let mut notice = self.plan_prompt.notice(cause);
        let tasks = vec![];
        let stop = JournalEntry::PlanAccessStopped { cause, tasks };
        if let Some(ctl) = &self.ctl
            && let Err(e) = ctl.record(&stop)
        {
            notice.push_str(&format!(" Journal write failed: {e}"));
        }
        self.notice = Some(notice);
    }

    pub fn on_plan_stops(&mut self, view: fusor_supervisor::PlanStops) {
        let why = self.sign_in_cause(self.plan_prompt.new_sign_in(&view));
        for raised in self.plan_prompt.on_stops(&view, why) {
            self.plan_note(raised);
        }
    }

    fn sign_in_cause(&self, needed: bool) -> Option<crate::SignInCause> {
        let hooks = self.ctl.as_ref()?.plan_hooks.as_ref()?;
        if needed { (hooks.cause)() } else { None }
    }

    pub(crate) fn plan_note(&mut self, raised: plan_prompt::Raised) {
        // One off the plan is not what stopped.
        let sidekick = self.ctl.as_ref().is_some_and(|ctl| {
            let on_plan = |m| ctl.access_for(&m) == fusor_protocol::Access::Plan;
            ctl.sidekick_stays().is_none() && ctl.sidekick().is_some_and(on_plan)
        });
        let dropped = self.ctl.as_ref().is_some_and(|ctl| ctl.dropped_sidekick());
        self.transcript
            .aside_note(&plan_prompt::note(&raised, sidekick, dropped));
        if matches!(raised, plan_prompt::Raised::New(..)) && self.has_overlay() {
            // Its row is under the screen that is open, so it comes up over it. A key on
            // its way to that screen must not answer it.
            self.plan_prompt.come_front();
            self.keys_back = Some(Instant::now());
        }
        self.bell |= quiet_long_enough(self.last_key, Instant::now());
    }

    /// A resolve of a held landing finished: the transcript says how.
    pub fn on_resolved(&mut self, done: &crate::landings::Resolved) {
        let line = self.landings.resolved(done);
        // A refused or failed action need not leave a journal entry.
        if !self.landings.already_reported(done) {
            let text = line
                .strip_prefix(&format!("↳ {} ", done.0))
                .unwrap_or(&line);
            use fusor_supervisor::landing::{LandingOutcome, RevertOutcome};
            let mark = match &done.2 {
                Ok(LandingOutcome::Landed { not_landed, .. }) if not_landed.is_empty() => '✓',
                Ok(LandingOutcome::Reverted(RevertOutcome::Reverted { .. })) => '✓',
                Ok(LandingOutcome::Held { .. }) => '?',
                _ => '✗',
            };
            let note = crate::delegation::Notice::literal(mark, done.0, text)
                .draw(&self.palette(), self.scanner.as_deref());
            self.transcript.block([note]);
        }
    }

    /// An approval request: queued, and shown when it is the oldest. The bell rings when a
    /// prompt appears and the person has not typed for a while; one that appears while they
    /// type waits for them to pause.
    pub fn on_request(&mut self, req: ApprovalRequest, waiter: oneshot::Sender<Answered>) {
        // The lead reached a tool boundary. Show any completed quiet calls
        // above the question, even while its next messages are still unsent.
        if req.details.typed.is_some() {
            self.transcript.close_run();
        }
        match self.approvals.push(req, waiter) {
            QueueChange::Front => self.prompt_shown(Instant::now()),
            QueueChange::Callers => self.callers_changed(),
            _ => {}
        }
    }

    /// A key may now answer different callers or grant a different scope.
    /// The refusal field still owns exactly the same editing keys.
    fn callers_changed(&mut self) {
        match self.prompt {
            PromptInput::Comment(_) => self.callers_changed_in_comment = true,
            PromptInput::Choosing if self.approvals.unread() => {}
            _ => self.show_changed_choices(),
        }
    }

    fn show_changed_choices(&mut self) {
        self.approvals.hidden();
        self.prompt = PromptInput::Choosing;
        self.guard = Some(Instant::now());
    }

    /// Withdraws the prompts nobody waits on any more. Another prompt in
    /// place of the one on screen starts afresh.
    pub fn withdraw(&mut self) -> bool {
        match self.approvals.prune() {
            QueueChange::None => return false,
            QueueChange::Behind => {}
            QueueChange::Callers => self.callers_changed(),
            QueueChange::Front => {
                self.prompt = PromptInput::Choosing;
                self.guard = None;
                // A key on its way to the prompt must not answer a warning under it.
                let now = Instant::now();
                self.keys_back = Some(now);
                if self.approvals.current().is_some() {
                    self.prompt_shown(now);
                    // Nor the prompt that takes its place, however long ago the last key was.
                    self.guard = Some(now);
                }
            }
        }
        true
    }

    /// Lets the prompt on screen take its answer keys once the person has paused for
    /// [`PAUSE`]. Returns whether it just did, so the screen changes.
    pub fn lift_guard(&mut self, now: Instant) -> bool {
        match self.guard {
            Some(t) if now.saturating_duration_since(t) >= PAUSE => {
                self.approvals.delay_until(t + PAUSE);
                self.guard = None;
                true
            }
            _ => false,
        }
    }

    /// Whether the oldest prompt takes no answer yet: it is still to be drawn, or waits for
    /// the person to pause.
    fn guarded(&self, read: Instant) -> bool {
        self.approvals.too_early(read) || self.pausing(read)
    }

    // A late key or paste restarts the next question's pause, but must
    // leave a restored reason field or scope ready for its own input.
    fn withdrawn_input(&mut self, read: Instant, now: Instant) -> bool {
        let withdrawn = self.approvals.withdrawn_key(read);
        if withdrawn && !self.approvals.is_empty() && self.prompt == PromptInput::Choosing {
            self.guard = Some(now);
        }
        withdrawn
    }

    pub(crate) fn pausing(&self, now: Instant) -> bool {
        self.guard
            .is_some_and(|t| now.saturating_duration_since(t) < PAUSE)
    }

    pub(crate) fn approval_enter_blocked(&self, read: Instant) -> bool {
        self.after_answer.blocks(read) || self.after_folder.blocks(read)
    }

    /// The frame just drawn reached the terminal: the question it shows can be answered.
    pub fn frame_drawn(&mut self) {
        self.slash.drawn();
        self.after_answer.drawn();
        if self.landings.open() && self.showing_card() {
            self.after_folder = AfterAnswer::WaitingForFrame;
        } else {
            self.after_folder.drawn();
        }
        // A card or a list covers the draft.
        if !self.showing_card() && self.overlay_rows().is_none() {
            self.after_return.drawn();
        }
        self.approvals.drawn();
        if matches!(self.prompt, PromptInput::Lasting { .. }) && !self.approvals.scope_clipped.get()
        {
            self.scope_from.get_or_insert_with(Instant::now);
        } else {
            self.scope_from = None;
        }
        let prompt = !self.approvals.is_empty();
        if let Some(dialog) = &mut self.quit_dialog {
            dialog.drawn = !prompt;
        }
        self.landings.drawn();
    }

    /// The window changed size or could not be drawn in: the questions that cost money or
    /// send code somewhere new are answered only after they are drawn again.
    pub fn disarm(&mut self) {
        self.slash.disarm();
        self.landings.disarm();
        self.scope_from = None;
        self.plan_prompt.confirm_drawn = false;
        if let Some(warning) = &mut self.warning {
            warning.drawn = false;
        }
    }

    /// The frame that shows what the keys act on is held back: no answer until a pause after
    /// it.
    pub fn hold_answers(&mut self) {
        self.keys_back = Some(Instant::now());
    }

    fn prompt_shown(&mut self, now: Instant) {
        // A key for the plan row can already be on its way to this prompt.
        if self.plan_prompt.in_front() || typing(self.last_key, now) {
            self.guard = Some(now);
        }
        self.plan_prompt.leave_front();
        self.landings.clear_focus();
        // A late or doubled answer to this prompt must not answer the question under it.
        self.landings.close_question();
        if quiet_long_enough(self.last_key, now) {
            self.bell = true;
        }
    }

    /// The first No is final. Tab starts a refusal with an optional reason.
    fn prompt_key(&mut self, key: KeyEvent, ctrl: bool, read: Instant) {
        let plain = KeyModifiers::SHIFT.contains(key.modifiers);
        if let PromptInput::Comment(editor) = &mut self.prompt {
            match key.code {
                KeyCode::Enter if plain => {
                    let comment = editor.text().trim().to_owned();
                    if let Some(scanner) = &self.scanner
                        && let Err(e) = check_input(scanner, &comment)
                    {
                        self.notice = Some(format!("not sent: {e}"));
                        return;
                    }
                    let comment = (!comment.is_empty()).then_some(comment);
                    self.answer(Answer::No { comment });
                }
                KeyCode::Esc if self.callers_changed_in_comment => self.show_changed_choices(),
                KeyCode::Esc => self.prompt = PromptInput::Choosing,
                KeyCode::Char('u') if ctrl => editor.clear_to_start(),
                KeyCode::Char(c) if !ctrl => editor.insert(c),
                KeyCode::Backspace => editor.backspace(),
                KeyCode::Delete => editor.delete(),
                KeyCode::Left => editor.left(),
                KeyCode::Right => editor.right(),
                KeyCode::Home => editor.home(),
                KeyCode::End => editor.end(),
                _ => {}
            }
            return;
        }
        if !plain {
            return;
        }
        if let PromptInput::Lasting { session } = self.prompt {
            let switch = !self.approvals.session_only();
            let confirm = self.scope_from.is_some_and(|from| read >= from);
            match key.code {
                KeyCode::Enter if confirm => self.grant(session),
                KeyCode::Char('a' | 'A') if confirm && switch => self.grant(session),
                KeyCode::Tab if switch => {
                    self.prompt = PromptInput::Lasting { session: !session };
                    self.scope_from = None;
                    self.approvals.hidden();
                }
                KeyCode::Esc => self.prompt = PromptInput::Choosing,
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => self.answer(Answer::Yes),
            KeyCode::Char('a' | 'A') => match self.approvals.current() {
                Some(req) if self.approvals.offers_grant() => {
                    if req.asker == fusor_agent::Asker::Lead {
                        self.grant(false);
                    } else {
                        self.scope_from = None;
                        self.prompt = PromptInput::Lasting {
                            session: req.details.session_only,
                        };
                    }
                }
                _ => {}
            },
            KeyCode::Tab => {
                self.callers_changed_in_comment = false;
                self.prompt = PromptInput::Comment(Editor::default());
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => self.answer(Answer::No { comment: None }),
            _ => {}
        }
    }

    /// "Yes, don't ask again" for the prompt on screen: each asker joined on it gets its own
    /// scope, a task's widened to the session when `session` (Ruling T10).
    fn grant(&mut self, session: bool) {
        self.prompt = PromptInput::Choosing;
        self.notice = None;
        if let Some(req) = self.approvals.answer_each(|asker| Answer::YesRule {
            scope: scope_for(asker, session),
        }) {
            let whom = match (&req.asker, session) {
                (fusor_agent::Asker::Lead, _) | (_, true) => String::new(),
                (a, false) => format!(" in {}", crate::approvals::asker_task(a)),
            };
            use fusor_agent::ApprovalCoverage::{LeadOnly, Partial, Stripped, Unnamed};
            let note = match crate::approvals::coverage(&req) {
                LeadOnly { .. } => format!(
                    "allowed · the lead won't be asked again in the project root this session · {} will still ask",
                    crate::approvals::asker_task(&req.asker)
                ),
                Partial { covered, still_ask } => {
                    let mut note = format!(
                        "allowed, and not asked again{whom} for {}",
                        covered.join(", ")
                    );
                    if !still_ask.is_empty() {
                        note.push_str(&format!(" · still asks for {}", still_ask.join(", ")));
                    }
                    note
                }
                Unnamed | Stripped => format!("allowed{whom} · some commands may still ask"),
                _ => format!("allowed, and not asked again{whom}"),
            };
            self.permission_note(&req, &note);
        }
        self.answered_prompt();
    }

    /// Answers the prompt on screen, and notes the answer under it in the transcript.
    fn answer(&mut self, answer: Answer) {
        self.prompt = PromptInput::Choosing;
        self.notice = None;
        let note = match &answer {
            Answer::Yes => "allowed".to_owned(),
            Answer::YesRule { .. } => "allowed, and not asked again".to_owned(),
            Answer::No { comment: None } => "denied".to_owned(),
            Answer::No { comment: Some(c) } => format!("denied: {c}"),
        };
        // A lead call will print the refusal with its result. The lead
        // can also have joined a question a sidekick asked first.
        let lead_result = std::cell::Cell::new(false);
        let req = if matches!(answer, Answer::No { .. }) && self.tools.is_running() {
            self.approvals.answer_each(|asker| {
                if matches!(asker, fusor_agent::Asker::Lead) {
                    lead_result.set(true);
                }
                answer.clone()
            })
        } else {
            self.approvals.answer(answer)
        };
        if let Some(req) = req
            && !lead_result.get()
            // Only the journal can say whether the answer was still applicable.
            && !(req.tool == "Merge" && matches!(req.asker, fusor_agent::Asker::Runtime {..}))
        {
            self.permission_note(&req, &note);
        }
        self.answered_prompt();
    }

    fn permission_note(&mut self, req: &ApprovalRequest, note: &str) {
        let scanner = self
            .scanner
            .as_deref()
            .cloned()
            .unwrap_or_else(Scanner::empty);
        let row = self
            .tools
            .permission(req, note, &scanner)
            .unwrap_or_else(|| {
                let text = format!("  {note} · {} {}", req.tool, first_line(&subject(req)));
                Row::new(
                    Kind::Note,
                    crate::delegation::shown_text(&text, Some(&scanner)),
                )
            });
        self.transcript.block([row]);
    }

    fn answered_prompt(&mut self) {
        if self.approvals.is_empty() {
            self.after_answer = AfterAnswer::WaitingForFrame;
        } else {
            self.prompt_shown(Instant::now());
        }
    }

    /// Pasted text goes into the editor as typed text, its newlines kept; nothing is sent.
    /// Into a prompt's comment it goes on one line.
    #[cfg(test)]
    pub fn on_paste(&mut self, text: &str) {
        self.on_paste_at(text, Instant::now());
    }

    pub(crate) fn on_paste_at(&mut self, text: &str, read: Instant) {
        // A paste is typing: a prompt that appears next, or one waiting for a pause, waits on.
        let now = Instant::now();
        self.last_key = Some(now);
        if self.landings.open() || self.after_folder.blocks(read) {
            return;
        }
        // Input arrives in read order, so an open reason still belongs to the
        // question the paste was read on, even across a blank frame.
        let commenting = matches!(self.prompt, PromptInput::Comment(_));
        if !commenting {
            if self.withdrawn_input(read, now) {
                return;
            }
            if self.guarded(read) {
                self.guard = Some(now);
            }
        }
        self.plan_prompt.leave_front();
        if self.overlay_open() && !commenting {
            return;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if let PromptInput::Comment(editor) = &mut self.prompt {
            editor.paste(&text.replace('\n', " "));
            return;
        }
        // Over a prompt it goes into the draft, which waits behind it.
        self.files.close();
        self.slash = Default::default();
        self.editor.paste(&text);
    }

    /// Puts messages that were not sent back into the editor, before any draft.
    fn give_back(&mut self, texts: &[String]) {
        self.files.close();
        self.slash = Default::default();
        self.editor.prepend_messages(texts);
        self.after_return = AfterAnswer::WaitingForFrame;
    }

    /// Keep the status line and `/status` on the same model and window.
    fn show_model(&mut self, model: ModelRef) {
        if let Some(ctl) = &mut self.ctl {
            self.status.window = ctl
                .switch
                .prices()
                .lookup_ref(&model)
                .and_then(|p| p.context_window);
            self.status.model.clone_from(&model.model);
            ctl.model = model;
        }
    }

    /// The lead has not finished the person's request. At a plan stop it is idle, but
    /// what it sends next continues that request.
    pub(crate) fn request_open(&self) -> bool {
        self.busy || self.plan_prompt.lead_paused().is_some()
    }

    /// A task can wake the lead after EndTurn. The inbox can also be
    /// ahead of the screen, so check for queued live events last.
    /// Returns whether it closed a turn, so the screen changes.
    pub(crate) fn close_if_idle(&mut self, live: &mpsc::UnboundedReceiver<LiveEvent>) -> bool {
        let over =
            !self.busy && self.last_response.is_some() && self.steer.idle() && live.is_empty();
        if over {
            self.close_turn();
        }
        over
    }

    fn close_turn(&mut self) {
        let times = self.turn_started.take().zip(self.last_response.take());
        self.transcript.completed(times);
    }

    pub fn on_live(&mut self, ev: LiveEvent) {
        match ev {
            LiveEvent::TextDelta(t) => self.transcript.delta(&t),
            // A reviewed block can arrive after its TurnDone.
            LiveEvent::Released { text, ts } => {
                self.last_response = Some(ts);
                self.transcript.delta(&text);
                self.transcript.block_done();
                self.transcript.attempt_done();
            }
            LiveEvent::BlockDone => self.transcript.block_done(),
            LiveEvent::Retrying(class) => self.transcript.retrying(&class),
            LiveEvent::ToolCall {
                id,
                name,
                input,
                decision,
                before,
                existing,
                ..
            } => {
                // An asked file change's prompt showed its diff.
                let asked = matches!(decision, Decision::Ask { .. });
                self.transcript.tool_started(&name, asked);
                self.tools
                    .start(&id, &name, input, (before, existing), &decision, &self.cwd);
            }
            LiveEvent::ToolResult {
                id,
                content,
                is_error,
                ..
            } => {
                self.transcript
                    .tool_result(&mut self.tools, &id, is_error, content, None);
            }
            LiveEvent::SkillActive { name, tools } => {
                let text = format!("{name}, without asking: {tools}");
                self.transcript.under(text);
            }
            LiveEvent::SpendChanged => {}
            LiveEvent::CriticNotice(notice) => {
                if let Some(note) = crate::delegation::critic(&notice) {
                    self.transcript
                        .block([note.draw(&self.palette(), self.scanner.as_deref())]);
                } else {
                    self.transcript.aside_note(&notice);
                }
            }
            LiveEvent::CriticCleared { critic, lead } => {
                crate::commands::critic_cleared(self, &critic, &lead);
            }
            LiveEvent::SnapshotUnavailable => {
                self.transcript.aside_note(fusor_agent::changes::FALLBACK)
            }
            LiveEvent::Context(reading) => self.status.context = Some(reading),
            // This accounts for a model response before its tools execute. Only
            // the end of the person's turn closes a run of tool-only responses.
            LiveEvent::TurnDone { ts, .. } => {
                self.last_response = Some(ts);
                self.has_answered = true;
                self.transcript.attempt_done();
            }
            // "Would stop here": the lead is idle unless a message is already waiting for it.
            LiveEvent::Paused(why @ (Pause::EndTurn | Pause::PlanStopped(_))) => {
                let queued = self.steer.will_resume();
                if why == Pause::EndTurn
                    && !queued
                    && self.send_after.is_none()
                    && !self.steer.supervised
                {
                    self.close_turn();
                } else {
                    self.transcript.finish();
                }
                self.interrupting = false;
                if let Some(text) = self.send_after.take() {
                    // The turn ended before the send-now's interrupt reached it: that fire
                    // is pending, and must not end the replacement's turn.
                    self.interrupt.clear();
                    self.send(text);
                } else if !queued {
                    self.busy = false;
                    // An Esc that reached no turn was for the one just over.
                    self.interrupt.clear();
                }
                // Otherwise the queued messages are the lead's next.
                if let Pause::PlanStopped(class) = why {
                    self.turn_started = None;
                    self.last_response = None;
                    self.lead_stopped(class);
                }
            }
            // The lead got them: it works on them, whether it took them at a tool boundary or
            // as it waited.
            LiveEvent::HumanSent { texts, ts } => {
                // Neither steering nor a task wake starts the clock over.
                self.turn_started.get_or_insert(ts);
                for text in texts {
                    self.show_sent(&text);
                }
                self.steer.resumed();
                self.busy = true;
            }
            LiveEvent::Paused(Pause::Interrupted) if self.delegating => {
                self.turn_started = None;
                self.last_response = None;
                self.transcript.interrupted();
                self.interrupting = false;
                self.interrupt.clear();
                self.steer.resumed();
                // Keep the replacement after any messages already queued for the lead.
                if let Some(text) = self.send_after.take() {
                    self.steer.push(text);
                }
                self.busy = self.steer.will_resume();
            }
            LiveEvent::Paused(Pause::Interrupted) => {
                self.turn_started = None;
                self.last_response = None;
                self.transcript.interrupted();
                self.busy = false;
                self.interrupting = false;
                // A second Esc for this turn interrupts nothing after it.
                self.interrupt.clear();
                self.steer.resumed();
                // What the lead did not take goes back to the editor, before any draft
                // (Ruling T7).
                let back = self.steer.take_back();
                if !back.is_empty() {
                    self.give_back(&back);
                }
                if let Some(text) = self.send_after.take() {
                    self.send(text);
                }
            }
            // Other pauses have no corresponding end-of-turn record in the log.
            LiveEvent::Paused(_) => self.transcript.block_done(),
            // A new turn: the person's messages, or a task's result, resumed the lead.
            LiveEvent::Resumed => {
                self.last_response = None;
                if let Some(cause) = self.plan_prompt.lead_paused()
                    && self.notice == Some(self.plan_prompt.notice(cause))
                {
                    self.notice = None;
                }
                self.plan_prompt.on_lead_resumed();
                self.busy = true;
            }
            // The supervisor refused them: back to the editor, before any draft, with why.
            LiveEvent::Refused {
                texts,
                reason,
                waiting,
                more,
            } => {
                self.give_back(&texts);
                let why = format!("not sent: {reason}");
                if self.plan_prompt.lead_paused().is_some() {
                    // The plan stop takes the notice back.
                    self.transcript.aside_note(&why);
                }
                self.notice = Some(why);
                if !more {
                    // No message follows to end the resume they were taken for.
                    self.steer.resumed();
                }
                if waiting {
                    self.turn_started = None;
                    self.last_response = None;
                    self.interrupting = false;
                    self.interrupt.clear();
                    self.busy = self.steer.will_resume();
                    if let Some(text) = self.send_after.take() {
                        self.send(text);
                    }
                }
            }
            LiveEvent::ModelSwitched { from, to, undone } => {
                let destination = Destination::of(&to);
                let crosses = destination != Destination::of(&from);
                let mut line = if let Some(class) = &undone {
                    // What to fix, from the class alone: none of the provider's text.
                    let why = match class {
                        ErrorClass::Invalid => "refused the request as invalid",
                        ErrorClass::ContextOverflow => {
                            "refused the conversation as too long for its window"
                        }
                        ErrorClass::Auth => "refused the key",
                        ErrorClass::CreditsExhausted => "has no credit",
                        ErrorClass::RetiredModel => "does not offer that model",
                        ErrorClass::SpendCap => "has reached its spend limit",
                        ErrorClass::SignInEnded => "ended the sign-in",
                        ErrorClass::PlanLimit => "has reached the plan's limit",
                        // The session retries these, and never undoes a change for one.
                        ErrorClass::Overloaded
                        | ErrorClass::Dropped
                        | ErrorClass::RateLimited { .. } => "refused the request",
                    };
                    format!("model: back to {to}. {from} {why}.")
                } else if self
                    .ctl
                    .as_ref()
                    .is_some_and(|ctl| ctl.auto_compact && (ctl.compact_at)(&to).is_none())
                {
                    // What a launch on this model says.
                    format!(
                        "model: now {to}. Compaction is off: its context window is unknown; \
                         add `context_window` to its entry in ~/.fusor/prices.json"
                    )
                } else {
                    format!("model: now {to}")
                };
                if crosses {
                    let sent = models::sent_to(&destination);
                    if undone.is_some() {
                        line.push_str(&format!(" This conversation is sent to {sent} again."));
                    } else {
                        line.push_str(&format!(". This conversation is now sent to {sent}."));
                    }
                    if let Some(warning) = &mut self.warning {
                        warning.reset();
                    }
                }
                // Choosing the first model again sets it in this session. An automatic
                // undo, on the other hand, restores its original setting.
                if undone.is_none()
                    && let Some(ctl) = &mut self.ctl
                    && ctl.first_lead.as_ref() == Some(&to)
                {
                    ctl.first_lead = None;
                }
                // Events arrive in order, each with the session's model at that moment.
                self.show_model(to);
                self.transcript.aside_note(&line);
                models::close_answered(self);
            }
            LiveEvent::ModelSwitchDropped {
                to,
                kept,
                size,
                limit,
                why,
            } => {
                self.show_model(kept);
                let reason = match why {
                    SwitchDrop::NoProvider => {
                        "No client was built for its provider; choose it again.".into()
                    }
                    SwitchDrop::TooLarge => {
                        format!("The conversation is about {size} tokens and its limit is {limit}.")
                    }
                    SwitchDrop::StillTooLarge => format!(
                        "The conversation is about {size} tokens and its limit is {limit} even after compacting."
                    ),
                    SwitchDrop::CompactionFailed => {
                        "The conversation could not be compacted first.".into()
                    }
                    SwitchDrop::Unconfirmed => format!(
                        "The model in use changed after you chose it, so it would now send \
                         this conversation somewhere you were not asked about. Choose {} \
                         again to be asked.",
                        models::name(&to)
                    ),
                };
                self.transcript
                    .aside_note(&format!("model: not changed to {to}. {reason}"));
                models::close_answered(self);
            }
            // The summary itself is never shown: it is not the lead's answer to anyone.
            LiveEvent::CompactionStarted { reason } => self.transcript.note(match reason {
                CompactionReason::Threshold => "Compacting the conversation…",
                CompactionReason::Overflow => {
                    "Compacting the conversation: the last request did not fit…"
                }
                CompactionReason::Requested => {
                    "Compacting the conversation before the model change…"
                }
            }),
            LiveEvent::CompactionInstalled(reading) => {
                self.status.context = Some(reading);
                self.transcript.note("Conversation compacted");
            }
            LiveEvent::CompactionDone { accepted: true } => {
                self.transcript.note("Conversation compacted")
            }
            LiveEvent::CompactionDone { accepted: false } => self
                .transcript
                .aside_note("Compaction did not finish; kept the full history"),
            LiveEvent::RateLimitWait { provider, until } => self
                .transcript
                .rate_limit_wait(&fusor_agent::live::wait_line(provider, until)),
        }
    }

    /// Enter queues a prompt while the lead works. Ctrl+Enter or Ctrl+X
    /// Ctrl+S interrupts first and delivers the replacement after the pause.
    fn submit(&mut self, interrupt: bool) {
        if self.busy && interrupt && self.send_after.is_some() {
            self.notice = Some("a message is already waiting for the interrupt".into());
            return;
        }
        let Some(text) = self.checked() else {
            return;
        };
        // Snapshot at submission, before saving history or waiting for the
        // lead. A later delivery must not dismiss a newly finished task.
        if let Some(sup) = self.ctl.as_ref().and_then(|ctl| ctl.sup.as_ref()) {
            self.panel
                .update(sup.task_rows(), std::time::SystemTime::now());
        }
        self.history.push(&text, &mut self.editor);
        if !self.busy {
            if !self.send(text) {
                return;
            }
        } else if interrupt {
            self.send_after = Some(text);
            self.interrupt();
        } else {
            self.steer.push(text);
        }
        self.panel.prompt_sent();
    }

    /// The editor's message, if it can be sent: a `/` command runs instead, nothing is sent
    /// once quitting or once the run is ending (it stays in the editor), and a message with a known secret stays in
    /// the editor with the reason (Ruling T5).
    fn checked(&mut self) -> Option<String> {
        let text = self.editor.text().trim();
        if text.is_empty() {
            return None;
        }
        if text.starts_with('/') {
            // A command, never a message: it goes into the history, so Up recalls it.
            let text = text.to_owned();
            if !commands::runs_extension(self, &text) {
                self.history.push(&text, &mut self.editor);
                commands::run(self, &text);
                return None;
            }
            // The session runs it. Without the spaces before it, as with any command.
            let typed = self.editor.message().trim_start().to_owned();
            return self.sendable(typed);
        }
        let text = self.editor.message().to_owned();
        self.sendable(text)
    }

    pub(crate) fn command_row(&self, line: &str) -> Row {
        let text = Typed::Command.show(line, self.scanner.as_deref());
        Row::new(Kind::Command, format!("› {text}"))
    }

    pub(crate) fn skill_row(&self, line: &str) -> Row {
        Row {
            kind: Kind::Prompt,
            ..self.command_row(line)
        }
    }

    fn sendable(&mut self, text: String) -> Option<String> {
        if self.quitting || self.ending {
            self.notice = Some("not sent: the session is ending".into());
            return None;
        }
        if let Some(scanner) = &self.scanner
            && let Err(e) = check_input(scanner, &text)
        {
            self.notice = Some(format!("not sent: {e}"));
            return None;
        }
        self.notice = None;
        Some(text)
    }

    /// A second Ctrl+C asked to cancel the tasks while the run ends: taken once.
    pub fn take_cancel_asked(&mut self) -> bool {
        std::mem::take(&mut self.cancel_asked)
    }

    /// Ends the session at its next stop. Messages still queued for the lead are dropped,
    /// and the transcript says so.
    pub(crate) fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        let mut dropped = self.steer.take_back().len();
        dropped += usize::from(self.send_after.take().is_some());
        match dropped {
            0 => {}
            1 => self
                .transcript
                .aside_note("1 queued message not sent: you quit"),
            n => self
                .transcript
                .aside_note(&format!("{n} queued messages not sent: you quit")),
        }
        let _ = self.user.send(UserInput::Quit);
        // The supervisor can cancel the tasks only once the lead stops and takes Quit.
        if self.end_choice == Some(fusor_supervisor::RunEnd::Interrupted) {
            self.interrupt();
        }
    }

    /// A message queued for the lead, as one sent while it works is.
    #[cfg(test)]
    pub(crate) fn steer_for_test(&self, text: &str) {
        self.steer.push(text.to_owned());
    }

    /// As if the person had not pressed a key for [`PAUSE`].
    #[cfg(test)]
    pub(crate) fn pause(&mut self) {
        self.age(PAUSE);
        self.landings.pause();
    }

    /// As if `by` had passed since every key and every prompt so far.
    #[cfg(test)]
    pub(crate) fn age(&mut self, by: Duration) {
        let back = |t: Instant| t.checked_sub(by).unwrap_or(t);
        self.last_key = self.last_key.map(back);
        self.guard = self.guard.map(back);
        self.closed_by = self.closed_by.map(|(t, code, ctrl)| (back(t), code, ctrl));
        self.keys_back = self.keys_back.map(back);
    }

    /// Draw as on another terminal, whatever this one is.
    #[cfg(test)]
    pub(crate) fn set_colours(&mut self, enabled: bool, true_colour: bool, light: bool) {
        self.colour_enabled = enabled;
        self.true_colour = true_colour;
        self.light_background = light;
        let colours = self.palette();
        self.transcript = Transcript::with_scanner(colours, self.scanner.as_deref());
        self.tools = ToolRows::new(colours, self.scanner.as_deref());
    }

    /// As if the person had been away from the keys long enough for the bell.
    #[cfg(test)]
    pub(crate) fn away(&mut self) {
        self.last_key = None;
        self.guard = None;
    }

    pub(crate) fn showing_card(&self) -> bool {
        self.approvals.current().is_some()
            || (self.landings.open() && self.quit_dialog.is_none() && self.overlay_rows().is_none())
    }

    pub(crate) fn live_card(&self) -> Option<crate::card::Card> {
        if !self.showing_card() {
            return None;
        }
        self.card().or_else(|| self.folder_card())
    }

    /// State and keyboard hints that replace the lead's status and spark.
    pub(crate) fn status_hints(&self) -> Option<&'static [Hint]> {
        if self.approvals.current().is_some() {
            return Some(match self.prompt {
                _ if self.pausing(Instant::now()) => &[
                    ("", &[("", "(keys active in a moment)")]),
                    ("", &[("", "Wait")]),
                ],
                PromptInput::Choosing => &[("Waiting for your answer", &[]), ("Waiting", &[])],
                PromptInput::Comment(_) => &[
                    (
                        "",
                        &[
                            ("", "Type why, "),
                            ("Enter", " sends · "),
                            ("Esc", " goes back"),
                        ],
                    ),
                    ("", &[("Enter", " sends · "), ("Esc", " back")]),
                    ("", &[("Esc", " back")]),
                ],
                PromptInput::Lasting { .. } if self.approvals.scope_clipped.get() => {
                    if self.approvals.session_only() {
                        &[("", &[("Esc", " back")])]
                    } else {
                        &[
                            ("", &[("Tab", " scope · "), ("Esc", " back")]),
                            ("", &[("Esc", " back")]),
                        ]
                    }
                }
                PromptInput::Lasting { .. } if self.approvals.session_only() => &[
                    (
                        "",
                        &[
                            ("Enter", " allows for this session · "),
                            ("Esc", " goes back"),
                        ],
                    ),
                    ("", &[("Enter", " yes · "), ("Esc", " back")]),
                    ("", &[("Esc", " back")]),
                ],
                PromptInput::Lasting { .. } => &[
                    (
                        "Don't ask again",
                        &[
                            ("", " · "),
                            ("Enter", " sends · "),
                            ("Tab", " changes the scope · "),
                            ("Esc", " goes back"),
                        ],
                    ),
                    (
                        "",
                        &[("Tab", " scope · "), ("Enter", " yes · "), ("Esc", " back")],
                    ),
                    (
                        "",
                        &[("Tab", " scope "), ("Enter", " yes "), ("Esc", " back")],
                    ),
                    ("", &[("Enter", " yes · "), ("Esc", " back")]),
                    ("", &[("Esc", " back")]),
                ],
            });
        }
        if let Some(s) = crate::quit::state(self) {
            return Some(s);
        }
        if self.landings.open() {
            return Some(&[("Waiting for your answer", &[]), ("Waiting", &[])]);
        }
        if self.plan_prompt.in_front() {
            return Some(&[
                (
                    "ChatGPT plan",
                    &[("", " · choose a letter · "), ("Esc", " not now")],
                ),
                ("", &[("Esc", " not now")]),
            ]);
        }
        if self.files.open() {
            return Some(&[
                (
                    "",
                    &[
                        ("↑↓", " select · "),
                        ("Tab", " or "),
                        ("Enter", " inserts · "),
                        ("Esc", " closes"),
                    ],
                ),
                (
                    "",
                    &[
                        ("↑↓", " pick "),
                        ("Tab", "/"),
                        ("Enter", " add "),
                        ("Esc", " back"),
                    ],
                ),
                (
                    "",
                    &[("Tab", "/"), ("Enter", " insert · "), ("Esc", " close")],
                ),
                ("", &[("Tab", " add · "), ("Esc", " close")]),
                ("", &[("Esc", " close")]),
            ]);
        }
        None
    }

    /// Whether the status line's state is a question the person has to answer.
    pub(crate) fn asking(&self) -> bool {
        self.approvals.current().is_some()
            || self.quit_dialog.is_some()
            || self.landings.open()
            || (self.end_choice.is_none() && self.plan_prompt.in_front())
    }

    pub fn shows_spark(&self) -> bool {
        self.busy && self.status_hints().is_none() && self.landings.waiting().next().is_none()
    }
}

/// What a first Ctrl+C on an empty or hidden draft says while idle.
const QUIT_AGAIN: &str = "press Ctrl+C again to quit";

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread")]
async fn closing_row_waits_until_the_sidekick_and_lead_finish() {
    use crate::panel::tests::{brief, call, delegate, delegating, fixture, report};
    use crate::tests::{chat, end, has};
    use fusor_agent::{FakeProvider, HeldProvider};
    use fusor_protocol::task::TaskKind;

    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("waiting"), end("found it")]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "r1",
        "Report",
        report("found"),
    )]));
    let (launch, _) = delegating(
        &fx,
        Arc::new(FakeProvider::new(script)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(launch);
    c.send("look it up");
    let start = Timestamp::now() - time::SignedDuration::seconds(5);
    c.app.turn_started = Some(start);
    c.idle().await;
    assert!(has(&c.committed(), "● waiting"));
    assert!(!has(&c.committed(), "✦ Done"));
    let replay = |id| {
        let mut log = fx.store.read_log(&id).unwrap();
        let prompt = log
            .iter_mut()
            .find(|r| matches!(r.event, fusor_protocol::LogEvent::HistoryMessage { .. }))
            .unwrap();
        prompt.ts = start;
        crate::resume::transcript_tail(&log, &fx.user, &Scanner::empty(), &Palette::default())
            .into_iter()
            .filter(|row| row.text.starts_with("✦ Done"))
            .map(|r| r.text)
            .collect::<Vec<_>>()
    };
    assert!(replay(c.id).is_empty());
    sidekick.release();
    c.pump_until(|c| has(&c.committed(), "● found it") && has(&c.committed(), "✦ Done"))
        .await;
    let rows = c.committed().join("\n");
    assert_eq!(rows.matches("✦ Done").count(), 1);
    let log = fx.store.read_log(&c.id).unwrap();
    let answer = log
        .iter()
        .rev()
        .find(|r| matches!(r.event, fusor_protocol::LogEvent::ModelTurn { .. }))
        .unwrap();
    let seconds = (answer.ts - start).whole_seconds();
    assert!(rows.contains(&format!("✦ Done in {seconds}s")), "{rows}");
    assert_eq!(replay(c.id), [format!("✦ Done in {seconds}s")]);
    c.quit().await;
}
