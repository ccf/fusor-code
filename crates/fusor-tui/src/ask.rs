//! The list reader shared by questions before the chat.

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::{Terminal, TerminalOptions, Viewport};
use unicode_width::UnicodeWidthChar;

use crate::Input;
use crate::approvals::PAUSE;

/// A character that draws nothing, or only moves or reorders what is drawn: Unicode's
/// Default_Ignorable_Code_Point set (the direction marks are in it), the line and
/// paragraph separators, the interlinear annotation marks and the blank braille pattern.
fn invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

fn safe_char(ch: char) -> char {
    if ch.is_control() || invisible(ch) {
        '?'
    } else {
        ch
    }
}

/// A combining mark, as the width table has it: a character that takes no column of its
/// own. The conjoining Hangul vowels and finals take none either, and are letters.
fn mark(ch: char) -> bool {
    ch.width() == Some(0) && !matches!(ch, '\u{1160}'..='\u{11ff}' | '\u{d7b0}'..='\u{d7ff}')
}

/// Show folder-controlled text without terminal controls, direction marks or characters
/// that draw nothing. Paths are never shortened.
pub fn shown_safely(text: &str) -> String {
    text.chars().map(safe_char).collect()
}

/// How many characters of a rule are shown before Fusor's own marker.
const RULE_SHOWN: usize = 80;

/// As for a path, with two more rules, so a rule never looks shorter than it is.
///
/// - At most one combining mark shows after a character. A mark that follows another
///   mark becomes `?`, so a stack of accents takes a column for each.
/// - At most 80 characters are shown, counted after the replacements above. A longer
///   rule ends with `… (+N more)`, where N is how many characters are not shown.
///
/// Two cut rules of the same length that differ only in the part not shown still draw
/// the same. Showing the whole rule on request is a later part's work.
pub fn shown_rule(text: &str) -> String {
    let mut after_mark = false;
    let safe: Vec<char> = text
        .chars()
        .map(safe_char)
        .map(|ch| {
            let stacked = mark(ch) && after_mark;
            after_mark = mark(ch);
            if stacked { '?' } else { ch }
        })
        .collect();
    let mut shown: String = safe.iter().take(RULE_SHOWN).collect();
    if let Some(more) = safe.len().checked_sub(RULE_SHOWN).filter(|&n| n > 0) {
        shown.push_str(&format!("… (+{more} more)"));
    }
    shown
}

pub struct Question {
    /// Printed once before the rows. The caller has made these lines safe.
    pub text: Vec<String>,
    pub rows: Vec<Row>,
    /// Zero-based index of the initial mark, or no mark.
    pub marked: Option<usize>,
    pub footer: String,
}

pub struct Row {
    pub label: String,
    /// A second line under the label, indented.
    pub detail: Option<String>,
    /// Why this row is dim and cannot be chosen.
    pub not_offered: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Row(usize),
    Esc,
    Interrupt,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    Redraw,
    Done(Answer),
}

impl Question {
    fn offered(&self, index: usize) -> bool {
        self.rows
            .get(index)
            .is_some_and(|row| row.not_offered.is_none())
    }

    /// The rows, their detail lines, one blank line and the footer.
    fn height(&self) -> usize {
        self.rows.len() + self.rows.iter().filter(|r| r.detail.is_some()).count() + 2
    }

    fn lines(&self, fits: bool) -> Vec<Line<'static>> {
        if !fits {
            return vec![Line::from("Make the window taller to answer.")];
        }
        let mut lines = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let marked = self.marked == Some(i) && self.offered(i);
            let mark = if marked { '❯' } else { ' ' };
            let mut label = format!("{mark} {}. {}", i + 1, row.label);
            if let Some(reason) = &row.not_offered {
                label.push_str("  ");
                label.push_str(reason);
            }
            let line = |s| {
                let line = Line::from(s);
                if row.not_offered.is_some() {
                    line.dim()
                } else {
                    line
                }
            };
            lines.push(line(label));
            if let Some(detail) = &row.detail {
                lines.push(line(format!("     {detail}")));
            }
        }
        lines.push(Line::default());
        lines.push(Line::from(self.footer.clone()));
        lines
    }
}

/// Key handling with the clock and the events supplied by the caller.
pub struct Asking {
    question: Question,
    // The pause runs from here: the draw that first showed the rows, or the last key
    // that arrived inside the pause.
    quiet: Instant,
    pause: Duration,
    burst: Duration,
    last: Option<Instant>,
    // A second isolated key can arrive before the tick that applies the first.
    held: VecDeque<(Instant, KeyCode)>,
    // Answer only while the last draw showed the rows.
    fits: Cell<bool>,
    // A draw has shown the rows after one that could not. Nobody has read them yet.
    grown: Cell<bool>,
    // The rows did not fit because a line is wider than the window.
    narrow: Cell<bool>,
}

#[cfg(all(feature = "test-rig", debug_assertions))]
fn rig_duration(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(default, Duration::from_millis)
}

impl Asking {
    pub fn new(mut question: Question, drawn: Instant) -> Self {
        question.marked = question.marked.filter(|&i| question.offered(i));
        let pause = PAUSE;
        let burst = Duration::from_millis(50);
        #[cfg(all(feature = "test-rig", debug_assertions))]
        let pause = rig_duration("FUSOR_RIG_ASK_PAUSE_MS", pause);
        #[cfg(all(feature = "test-rig", debug_assertions))]
        let burst = rig_duration("FUSOR_RIG_ASK_BURST_MS", burst);
        Self {
            question,
            quiet: drawn,
            pause,
            burst,
            last: None,
            held: VecDeque::new(),
            fits: Cell::new(true),
            grown: Cell::new(false),
            narrow: Cell::new(false),
        }
    }

    /// Call after each draw. When that draw showed the rows after one that could not,
    /// the pause starts again and a key held from before is dropped. `on_event` and
    /// `on_tick` do the same with their own clock if the caller has not.
    pub fn settle(&mut self, now: Instant) {
        if self.grown.take() {
            self.quiet = now;
            self.held.clear();
        }
    }

    pub fn on_event(&mut self, event: &Event, now: Instant) -> Step {
        if let Event::Key(key) = event {
            // A release is not something the person did to the question. It neither
            // voids the press it follows nor counts as an event before the next one.
            if key.kind == KeyEventKind::Release {
                return Step::Wait;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Step::Done(Answer::Interrupt);
            }
        }
        self.settle(now);

        // Count even a discarded event, so a burst of three cannot leave its last key.
        let close = self
            .last
            .replace(now)
            .is_some_and(|t| now.duration_since(t) < self.burst);
        self.held
            .pop_back_if(|(t, _)| now.duration_since(*t) < self.burst);
        match event {
            Event::Resize(..) => return Step::Redraw,
            Event::Paste(_) => self.held.clear(),
            // Every key inside the pause restarts it, as the chat's prompts do, so neither
            // a held key nor a line typed across the draw answers. A repeat is a held
            // key whenever it comes: it answers nothing and the pause starts again.
            Event::Key(key)
                if key.kind != KeyEventKind::Press
                    || now.saturating_duration_since(self.quiet) < self.pause =>
            {
                self.quiet = now;
            }
            Event::Key(key) if !close && (self.fits.get() || key.code == KeyCode::Esc) => {
                self.held.push_back((now, key.code));
            }
            _ => {}
        }
        Step::Wait
    }

    pub fn on_tick(&mut self, now: Instant) -> Step {
        self.settle(now);
        let Some((_, key)) = self
            .held
            .pop_front_if(|(t, _)| now.duration_since(*t) >= self.burst)
        else {
            return Step::Wait;
        };
        let q = &mut self.question;
        let next = match key {
            KeyCode::Esc => return Step::Done(Answer::Esc),
            _ if !self.fits.get() => return Step::Wait,
            KeyCode::Enter => return q.marked.map_or(Step::Wait, |i| Step::Done(Answer::Row(i))),
            KeyCode::Down => (q.marked.map_or(0, |i| i + 1)..q.rows.len()).find(|&i| q.offered(i)),
            KeyCode::Up => (0..q.marked.unwrap_or(q.rows.len()))
                .rev()
                .find(|&i| q.offered(i)),
            KeyCode::Char(digit) => digit
                .to_digit(10)
                .and_then(|d| (d as usize).checked_sub(1))
                .filter(|&i| q.offered(i)),
            _ => None,
        };
        if next.is_some() && next != q.marked {
            q.marked = next;
            Step::Redraw
        } else {
            Step::Wait
        }
    }

    /// Whether a window of this size shows every row whole. A line wider than the
    /// window would be clipped, so it counts as not fitting.
    pub fn fits(&self, width: u16, height: u16) -> bool {
        let tall = usize::from(height) >= self.question.height();
        let wide = self
            .question
            .lines(true)
            .iter()
            .all(|line| line.width() <= usize::from(width));
        self.narrow.set(tall && !wide);
        tall && wide
    }

    /// Draw the live region and remember whether the person can see the rows.
    pub fn lines(&self, fits: bool) -> Vec<Line<'static>> {
        if !self.fits.replace(fits) && fits {
            self.grown.set(true);
        }
        if !fits && self.narrow.get() {
            return vec![Line::from("Make the window wider to answer.")];
        }
        self.question.lines(fits)
    }
}

/// Give the terminal back on every way out of `ask`, a dropped future too.
struct Leave;

impl Drop for Leave {
    fn drop(&mut self) {
        crate::leave(false);
    }
}

// Events::drop bounds its wait for the reader. Wait as long here, and never race a
// previous reader that is still in a read.
fn lock_reader(reading: &Mutex<()>, wait: Duration) -> io::Result<MutexGuard<'_, ()>> {
    let start = Instant::now();
    loop {
        match reading.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::WouldBlock) if start.elapsed() < wait => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return Err(io::Error::other("terminal reader still busy")),
        }
    }
}

// The cursor query that places an inline viewport can itself consume waiting bytes.
// Drain before the query, with no buffered read-ahead into a later cooked prompt.
fn drain(input: &Input) -> io::Result<()> {
    let _guard = lock_reader(&input.reading, crate::READER_WAIT)?;
    let stdin = io::stdin();
    let mut fd = std::fs::File::from(stdin.as_fd().try_clone_to_owned()?);
    while fusor_tools::poll_input(&stdin, Duration::ZERO)? {
        if fd.read(&mut [0; 1024])? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

/// One draw. Returns the window's size as the draw saw it.
fn draw(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    asking: &mut Asking,
) -> io::Result<ratatui::layout::Size> {
    let drawn = term.draw(|frame| {
        let area = frame.area();
        let fits = asking.fits(area.width, area.height);
        frame.render_widget(Paragraph::new(asking.lines(fits)), area);
    })?;
    let size = drawn.area.as_size();
    asking.settle(Instant::now());
    Ok(size)
}

async fn read_answer(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    question: Question,
    input: &mut Input,
) -> io::Result<Answer> {
    let mut asking = Asking::new(question, Instant::now());
    let mut size = draw(term, &mut asking)?;
    // The pause runs from the first draw, whatever it showed.
    asking.quiet = Instant::now();
    let mut events = input.events();
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut resize = tokio::time::interval(Duration::from_millis(100));
    loop {
        let step = tokio::select! {
            // Consume queued input before applying a held key.
            biased;
            _ = resize.tick() => if term.size()? != size { Step::Redraw } else { continue },
            event = events.next() => match event.transpose()? {
                Some(event) => asking.on_event(&event, Instant::now()),
                None => return Ok(Answer::Interrupt),
            },
            _ = tick.tick(), if !asking.held.is_empty() => {
                // A missed resize must not let Enter choose a row that disappeared.
                if term.size()? != size { Step::Redraw } else { asking.on_tick(Instant::now()) }
            }
        };
        match step {
            Step::Done(answer) => return Ok(answer),
            Step::Wait => {}
            Step::Redraw => size = draw(term, &mut asking)?,
        }
    }
}

/// Ask on this process's terminal, leaving only the question text in scrollback.
/// The caller treats an error like an interrupt.
pub async fn ask(question: Question, input: &mut Input) -> io::Result<Answer> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Ok(Answer::Interrupt);
    }
    // Dropped after the block below, or with this future if the caller drops it.
    let _leave = Leave;
    async {
        let mut stdout = io::stdout();
        for line in &question.text {
            writeln!(stdout, "{line}")?;
        }
        writeln!(stdout)?;
        stdout.flush()?;
        crate::enter()?;
        drain(input)?;
        let height = u16::try_from(question.height())
            .map_err(|_| io::Error::other("too many rows in question"))?;
        let mut term = Terminal::with_options(
            CrosstermBackend::new(stdout),
            TerminalOptions {
                viewport: Viewport::Inline(height),
            },
        )?;
        let result = read_answer(&mut term, question, input).await;
        // Erase the live region even if reading or drawing failed.
        let top = term.get_frame().area().as_position();
        term.set_cursor_position(top)?;
        term.backend_mut().clear_region(ClearType::AfterCursor)?;
        Backend::flush(term.backend_mut())?;
        io::stdout().flush()?;
        result
    }
    .await
}

#[cfg(test)]
mod tests;
