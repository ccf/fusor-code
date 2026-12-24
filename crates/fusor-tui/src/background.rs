//! The first screen asks before any cursor query or reader thread. Later screens
//! (including a chat after the model picker) use the same answer, even on timeout.

use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

use crate::{Input, ask, banner, highlight, palette::Background};

static ANSWER: OnceLock<Background> = OnceLock::new();
const WAIT: Duration = Duration::from_millis(200);

// Crossterm's Unix poll reads again on an incomplete key or paste. A
// blocking read there would outlast the poll timeout. Keep the guard where
// the signal handler that restores raw mode can drop it too.
static READING: Mutex<Option<Nonblocking<io::Stdin>>> = Mutex::new(None);

pub(super) struct Nonblocking<F: AsFd> {
    fd: F,
    original: OFlags,
}

impl<F: AsFd> Nonblocking<F> {
    pub(super) fn new(fd: F) -> io::Result<Self> {
        let original = fcntl_getfl(&fd)?;
        fcntl_setfl(&fd, original | OFlags::NONBLOCK)?;
        Ok(Self { fd, original })
    }
}

impl<F: AsFd> Drop for Nonblocking<F> {
    fn drop(&mut self) {
        let _ = fcntl_setfl(&self.fd, self.original);
    }
}

pub(super) fn restore() {
    READING.lock().unwrap_or_else(|e| e.into_inner()).take();
}

pub(super) fn current() -> Background {
    ANSWER.get().copied().unwrap_or_default()
}

pub(super) fn can_query(colours: bool, stdin: bool, stdout: bool, term: Option<&str>) -> bool {
    colours && stdin && stdout && ask::can_ask(term) && term != Some("linux")
}

impl Input {
    pub(super) fn query_background(&mut self, mut out: &io::Stdout) {
        ANSWER.get_or_init(|| {
            if !can_query(
                banner::colour_enabled(),
                io::stdin().is_terminal(),
                out.is_terminal(),
                std::env::var("TERM").ok().as_deref(),
            ) {
                return Background::Unknown;
            }
            #[cfg(all(feature = "test-rig", debug_assertions))]
            crate::rig_hold("before background query");
            {
                let _modes = crate::modes();
                let Ok(guard) = Nonblocking::new(io::stdin()) else {
                    return Background::Unknown;
                };
                *READING.lock().unwrap_or_else(|e| e.into_inner()) = Some(guard);
            }
            let answer = self.wait_for_background(&mut out, Instant::now, |remaining| {
                event::poll(remaining)?.then(event::read).transpose()
            });
            let _modes = crate::modes();
            restore();
            answer
        });
    }

    pub(super) fn wait_for_background(
        &mut self,
        out: &mut impl Write,
        now: impl Fn() -> Instant,
        mut read: impl FnMut(Duration) -> io::Result<Option<Event>>,
    ) -> Background {
        if out
            .write_all(b"\x1b]11;?\x07")
            .and_then(|()| out.flush())
            .is_err()
        {
            return Background::Unknown;
        }
        let start = now();
        let deadline = start + WAIT;
        self.reports.expect_background(start);
        while let Some(left) = deadline
            .checked_duration_since(now())
            .filter(|d| !d.is_zero())
        {
            let event = match read(left) {
                Ok(None) => break,
                Ok(Some(event)) => Ok(event),
                Err(e) => {
                    self.reports.push(&self.cursor, now(), Err(e));
                    break;
                }
            };
            let at = now();
            if let Some(answer) = self.reports.push(&self.cursor, at, event) {
                if at <= deadline {
                    return answer;
                }
                break;
            }
        }
        Background::Unknown
    }
}

/// OSC components fill their own range, so f, ff and ffff all mean full intensity.
pub(super) fn parse(body: &str) -> Option<Background> {
    let (kind, channels) = body.split_once(':')?;
    let mut fields = channels.split('/');
    let mut channel = || {
        let s = fields.next()?;
        if !(1..=4).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(s, 16).ok()?;
        let max = (1 << (s.len() * 4)) - 1;
        Some(((value * 255 + max / 2) / max) as u8)
    };
    let rgb = [channel()?, channel()?, channel()?];
    match kind {
        "rgb" => {}
        "rgba" => {
            channel()?;
        }
        _ => return None,
    }
    if fields.next().is_some() {
        return None;
    }
    // Use the side with greater contrast against the background, black or white.
    let l = highlight::luminance(rgb) + 0.05;
    Some(if l / 0.05 > 1.05 / l {
        Background::Light
    } else {
        Background::Dark
    })
}
