//! The real terminal shared by the chat, session picker and launch questions.

use std::collections::VecDeque;
use std::io::{self, Stdout, Write};
use std::ops::Range;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::queue;
use crossterm::style::{ContentStyle, Print, PrintStyledContent};
use crossterm::terminal::{Clear, ClearType::FromCursorDown};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, IntoCrossterm, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Size};

use crate::{Input, inline_terminal};

pub(super) type Screen<'a> = Terminal<Tty<'a>>;

#[derive(Default)]
pub(super) struct Cursor {
    reports: OnceLock<Range<Instant>>,
    // Filled by the probe, drained by the first viewport and taken by
    // the first reader. Later queries drain through the active reader.
    pub(super) startup: Mutex<Option<crate::cursor::Reports>>,
    // A viewport rebuild and the reader share crossterm's queue. Hold
    // the same lock for poll/read pairs and pass drained input to the
    // reader ahead of its next poll. Turn zero means nobody is reading.
    pub(super) reading: Mutex<VecDeque<crate::Stamped>>,
    pub(super) active: AtomicU64,
    pub(super) outstanding: AtomicU8,
}

impl Cursor {
    pub(super) fn expired(&self, read: Instant) -> bool {
        self.reports.get().is_some_and(|times| read >= times.end)
    }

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
    /// Nothing written since `last_move` can have moved the cursor.
    still: bool,
}

impl Input {
    pub(super) fn backend<'a>(&mut self, out: &'a Stdout) -> Tty<'a> {
        self.query_background(out);
        Tty {
            inner: CrosstermBackend::new(out),
            cursor: self.cursor.clone(),
            last_move: None,
            still: false,
        }
    }
}

impl Tty<'_> {
    pub(super) fn timed_out(&self) -> bool {
        self.cursor.reports.get().is_some()
    }
}

/// Takes the live area off the screen as the chat leaves, `up` rows above the cursor, and
/// writes `rows` in its place. It counts from the cursor and asks nothing, so it holds when
/// the size has just changed, and does not wait on a terminal that never answers.
pub(super) fn replace_area(mut out: impl Write, up: u16, rows: &Buffer) -> io::Result<()> {
    // Moving up by 0 rows is moving up by 1.
    if up > 0 {
        queue!(out, MoveUp(up))?;
    }
    queue!(out, MoveToColumn(0), Clear(FromCursorDown))?;
    let blank = Buffer::empty(rows.area);
    let mut at = Position::ORIGIN;
    for (x, y, cell) in blank.diff_iter(rows) {
        if y > at.y {
            queue!(out, Print("\r\n".repeat(usize::from(y - at.y))))?;
            at.y = y;
        }
        let style: ContentStyle = cell.style().into_crossterm();
        queue!(
            out,
            MoveToColumn(x),
            PrintStyledContent(style.apply(cell.symbol()))
        )?;
    }
    let left = rows.area.height.saturating_sub(at.y);
    queue!(out, Print("\r\n".repeat(usize::from(left))))?;
    out.flush()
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
        #[cfg(all(feature = "test-rig", debug_assertions))]
        crate::rig_hold("before cursor query");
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
                        self.cursor
                            .drain(true, || crate::background::read_event(Duration::ZERO))?;
                        let pos = pos.into();
                        self.last_move = Some(pos);
                        self.still = true;
                        return Ok(pos);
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
        // If a previous draw failed to acquire the reader after the retry,
        // finish its drain before a fallback frame can arm a question.
        self.cursor
            .drain(false, || crate::background::read_event(Duration::ZERO))?;
        // A remake just moved to the old area's top. At launch we may have
        // no such anchor. Move to the assumed position before ratatui appends
        // lines, so the space it makes and the rows it paints agree.
        let size = self.size()?;
        let bottom = size.height.saturating_sub(1);
        let unanchored = self.last_move.is_none();
        let mut pos = self.last_move.unwrap_or(Position::new(0, bottom));
        pos.x = pos.x.min(size.width.saturating_sub(1));
        pos.y = pos.y.min(bottom);
        // Where the cursor really is was not said, so this move is always written.
        self.still = false;
        self.set_cursor_position(pos)?;
        if unanchored {
            // The bottom row may hold shell output. Give the viewport a fresh row.
            self.append_lines(1)?;
        }
        Ok(pos)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let pos = position.into();
        // A terminal that has just grown may have moved the cursor down with its rows. Naming
        // the old row again would lose the only sign of where they went.
        if self.still && self.last_move == Some(pos) {
            return Ok(());
        }
        self.inner.set_cursor_position(pos)?;
        self.last_move = Some(pos);
        self.still = true;
        Ok(())
    }

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        self.still = false;
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.still = false;
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn clear(&mut self) -> io::Result<()> {
        self.still = false;
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.still = false;
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }

    fn scroll_region_up(&mut self, region: Range<u16>, n: u16) -> io::Result<()> {
        self.still = false;
        self.inner.scroll_region_up(region, n)
    }

    fn scroll_region_down(&mut self, region: Range<u16>, n: u16) -> io::Result<()> {
        self.still = false;
        self.inner.scroll_region_down(region, n)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    // From wherever the cursor is, under text that moved.
    #[test]
    fn the_last_rows_take_the_place_of_the_live_area() {
        let mut parser = vt100::Parser::new(8.try_into().unwrap(), 20.try_into().unwrap(), 0);
        parser.process(b"kept\r\n----\r\ndraft\r\n----\r\nstatus\x1b[3;4H");
        let mut rows = Buffer::empty(Rect::new(0, 0, 20, 4));
        rows.set_string(2, 0, "\u{6f22}\u{5b57} said", ratatui::style::Style::new());
        rows.set_string(0, 2, "last", ratatui::style::Style::new());
        let mut out = Vec::new();
        replace_area(&mut out, 1, &rows).unwrap();
        parser.process(&out);
        let screen = parser.screen();
        assert_eq!(
            screen.contents().trim_end(),
            "kept\n  \u{6f22}\u{5b57} said\n\nlast"
        );
        assert_eq!(screen.cursor_position(), (5, 0));
    }
}
