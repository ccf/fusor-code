use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{Answer, Answered, ApprovalRequest, Asker, FakeProvider, HeldProvider};
use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Rect, Size};
use tokio::sync::oneshot;

use super::{NAMES, name};
use crate::Chat;
use crate::app::{App, PromptInput};
use crate::tests::{Env, chat, chat_sized, end, env, has, launch, rows};

fn model(provider: ProviderId, id: &str) -> ModelRef {
    ModelRef {
        provider,
        model: id.to_owned(),
    }
}

#[test]
fn a_model_with_no_name_row_shows_its_id() {
    use ProviderId::{Anthropic, OpenAi};

    assert_eq!(name(&model(Anthropic, "claude-opus-5-5")), "Opus 5.5");
    assert_eq!(
        name(&model(Anthropic, "claude-unknown-9")),
        "claude-unknown-9"
    );
    assert_eq!(name(&model(OpenAi, "claude-opus-5-5")), "claude-opus-5-5");
}

#[test]
fn every_name_row_has_a_bundled_price_row() {
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    for &(provider, id, _) in NAMES {
        let reference = model(provider, id);
        assert!(prices.lookup_ref(&reference).is_some(), "{reference}");
    }
}

#[test]
fn the_names_table_has_no_duplicate_ids() {
    let mut seen = HashSet::new();
    for &(provider, id, _) in NAMES {
        assert!(seen.insert((provider, id)), "duplicate {provider}:{id}");
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn ask(app: &mut App) -> oneshot::Receiver<Answered> {
    let (tx, rx) = oneshot::channel();
    app.on_request(
        ApprovalRequest {
            tool: "Bash".into(),
            input: serde_json::json!({"command": "one\ntwo\nthree\nfour\nfive"}),
            cwd: "/repo".into(),
            reason: "check".into(),
            asker: Asker::Lead,
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
    rx
}

#[tokio::test]
async fn the_model_command_opens_the_picker_and_esc_closes_it() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.draw().unwrap();
    let before = c.committed();
    c.send("/model");
    let live = c.live_region();
    assert_eq!(live.lines().next(), Some("Select lead"));
    assert!(
        live.starts_with("Select lead\nEnter uses your pick for this session only.\n\nesc close\n")
    );
    assert!(!live.contains('─') && !live.contains("ready ("));
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    let live = c.live_region();
    assert!(live.contains("ready ("));
    assert_eq!(live.lines().filter(|l| l.contains('─')).count(), 2);
    assert_eq!(c.committed(), before);
    assert!(!c.app.interrupting && !c.app.quitting);
    c.on_event(ctrl('c'));
    assert_eq!(c.app.notice.as_deref(), Some("press Ctrl+C again to quit"));
    assert!(!c.app.quitting);
    c.quit().await;
}

#[tokio::test]
async fn keys_typed_in_the_picker_do_not_reach_the_input() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let mode = c.app.status.mode;
    c.send("/model");
    let before = c.committed();
    c.type_str("hello");
    c.on_event(key(KeyCode::Up));
    c.on_event(key(KeyCode::Tab));
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    c.on_event(ctrl('d'));
    c.on_event(ctrl('o'));
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    assert!(c.live_region().contains("Select lead"));
    assert_eq!(c.committed(), before);
    c.on_event(key(KeyCode::Esc));
    assert!(c.app.editor.is_empty());
    assert_eq!(c.app.status.mode, mode);
    assert!(!c.app.quitting);
    c.quit().await;
}

async fn working(e: &Env) -> Chat<TestBackend> {
    let held = Arc::new(HeldProvider::new(vec![end("first line\nstill working")]));
    let mut c = chat(launch(e, held.clone(), None));
    c.send("first");
    c.pump_until(|c| has(&c.committed(), "first line")).await;
    assert_eq!(held.requests().len(), 1);
    c
}

async fn close_while_working(e: &Env, close: Event) {
    let mut c = working(e).await;
    c.send("/model");
    assert!(c.live_region().contains("Select lead"));
    // A held Esc or a doubled Ctrl+C: the repeat lands just after the picker closed.
    for _ in 0..2 {
        c.on_event(close.clone());
        c.draw().unwrap();
        assert!(c.app.picker.is_none());
        assert!(!c.live_region().contains("Select lead"));
        assert!(c.app.busy && !c.app.interrupting && !c.app.quitting);
        assert_eq!(c.app.notice, None);
    }
    c.app.pause();
    c.on_event(close);
    assert!(c.app.interrupting);
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn esc_under_the_picker_does_not_interrupt_a_working_lead() {
    close_while_working(&env(), key(KeyCode::Esc)).await;
}

#[tokio::test]
async fn ctrl_c_under_the_picker_only_closes_it_whether_the_lead_is_idle_or_working() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    c.on_event(ctrl('c'));
    c.draw().unwrap();
    assert!(c.app.picker.is_none());
    assert!(c.live_region().contains("ready ("));
    assert!(!c.app.quitting && !c.app.interrupting);
    assert_eq!(c.app.notice, None);
    // The second of a habitual pair does not arm the quit.
    c.on_event(ctrl('c'));
    assert_eq!(c.app.notice, None);
    c.app.pause();
    c.on_event(ctrl('c'));
    assert_eq!(c.app.notice.as_deref(), Some("press Ctrl+C again to quit"));
    assert!(!c.app.quitting);
    c.quit().await;
    close_while_working(&e, ctrl('c')).await;
}

#[tokio::test]
async fn another_key_after_the_picker_closes_ends_the_wait_for_a_repeat() {
    let e = env();
    let mut c = working(&e).await;
    c.send("/model");
    c.on_event(key(KeyCode::Esc));
    c.type_str("x");
    c.on_event(key(KeyCode::Esc));
    assert!(c.app.interrupting);
    c.on_event(ctrl('u'));
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn the_picker_closes_when_the_run_ends() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    assert!(c.app.picker.is_some());
    assert!(c.end_run(&Ok(None)).is_none());
    assert!(c.app.picker.is_none());
    c.app.ending = false;
    c.quit().await;
}

#[tokio::test]
async fn ctrl_c_closes_a_picker_hidden_by_an_approval_prompt_and_the_prompt_stays() {
    let e = env();
    let mut c = working(&e).await;
    c.send("/model");
    let mut rx = ask(&mut c.app);
    c.on_event(ctrl('c'));
    assert!(c.app.picker.is_none());
    assert!(!c.app.interrupting);
    assert!(c.app.approvals.current().is_some());
    assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    c.app.pause();
    c.type_str("y");
    c.draw().unwrap();
    assert!(!c.live_region().contains("Select lead"));
    c.on_event(ctrl('c'));
    assert!(c.app.interrupting);
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn an_approval_prompt_takes_the_keys_and_the_picker_returns_as_it_was() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    let mut rx = ask(&mut c.app);
    c.app.pause();
    c.draw().unwrap();
    let live = c.live_region();
    assert!(live.contains("Allow Bash?") && !live.contains("Select lead"));
    c.type_str("y");
    assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
    c.draw().unwrap();
    assert!(c.live_region().contains("Select lead"));
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn keys_during_the_approval_pause_reach_neither_the_draft_nor_the_picker() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    c.app.pause();
    c.type_str("a");
    let mut rx = ask(&mut c.app);
    c.type_str("x");
    c.on_event(key(KeyCode::Esc));
    assert!(c.app.editor.is_empty());
    assert!(c.app.picker.is_some());
    assert!(c.app.approvals.current().is_some());
    assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    c.app.pause();
    c.type_str("y");
    c.draw().unwrap();
    assert!(c.live_region().contains("Select lead"));
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn a_paste_under_the_picker_is_dropped() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    c.on_event(Event::Paste("hidden\ndraft".into()));
    assert!(c.app.editor.is_empty());
    let _rx = ask(&mut c.app);
    c.on_event(Event::Paste("still hidden".into()));
    assert!(c.app.editor.is_empty());
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.on_event(Event::Paste("a\ncomment".into()));
    assert!(matches!(&c.app.prompt, PromptInput::Comment(ed) if ed.text() == "a comment"));
    c.on_event(key(KeyCode::Enter));
    c.on_event(key(KeyCode::Esc));
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn the_model_command_is_refused_while_the_session_ends() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    for (quitting, rows) in [(true, 30), (false, 8)] {
        c.app.quitting = quitting;
        c.app.ending = !quitting;
        c.app.set_rows(rows);
        c.send("/model");
        assert_eq!(
            c.app.notice.as_deref(),
            Some("not available: the session is ending")
        );
        assert!(!c.live_region().contains("Select lead"));
    }
    c.app.ending = false;
    c.quit().await;
}

#[track_caller]
fn area(c: &mut Chat<TestBackend>, height: u16) -> Rect {
    let area = c.term.get_frame().area();
    assert_eq!(area.height, height);
    assert_eq!(c.height, area.height);
    area
}

fn resize(c: &mut Chat<TestBackend>, rows: u16) {
    c.term.backend_mut().resize(80, rows);
    c.draw().unwrap();
}

fn close_picker(c: &mut Chat<TestBackend>) {
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    assert!(c.app.picker.is_none());
}

#[tokio::test]
async fn the_picker_takes_its_rows_and_gives_them_back() {
    for (delegating, usual) in [(false, 10), (true, 16)] {
        let e = env();
        let fake = Arc::new(FakeProvider::new(vec![end("hello")]));
        let mut c = chat(launch(&e, fake, None));
        c.app.delegating = delegating;
        c.send("first");
        c.idle().await;
        let before = c.committed();
        assert!(has(&before, "hello"));
        let original = area(&mut c, usual);
        c.send("/model");
        assert_eq!(area(&mut c, usual + 2).y, original.y);
        assert_eq!(c.live_region().lines().next(), Some("Select lead"));
        assert_eq!(c.committed(), before);
        close_picker(&mut c);
        assert_eq!(area(&mut c, usual), original);
        let screen = rows(c.term.backend().buffer());
        let bottom = usize::from(original.bottom());
        assert_eq!(screen[bottom..bottom + 2], ["", ""]);
        assert_eq!(c.live_region().matches(&"─".repeat(80)).count(), 2);
        assert_eq!(c.committed(), before);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_area_is_capped_at_the_terminals_height_before_it_is_made() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("hello")]));
    let mut c = chat_sized(launch(&e, fake, None), 80, 12);
    c.app.delegating = true;
    assert_eq!(c.wanted_height(12), 16);
    c.send("first");
    area(&mut c, 12);
    c.idle().await;
    let before = c.committed();
    assert!(has(&before, "hello"));
    assert_eq!(area(&mut c, 12).y, 0);
    c.send("/model");
    assert!(c.app.picker.is_some());
    assert_eq!(c.wanted_height(12), 12);
    assert_eq!(area(&mut c, 12).y, 0);
    assert_eq!(c.committed(), before);
    close_picker(&mut c);
    assert_eq!(area(&mut c, 12).y, 0);
    assert_eq!(c.committed(), before);
    c.quit().await;
}

#[tokio::test]
async fn a_short_terminal_that_grows_gets_the_usual_height_back() {
    let e = env();
    let start = |height| {
        chat_sized(
            launch(&e, Arc::new(FakeProvider::default()), None),
            80,
            height,
        )
    };

    let mut c = start(11);
    c.draw().unwrap();
    area(&mut c, 11);
    resize(&mut c, 9);
    area(&mut c, 9);
    resize(&mut c, 30);
    area(&mut c, 10);
    let live = c.live_region();
    assert_eq!(live.matches(&"─".repeat(80)).count(), 2);
    assert!(live.contains("ready ("));
    c.quit().await;

    let mut c = start(30);
    c.send("/model");
    area(&mut c, 12);
    resize(&mut c, 9);
    area(&mut c, 9);
    assert!(c.app.picker.is_none());
    assert!(has(&c.committed(), "this terminal has 9"));
    resize(&mut c, 30);
    area(&mut c, 10);
    c.quit().await;

    let mut c = start(12);
    c.app.delegating = true;
    c.draw().unwrap();
    area(&mut c, 12);
    c.send("/model");
    area(&mut c, 12);
    close_picker(&mut c);
    area(&mut c, 12);
    resize(&mut c, 40);
    area(&mut c, 16);
    c.quit().await;
}

#[tokio::test]
async fn a_single_spare_row_above_goes_to_the_picker() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 80, 13);
    c.draw().unwrap();
    area(&mut c, 10);
    c.send("/model");
    area(&mut c, 13);
    close_picker(&mut c);
    area(&mut c, 10);
    c.quit().await;
}

#[tokio::test]
async fn under_10_rows_the_picker_does_not_open_and_the_chat_says_so() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 80, 8);
    assert_eq!(c.height, 10);
    c.send("/model");
    area(&mut c, 8);
    assert!(c.app.picker.is_none());
    assert!(has(
        &c.committed(),
        "The picker needs 10 rows; this terminal has 8. Use /model NAME."
    ));
    c.type_str("x");
    assert_eq!(c.app.editor.text(), "x");
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn a_resize_under_an_open_picker_re_creates_its_rows_and_closes_it_under_10() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/model");
    resize(&mut c, 20);
    assert!(c.app.picker.is_some());
    assert_eq!(area(&mut c, 12).y, 0);
    assert!(!has(&c.committed(), "Select lead"));
    assert_eq!(c.live_region().matches("Select lead").count(), 1);
    resize(&mut c, 9);
    assert!(c.app.picker.is_none());
    assert!(c.live_region().contains("ready ("));
    c.draw().unwrap();
    assert_eq!(
        c.committed()
            .join("\n")
            .matches("this terminal has 9")
            .count(),
        1
    );
    c.quit().await;
}

#[tokio::test]
async fn the_task_panel_stays_above_the_open_picker() {
    let e = env();
    let launch = launch(&e, Arc::new(FakeProvider::default()), None);
    let model = launch.cfg.model.clone();
    let task = |id, title: &str| fusor_supervisor::TaskRow {
        id: fusor_protocol::task::TaskId(id),
        title: title.into(),
        state: fusor_protocol::task::TaskState::Running,
        model: model.clone(),
        spent: Default::default(),
        since: std::time::SystemTime::now(),
        paused: None,
    };
    let mut c = chat(launch);
    c.app.delegating = true;
    c.app.on_tasks(vec![task(1, "first task")], vec![]);
    c.send("/model");
    area(&mut c, 18);
    let live = c.live_region();
    assert!(live.lines().next().unwrap().contains("first task"));
    assert_eq!(live.lines().nth(1), Some("Select lead"));
    c.app.on_tasks(vec![task(1, "updated task")], vec![]);
    c.draw().unwrap();
    assert!(
        c.live_region()
            .lines()
            .next()
            .unwrap()
            .contains("updated task")
    );

    c.app
        .on_tasks((1..=6).map(|id| task(id, "task")).collect(), vec![]);
    let mut term = ratatui::Terminal::new(TestBackend::new(80, 10)).unwrap();
    term.draw(|f| crate::render(&c.app, f)).unwrap();
    let screen = rows(term.backend().buffer());
    assert_eq!(screen[0], "Select lead");
    assert!(!has(&screen, "task"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_closed_picker_leaves_nothing_in_the_scrollback() {
    let e = env();
    let reply = (1..=30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let fake = Arc::new(FakeProvider::new(vec![end("hello"), end(&reply)]));
    let mut c = chat(launch(&e, fake, None));
    c.send("first");
    c.idle().await;
    c.send("/model");
    assert!(c.live_region().contains("Select lead"));
    close_picker(&mut c);
    c.send("second");
    c.idle().await;
    let committed = c.committed();
    assert!(has(&committed, "line 30"));
    let live = c.live_region();
    for text in [
        "Select lead",
        "Enter uses your pick for this session only.",
        "esc close",
    ] {
        assert!(!has(&committed, text) && !live.contains(text), "{text}");
    }
    c.quit().await;
}

/// A terminal that can stop answering where its cursor is, as a real one's query times out.
#[derive(Clone)]
struct Flaky {
    inner: TestBackend,
    silent: Arc<AtomicBool>,
}

#[derive(Debug)]
struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the terminal did not say where its cursor is")
    }
}

impl std::error::Error for NoAnswer {}

fn sure<T>(r: Result<T, std::convert::Infallible>) -> Result<T, NoAnswer> {
    r.map_err(|e| match e {})
}

impl Backend for Flaky {
    type Error = NoAnswer;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), NoAnswer>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        sure(self.inner.draw(content))
    }

    fn append_lines(&mut self, n: u16) -> Result<(), NoAnswer> {
        sure(self.inner.append_lines(n))
    }

    fn hide_cursor(&mut self) -> Result<(), NoAnswer> {
        sure(self.inner.hide_cursor())
    }

    fn show_cursor(&mut self) -> Result<(), NoAnswer> {
        sure(self.inner.show_cursor())
    }

    fn get_cursor_position(&mut self) -> Result<Position, NoAnswer> {
        if self.silent.load(Ordering::Relaxed) {
            return Err(NoAnswer);
        }
        sure(self.inner.get_cursor_position())
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), NoAnswer> {
        sure(self.inner.set_cursor_position(position))
    }

    fn clear(&mut self) -> Result<(), NoAnswer> {
        sure(self.inner.clear())
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), NoAnswer> {
        sure(self.inner.clear_region(clear_type))
    }

    fn size(&self) -> Result<Size, NoAnswer> {
        sure(self.inner.size())
    }

    fn window_size(&mut self) -> Result<WindowSize, NoAnswer> {
        sure(self.inner.window_size())
    }

    fn flush(&mut self) -> Result<(), NoAnswer> {
        sure(self.inner.flush())
    }

    fn scroll_region_up(&mut self, region: Range<u16>, n: u16) -> Result<(), NoAnswer> {
        sure(self.inner.scroll_region_up(region, n))
    }

    fn scroll_region_down(&mut self, region: Range<u16>, n: u16) -> Result<(), NoAnswer> {
        sure(self.inner.scroll_region_down(region, n))
    }
}

#[tokio::test]
async fn a_live_area_that_cannot_be_re_created_is_left_as_it_was() {
    let e = env();
    let silent = Arc::new(AtomicBool::new(false));
    let backend = Flaky {
        inner: TestBackend::new(80, 30),
        silent: silent.clone(),
    };
    let launch = launch(&e, Arc::new(FakeProvider::default()), None);
    let Ok(mut c) = Chat::start(launch, backend, false, tokio::sync::watch::channel(None).1) else {
        panic!("start failed");
    };
    let screen = |c: &Chat<Flaky>| rows(c.term.backend().inner.buffer());
    let send = |c: &mut Chat<Flaky>, s: &str| {
        for ch in s.chars() {
            c.on_event(key(KeyCode::Char(ch)));
        }
        c.on_event(key(KeyCode::Enter));
    };
    c.draw().unwrap();
    let usual = screen(&c);
    assert!(has(&usual, "ready ("));

    // Opening: nothing is cleared, and no picker is left open over an area never made.
    silent.store(true, Ordering::Relaxed);
    send(&mut c, "/model");
    assert!(c.app.picker.is_some());
    // The same draw goes on in the area as it was and shows why the picker closed, so
    // the person sees it without pressing another key.
    c.draw().unwrap();
    assert!(has(&screen(&c), "the picker closed"));
    assert!(!has(&screen(&c), "Select lead"));
    assert!(c.app.picker.is_none());
    assert_eq!(c.height, 10);
    assert!(
        c.app
            .notice
            .as_deref()
            .unwrap()
            .contains("the picker closed")
    );
    c.draw().unwrap();
    assert!(has(&screen(&c), "ready ("));

    // Closing: the picker's rows stay on screen until the usual area exists.
    silent.store(false, Ordering::Relaxed);
    send(&mut c, "/model");
    c.draw().unwrap();
    let open = screen(&c);
    assert!(has(&open, "Select lead"));
    c.on_event(key(KeyCode::Esc));
    silent.store(true, Ordering::Relaxed);
    assert!(c.draw().is_err());
    assert_eq!(screen(&c), open);
    assert_eq!(c.height, 12);
    silent.store(false, Ordering::Relaxed);
    c.draw().unwrap();
    assert_eq!(c.height, 10);
    let after = screen(&c);
    assert!(has(&after, "ready (") && !has(&after, "Select lead"));

    send(&mut c, "/quit");
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        c.run_loop(futures::stream::pending()),
    )
    .await
    .expect("the session ends after /quit");
}
