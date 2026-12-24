//! A cursor report split after Escape and all OSC 11 replies reach
//! crossterm as ordinary keys. Only hold a possible report while owed.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::Context;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::time::Sleep;

use crate::palette::Background;
use crate::tty::Cursor;

const HOLD: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Reports {
    pub background: bool,
    replay: VecDeque<crate::Timed>,
    partial: Option<Partial>,
}

struct Partial {
    // Once ]11; is certain, only a possible Escape before ST can be replayed.
    keys: Vec<(Instant, KeyEvent)>,
    timer: Pin<Box<Sleep>>,
    state: State,
}

enum State {
    Escape { cursor: bool, background: bool },
    Cursor { column: bool, digits: u8 },
    Osc(&'static str),
    Body { text: String, escaped: bool },
}

enum Step {
    More,
    Cursor,
    Colour(Background),
    Mismatch,
}

impl Partial {
    fn advance(&mut self, read: Instant, key: KeyEvent, cursor_owed: bool) -> Step {
        use KeyCode::{Char, Esc};
        use KeyModifiers as M;
        if key.kind != KeyEventKind::Press {
            return Step::Mismatch;
        }
        let k = (key.code, key.modifiers);
        match &mut self.state {
            State::Escape { cursor, background } => {
                self.state = match k {
                    (Char('['), M::NONE) if *cursor => State::Cursor {
                        column: false,
                        digits: 0,
                    },
                    (Char(']'), M::NONE) if *background => State::Osc("11;"),
                    _ => return Step::Mismatch,
                };
            }
            // CSI row ; column R. Both coordinates are u16.
            State::Cursor { column, digits } => match k {
                (Char('0'..='9'), M::NONE) if *digits < 5 => *digits += 1,
                (Char(';'), M::NONE) if !*column && *digits > 0 => {
                    *column = true;
                    *digits = 0;
                }
                (Char('R'), M::NONE | M::SHIFT) if *column && *digits > 0 => return Step::Cursor,
                _ => return Step::Mismatch,
            },
            State::Osc(rest) => {
                let (Char(ch), M::NONE) = k else {
                    return Step::Mismatch;
                };
                let Some(next) = rest.strip_prefix(ch) else {
                    return Step::Mismatch;
                };
                if next.is_empty() {
                    self.keys.clear();
                    self.state = State::Body {
                        text: String::new(),
                        escaped: false,
                    };
                    return Step::More;
                }
                *rest = next;
            }
            // The only held key inside a body is a possible ST's Escape.
            // It may instead introduce a split cursor reply after a retry.
            State::Body { text, escaped } => match (*escaped, k) {
                (false, (Char('g'), M::CONTROL) | (Char('\\'), M::ALT))
                | (true, (Char('\\'), M::NONE)) => {
                    return Step::Colour(crate::background::parse(text).unwrap_or_default());
                }
                (true, (Char('['), M::NONE)) if cursor_owed => {
                    self.state = State::Cursor {
                        column: false,
                        digits: 0,
                    };
                }
                (false, (Esc, M::NONE)) => *escaped = true,
                (false, (Char(ch), M::NONE | M::SHIFT)) if crate::background::accepts(text, ch) => {
                    text.push(ch);
                    return Step::More;
                }
                _ => return Step::Mismatch,
            },
        }
        self.keys.push((read, key));
        Step::More
    }
}

impl Reports {
    pub(super) fn pop(&mut self) -> Option<crate::Timed> {
        self.replay.pop_front()
    }

    pub(super) fn end_turn(&mut self) {
        self.replay.clear();
        // Keep a confirmed body, including a split ST, but never replay
        // the previous screen's Escape if the next byte isn't a backslash.
        match &mut self.partial {
            Some(p) if matches!(p.state, State::Body { .. }) => p.keys.clear(),
            _ => self.partial = None,
        }
    }

    pub(super) fn release(&mut self) {
        if let Some(p) = self.partial.take() {
            self.replay
                .extend(p.keys.into_iter().map(|(at, k)| (at, Ok(Event::Key(k)))));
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
        // SIGWINCH isn't part of the input byte stream and never waits.
        if matches!(next, Ok(Event::Resize(..))) {
            self.replay.push_back((read, next));
            return None;
        }
        let cursor_owed = cursor.awaiting(read);
        if let Some(p) = &mut self.partial {
            let step = match next {
                Ok(Event::Key(k)) if read <= p.timer.deadline().into_std() => {
                    p.advance(read, k, cursor_owed)
                }
                _ => Step::Mismatch,
            };
            match step {
                Step::More => {
                    if matches!(p.state, State::Body { .. }) {
                        self.background = false;
                        p.timer.as_mut().reset((read + HOLD).into());
                    }
                    return None;
                }
                Step::Cursor => {
                    self.partial = None;
                    self.background = false;
                    cursor.answered();
                    return None;
                }
                Step::Colour(colour) => {
                    self.partial = None;
                    return Some(colour);
                }
                Step::Mismatch => self.release(),
            }
        }

        // A mismatching key may itself start the next report.
        if let Ok(Event::Key(key)) = next
            && key.kind == KeyEventKind::Press
        {
            let background = self.background && !cursor.expired(read);
            let cursor = cursor_owed;
            let state = match (key.code, key.modifiers) {
                (KeyCode::Esc, KeyModifiers::NONE) if background || cursor => {
                    Some(State::Escape { cursor, background })
                }
                (KeyCode::Char(']'), KeyModifiers::ALT) if background => Some(State::Osc("11;")),
                _ => None,
            };
            if let Some(state) = state {
                self.partial = Some(Partial {
                    keys: vec![(read, key)],
                    timer: Box::pin(tokio::time::sleep_until((read + HOLD).into())),
                    state,
                });
                return None;
            }
        }
        self.replay.push_back((read, next));
        None
    }
}

impl Cursor {
    /// The Unix cursor filter queues earlier keys in order, including both
    /// halves of a split OSC. Their arrival times are unknown. Process the
    /// entire batch at one instant, without charging the cursor wait to HOLD.
    pub(super) fn drain(
        &self,
        answered: bool,
        mut read: impl FnMut() -> io::Result<Option<Event>>,
    ) -> io::Result<()> {
        let mut startup = self.startup.lock().unwrap();
        // During a rebuild the reader may already have older keys in its
        // channel. Pass this batch through it in order, with the time here.
        let turn = self.active.load(Ordering::Acquire);
        let mut queue = if startup.is_some() {
            None
        } else if turn != 0 {
            Some(crate::ask::lock_reader(&self.reading, crate::READER_WAIT)?)
        } else {
            return Ok(());
        };
        let now = Instant::now();
        // A zero-time poll can stop on a private cursor event. Allow one
        // such miss for each spare reply after a retry.
        let mut spare = self.outstanding.load(Ordering::Relaxed);
        loop {
            let next = match read().transpose() {
                Some(event) => event,
                None if spare > 0 => {
                    spare -= 1;
                    continue;
                }
                None => break,
            };
            let failed = next.is_err();
            if let Some(reports) = startup.as_mut() {
                // Without a new byte a timeout must not extend the old hold.
                if matches!(next, Ok(Event::Key(_)))
                    && let Some(p) = &mut reports.partial
                {
                    p.timer.as_mut().reset((now + HOLD).into());
                }
                reports.push(self, now, next);
            } else if let Some(queue) = &mut queue {
                queue.push_back((turn, now, next));
            }
            if failed {
                break;
            }
        }
        if answered && let Some(reports) = startup.as_mut() {
            reports.background = false;
            match reports.partial.as_mut().map(|p| &mut p.state) {
                Some(State::Escape {
                    cursor: true,
                    background,
                }) => *background = false,
                Some(State::Cursor { .. }) => {}
                _ => reports.release(),
            }
        }
        Ok(())
    }
}
