//! The list reader shared by questions before the chat.

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::{Terminal, TerminalOptions, Viewport};

use crate::Input;
use crate::approvals::PAUSE;

fn safe_char(ch: char) -> char {
    if ch.is_control()
        || matches!(ch, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    {
        '?'
    } else {
        ch
    }
}

/// Show folder-controlled text without terminal controls or direction marks.
/// Paths are never shortened.
pub fn shown_safely(text: &str) -> String {
    text.chars().map(safe_char).collect()
}

/// As for a path, but show at most 80 characters of a rule.
pub fn shown_rule(text: &str) -> String {
    text.chars().take(80).map(safe_char).collect()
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
    drawn: Instant,
    pause: Duration,
    burst: Duration,
    last: Option<Instant>,
    // A second isolated key can arrive before the tick that applies the first.
    held: VecDeque<(Instant, KeyCode)>,
    // Answer only while the last draw showed the rows.
    fits: Cell<bool>,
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
            drawn,
            pause,
            burst,
            last: None,
            held: VecDeque::new(),
            fits: Cell::new(true),
        }
    }

    pub fn on_event(&mut self, event: &Event, now: Instant) -> Step {
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
            && key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Step::Done(Answer::Interrupt);
        }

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
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && now.duration_since(self.drawn) >= self.pause
                    && !close
                    && (self.fits.get() || key.code == KeyCode::Esc) =>
            {
                self.held.push_back((now, key.code));
            }
            _ => {}
        }
        Step::Wait
    }

    pub fn on_tick(&mut self, now: Instant) -> Step {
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

    /// Draw the live region and remember whether the person can see the rows.
    pub fn lines(&self, fits: bool) -> Vec<Line<'static>> {
        self.fits.set(fits);
        self.question.lines(fits)
    }
}

// The cursor query that places an inline viewport can itself consume waiting bytes.
// Drain before the query, with no buffered read-ahead into a later cooked prompt.
fn drain(input: &Input) -> io::Result<()> {
    // Events::drop bounds its wait. Don't race a previous reader stuck in a read.
    let _guard = input
        .reading
        .try_lock()
        .map_err(|_| io::Error::other("terminal reader still busy"))?;
    let stdin = io::stdin();
    let mut fd = std::fs::File::from(stdin.as_fd().try_clone_to_owned()?);
    while fusor_tools::poll_input(&stdin, Duration::ZERO)? {
        if fd.read(&mut [0; 1024])? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

async fn read_answer(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    height: u16,
    question: Question,
    input: &mut Input,
) -> io::Result<Answer> {
    let first = term.draw(|frame| {
        let area = frame.area();
        frame.render_widget(Paragraph::new(question.lines(area.height >= height)), area);
    })?;
    let mut asking = Asking::new(question, Instant::now());
    let mut size = first.area.as_size();
    asking.fits.set(first.buffer.area.height >= height);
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
            Step::Redraw => {
                let drawn = term.draw(|frame| {
                    let area = frame.area();
                    frame.render_widget(Paragraph::new(asking.lines(area.height >= height)), area);
                })?;
                size = drawn.area.as_size();
            }
        }
    }
}

/// Ask on this process's terminal, leaving only the question text in scrollback.
/// The caller treats an error like an interrupt.
pub async fn ask(question: Question, input: &mut Input) -> io::Result<Answer> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Ok(Answer::Interrupt);
    }
    let answer = async {
        let mut stdout = io::stdout();
        for line in &question.text {
            writeln!(stdout, "{line}")?;
        }
        writeln!(stdout)?;
        stdout.flush()?;
        crate::enter()?;
        drain(input)?;
        let details = question.rows.iter().filter(|r| r.detail.is_some()).count();
        let height = u16::try_from(question.rows.len() + details + 2)
            .map_err(|_| io::Error::other("too many rows in question"))?;
        let mut term = Terminal::with_options(
            CrosstermBackend::new(stdout),
            TerminalOptions {
                viewport: Viewport::Inline(height),
            },
        )?;
        let result = read_answer(&mut term, height, question, input).await;
        // Erase the live region even if reading or drawing failed.
        let top = term.get_frame().area().as_position();
        term.set_cursor_position(top)?;
        term.backend_mut().clear_region(ClearType::AfterCursor)?;
        Backend::flush(term.backend_mut())?;
        io::stdout().flush()?;
        result
    }
    .await;
    crate::leave(false);
    answer
}

#[cfg(test)]
mod tests;
