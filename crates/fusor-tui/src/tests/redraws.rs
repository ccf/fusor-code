//! What asks for a frame once nothing redraws on a timer.

use std::ops::Range;
use std::sync::Mutex;

use fusor_agent::Pause;
use fusor_protocol::Timestamp;
use ratatui::backend::WindowSize;
use ratatui::buffer::Cell;
use ratatui::layout::Size;
use ratatui::style::Modifier;

use super::*;

/// The screen of a chat that runs in its own loop, and how often it was drawn.
#[derive(Clone)]
struct Watched(Arc<Mutex<(TestBackend, usize)>>);

impl Watched {
    fn new(cols: u16, rows: u16) -> Self {
        Self(Arc::new(Mutex::new((TestBackend::new(cols, rows), 0))))
    }

    fn with<T>(&self, f: impl FnOnce(&mut TestBackend) -> T) -> T {
        f(&mut self.0.lock().unwrap().0)
    }

    /// Ratatui shows or hides the cursor once in every frame.
    fn frame(&self) {
        self.0.lock().unwrap().1 += 1;
    }

    fn text(&self) -> String {
        self.with(|t| rows(t.buffer()).join("\n"))
    }

    /// Whether `word` in the row that starts with `row` is as bold as a key that works.
    fn bold(&self, row: &str, word: &str) -> bool {
        self.with(|t| {
            let screen = rows(t.buffer());
            let y = screen.iter().rposition(|r| r.contains(row)).unwrap();
            let x = crate::words::width(screen[y].split_once(word).unwrap().0);
            t.buffer()[(x as u16, y as u16)]
                .modifier
                .contains(Modifier::BOLD)
        })
    }

    /// The count of frames, once the chat has stopped drawing.
    async fn settled(&self) -> usize {
        loop {
            let before = self.0.lock().unwrap().1;
            tokio::time::sleep(Duration::from_millis(600)).await;
            if before > 0 && self.0.lock().unwrap().1 == before {
                return before;
            }
        }
    }
}

impl Backend for Watched {
    type Error = std::convert::Infallible;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.with(|t| t.draw(content))
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.with(|t| t.append_lines(n))
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.frame();
        self.with(TestBackend::hide_cursor)
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.frame();
        self.with(TestBackend::show_cursor)
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.with(TestBackend::get_cursor_position)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.with(|t| t.set_cursor_position(position))
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.with(TestBackend::clear)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.with(|t| t.clear_region(clear_type))
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.with(|t| t.size())
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.with(TestBackend::window_size)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.with(TestBackend::flush)
    }

    fn scroll_region_up(&mut self, region: Range<u16>, n: u16) -> Result<(), Self::Error> {
        self.with(|t| t.scroll_region_up(region, n))
    }

    fn scroll_region_down(&mut self, region: Range<u16>, n: u16) -> Result<(), Self::Error> {
        self.with(|t| t.scroll_region_down(region, n))
    }
}

/// Runs the chat's own loop, with no key pressed, for as long as `check` takes.
async fn while_running(c: Chat<Watched>, check: impl Future<Output = ()>) {
    let checked = tokio::time::timeout(WAIT_LIMIT, async {
        tokio::select! {
            _ = c.run_loop(futures::stream::pending()) => panic!("the chat ended"),
            () = check => {}
        }
    });
    checked.await.expect("the chat keeps drawing or never drew");
}

#[tokio::test]
async fn the_closing_line_takes_one_frame_when_the_lead_becomes_idle() {
    use crate::panel::tests::{delegating, fixture};
    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (l, _) = delegating(&fx, fake.clone(), fake, None).await;
    let screen = Watched::new(100, 24);
    let mut c = Chat::for_test(l, screen.clone());
    let (_live, rx) = mpsc::unbounded_channel();
    c.live = rx;
    let ts = Timestamp::now();
    c.on_live(LiveEvent::HumanSent {
        ts: ts - time::SignedDuration::seconds(5),
        texts: vec!["look".into()],
    });
    c.on_live(LiveEvent::TurnDone {
        ts,
        usage: Usage::default(),
        cost_usd: Decimal::ZERO,
    });
    c.on_live(LiveEvent::Paused(Pause::EndTurn));
    let steer = c.app.steer.clone();
    while_running(c, async {
        let before = screen.settled().await;
        assert!(!screen.text().contains("Done in"), "{}", screen.text());
        steer.set_idle(true);
        assert_eq!(screen.settled().await, before + 1);
        assert!(screen.text().contains("✦ Done in 5s"), "{}", screen.text());
        // Nothing is left to close, so neither change shows.
        steer.set_idle(false);
        steer.set_idle(true);
        assert_eq!(screen.settled().await, before + 1);
    })
    .await;
}

#[tokio::test]
async fn a_key_held_after_a_picker_closes_lights_up_without_another_event() {
    let e = env();
    for (code, word, draft) in [
        (KeyCode::Esc, "Esc", ""),
        (KeyCode::Enter, "Enter", ""),
        // The open slash menu has its own hint for Esc.
        (KeyCode::Esc, "Esc", "/"),
    ] {
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.motion = false;
        let screen = Watched::new(100, 24);
        let mut c = Chat::for_test(l, screen.clone());
        c.app.busy = true;
        c.app.editor.set(draft);
        c.app.wait_out(KeyEvent::new(code, KeyModifiers::NONE));
        while_running(c, async {
            // The first frame, and on a fast enough host one more when the key works.
            while !screen.text().contains("Working") || !screen.bold("Working", word) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(screen.settled().await <= 2);
        })
        .await;
    }
}

#[tokio::test]
async fn a_held_key_schedules_one_frame_for_when_it_works_again() {
    let e = env();
    for colours in [true, false] {
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.motion = false;
        let mut c = chat_sized(l, 100, 24);
        c.app.set_colours(colours, true, false);
        c.app.busy = true;
        assert!(!c.redraw(&mut 0));
        assert!(c.activity.clock.is_none());
        let before = Instant::now();
        c.app.wait_out_enter();
        let after = Instant::now();
        assert!(!c.redraw(&mut 0));
        let pause = crate::approvals::PAUSE;
        let at = c.activity.clock.expect("a frame for the end of the block");
        assert!((before + pause..=after + pause).contains(&at));
        // The block ends, and no frame is due after the one that shows it.
        c.app.age(pause);
        assert!(!c.redraw(&mut 0));
        assert!(c.activity.clock.is_none());
        // An idle chat names no key, so the block needs no frame.
        c.app.wait_out_enter();
        c.app.busy = false;
        assert!(!c.redraw(&mut 0));
        assert!(c.activity.clock.is_none());
        c.app.pause();
        c.quit().await;
    }
}

#[tokio::test]
async fn enter_lights_up_in_the_frame_after_the_one_that_replaced_the_question() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.motion = false;
    let mut c = chat_sized(l, 100, 24);
    c.app.busy = true;
    let (tx, _answer) = oneshot::channel();
    c.on_request(cards::command("make"), tx);
    assert!(!c.redraw(&mut 0));
    c.on_event(key(KeyCode::Char('n')));
    assert!(c.redraw(&mut 0), "Enter works from this frame on");
    assert!(!c.redraw(&mut 0));
    c.app.busy = false;
    c.quit().await;
}

#[tokio::test]
async fn a_charge_with_no_task_or_event_of_its_own_updates_the_cost() {
    use crate::panel::tests::{delegating, fixture};
    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (l, _) = delegating(&fx, fake.clone(), fake, None).await;
    let mut c = chat_sized(l, 100, 24);
    c.poll_tasks();
    c.draw().unwrap();
    assert!(!c.poll_tasks());
    let meter = c.app.status.meter.clone().unwrap();
    meter.charge(Decimal::new(25, 2));
    assert!(c.poll_tasks());
    c.draw().unwrap();
    assert!(c.live_region().contains("$0.25"));
    assert!(!c.poll_tasks());
    // Too little to change the amount shown.
    meter.charge(Decimal::new(1, 4));
    assert!(!c.poll_tasks());
    meter.mark_partial();
    assert!(c.poll_tasks());
    c.draw().unwrap();
    assert!(!c.poll_tasks());
    c.quit().await;
}
