//! A report split just after Escape reaches crossterm as a run of ordinary keys.
//! Hold only a possible report, and only while the terminal owes us a reply.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::Context;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::time::Sleep;

use crate::tty::Cursor;

const HOLD: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Reports {
    partial: Option<Partial>,
    replay: VecDeque<io::Result<Event>>,
}

struct Partial {
    keys: Vec<KeyEvent>,
    timer: Pin<Box<Sleep>>,
    column: bool,
    digits: u8,
}

enum Step {
    More,
    Complete,
    Mismatch,
}

impl Partial {
    // CSI row ; column R. Crossterm marks the uppercase R with Shift.
    fn advance(&mut self, key: KeyEvent) -> Step {
        if key.kind != KeyEventKind::Press {
            return Step::Mismatch;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('['), KeyModifiers::NONE) if self.keys.len() == 1 => {}
            (KeyCode::Char('0'..='9'), KeyModifiers::NONE)
                if self.keys.len() > 1 && self.digits < 5 =>
            {
                // Both coordinates are u16. Bound the amount of held typing.
                self.digits += 1;
            }
            (KeyCode::Char(';'), KeyModifiers::NONE) if !self.column && self.digits > 0 => {
                self.column = true;
                self.digits = 0;
            }
            (KeyCode::Char('R'), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if self.column && self.digits > 0 =>
            {
                return Step::Complete;
            }
            _ => return Step::Mismatch,
        }
        self.keys.push(key);
        Step::More
    }
}

impl Reports {
    pub(super) fn pop(&mut self) -> Option<io::Result<Event>> {
        self.replay.pop_front()
    }

    pub(super) fn release(&mut self) {
        if let Some(partial) = self.partial.take() {
            self.replay
                .extend(partial.keys.into_iter().map(|key| Ok(Event::Key(key))));
        }
    }

    pub(super) fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.partial
            .as_mut()
            .is_some_and(|p| p.timer.as_mut().poll(cx).is_ready())
    }

    pub(super) fn push(
        &mut self,
        cursor: &Cursor,
        read: Instant,
        next: io::Result<Event>,
    ) -> Option<io::Result<Event>> {
        if let Some(partial) = &mut self.partial {
            if read <= partial.timer.deadline().into_std() {
                match next {
                    // SIGWINCH is independent of the terminal's input bytes.
                    Ok(Event::Resize(..)) => return Some(next),
                    Ok(Event::Key(key)) => match partial.advance(key) {
                        Step::More => return None,
                        Step::Complete => {
                            self.partial = None;
                            cursor.answered();
                            return None;
                        }
                        Step::Mismatch => {}
                    },
                    _ => {}
                }
            }
            self.release();
        }

        // A mismatching key can itself start the next report.
        if let Ok(Event::Key(key)) = next
            && key.code == KeyCode::Esc
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
            && cursor.awaiting(read)
        {
            self.partial = Some(Partial {
                keys: vec![key],
                timer: Box::pin(tokio::time::sleep_until((read + HOLD).into())),
                column: false,
                digits: 0,
            });
            return None;
        }
        if self.replay.is_empty() {
            return Some(next);
        }
        self.replay.push_back(next);
        None
    }
}
