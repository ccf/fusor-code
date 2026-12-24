//! A cursor report split just after Escape and all OSC 11 replies reach
//! crossterm as ordinary keys. Only hold a possible report while one is owed.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::Context;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::time::Sleep;

use crate::palette::Background;
use crate::tty::Cursor;

const HOLD: Duration = Duration::from_millis(500);
const MAX_BODY: usize = 64;
const WINDOW: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Reports {
    partial: Option<Partial>,
    replay: VecDeque<io::Result<Event>>,
    background_until: Option<Instant>,
    body: Option<Body>,
}

/// Only an ambiguous prefix is replayable. After OSC 11's semicolon
/// even a malformed or interrupted body belongs to the terminal.
struct Partial {
    held: Vec<Event>,
    timer: Pin<Box<Sleep>>,
    prefix: Prefix,
}

enum Prefix {
    Escape { cursor: bool, background: bool },
    Cursor { column: bool, digits: u8 },
    Osc(&'static str),
}

enum Step {
    More,
    Cursor,
    Background,
    Mismatch,
}

impl Prefix {
    fn advance(&mut self, key: KeyEvent) -> Step {
        if key.kind != KeyEventKind::Press {
            return Step::Mismatch;
        }
        if let Self::Escape { cursor, background } = *self {
            *self = match (key.code, key.modifiers) {
                (KeyCode::Char('['), KeyModifiers::NONE) if cursor => Self::Cursor {
                    column: false,
                    digits: 0,
                },
                (KeyCode::Char(']'), KeyModifiers::NONE) if background => Self::Osc("11;"),
                _ => return Step::Mismatch,
            };
            return Step::More;
        }
        match (self, key.code, key.modifiers) {
            (Self::Osc(rest), KeyCode::Char(c), KeyModifiers::NONE) => {
                let Some(next) = rest.strip_prefix(c) else {
                    return Step::Mismatch;
                };
                if next.is_empty() {
                    return Step::Background;
                }
                *rest = next;
            }
            // CSI row ; column R. Both coordinates are u16.
            (Self::Cursor { digits, .. }, KeyCode::Char('0'..='9'), KeyModifiers::NONE)
                if *digits < 5 =>
            {
                *digits += 1
            }
            (Self::Cursor { column, digits }, KeyCode::Char(';'), KeyModifiers::NONE)
                if !*column && *digits > 0 =>
            {
                *column = true;
                *digits = 0;
            }
            (
                Self::Cursor {
                    column: true,
                    digits,
                },
                KeyCode::Char('R'),
                KeyModifiers::NONE | KeyModifiers::SHIFT,
            ) if *digits > 0 => return Step::Cursor,
            _ => return Step::Mismatch,
        }
        Step::More
    }
}

#[derive(Default)]
struct Body {
    text: String,
    escape: bool,
}

impl Body {
    fn push(&mut self, key: KeyEvent) -> Option<Background> {
        // Crossterm reports BEL as Ctrl+G, and ST as Alt+\\ or two keys.
        match (key.code, key.modifiers) {
            (KeyCode::Char('g'), KeyModifiers::CONTROL)
            | (KeyCode::Char('\\'), KeyModifiers::ALT) => {}
            (KeyCode::Char('\\'), KeyModifiers::NONE) if self.escape => {}
            (KeyCode::Esc, KeyModifiers::NONE) if !self.escape => {
                self.escape = true;
                return None;
            }
            (code, mods) => {
                if self.escape {
                    self.text.push('?');
                    self.escape = false;
                }
                self.text.push(match (code, mods) {
                    (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT)
                        if c.is_ascii() =>
                    {
                        c
                    }
                    _ => '?',
                });
                return (self.text.len() >= MAX_BODY).then_some(Background::Unknown);
            }
        }
        Some(crate::background::parse(&self.text).unwrap_or_default())
    }
}

impl Reports {
    pub(super) fn expect_background(&mut self, start: Instant) {
        self.background_until = Some(start + WINDOW);
    }

    pub(super) fn pop(&mut self) -> Option<io::Result<Event>> {
        self.replay.pop_front()
    }

    pub(super) fn end_turn(&mut self) {
        // Never send keys queued for a previous screen into the next one.
        self.replay.clear();
        self.partial = None;
    }

    pub(super) fn release(&mut self) {
        if let Some(partial) = self.partial.take() {
            self.replay.extend(partial.held.into_iter().map(Ok));
        }
    }

    pub(super) fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.partial
            .as_mut()
            .is_some_and(|p| p.timer.as_mut().poll(cx).is_ready())
    }

    /// Queue ordinary input. Only the initial wait uses the returned colour.
    pub(super) fn push(
        &mut self,
        cursor: &Cursor,
        read: Instant,
        next: io::Result<Event>,
    ) -> Option<Background> {
        if self.background_until.is_some_and(|until| read >= until) {
            self.background_until = None;
            self.body = None;
        }
        let background = self.background_until.is_some();
        if let Some(body) = &mut self.body {
            if let Ok(Event::Key(key)) = next {
                let answer = body.push(key)?;
                self.body = None;
                self.background_until = None;
                return Some(answer);
            }
            self.replay.push_back(next);
            return None;
        }

        if let Some(mut partial) = self.partial.take() {
            let step = match &next {
                _ if read > partial.timer.deadline().into_std() => Step::Mismatch,
                // SIGWINCH is independent of the terminal's input bytes.
                Ok(Event::Resize(..)) => Step::More,
                Ok(Event::Key(key)) => partial.prefix.advance(*key),
                _ => Step::Mismatch,
            };
            match step {
                Step::More => {
                    if let Ok(event) = next {
                        partial.held.push(event);
                    }
                    self.partial = Some(partial);
                    return None;
                }
                Step::Mismatch => self.replay.extend(partial.held.into_iter().map(Ok)),
                Step::Cursor | Step::Background => {
                    self.replay.extend(
                        partial
                            .held
                            .into_iter()
                            .filter(|e| !matches!(e, Event::Key(_)))
                            .map(Ok),
                    );
                    if matches!(step, Step::Cursor) {
                        cursor.answered();
                    } else {
                        // A reply started just before the window closed must
                        // still be consumed through its terminator.
                        self.body = Some(Body::default());
                        self.background_until = Some(read + WINDOW);
                    }
                    return None;
                }
            }
        }

        // A mismatching key can itself start the next report.
        if let Ok(Event::Key(key)) = next
            && key.kind == KeyEventKind::Press
        {
            let cursor = cursor.awaiting(read);
            let prefix = match (key.code, key.modifiers) {
                (KeyCode::Esc, KeyModifiers::NONE) if background || cursor => {
                    Some(Prefix::Escape { cursor, background })
                }
                (KeyCode::Char(']'), KeyModifiers::ALT) if background => Some(Prefix::Osc("11;")),
                _ => None,
            };
            if let Some(prefix) = prefix {
                self.partial = Some(Partial {
                    held: vec![Event::Key(key)],
                    timer: Box::pin(tokio::time::sleep_until((read + HOLD).into())),
                    prefix,
                });
                return None;
            }
        }
        self.replay.push_back(next);
        None
    }
}
