//! The first screen asks before any cursor query or reader thread. Later screens
//! (including a chat after the model picker) use the same answer, even on timeout.

use std::io::{self, IsTerminal, Write};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};

use crate::{Input, ask, banner, highlight, palette::Background};

static ANSWER: OnceLock<Background> = OnceLock::new();
const WAIT: Duration = Duration::from_millis(200);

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
            self.wait_for_background(&mut out, Instant::now, read_event)
        });
    }

    pub(super) fn wait_for_background(
        &mut self,
        out: &mut impl Write,
        now: impl Fn() -> Instant,
        mut read: impl FnMut(Duration) -> io::Result<Option<Event>>,
    ) -> Background {
        // Even a failed flush may leave the query buffered for a later write.
        let mut startup = self.cursor.startup.lock().unwrap();
        let reports = startup.get_or_insert_default();
        reports.background = true;
        if out
            .write_all(b"\x1b]11;?\x07")
            .and_then(|()| out.flush())
            .is_err()
        {
            return Background::Unknown;
        }
        let deadline = now() + WAIT;
        while let Some(left) = deadline
            .checked_duration_since(now())
            .filter(|d| !d.is_zero())
        {
            let Some(event) = read(left).transpose() else {
                break;
            };
            let at = now();
            let failed = event.is_err();
            let answer = reports.push(&self.cursor, at, event);
            if failed || at > deadline {
                break;
            }
            if let Some(answer) = answer {
                return answer;
            }
        }
        Background::Unknown
    }
}

pub(super) fn read_event(wait: Duration) -> io::Result<Option<Event>> {
    event::poll(wait)?.then(event::read).transpose()
}

/// Accept only prefixes of rgb: or rgba: with one to four hex digits per
/// channel. This bounds the body and gives unrelated keys back immediately.
pub(super) fn accepts(body: &str, ch: char) -> bool {
    let Some((kind, fields)) = body.split_once(':') else {
        return ["rgb:", "rgba:"].iter().any(|prefix| {
            prefix
                .strip_prefix(body)
                .is_some_and(|rest| rest.starts_with(ch))
        });
    };
    let mut parts = fields.rsplit('/');
    let last = parts.next().unwrap_or_default();
    if ch == '/' {
        !last.is_empty() && parts.count() < kind.len() - 1
    } else {
        last.len() < 4 && ch.is_ascii_hexdigit()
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
