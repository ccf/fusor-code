//! The chat's state: the transcript, the editor and the status, changed by keys and by the
//! session's live events.

use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fusor_agent::{LiveEvent, Pause, check_input};
use fusor_secrets::Scanner;
use tokio::sync::mpsc;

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
            scanner,
            user,
            cwd,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if self.busy {
                    return Action::Cancel;
                }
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

    /// Pasted text goes into the editor as typed text, its newlines kept; nothing is sent.
    pub fn on_paste(&mut self, text: &str) {
        for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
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

    /// The status line's text.
    pub fn status_line(&self) -> String {
        let state = match (self.quitting, self.busy) {
            (true, true) => "quitting after this turn",
            (true, false) => "quitting",
            (false, true) => "working (Ctrl+C ends the session)",
            (false, false) => "ready (/quit to quit)",
        };
        format!("{state} · {}", self.status)
    }
}
