//! The reader shared by the questions before the chat and the model screen there.

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::backend::{Backend, ClearType};
use ratatui::layout::Size;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::Input;
use crate::approvals::PAUSE;
use crate::palette::Palette;
use crate::tty::Screen;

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

/// In a diff an emoji presentation selector can turn a one-cell symbol
/// into a two-cell glyph. Keep it only when it has that visible effect.
pub(super) fn shown_code(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => shown.push_str("    "),
            '\u{fe0f}'
                if shown.chars().next_back().is_some_and(|base| {
                    base.width() == Some(1) && format!("{base}{ch}").width() == 2
                }) =>
            {
                shown.push(ch)
            }
            _ => shown.push(safe_char(ch)),
        }
    }
    shown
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
    shown_rule_noting(text, "")
}

/// `shown_rule`, with `note` inside the marker of a rule that is cut: `… (+N more, with
/// a wildcard)` for the note `, with a wildcard`. The caller knows what the part not
/// shown holds; a rule shown whole gets no note.
pub fn shown_rule_noting(text: &str, note: &str) -> String {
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
        shown.push_str(&format!("… (+{more} more{note})"));
    }
    shown
}

/// Under this many columns the question is not drawn: wrapped that hard it could not be
/// read, so the reader asks for a wider window instead.
const NARROW: u16 = 40;

/// Said in the footer while keys do not count yet, as the chat's prompts say it.
const WAITS: &str = "keys active in a moment";

/// Drawn instead of the question in a window that cannot show all of it.
const WIDER: &str = "Make the window wider to answer.";
const TALLER: &str = "Make the window taller to answer.";

/// Break `text` into lines of at most `width` columns, by display width. The first line
/// starts with `head` and the others with as many spaces. A line breaks at its last
/// space, which is not drawn; a word wider than the room is broken where the room ends.
/// Nothing else is dropped, so what a folder wrote is all on screen.
fn wrap(text: &str, head: &str, width: usize) -> Vec<String> {
    let indent = head.width();
    let room = width.saturating_sub(indent).max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    // The byte in `line` of its last space.
    let mut space = None;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > room {
            let rest = match space {
                _ if ch == ' ' => String::new(),
                Some(at) => {
                    let rest = line.split_off(at + 1);
                    line.pop();
                    rest
                }
                None => String::new(),
            };
            lines.push(std::mem::replace(&mut line, rest));
            used = line.width();
            space = None;
            if ch == ' ' {
                continue;
            }
            // A wide character after a line that was all but full.
            if used + w > room {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
        }
        if ch == ' ' {
            space = Some(line.len());
        }
        line.push(ch);
        used += w;
    }
    lines.push(line);
    let pad = " ".repeat(indent);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| format!("{}{line}", if i == 0 { head } else { &pad }))
        .collect()
}

pub struct Question {
    /// Drawn above the rows, wrapped like them and counted with them: no answer is taken
    /// while any of it is off screen. The caller has made these lines safe.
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
    /// Why this row is dim and cannot be chosen. Drawn on its own line under the label.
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

/// What the reader has on screen. It gets a key only once the screen has been still for a
/// moment, and never while part of what an answer confirms is out of view.
pub trait Ask {
    /// Every line, for a window that has at least [`Ask::least`] rows.
    fn lines(&self, width: u16, height: u16, waiting: bool) -> Vec<Line<'static>>;
    /// How many rows it wants in a window `width` columns wide.
    fn rows(&self, width: u16) -> u16;
    /// The fewest rows that show all that an answer confirms.
    fn least(&self, width: u16) -> u16 {
        self.rows(width)
    }
    /// How many of its first rows stay on screen when the answer is in.
    fn kept(&self, _width: u16) -> u16 {
        0
    }
    /// Said in its place in a window that is too narrow, or else too short.
    fn too_small(&self, narrow: bool) -> String {
        if narrow { WIDER } else { TALLER }.to_owned()
    }
    /// Whether this key confirms what is on screen. Pressed before the last draw, it was
    /// meant for what that draw replaced, so it is dropped.
    fn confirms(&self, _key: KeyCode) -> bool {
        false
    }
    fn on_key(&mut self, key: KeyEvent) -> Step;
}

impl Question {
    fn offered(&self, index: usize) -> bool {
        self.rows
            .get(index)
            .is_some_and(|row| row.not_offered.is_none())
    }

    /// The text above the rows for a window `width` columns wide, then a blank line. A
    /// line that wraps keeps its indent on every line it takes. Nothing when there is
    /// no text.
    fn intro(&self, width: usize) -> Vec<String> {
        let mut lines = Vec::new();
        for line in &self.text {
            let text = line.trim_start_matches(' ');
            let head = &line[..line.len() - text.len()];
            lines.extend(wrap(text, head, width));
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }

    /// Every line of the live region for a window `width` columns wide, wrapped so that
    /// none is clipped. The text and a blank line. Each row's label, then the reason it
    /// is not offered, then its detail, the last two at the label's text column. Then a
    /// blank line and the footer.
    fn layout(&self, width: usize, waiting: bool) -> Vec<Line<'static>> {
        let mut lines: Vec<Line<'static>> = self.intro(width).into_iter().map(Line::from).collect();
        for (i, row) in self.rows.iter().enumerate() {
            let marked = self.marked == Some(i) && self.offered(i);
            let mark = if marked { '❯' } else { ' ' };
            let head = format!("{mark} {}. ", i + 1);
            let pad = " ".repeat(head.width());
            let parts = [
                (Some(&row.label), &head),
                (row.not_offered.as_ref(), &pad),
                (row.detail.as_ref(), &pad),
            ];
            for (text, head) in parts {
                for line in text.iter().flat_map(|text| wrap(text, head, width)) {
                    let line = Line::from(line);
                    lines.push(if row.not_offered.is_some() {
                        line.style(Palette::DIM)
                    } else {
                        line
                    });
                }
            }
        }
        lines.push(Line::default());
        if waiting {
            let footer = format!("{WAITS} · {}", self.footer);
            lines.extend(
                wrap(&footer, "", width)
                    .into_iter()
                    .map(|s| Line::from(s).style(Palette::DIM)),
            );
        } else {
            lines.extend(wrap(&self.footer, "", width).into_iter().map(Line::from));
        }
        lines
    }
}

impl Ask for Question {
    fn lines(&self, width: u16, _height: u16, waiting: bool) -> Vec<Line<'static>> {
        self.layout(usize::from(width), waiting)
    }

    /// Counted with the footer that says keys wait, the longer of the two, so the count
    /// does not change when the wait ends.
    fn rows(&self, width: u16) -> u16 {
        u16::try_from(self.layout(usize::from(width), true).len()).unwrap_or(u16::MAX)
    }

    /// The text and the blank line under it.
    fn kept(&self, width: u16) -> u16 {
        u16::try_from(self.intro(usize::from(width)).len()).unwrap_or(u16::MAX)
    }

    fn on_key(&mut self, key: KeyEvent) -> Step {
        let next = match key.code {
            KeyCode::Esc => return Step::Done(Answer::Esc),
            KeyCode::Enter => {
                return self
                    .marked
                    .map_or(Step::Wait, |i| Step::Done(Answer::Row(i)));
            }
            KeyCode::Down => {
                (self.marked.map_or(0, |i| i + 1)..self.rows.len()).find(|&i| self.offered(i))
            }
            KeyCode::Up => (0..self.marked.unwrap_or(self.rows.len()))
                .rev()
                .find(|&i| self.offered(i)),
            KeyCode::Char(digit) => digit
                .to_digit(10)
                .and_then(|d| (d as usize).checked_sub(1))
                .filter(|&i| self.offered(i)),
            _ => None,
        };
        if next.is_some() && next != self.marked {
            self.marked = next;
            Step::Redraw
        } else {
            Step::Wait
        }
    }
}

/// Key handling with the clock and the events supplied by the caller.
pub struct Asking<Q = Question> {
    question: Q,
    // The pause runs from here: the draw that first showed the rows, or the last key
    // that arrived inside the pause.
    quiet: Instant,
    pause: Duration,
    burst: Duration,
    last: Option<Instant>,
    // A second isolated key can arrive before the tick that applies the first.
    held: VecDeque<(Instant, KeyEvent)>,
    // Answer only while the last draw showed the whole question, its text included.
    fits: Cell<bool>,
    // The question reappeared after it did not fit or a cursor query timed out.
    restart_pause: Cell<bool>,
    // The window is under `NARROW` columns.
    narrow: Cell<bool>,
    // The size the last `fits` was asked about. Lines are wrapped to its width.
    size: Cell<(u16, u16)>,
    // The footer says that keys wait.
    waits: bool,
    // When the last draw ended. Nothing since the last change is on screen while it is
    // `None`.
    shown: Option<Instant>,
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
        Self::over(question, drawn)
    }
}

impl<Q> Asking<Q> {
    pub(crate) fn into_inner(self) -> Q {
        self.question
    }
}

impl<Q: Ask> Asking<Q> {
    pub(crate) fn over(question: Q, drawn: Instant) -> Self {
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
            restart_pause: Cell::new(false),
            narrow: Cell::new(false),
            size: Cell::new((u16::MAX, u16::MAX)),
            waits: false,
            shown: Some(drawn),
        }
    }

    /// Call after each draw. When that draw brought the rows back into view,
    /// the pause starts again and a key held from before is dropped. `on_event` and
    /// `on_tick` do the same with their own clock if the caller has not.
    pub fn settle(&mut self, now: Instant) {
        if self.restart_pause.take() {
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
            // A paste is typing too: whenever it comes, a quiet second starts after it.
            Event::Paste(_) => {
                self.held.clear();
                self.quiet = now;
            }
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
                self.held.push_back((now, *key));
            }
            _ => {}
        }
        Step::Wait
    }

    pub fn on_tick(&mut self, now: Instant) -> Step {
        self.settle(now);
        let Some((pressed, key)) = self
            .held
            .pop_front_if(|(t, _)| now.duration_since(*t) >= self.burst)
        else {
            return Step::Wait;
        };
        if key.code != KeyCode::Esc && !self.fits.get() {
            return Step::Wait;
        }
        let seen = self.shown.is_some_and(|shown| shown <= pressed);
        if self.question.confirms(key.code) && !seen {
            return Step::Wait;
        }
        let step = self.question.on_key(key);
        if step == Step::Redraw {
            self.shown = None;
        }
        step
    }

    /// The change that a key made is on screen from here.
    pub(crate) fn shown(&mut self, now: Instant) {
        self.shown = Some(now);
    }

    /// Whether keys still wait at `now`: the quiet second is not over.
    pub fn waiting(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.quiet) < self.pause
    }

    /// Set what the footer says from the clock. Returns whether that changed, so the
    /// caller redraws: the footer must not say Enter chooses while Enter is swallowed.
    pub fn mark_waiting(&mut self, now: Instant) -> bool {
        let waits = self.waiting(now);
        std::mem::replace(&mut self.waits, waits) != waits
    }

    /// How many lines the question takes in a window `width` columns wide: its text, its
    /// rows and its footer.
    pub fn height(&self, width: u16) -> u16 {
        self.question.rows(width.max(NARROW))
    }

    /// How many lines the reader draws in a window `width` columns wide: the question,
    /// or under `NARROW` columns the words that ask for a wider window, wrapped too.
    pub fn wanted(&self, width: u16) -> u16 {
        if width >= NARROW {
            return self.height(width);
        }
        let lines = wrap(&self.question.too_small(true), "", usize::from(width)).len();
        u16::try_from(lines).unwrap_or(u16::MAX)
    }

    /// Whether a window of this size shows all that an answer confirms, and for a question
    /// that is every line. Lines are wrapped to the width and never clipped, so only the
    /// height can be short, but for a window under `NARROW` columns, which is asked to be
    /// wider.
    pub fn fits(&self, width: u16, height: u16) -> bool {
        self.size.set((width, height));
        self.narrow.set(width < NARROW);
        width >= NARROW && height >= self.question.least(width)
    }

    /// Draw the live region and remember whether the person can see the whole question.
    pub fn lines(&self, fits: bool) -> Vec<Line<'static>> {
        if !self.fits.replace(fits) && fits {
            self.restart_pause.set(true);
        }
        let (width, height) = self.size.get();
        if fits {
            return self.question.lines(width, height, self.waits);
        }
        let floor = self.question.too_small(self.narrow.get());
        let lines = wrap(&floor, "", usize::from(width));
        lines.into_iter().map(Line::from).collect()
    }

    /// How many of the lines last drawn stay on screen when the answer is in.
    fn kept(&self) -> u16 {
        if !self.fits.get() {
            return 0;
        }
        self.question.kept(self.size.get().0)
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
pub(super) fn lock_reader<T>(reading: &Mutex<T>, wait: Duration) -> io::Result<MutexGuard<'_, T>> {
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
    let _guard = lock_reader(&input.cursor.reading, crate::READER_WAIT)?;
    let stdin = io::stdin();
    let mut fd = std::fs::File::from(stdin.as_fd().try_clone_to_owned()?);
    while fusor_tools::poll_input(&stdin, Duration::ZERO)? {
        if fd.read(&mut [0; 1024])? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

/// Put the cursor `keep` rows under the live region's top row and erase from there down.
fn erase(term: &mut Screen<'_>, keep: u16) -> io::Result<()> {
    let area = term.get_frame().area();
    let mut top = area.as_position();
    top.y += keep.min(area.height);
    term.set_cursor_position(top)?;
    term.backend_mut().clear_region(ClearType::AfterCursor)?;
    Backend::flush(term.backend_mut())
}

/// The live region for this question in a window of this size: as tall as its wrapped
/// lines, and never taller than the window.
fn wanted<Q: Ask>(asking: &Asking<Q>, size: Size) -> u16 {
    asking.wanted(size.width).min(size.height).max(1)
}

/// One draw. Returns the window's size as the draw saw it.
fn draw<Q: Ask>(
    term: &mut Screen<'_>,
    asking: &mut Asking<Q>,
    built: &mut Size,
) -> io::Result<Size> {
    let already_timed_out = term.backend().timed_out();
    // A window that changed size has moved or rewrapped what was drawn, and where to
    // is the terminal's own business. So nothing drawn before is trusted: the window
    // is cleared and everything the reader owns, the question's text too, is drawn
    // again from the top.
    // The same goes for a question that a key has made taller than its area.
    let size = term.size()?;
    let rows = wanted(asking, size);
    if size != *built || rows > term.get_frame().area().height {
        crate::tty::rebuild(term, rows)?;
        *built = size;
    }
    loop {
        asking.mark_waiting(Instant::now());
        let drawn = term.draw(|frame| {
            let area = frame.area();
            let fits = asking.fits(area.width, area.height);
            frame.render_widget(
                Paragraph::new(Palette::terminal().resolve(asking.lines(fits))),
                area,
            );
        })?;
        let size = drawn.area.as_size();
        // A rebuild or draw's automatic resize may have left the question
        // blank past the quiet second. Even a successful retry needs a new
        // pause so a held or queued Enter cannot answer the redrawn rows.
        if !already_timed_out && term.backend().timed_out() {
            asking.restart_pause.set(true);
        }
        asking.settle(Instant::now());
        // Rows this draw showed for the first time start their pause now, and the
        // footer has to say so.
        if !asking.mark_waiting(Instant::now()) {
            asking.shown(Instant::now());
            return Ok(size);
        }
    }
}

async fn read_answer<Q: Ask>(
    term: &mut Screen<'_>,
    asking: &mut Asking<Q>,
    built: &mut Size,
    input: &mut Input,
) -> io::Result<Answer> {
    // The pause runs from the first draw, whatever it showed.
    asking.quiet = Instant::now();
    let mut size = draw(term, asking, built)?;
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
            // While keys wait, the tick also ends the footer's wait on time.
            _ = tick.tick(), if !asking.held.is_empty() || asking.waits => {
                // A missed resize must not let Enter choose a row that disappeared.
                if term.size()? != size { Step::Redraw } else { asking.on_tick(Instant::now()) }
            }
        };
        match step {
            Step::Done(answer) => return Ok(answer),
            Step::Redraw => size = draw(term, asking, built)?,
            Step::Wait if asking.mark_waiting(Instant::now()) => {
                size = draw(term, asking, built)?;
            }
            Step::Wait => {}
        }
    }
}

/// Whether `TERM` indicates that the terminal can place the cursor. Both launch
/// questions and positioning the cursor without a reply require this.
pub fn can_ask(term: Option<&str>) -> bool {
    !matches!(term, None | Some("" | "dumb"))
}

/// Ask on this process's terminal. When the answer is in, the rows and the footer are
/// erased and the question's text stays. The caller treats an error like an interrupt.
pub async fn ask(question: Question, input: &mut Input) -> io::Result<Answer> {
    read(&mut Asking::new(question, Instant::now()), input).await
}

/// `ask` for anything the reader can show.
pub(crate) async fn read<Q: Ask>(asking: &mut Asking<Q>, input: &mut Input) -> io::Result<Answer> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Ok(Answer::Interrupt);
    }
    // Dropped after the block below, or with this future if the caller drops it.
    let _leave = Leave;
    async {
        crate::enter()?;
        drain(input)?;
        // The question starts on this row, which can hold the line that says a chat is starting.
        io::stdout().write_all(b"\r\x1b[2K")?;
        let mut built: Size = crossterm::terminal::size()?.into();
        let stdout = io::stdout();
        let mut term = crate::inline_terminal(input.backend(&stdout), wanted(asking, built))?;
        let result = read_answer(&mut term, asking, &mut built, input).await;
        // Erase the rows even if reading or drawing failed.
        erase(&mut term, asking.kept())?;
        io::stdout().flush()?;
        result
    }
    .await
}

#[cfg(test)]
mod tests;
