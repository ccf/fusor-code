//! The first chat clears stderr. Later chats leave it in scrollback, so
//! successful relaunches should show informational lines only in the chat.
//! Questions and stops keep their own immediate paths.

use std::io::Write;

use fusor_secrets::{KnownSecrets, Scanner};
use fusor_tui::FirstRun;

pub(super) struct Notices {
    defer: bool,
    scanner: Option<Scanner>,
    pending: Vec<String>,
    warnings: Vec<String>,
}

impl Notices {
    pub(super) fn new(launch: &super::Process, print: bool, first: bool) -> Self {
        Self {
            defer: !print && !first,
            scanner: (!print).then(|| Scanner::new(KnownSecrets::from_env(&launch.env, &[]))),
            pending: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub(super) fn use_scanner(&mut self, scanner: &Scanner) {
        if self.scanner.is_some() {
            self.scanner = Some(scanner.clone());
        }
    }

    /// The launch already carries this line into the chat.
    pub(super) fn echo(&mut self, line: &str) {
        self.say(line, false);
    }

    pub(super) fn say(&mut self, line: &str, before_restart: bool) {
        let Some(scanner) = &self.scanner else {
            eprintln!("fusor: {line}");
            return;
        };
        let line = super::safe_line(line, scanner);
        let shown = scanner.redact(&format!("fusor: {line}")).text;
        if self.defer && !before_restart {
            self.pending.push(shown);
        } else {
            eprintln!("{shown}");
        }
    }

    /// Warnings about the active session stay out of the list of file problems.
    pub(super) fn session(&mut self, notes: &mut Vec<String>, line: String) {
        self.echo(&line);
        if let Some(scanner) = &self.scanner {
            notes.push(super::safe_line(&line, scanner));
        }
    }

    /// Keep a diagnostic that would otherwise be lost on the first clear.
    pub(super) fn warn(&mut self, line: String) {
        self.echo(&line);
        self.warnings.push(line);
    }

    pub(super) fn finish(mut self, chat: &mut FirstRun) {
        self.pending.clear();
        let Some(scanner) = &self.scanner else { return };
        for line in &self.warnings {
            if !chat.role_notes.is_empty() {
                chat.role_notes.push('\n');
            }
            chat.role_notes.push_str(&super::safe_line(line, scanner));
        }
        // The run only needs to remember words that can actually be shown.
        let warnings = [&mut chat.role_notes, &mut chat.session_warnings];
        for note in chat.notes.iter_mut().chain(warnings) {
            *note = scanner.redact(note).text;
        }
    }
}

impl Drop for Notices {
    fn drop(&mut self) {
        // A failed launch has no chat in which to read the explanation.
        if let Some(scanner) = &self.scanner {
            for line in &self.pending {
                let _ = writeln!(std::io::stderr(), "{}", scanner.redact(line).text);
            }
        }
    }
}
