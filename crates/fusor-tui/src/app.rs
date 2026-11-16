//! The chat's state: the transcript, the editor and the status, changed by keys and by the
//! session's live events.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fusor_agent::{Answer, Answered, ApprovalRequest, LiveEvent, Pause, check_input};
use fusor_protocol::CompactionReason;
use fusor_secrets::Scanner;
use tokio::sync::{mpsc, oneshot};

use crate::approvals::{ApprovalQueue, PAUSE, lasting_choice, quiet_long_enough, subject, typing};
use crate::chat_inbox::UserInput;
use crate::editor::Editor;
use crate::transcript::{Transcript, tool_label};

/// What a key asks of the session beyond the app's own state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    /// Stop the session now: Ctrl+C while it works.
    Cancel,
}

/// How far the person is in answering the prompt on screen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PromptInput {
    /// Nothing chosen yet.
    #[default]
    Choosing,
    /// No is chosen: Enter sends it, Tab adds a comment.
    No,
    /// No, with a comment being typed.
    Comment(Editor),
}

/// The chat's state.
pub struct App {
    pub transcript: Transcript,
    pub editor: Editor,
    /// A one-line message under the transcript, such as why a message was not sent.
    pub notice: Option<String>,
    /// Whether the lead is working on a message.
    pub busy: bool,
    /// Messages sent while the lead works, which it takes as soon as it stops; shown in the
    /// transcript then, so they never split its answer.
    queued: std::collections::VecDeque<String>,
    /// A quit was sent: the session ends at its next stop.
    pub quitting: bool,
    /// The status line's fixed part: model, effort and delegation.
    pub status: String,
    /// The approval prompts, the oldest on screen.
    pub approvals: ApprovalQueue,
    /// How the person is answering the prompt on screen.
    pub prompt: PromptInput,
    /// When the person last pressed a key.
    last_key: Option<Instant>,
    /// Set when a prompt appears while the person types: until they pause for [`PAUSE`]
    /// after this instant, their keys go to the draft and answer nothing.
    guard: Option<Instant>,
    /// Ring the terminal's bell at the next draw.
    pub bell: bool,
    scanner: Option<Arc<Scanner>>,
    user: mpsc::UnboundedSender<UserInput>,
    cwd: PathBuf,
}

impl App {
    pub fn new(
        status: String,
        scanner: Option<Arc<Scanner>>,
        user: mpsc::UnboundedSender<UserInput>,
        cwd: PathBuf,
    ) -> Self {
        Self {
            transcript: Transcript::default(),
            editor: Editor::default(),
            notice: None,
            busy: false,
            queued: Default::default(),
            quitting: false,
            status,
            approvals: ApprovalQueue::default(),
            prompt: PromptInput::default(),
            last_key: None,
            guard: None,
            bell: false,
            scanner,
            user,
            cwd,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let now = Instant::now();
        self.last_key = Some(now);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.busy && ctrl && key.code == KeyCode::Char('c') {
            return Action::Cancel;
        }
        if self.guarded(now) && self.approvals.current().is_some() {
            // Typing goes on into the draft, and the pause starts again.
            self.guard = Some(now);
            match key.code {
                KeyCode::Char(c) if !ctrl => self.editor.insert(c),
                KeyCode::Backspace => self.editor.backspace(),
                _ => {}
            }
            return Action::None;
        }
        if self.approvals.current().is_some() {
            self.prompt_key(key, ctrl);
            return Action::None;
        }
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if self.editor.is_empty() {
                    self.quit();
                } else {
                    self.editor.take();
                    self.notice = None;
                }
            }
            KeyCode::Char('d') if ctrl => {
                if self.editor.is_empty() {
                    self.quit();
                }
            }
            KeyCode::Char('a') if ctrl => self.editor.home(),
            KeyCode::Char('e') if ctrl => self.editor.end(),
            KeyCode::Char('u') if ctrl => self.editor.clear_to_start(),
            KeyCode::Char(c) if !ctrl => self.editor.insert(c),
            KeyCode::Enter => self.submit(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            _ => {}
        }
        Action::None
    }

    /// An approval request: queued, and shown when it is the oldest. The bell rings when a
    /// prompt appears and the person has not typed for a while; one that appears while they
    /// type waits for them to pause.
    pub fn on_request(&mut self, req: ApprovalRequest, waiter: oneshot::Sender<Answered>) {
        if self.approvals.push(req, waiter) {
            self.prompt_shown(Instant::now());
        }
    }

    /// Withdraws the prompts nobody waits on any more. Returns whether anything changed on
    /// screen. Another prompt in place of the one on screen starts afresh.
    pub fn withdraw(&mut self) -> bool {
        let w = self.approvals.prune();
        if w.on_screen {
            self.prompt = PromptInput::Choosing;
            self.guard = None;
            if self.approvals.current().is_some() {
                self.prompt_shown(Instant::now());
            }
        }
        w.any
    }

    /// Lets the prompt on screen take its answer keys once the person has paused for
    /// [`PAUSE`]. Returns whether it just did, so the screen changes.
    pub fn lift_guard(&mut self, now: Instant) -> bool {
        match self.guard {
            Some(t) if now.saturating_duration_since(t) >= PAUSE => {
                self.guard = None;
                true
            }
            _ => false,
        }
    }

    /// Whether the prompt on screen is still waiting for the person to pause.
    fn guarded(&self, now: Instant) -> bool {
        self.guard
            .is_some_and(|t| now.saturating_duration_since(t) < PAUSE)
    }

    fn prompt_shown(&mut self, now: Instant) {
        if quiet_long_enough(self.last_key, now) {
            self.bell = true;
        }
        if typing(self.last_key, now) {
            self.guard = Some(now);
        }
    }

    /// Writes the prompt on screen in full above the live region, once, for a prompt too tall
    /// for it.
    pub fn announce_prompt(&mut self) {
        let Some(req) = self.approvals.current() else {
            return;
        };
        let card = vec![
            format!(
                "{} asks to run {}:",
                crate::approvals::asker_label(&req.asker),
                req.tool
            ),
            subject(req),
            format!("why: {}", req.reason),
            format!("in: {}", req.cwd.display()),
        ];
        if self.approvals.announce() {
            self.transcript.prompt_card(&card);
        }
    }

    /// A key while a prompt is on screen: `y` Yes, `a` Yes and don't ask again (a command
    /// only), `n` picks No, which Enter sends and Tab adds a comment to, and Esc denies.
    fn prompt_key(&mut self, key: KeyEvent, ctrl: bool) {
        if let PromptInput::Comment(editor) = &mut self.prompt {
            match key.code {
                KeyCode::Enter => {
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
                KeyCode::Esc => self.prompt = PromptInput::No,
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
        if ctrl {
            return;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => self.answer(Answer::Yes),
            KeyCode::Char('a' | 'A') => {
                if let Some(scope) = self.approvals.current().and_then(lasting_choice) {
                    self.answer(Answer::YesRule { scope });
                }
            }
            KeyCode::Char('n' | 'N') => self.prompt = PromptInput::No,
            KeyCode::Tab => self.prompt = PromptInput::Comment(Editor::default()),
            KeyCode::Enter if self.prompt == PromptInput::No => {
                self.answer(Answer::No { comment: None });
            }
            KeyCode::Esc => self.answer(Answer::No { comment: None }),
            _ => {}
        }
    }

    /// Answers the prompt on screen, and notes the answer under it in the transcript.
    fn answer(&mut self, answer: Answer) {
        self.prompt = PromptInput::Choosing;
        self.notice = None;
        let note = match &answer {
            Answer::Yes => "↳ allowed".to_owned(),
            Answer::YesRule { .. } => "↳ allowed, and not asked again".to_owned(),
            Answer::No { comment: None } => "↳ denied".to_owned(),
            Answer::No { comment: Some(c) } => format!("↳ denied: {c}"),
        };
        if let Some(req) = self.approvals.answer(answer) {
            self.transcript.note(&format!(
                "{note} · {} {}",
                req.tool,
                first_line(&subject(&req))
            ));
        }
        // The next prompt starts afresh: a held or repeated key answers nothing unread.
        if self.approvals.current().is_some() {
            self.prompt_shown(Instant::now());
        }
    }

    /// Pasted text goes into the editor as typed text, its newlines kept; nothing is sent.
    /// Into a prompt's comment it goes on one line.
    pub fn on_paste(&mut self, text: &str) {
        // A paste is typing: a prompt that appears next, or one waiting for a pause, waits on.
        let now = Instant::now();
        self.last_key = Some(now);
        if self.guarded(now) {
            self.guard = Some(now);
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if let PromptInput::Comment(editor) = &mut self.prompt {
            text.chars()
                .map(|c| if c == '\n' { ' ' } else { c })
                .for_each(|c| editor.insert(c));
            return;
        }
        // Over a prompt it goes into the draft, which waits behind it.
        for c in text.chars() {
            self.editor.insert(c);
        }
    }

    pub fn on_live(&mut self, ev: LiveEvent) {
        match ev {
            LiveEvent::TextDelta(t) => self.transcript.delta(&t),
            LiveEvent::BlockDone => self.transcript.block_done(),
            LiveEvent::Retrying => self.transcript.retrying(),
            LiveEvent::ToolCall {
                id, name, input, ..
            } => {
                let label = tool_label(&name, &input, &self.cwd);
                self.transcript.tool_call(&id, label);
            }
            LiveEvent::ToolResult {
                id,
                content,
                is_error,
            } => self.transcript.tool_result(&id, is_error, &content),
            LiveEvent::TurnDone { .. } => self.transcript.attempt_done(),
            // "Would stop here": the lead is idle unless a message is already waiting for it.
            // Nothing is drawn for the pause itself, since most pauses end the run at once.
            LiveEvent::Paused(Pause::EndTurn) => {
                self.transcript.block_done();
                match self.queued.pop_front() {
                    Some(text) => self.transcript.user(&text),
                    None => self.busy = false,
                }
            }
            LiveEvent::Paused(_) => {}
            // The summary itself is never shown: it is not the lead's answer to anyone.
            LiveEvent::CompactionStarted { reason } => self.transcript.note(match reason {
                CompactionReason::Threshold => "Compacting the conversation…",
                CompactionReason::Overflow => {
                    "Compacting the conversation: the last request did not fit…"
                }
            }),
            LiveEvent::CompactionDone { accepted } => self.transcript.note(if accepted {
                "Conversation compacted"
            } else {
                "Compaction did not finish; kept the full history"
            }),
            LiveEvent::RateLimitWait { provider, until } => self
                .transcript
                .rate_limit_wait(&fusor_agent::live::wait_line(provider, until)),
        }
    }

    /// Enter: `/quit` quits, another `/` command is refused, and a message is checked for
    /// known secrets and sent, or kept in the editor with the reason (Ruling T5).
    fn submit(&mut self) {
        let text = self.editor.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if text.starts_with('/') {
            match text.as_str() {
                "/quit" | "/exit" => {
                    self.editor.take();
                    self.quit();
                }
                _ => {
                    let name = text.split_whitespace().next().unwrap_or(&text);
                    self.notice = Some(format!(
                        "unknown command {name}; /quit is the only command in this build"
                    ));
                }
            }
            return;
        }
        if let Some(scanner) = &self.scanner
            && let Err(e) = check_input(scanner, &text)
        {
            self.notice = Some(format!("not sent: {e}"));
            return;
        }
        self.editor.take();
        self.notice = None;
        if self.user.send(UserInput::Message(text.clone())).is_err() {
            self.notice = Some("the session has ended".into());
            return;
        }
        if self.busy {
            self.queued.push_back(text);
        } else {
            self.transcript.user(&text);
            self.busy = true;
        }
    }

    fn quit(&mut self) {
        if !self.quitting {
            self.quitting = true;
            let _ = self.user.send(UserInput::Quit);
        }
    }

    /// As if the person had not pressed a key for [`PAUSE`].
    #[cfg(test)]
    pub(crate) fn pause(&mut self) {
        let back = |t: Instant| t.checked_sub(PAUSE).unwrap_or(t);
        self.last_key = self.last_key.map(back);
        self.guard = self.guard.map(back);
    }

    /// The status line's text.
    pub fn status_line(&self) -> String {
        if self.approvals.current().is_some() {
            let keys = match self.prompt {
                _ if self.guarded(Instant::now()) => "(keys active in a moment)",
                PromptInput::Choosing => "waiting for your answer",
                PromptInput::No => "No: Enter sends it · Tab adds a comment",
                PromptInput::Comment(_) => "type why, Enter sends · Esc goes back",
            };
            return format!("{keys} · {}", self.status);
        }
        let state = match (self.quitting, self.busy) {
            (true, true) => "quitting after this turn",
            (true, false) => "quitting",
            (false, true) => "working (Ctrl+C ends the session)",
            (false, false) => "ready (/quit to quit)",
        };
        format!("{state} · {}", self.status)
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}
