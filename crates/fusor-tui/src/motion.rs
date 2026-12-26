//! A question owns its first appearance. Only the live frame owns the animation.

use std::time::{Duration, Instant};

use ratatui::text::Line;

const DRAW_TIME: Duration = Duration::from_millis(100);

/// Only marks and times that fit in the last frame need a wakeup.
#[derive(Default, Clone, Copy)]
pub(crate) struct Activity {
    pub spark: bool,
    pub clock: Option<Instant>,
}

impl Activity {
    pub fn has_spark(row: &Line<'_>, spark: char) -> bool {
        row.spans
            .first()
            .is_some_and(|s| s.content.starts_with(spark))
    }

    pub fn refresh_at(&mut self, next: Option<Instant>) {
        if let Some(at) = next {
            self.clock = Some(self.clock.map_or(at, |old| old.min(at)));
        }
    }
}

pub(crate) fn remote() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
}

#[derive(Default)]
pub(crate) struct Bar {
    enabled: bool,
    start: Option<Instant>,
    height: usize,
    drawn: usize,
}

impl Bar {
    pub fn new(motion: bool, remote: bool, query: Duration) -> Self {
        // The existing cursor query gives us a round trip at no extra cost.
        Self {
            enabled: motion && !remote && query < DRAW_TIME,
            ..Self::default()
        }
    }

    pub fn prepare(&mut self, app: &mut crate::app::App) {
        if !self.enabled {
            return;
        }
        if !app.showing_card() {
            self.finish();
        } else if app.approvals.first_draw()
            || (app.approvals.is_empty() && app.landings.first_draw())
        {
            // Include time spent resizing the viewport and inserting the preview.
            self.start(Instant::now());
        }
    }

    fn start(&mut self, now: Instant) {
        self.start = Some(now);
        self.height = 0;
        self.drawn = 0;
    }

    pub fn finish(&mut self) {
        self.start = None;
    }

    pub fn active(&self) -> bool {
        self.start.is_some()
    }

    fn progress(&self, now: Instant) -> usize {
        let Some(start) = self.start else {
            return self.height;
        };
        let elapsed = now.saturating_duration_since(start).min(DRAW_TIME);
        // Always begin at the top unless the entire window has passed.
        // Later frames skip straight to the current position.
        if self.drawn == 0 && elapsed < DRAW_TIME {
            return 1;
        }
        1 + (self.height.saturating_sub(1) as u128 * elapsed.as_nanos() / DRAW_TIME.as_nanos())
            as usize
    }

    pub fn due(&self, now: Instant) -> bool {
        self.active() && self.progress(now) > self.drawn
    }

    fn visible(&mut self, height: usize, now: Instant) -> usize {
        if height <= 1 || self.height != 0 && self.height != height {
            self.finish();
        }
        self.height = height;
        self.drawn = self.progress(now);
        if self.drawn == height {
            self.finish();
        }
        self.drawn
    }

    pub fn paint(&mut self, rows: &mut [Line<'static>], now: Instant) {
        // Outside margins and the typed invocation are not part of the bar.
        let barred = |row: &Line<'_>| {
            row.spans
                .first()
                .is_some_and(|span| matches!(span.content.as_ref(), "▌" | "▌ "))
        };
        let height = rows.iter().filter(|row| barred(row)).count();
        let visible = self.visible(height, now);
        for row in rows.iter_mut().filter(|row| barred(row)).skip(visible) {
            let span = &mut row.spans[0];
            span.content = if span.content == "▌" { " " } else { "  " }.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Background;
    use crate::tests::{app, env};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    #[test]
    fn motion_preserves_all_other_cells_in_each_card_layout_and_palette() {
        let e = env();
        let (mut a, _rx) = app(&e);
        let (tx, _answer) = tokio::sync::oneshot::channel();
        let mut req = crate::panel::tests::sidekick_req(
            "/repo".as_ref(),
            "Bash",
            serde_json::json!({"command":"make 大 && echo ｶﾞ"}),
        );
        req.details.typed = Some("/test 大".into());
        a.on_request(req, tx);
        for (enabled, rgb, bg) in [
            (true, true, Background::Dark),
            (true, true, Background::Light),
            (true, true, Background::Unknown),
            (true, false, Background::Unknown),
            (false, false, Background::Unknown),
        ] {
            a.background = bg;
            a.set_colours(enabled, rgb, false);
            for (width, height) in [(100, 24), (60, 24), (100, 14), (60, 14), (9, 14), (4, 5)] {
                let card = a.card().unwrap();
                let rows = card.layout(&a, width, usize::from(height - 2)).lines;
                let draw = |lines: &[Line<'_>]| {
                    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
                    crate::render::draw_lines(lines, &mut buf);
                    buf
                };
                let complete = draw(&rows);
                let bars: Vec<_> = (0..height)
                    .filter(|&y| complete[(0, y)].symbol() == "▌")
                    .collect();
                assert!(bars.len() > 1);
                let mut bar = Bar::new(true, false, Duration::ZERO);
                let now = Instant::now();
                bar.start(now);
                for ms in [0, 50, 100, 200] {
                    let mut lines = rows.clone();
                    bar.paint(&mut lines, now + Duration::from_millis(ms));
                    let mut expected = complete.clone();
                    let count = 1 + (bars.len() - 1) * ms as usize / 100;
                    for &y in bars.iter().skip(count) {
                        expected[(0, y)].set_symbol(" ");
                    }
                    assert_eq!(draw(&lines), expected, "{width}×{height}, {ms}ms");
                }
            }
        }
    }

    #[test]
    fn motion_skips_remote_and_slow_terminals() {
        let (mut a, _rx) = app(&env());
        let (tx, _answer) = tokio::sync::oneshot::channel();
        a.on_request(
            crate::panel::tests::sidekick_req(
                "/repo".as_ref(),
                "Bash",
                serde_json::json!({"command":"make"}),
            ),
            tx,
        );
        for (remote, delay) in [(true, Duration::ZERO), (false, DRAW_TIME)] {
            let mut bar = Bar::new(true, remote, delay);
            bar.prepare(&mut a);
            assert!(!bar.active());
        }
    }

    #[test]
    fn motion_begins_at_the_top_after_a_short_viewport_query() {
        let mut bar = Bar::new(true, false, Duration::ZERO);
        let now = Instant::now();
        bar.start(now);
        assert_eq!(bar.visible(11, now + Duration::from_millis(21)), 1);
        assert_eq!(bar.visible(11, now + DRAW_TIME), 11);
    }

    #[test]
    fn motion_follows_elapsed_time_and_skips_unchanged_or_missed_frames() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut bar = Bar::new(true, false, Duration::ZERO);
        assert!(!bar.active());
        bar.start(start);
        for (ms, due, visible) in [
            (0, true, 1),
            (9, false, 1),
            (10, true, 2),
            (50, true, 6),
            (99, true, 10),
            (100, true, 11),
            (200, false, 11),
        ] {
            assert_eq!(bar.due(at(ms)), due, "{ms}ms");
            assert_eq!(bar.visible(11, at(ms)), visible, "{ms}ms");
            assert_eq!(bar.active(), ms < 100);
        }
        bar.start(start);
        assert_eq!(bar.visible(11, at(500)), 11);
        assert!(!bar.active());
        bar.start(start);
        assert_eq!(bar.visible(11, at(0)), 1);
        assert_eq!(bar.visible(11, at(500)), 11);
        assert!(!bar.active());
    }

    #[test]
    fn motion_has_no_ticks_for_a_single_row_a_missing_bar_or_a_changed_height() {
        for height in [0, 1, 12] {
            let mut bar = Bar::new(true, false, Duration::ZERO);
            let now = Instant::now();
            bar.start(now);
            if height > 1 {
                assert_eq!(bar.visible(9, now), 1);
            }
            assert_eq!(bar.visible(height, now), height);
            assert!(!bar.active());
        }
    }
}
