//! The real terminal shared by the chat, session picker and launch questions.

use std::io::{self, Stdout};
use std::ops::Range;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};

use crate::{Input, inline_terminal};

pub(super) type Screen<'a> = Terminal<Tty<'a>>;

#[derive(Default)]
pub(super) struct Cursor {
    reports: OnceLock<Range<Instant>>,
    outstanding: AtomicU8,
}

impl Cursor {
    pub(super) fn retry(&self, first: Instant, now: Instant) {
        // The reader can queue the first reply between the timeout and the
        // retry. Either request can supply the answer returned by position().
        self.reports
            .get_or_init(|| first..now + Duration::from_secs(30));
        self.outstanding.store(2, Ordering::Relaxed);
    }

    pub(super) fn answered(&self) {
        self.outstanding.fetch_sub(1, Ordering::Relaxed);
    }

    pub(super) fn awaiting(&self, read: Instant) -> bool {
        // Crossterm keeps complete reports received outside position() private.
        // Bound the effect of any such unobservable replies on Escape.
        self.outstanding.load(Ordering::Relaxed) != 0
            && self
                .reports
                .get()
                .is_some_and(|times| times.contains(&read))
    }
}

/// Intercept the cursor reads inside ratatui's inline placement and automatic
/// resize as well as the chat's explicit read. Leave the scrolling to ratatui.
#[derive(Clone)]
pub(super) struct Tty<'a> {
    inner: CrosstermBackend<&'a Stdout>,
    cursor: Arc<Cursor>,
    last_move: Option<Position>,
}

impl Input {
    pub(super) fn backend<'a>(&self, out: &'a Stdout) -> Tty<'a> {
        Tty {
            inner: CrosstermBackend::new(out),
            cursor: self.cursor.clone(),
            last_move: None,
        }
    }
}

impl Tty<'_> {
    pub(super) fn timed_out(&self) -> bool {
        self.cursor.reports.get().is_some()
    }
}

/// A resize may have rewrapped the old picker or question. Start again at the top.
pub(super) fn rebuild(term: &mut Screen<'_>, height: u16) -> io::Result<()> {
    term.backend_mut().clear()?;
    term.set_cursor_position(Position::ORIGIN)?;
    *term = inline_terminal(term.backend().clone(), height)?;
    Ok(())
}

impl Backend for Tty<'_> {
    type Error = io::Error;

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        if !self.timed_out() {
            // Crossterm waits two seconds per request. Keep the cursor still
            // for one retry so either reply can satisfy a four-second wait.
            // Its event reader keeps cursor reports separate from typed keys.
            // A spare reply has no request ID and could satisfy a *later*
            // query, so after a timeout stop querying across all input turns.
            let first = Instant::now();
            for retry in [false, true] {
                if retry {
                    self.cursor.retry(first, Instant::now());
                }
                match crossterm::cursor::position() {
                    Ok(pos) => {
                        if retry {
                            self.cursor.answered();
                        }
                        return Ok(pos.into());
                    }
                    // Crossterm 0.29 reports a cursor timeout as Other.
                    Err(e) if e.kind() == io::ErrorKind::Other => {
                        if !crate::ask::can_ask(std::env::var("TERM").ok().as_deref()) {
                            return Err(e);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        // A remake just moved to the old area's top. At launch we may have
        // no such anchor. Move to the assumed position before ratatui appends
        // lines, so the space it makes and the rows it paints agree.
        let size = self.size()?;
        let bottom = size.height.saturating_sub(1);
        let unanchored = self.last_move.is_none();
        let mut pos = self.last_move.unwrap_or(Position::new(0, bottom));
        pos.x = pos.x.min(size.width.saturating_sub(1));
        pos.y = pos.y.min(bottom);
        self.set_cursor_position(pos)?;
        if unanchored {
            // The bottom row may hold shell output. Give the viewport a fresh row.
            self.append_lines(1)?;
        }
        Ok(pos)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let pos = position.into();
        self.inner.set_cursor_position(pos)?;
        self.last_move = Some(pos);
        Ok(())
    }

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }

    fn scroll_region_up(&mut self, region: Range<u16>, n: u16) -> io::Result<()> {
        self.inner.scroll_region_up(region, n)
    }

    fn scroll_region_down(&mut self, region: Range<u16>, n: u16) -> io::Result<()> {
        self.inner.scroll_region_down(region, n)
    }
}
