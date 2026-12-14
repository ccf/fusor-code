//! Quitting with live work (Ruling T13). With delegated tasks live or landings held,
//! `/quit`, `/clear`, `/resume`, Ctrl+D and a second Ctrl+C ask first: Park and quit (the
//! default), Wait, or Cancel the tasks. With nothing live the quit is immediate.

use crossterm::event::{KeyCode, KeyEvent};
use fusor_supervisor::RunEnd;

use crate::app::App;

/// What follows the session's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// `fusor` exits.
    Quit,
    /// `/clear`: a new session starts (Ruling T12).
    Clear,
    /// `/resume`: the session picker opens.
    Resume,
}

/// The dialog's choices, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The supervisor parks what is live and keeps landings held: `RunEnd::Quit`.
    Park,
    /// Back to the session.
    Wait,
    /// The supervisor cancels what is live: `RunEnd::Interrupted`.
    Cancel,
}

const CHOICES: [(Choice, &str); 3] = [
    (
        Choice::Park,
        "Park and quit: save tasks and keep landings held for `fusor --continue`",
    ),
    (Choice::Wait, "Wait: go back to the session"),
    (
        Choice::Cancel,
        "Cancel the tasks and quit: their work is dropped",
    ),
];

/// The open dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuitDialog {
    after: After,
    /// The highlighted choice's index in [`CHOICES`].
    selected: usize,
    /// What is live, as the panel showed it when the dialog opened.
    tasks: usize,
    held: usize,
}

impl QuitDialog {
    /// The highlighted row, counting the heading as row zero.
    pub fn selected_row(&self) -> usize {
        1 + self.selected
    }

    /// The dialog's rows: what is live, the choices with the highlighted one marked, the
    /// keys.
    pub fn lines(&self) -> Vec<String> {
        let mut what = Vec::new();
        if self.tasks > 0 {
            what.push(format!(
                "{} task{} still running",
                self.tasks,
                if self.tasks == 1 { " is" } else { "s are" }
            ));
        }
        if self.held > 0 {
            what.push(format!(
                "{} landing{} held",
                self.held,
                if self.held == 1 { " is" } else { "s are" }
            ));
        }
        let verb = match self.after {
            After::Quit => "quit",
            After::Clear => "clear",
            After::Resume => "switch sessions",
        };
        let mut out = vec![format!("{}. Before you {verb}:", what.join(" and "))];
        for (i, (_, label)) in CHOICES.iter().enumerate() {
            let mark = if i == self.selected { "›" } else { " " };
            out.push(format!("{mark} {label}"));
        }
        out.push("p park · w wait · c cancel · ↑↓ and Enter chooses · Esc waits".into());
        out
    }

    /// A key while the dialog is open: the choice it makes, if any.
    fn on_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Choice> {
        match key.code {
            // Ctrl+C here closes the dialog: the safe way out of a quit pressed by mistake.
            KeyCode::Char('c') if ctrl => Some(Choice::Wait),
            _ if ctrl => None,
            KeyCode::Char('p' | 'P') => Some(Choice::Park),
            KeyCode::Char('w' | 'W') | KeyCode::Esc => Some(Choice::Wait),
            KeyCode::Char('c' | 'C') => Some(Choice::Cancel),
            KeyCode::Up | KeyCode::BackTab => {
                self.selected = (self.selected + CHOICES.len() - 1) % CHOICES.len();
                None
            }
            KeyCode::Down | KeyCode::Tab => {
                self.selected = (self.selected + 1) % CHOICES.len();
                None
            }
            KeyCode::Enter => Some(CHOICES[self.selected].0),
            _ => None,
        }
    }
}

/// The person asked to end the session, `after` it: asks first when tasks are live or
/// landings held, and ends it at once otherwise.
pub(crate) fn request(app: &mut App, after: After) {
    if app.quitting {
        return;
    }
    if app.ending {
        app.notice = Some("the session is already ending".into());
        return;
    }
    let (tasks, held) = (app.panel.live(), app.landings.held_ids().len());
    if app.delegating && (tasks > 0 || held > 0) {
        app.quit_dialog = Some(QuitDialog {
            after,
            selected: 0,
            tasks,
            held,
        });
        return;
    }
    end(app, after, None);
}

/// A key while the dialog is open.
pub(crate) fn on_key(app: &mut App, key: KeyEvent, ctrl: bool) {
    let Some(d) = &mut app.quit_dialog else {
        return;
    };
    let after = d.after;
    match d.on_key(key, ctrl) {
        None => {}
        Some(Choice::Wait) => app.quit_dialog = None,
        Some(Choice::Park) => {
            app.quit_dialog = None;
            end(app, after, Some(RunEnd::Quit));
        }
        Some(Choice::Cancel) => {
            app.quit_dialog = None;
            end(app, after, Some(RunEnd::Interrupted));
        }
    }
}

/// Ends the session, then `after`; `why` is how the supervisor ends the run, `None` when
/// nothing was live.
fn end(app: &mut App, after: After, why: Option<RunEnd>) {
    crate::commands::stays_held(app);
    match after {
        After::Quit => {}
        After::Clear => app.cleared = true,
        After::Resume => app.resume = true,
    }
    app.end_choice = why;
    app.quit();
}

/// Ctrl+C after Park was chosen, while the session or the run is ending: Cancel instead.
/// Returns whether it took the key.
pub(crate) fn cancel_instead(app: &mut App) -> bool {
    if app.end_choice != Some(RunEnd::Quit) {
        return false;
    }
    app.end_choice = Some(RunEnd::Interrupted);
    app.cancel_asked = true;
    app.notice = Some("cancelling the tasks instead of parking them".into());
    true
}

/// The status line's state while the session or the run ends, if it is.
pub(crate) fn state(app: &App) -> Option<&'static str> {
    if app.quit_dialog.is_some() {
        return Some("quit? p park · w wait · c cancel");
    }
    if !app.ending {
        return None;
    }
    Some(match app.end_choice {
        Some(RunEnd::Quit) => {
            "parking the tasks; a merge in progress finishes first… (Ctrl+C cancels the tasks)"
        }
        Some(RunEnd::Interrupted) => "cancelling the tasks…",
        _ => "the session ended; stopping its tasks…",
    })
}

#[cfg(test)]
mod tests;
