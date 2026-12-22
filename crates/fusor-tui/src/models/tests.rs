use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{
    Answer, Answered, ApprovalRequest, Asker, ContextReading, FakeProvider, HeldProvider,
    LiveEvent, SwitchRequest,
};
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use fusor_protocol::{CacheTier, CompactionReason, ErrorClass, LogEvent, ModelRef, ProviderId};
use fusor_provider::catalogue;
use fusor_provider::pricing::{BUILTIN_PRICES, PriceTable, load_price_table};
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::{Color, Modifier};
use rust_decimal::Decimal;
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use super::{Cursor, Facts, Group, PICKER_CAP, WarningFacts, estimate, groups, name, vendor_name};
use crate::app::{App, PromptInput};
use crate::tests::{
    Env, WAIT_LIMIT, chat, chat_sized, end, env, has, launch, rows, run_to_end, wait_until,
};
use crate::{Chat, TuiLaunch};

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
    for row in catalogue::names() {
        let reference = model(row.provider, row.id);
        assert!(prices.lookup_ref(&reference).is_some(), "{reference}");
        assert_eq!(name(&reference), row.name);
    }
}

#[test]
fn a_superseded_model_keeps_its_name_but_no_current_row() {
    for row in catalogue::names().filter(|row| row.superseded) {
        assert_ne!(name(&model(row.provider, row.id)), row.id);
        assert!(catalogue::find(row.provider, row.id).is_none());
    }
}

#[test]
fn the_names_table_has_no_duplicate_ids() {
    let mut seen = HashSet::new();
    for row in catalogue::names() {
        assert!(seen.insert((row.provider, row.id)), "duplicate {}", row.id);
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
    assert!(live.starts_with(
        "Select lead\nEnter uses your pick for this session only.\n\n  ▾ Anthropic\n"
    ));
    assert!(!live.contains('─') && !live.contains("Ready · "));
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    let live = c.live_region();
    assert!(live.contains("Ready · "));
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
    // A fixed table with every model priced: Up lands on a row that Enter can choose.
    let fake = Arc::new(FakeProvider::default());
    let mut c = chat(picker_launch(&e, fake.clone()));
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
    c.draw().unwrap();
    assert!(c.live_region().contains("❯   1. Fable 5.2"));
    assert_eq!(c.committed(), before);
    assert!(c.app.editor.is_empty());
    assert_eq!(c.app.status.mode, mode);
    assert!(!c.app.quitting);
    // Enter is the picker's too: it chooses the row and sends nothing typed here.
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    assert!(c.app.picker.is_none());
    assert_eq!(
        c.app.ctl.as_ref().unwrap().waiting(),
        Some(model(Anthropic, FABLE_CURRENT))
    );
    let mut after = c.committed();
    assert!(!has(&after, "hello"));
    after.retain(|row| !before.contains(row));
    assert!(after[0].contains("model: anthropic:claude-fable-5-2 from the next request."));
    assert!(c.app.editor.is_empty() && !c.app.busy);
    assert!(fake.requests().is_empty());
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
    assert!(c.live_region().contains("Ready · "));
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
    assert!(live.contains("Ready · "));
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
    // Four models and their provider take 12 rows, leaving one spare.
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.cfg.model = model(OpenAi, LUNA);
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    l.deps
        .prices
        .models
        .retain(|id, _| id.starts_with("openai:"));
    let mut c = chat_sized(l, 80, 13);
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
    assert!(c.live_region().contains("Ready · "));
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
        usage: None,
        spent: Default::default(),
        since: std::time::SystemTime::now(),
        on_plan: false,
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
    /// How many more times it answers before it stops.
    answers: Arc<AtomicU64>,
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
        let left = self.answers.load(Ordering::Relaxed);
        if left == 0 {
            return Err(NoAnswer);
        }
        self.answers.store(left - 1, Ordering::Relaxed);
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
        answers: Arc::new(AtomicU64::new(u64::MAX)),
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
    assert!(has(&usual, "Ready · "));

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
    assert!(has(&screen(&c), "Ready · "));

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
    assert!(has(&after, "Ready · ") && !has(&after, "Select lead"));

    send(&mut c, "/quit");
    run_to_end(c).await;
}

/// A chat under a 30-line reply, with a draft typed, so the cursor is below the area's top.
/// The draft has three lines and the cursor is on the first, four rows down: a top counted
/// twice from there is still on a 9-row screen.
async fn drafting_under_a_long_reply(e: &Env, backend: Flaky) -> (Chat<Flaky>, Vec<String>) {
    let reply: Vec<String> = (1..=30).map(|i| format!("line-{i}.")).collect();
    let fake = Arc::new(FakeProvider::new(vec![end(&reply.join("\n"))]));
    let launch = launch(e, fake, None);
    let Ok(mut c) = Chat::start(launch, backend, false, tokio::sync::watch::channel(None).1) else {
        panic!("start failed");
    };
    for ch in "start".chars() {
        c.on_event(key(KeyCode::Char(ch)));
    }
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    while c.app.busy {
        let ev = tokio::time::timeout(WAIT_LIMIT, c.live.recv()).await;
        c.on_live(ev.expect("the reply in time").expect("a live session"));
        c.draw().unwrap();
    }
    for ch in ['a', 'b'] {
        c.on_event(key(KeyCode::Char(ch)));
        c.on_event(ctrl('j'));
    }
    c.on_event(key(KeyCode::Char('c')));
    for _ in 0..2 {
        c.on_event(key(KeyCode::Up));
    }
    c.draw().unwrap();
    assert_eq!(c.cursor_row, 4);
    (c, reply)
}

/// Makes the terminal shorter as tmux and xterm do: the cursor's row becomes the last one,
/// the rows that no longer fit above it go to the scrollback and those below it are lost.
fn shorten(term: &mut TestBackend, rows: u16) {
    let Size { width, height } = term.size().unwrap();
    let at = term.get_cursor_position().unwrap();
    term.set_cursor_position((0, height - 1)).unwrap();
    term.append_lines(at.y + 1 - rows).unwrap();
    term.resize(width, rows);
    term.set_cursor_position((at.x, rows - 1)).unwrap();
}

fn everything(term: &TestBackend) -> Vec<String> {
    let mut all = rows(term.scrollback());
    all.extend(rows(term.buffer()));
    all
}

// Making the shorter area asks for the cursor a second time, after it was moved to the
// area's top. The retry must not count the draft's rows from there again.
#[tokio::test]
async fn a_shrink_retried_after_its_second_cursor_query_fails_keeps_every_reply_line() {
    let e = env();
    let answers = Arc::new(AtomicU64::new(u64::MAX));
    let backend = Flaky {
        inner: TestBackend::new(80, 30),
        silent: Arc::new(AtomicBool::new(false)),
        answers: answers.clone(),
    };
    let (mut c, reply) = drafting_under_a_long_reply(&e, backend).await;

    shorten(&mut c.term.backend_mut().inner, 9);
    answers.store(1, Ordering::Relaxed);
    assert!(c.draw().is_err());
    answers.store(u64::MAX, Ordering::Relaxed);
    c.draw().unwrap();

    assert_eq!(c.height, 9);
    let all = everything(&c.term.backend().inner);
    for line in &reply {
        let count = all.iter().filter(|row| row.contains(line.as_str())).count();
        assert_eq!(count, 1, "{line}\n{}", all.join("\n"));
    }
    assert!(has(&all, "› a"), "{}", all.join("\n"));
}

// The loop's own step: an idle chat gets no other event to draw on, so a draw that failed
// stays pending for the next tick, but not for ever from a terminal that never answers.
#[tokio::test]
async fn a_failed_draw_stays_pending_for_a_few_ticks_and_no_longer() {
    let e = env();
    let answers = Arc::new(AtomicU64::new(u64::MAX));
    let backend = || Flaky {
        inner: TestBackend::new(80, 30),
        silent: Arc::new(AtomicBool::new(false)),
        answers: answers.clone(),
    };
    #[track_caller]
    fn shrunk(c: &Chat<Flaky>, reply: &[String]) {
        assert_eq!(c.height, 9);
        let all = everything(&c.term.backend().inner);
        for line in reply {
            let count = all.iter().filter(|row| row.contains(line.as_str())).count();
            assert_eq!(count, 1, "{line}\n{}", all.join("\n"));
        }
        assert!(has(&all, "› a"), "{}", all.join("\n"));
    }
    let (mut c, reply) = drafting_under_a_long_reply(&e, backend()).await;
    let mut failed = 0;

    // One failure, and the next tick's attempt shows the shorter layout.
    shorten(&mut c.term.backend_mut().inner, 9);
    let old = everything(&c.term.backend().inner);
    answers.store(0, Ordering::Relaxed);
    assert!(c.redraw(&mut failed));
    assert_eq!(everything(&c.term.backend().inner), old);
    assert_eq!(c.height, 10);
    answers.store(u64::MAX, Ordering::Relaxed);
    assert!(!c.redraw(&mut failed));
    assert_eq!(failed, 0);
    shrunk(&c, &reply);

    // A terminal that never answers is asked a few times, each changing nothing.
    let f = env();
    let (mut c, reply) = drafting_under_a_long_reply(&f, backend()).await;
    shorten(&mut c.term.backend_mut().inner, 9);
    let old = everything(&c.term.backend().inner);
    answers.store(0, Ordering::Relaxed);
    for attempt in 1..=crate::DRAW_RETRIES {
        let pending = c.redraw(&mut failed);
        assert_eq!(pending, attempt < crate::DRAW_RETRIES, "attempt {attempt}");
        assert_eq!(everything(&c.term.backend().inner), old);
    }
    // An event sets the redraw pending again: one more attempt, and no more after it fails.
    c.on_event(key(KeyCode::Right));
    assert!(!c.redraw(&mut failed));
    assert_eq!(everything(&c.term.backend().inner), old);
    // The terminal answers the attempt after the next event, and the count starts again.
    answers.store(u64::MAX, Ordering::Relaxed);
    c.on_event(key(KeyCode::Left));
    assert!(!c.redraw(&mut failed));
    assert_eq!(failed, 0);
    shrunk(&c, &reply);
}

// A cursor reported below the last row puts the area's top where it cannot be. Nothing is
// cleared from that row: the resize is ratatui's own, as it is when the width changes too.
#[tokio::test]
async fn a_shrink_with_the_cursor_reported_off_the_screen_is_left_to_the_library() {
    let (e, f) = (env(), env());
    let mut chats = Vec::new();
    for env in [&e, &f] {
        let fake = Arc::new(FakeProvider::new(vec![end("hello")]));
        let mut c = chat(launch(env, fake, None));
        c.send("first");
        c.idle().await;
        c.send("/model");
        area(&mut c, 12);
        // The picker parks the cursor on its top row, so the report is the top itself.
        assert_eq!(c.cursor_row, 0);
        let term = c.term.backend_mut();
        term.resize(80, 11);
        term.set_cursor_position((0, 11)).unwrap();
        chats.push(c);
    }
    let [c, library] = &mut chats[..] else {
        unreachable!()
    };
    library.last_size.width += 1;

    c.draw().unwrap();
    library.draw().unwrap();

    assert_eq!(area(c, 11), area(library, 11));
    assert_eq!(c.screen(), library.screen());
    assert!(c.live_region().contains("Select lead"));
}

const OPUS_ID: &str = "claude-opus-5-5";
const SONNET_ID: &str = "claude-sonnet-5-5";
const FABLE_ID: &str = "claude-fable-5-1";
const FABLE_CURRENT: &str = "claude-fable-5-2";
const FOOTER: &str = "↑↓ move · ←→ fold · 1-9 jump · / filter · enter use this session · esc close";
const ROOMY: [&str; 12] = [
    "Select lead",
    "Enter uses your pick for this session only.",
    "",
    "  ▾ Anthropic",
    "    1. Fable 5.2         Most capable                                            $8 in / $40 out",
    "❯   2. Opus 5.5 ✓        For long coding work                                    $4 in / $20 out",
    "    3. Sonnet 5.5        Routine work, lower price                               $2 in / $10 out",
    "    4. Haiku 5.5         Fast and cheap                                     $0.10 in / $0.50 out",
    "",
    "claude-opus-5-5 · sent to Anthropic, as now · 1,000k window",
    "",
    FOOTER,
];

fn picker_prices() -> PriceTable {
    let mut prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    prices.models.retain(|id, _| id.starts_with("claude-"));
    assert_eq!(prices.models.len(), 5);
    for price in prices.models.values_mut() {
        price.context_window = Some(1_000_000);
    }
    prices
}

fn picker_launch(e: &Env, fake: Arc<FakeProvider>) -> TuiLaunch {
    let mut l = launch(e, fake, None);
    l.providers.add_fake(l.deps.provider.clone());
    l.deps.prices = picker_prices();
    l
}

fn opened(l: TuiLaunch) -> Chat<TestBackend> {
    let mut c = chat_sized(l, 100, 30);
    c.send("/model");
    c
}

fn rendered(app: &App, width: u16, height: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|frame| crate::render(app, frame)).unwrap();
    let screen = rows(term.backend().buffer());
    assert!(
        screen
            .iter()
            .all(|s| s.width() <= usize::from(width.min(96)))
    );
    screen
}

fn press(c: &mut Chat<TestBackend>, code: KeyCode) {
    c.on_event(key(code));
    c.draw().unwrap();
}

fn detail_for(app: &App, model: &ModelRef) -> String {
    let ctl = app.ctl.as_ref().unwrap();
    Facts::new(ctl, ctl.waiting()).detail(model)
}

#[tokio::test]
async fn the_picker_shows_every_row_at_30_rows_by_100_columns() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let top = area(&mut c, 12).y;
    assert_eq!(c.live_region().lines().take(12).collect::<Vec<_>>(), ROOMY);
    c.app.colour_enabled = true;
    c.app.true_colour = true;
    c.draw().unwrap();
    let buf = c.term.backend().buffer();
    assert!(buf[(0, top)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(0, top + 5)].modifier.contains(Modifier::DIM));
    assert_eq!(buf[(0, top + 5)].fg, Color::Rgb(59, 157, 255));
    for y in 4..=7 {
        assert!(buf[(25, top + y)].modifier.contains(Modifier::DIM));
    }
    c.app.true_colour = false;
    c.draw().unwrap();
    assert_eq!(c.term.backend().buffer()[(0, top + 5)].fg, Color::Blue);
    c.app.colour_enabled = false;
    c.draw().unwrap();
    assert_eq!(c.term.backend().buffer()[(0, top + 5)].fg, Color::Reset);
    close_picker(&mut c);
    let bottom = usize::from(area(&mut c, 10).bottom());
    assert_eq!(
        rows(c.term.backend().buffer())[bottom..bottom + 2],
        ["", ""]
    );
    c.quit().await;
}

#[tokio::test]
async fn a_model_row_shows_its_list_token_rates() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    let mut extra = l.deps.prices.models["claude-haiku-5-5"].clone();
    assert!(extra.long_prompt.is_some());
    extra.base.input = "2.50".parse().unwrap();
    extra.base.output = "0.125".parse().unwrap();
    l.deps.prices.models.insert("extra".into(), extra);
    let mut c = opened(l);
    let screen = rendered(&c.app, 100, 13);
    for (row, price) in screen[4..].iter().zip([
        "$8 in / $40 out",
        "$4 in / $20 out",
        "$2 in / $10 out",
        "$0.10 in / $0.50 out",
        "$2.50 in / $0.125 out",
    ]) {
        assert_eq!(row.width(), 96);
        assert!(row.ends_with(price), "{row}");
    }
    close_picker(&mut c);
    c.quit().await;
}

const LUNA: &str = "gpt-6-luna";
const ALL: [ProviderId; 3] = [Anthropic, OpenAi, OpenRouter];

fn wide_launch(e: &Env, keyed: &[ProviderId]) -> TuiLaunch {
    let mut l = launch(e, Arc::new(FakeProvider::default()), None);
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    for &id in keyed {
        l.providers
            .add_fake(Arc::new(FakeProvider::default().with_id(id)));
    }
    l
}

#[tokio::test]
async fn select_lead_lists_every_provider_with_a_priced_model() {
    let e = env();
    let mut c = opened(wide_launch(&e, &[Anthropic, OpenAi]));
    // The last provider is one row below the visible area.
    let top = area(&mut c, 14).y;
    let mut expected: Vec<_> = ROOMY.into_iter().filter(|s| !s.is_empty()).collect();
    let title = format!("Select lead{:>85}", "1-10 of 11");
    expected[0] = &title;
    expected.splice(7..7, [
        "  ▾ OpenAI",
        "    5. GPT-6.3 Astra     For complex coding work                                 $8 in / $40 out",
        "    6. GPT-6.2 Sol       For everyday coding                                     $2 in / $10 out",
        "    7. GPT-6.1 Terra     Lower-cost coding                                        $1 in / $5 out",
        "    8. GPT-6 Luna        Fast and affordable                                $0.10 in / $0.50 out",
    ]);
    assert_eq!(
        c.live_region().lines().take(14).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(super::picker_rows(c.app.ctl.as_ref().unwrap()), 14);
    c.type_str("8");
    press(&mut c, KeyCode::Down);
    let router = format!("❯ ▸ OpenRouter (3 models){:>71}", "no key");
    assert_eq!(c.live_region().lines().nth(11), Some(router.as_str()));
    for x in 0..96 {
        assert!(
            c.term.backend().buffer()[(x, top + 11)]
                .modifier
                .contains(Modifier::DIM)
        );
    }
    close_picker(&mut c);
    c.quit().await;
}

#[test]
fn a_provider_with_no_priced_model_is_not_listed() {
    let mut prices = picker_prices();
    prices
        .models
        .insert("local:anything".into(), prices.models[OPUS_ID].clone());
    let listed = groups(&prices, &model(Anthropic, OPUS_ID), None);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].provider, Anthropic);
    assert_eq!(listed[0].models.len(), 4);
}

#[tokio::test]
async fn a_superseded_model_is_listed_only_where_it_is_in_use_or_waits() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    let fable = model(Anthropic, FABLE_ID);
    assert!(!listed_ids(&l.deps.prices, &l.cfg.model, None).contains(&FABLE_ID.to_owned()));
    l.cfg.model = fable.clone();
    let mut c = opened(l);
    area(&mut c, 14);
    assert!(c.live_region().contains("❯   2. Fable 5.1 ✓"));
    close_picker(&mut c);
    c.quit().await;

    let mut l = wide_launch(&e, &ALL);
    l.cfg.model = model(OpenAi, LUNA);
    let mut c = opened(l);
    let ctl = c.app.ctl.as_ref().unwrap();
    ctl.switch
        .set(fable.clone(), (ctl.cache_intent)(&fable))
        .unwrap();
    c.draw().unwrap();
    assert!(c.live_region().contains("    2. Fable 5.1 →"));
    close_picker(&mut c);
    c.quit().await;

    let mut prices = picker_prices();
    let lead = model(OpenAi, FABLE_ID);
    prices
        .models
        .insert(lead.to_string(), prices.models[FABLE_ID].clone());
    let listed = groups(&prices, &lead, None);
    assert!(!listed[0].models.iter().any(|m| m.model == FABLE_ID));
    assert!(listed[1].models.contains(&lead));
}

#[tokio::test]
async fn a_superseded_row_goes_when_the_lead_moves_to_another_provider() {
    let e = env();
    let mut l = wide_launch(&e, &[Anthropic, OpenAi]);
    l.cfg.model = model(Anthropic, FABLE_ID);
    let mut c = opened(l);
    area(&mut c, 14);
    assert!(c.live_region().contains("❯   2. Fable 5.1 ✓"));
    c.on_live(LiveEvent::ModelSwitched {
        from: model(Anthropic, FABLE_ID),
        to: model(OpenAi, LUNA),
        undone: None,
    });
    c.draw().unwrap();
    area(&mut c, 14);
    assert!(!c.live_region().contains("Fable 5.1"));
    assert!(c.live_region().contains("❯   8. GPT-6 Luna ✓"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_provider_with_no_key_counts_only_the_models_it_lists() {
    let e = env();
    let mut l = wide_launch(&e, &[OpenAi]);
    l.cfg.model = model(OpenAi, LUNA);
    let mut c = opened(l);
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[2].starts_with("  ▸ Anthropic (4 models)"));
    assert!(screen[2].ends_with("no key"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_provider_with_no_key_does_not_open_and_says_what_to_set() {
    let e = env();
    let mut c = opened(wide_launch(&e, &[Anthropic, OpenAi]));
    c.type_str("8");
    press(&mut c, KeyCode::Down);
    let screen = c.live_region();
    assert!(screen.contains("❯ ▸ OpenRouter (3 models)"));
    assert!(screen.contains("OpenRouter · no key · set OPENROUTER_API_KEY to an OpenRouter API key, or run `fusor setup`"));
    assert!(screen.contains("↑↓ move · ←→ fold · 1-9 jump · / filter · esc close"));
    for key in [KeyCode::Enter, KeyCode::Right, KeyCode::Left] {
        press(&mut c, key);
        assert_eq!(c.live_region(), screen);
        assert!(c.app.ctl.as_ref().unwrap().waiting().is_none());
    }
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_filter_does_not_open_a_provider_with_no_key() {
    let e = env();
    let mut c = opened(wide_launch(&e, &[Anthropic, OpenAi]));
    c.type_str("/luna");
    let screen = rendered(&c.app, 100, 17);
    assert!(screen[0].ends_with("1 match"));
    assert_eq!(screen[3], "  ▾ OpenAI");
    assert!(screen[4].contains("1. GPT-6 Luna"));
    assert!(screen[6].contains("▸ OpenRouter (1 model)"));
    assert!(screen[6].ends_with("no key"));
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn with_a_key_openrouter_lists_every_vendor() {
    let e = env();
    let mut c = opened(wide_launch(&e, &ALL));
    // Nine is the last digit shortcut. The two remaining models scroll into view.
    c.type_str("9");
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 100, 20);
    assert_eq!(screen[0], format!("Select lead{:>85}", "4-13 of 14"));
    assert_eq!(screen[9], "  ▾ OpenRouter");
    assert!(screen[10].starts_with("    9. Opus 5.5 "));
    assert!(screen[11].starts_with("❯      Haiku 5.5 "));
    assert_eq!(screen[14..], ["", "", "", "", "", ""]);
    press(&mut c, KeyCode::Down);
    let last = rendered(&c.app, 100, 20);
    assert_eq!(last[0], format!("Select lead{:>85}", "5-14 of 14"));
    assert!(last[11].starts_with("❯      GPT-6 Luna "));
    assert_eq!(
        last[12],
        "openai/gpt-6-luna · sent to OpenAI through OpenRouter, from the next turn · 1,050k window"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_row_at_another_provider_says_where_it_is_sent() {
    let e = env();
    let mut c = opened(wide_launch(&e, &ALL));
    c.type_str("5");
    assert!(rendered(&c.app, 100, 20)[12].contains(" · sent to OpenAI, from the next turn · "));
    c.type_str("3");
    assert!(rendered(&c.app, 100, 20)[12].contains(" · sent to Anthropic, as now · "));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_list_does_not_change_when_the_lead_moves() {
    let e = env();
    let mut c = opened(wide_launch(&e, &ALL));
    let from = model(Anthropic, OPUS_ID);
    let to = model(OpenAi, LUNA);
    let before = rendered(&c.app, 100, 20);
    area(&mut c, 14);
    assert!(detail_for(&c.app, &to).contains("OpenAI, from the next turn"));
    c.on_live(LiveEvent::ModelSwitched {
        from: from.clone(),
        to: to.clone(),
        undone: None,
    });
    c.draw().unwrap();
    area(&mut c, 14);
    let after = rendered(&c.app, 100, 20);
    assert!(after[11].contains("GPT-6 Luna ✓"));
    for i in 2..12 {
        assert_eq!(before[i].replace(" ✓", "  "), after[i].replace(" ✓", "  "));
    }
    assert!(detail_for(&c.app, &to).contains("OpenAI, as now"));
    assert!(detail_for(&c.app, &from).contains("Anthropic, from the next turn"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_lead_with_no_vendor_says_sent_to_openrouter() {
    let e = env();
    assert_eq!(vendor_name("mistralai"), "mistralai");
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.cfg.model = model(OpenRouter, "plain");
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let mut price = l.deps.prices.models[OPUS_ID].clone();
    price.context_window = None;
    l.deps.prices.models.insert(l.cfg.model.to_string(), price);
    let mut c = opened(l);
    let screen = rendered(&c.app, 100, 16);
    assert!(screen[8].starts_with("❯   4. plain ✓"));
    assert_eq!(
        screen[9],
        "plain · sent to OpenRouter, as now · window unknown"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_row_for_a_model_with_no_name_row_shows_its_id() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    let price = l.deps.prices.models[OPUS_ID].clone();
    for id in [
        "claude-unknown-9",
        "anthropic:claude-unknown-9",
        "anthropic:claude-opus-5-5",
    ] {
        l.deps.prices.models.insert(id.into(), price.clone());
    }
    let mut c = opened(l);
    let screen = rendered(&c.app, 100, 13);
    assert_eq!(
        screen[8],
        format!("    5. claude-unknown-9{:>73}", "$4 in / $20 out")
    );
    assert_eq!(screen[9], "");
    close_picker(&mut c);
    c.quit().await;
}

fn without_fable(e: &Env) -> Chat<TestBackend> {
    let mut l = picker_launch(e, Arc::default());
    l.deps.prices.models.remove(FABLE_CURRENT).unwrap();
    opened(l)
}

#[tokio::test]
async fn numbers_run_through_open_providers_and_stop_at_nine() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let group = |provider, count| Group {
        provider,
        no_key: false,
        models: (1..=count)
            .map(|i| model(provider, &format!("{provider}-{i}")))
            .collect(),
    };
    let groups = [
        group(Anthropic, 5),
        group(OpenAi, 3),
        group(ProviderId::Local, 7),
    ];
    let picker = c.app.picker.as_mut().unwrap();
    picker.cursor = Cursor::Provider(Anthropic);
    picker.folded.insert(OpenAi);
    let ctl = c.app.ctl.as_ref().unwrap();
    let facts = Facts::new(ctl, ctl.waiting());
    let lines = picker.lines(&groups, &facts, 100, 30, Default::default());
    let mut term = ratatui::Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| crate::render::draw_lines(&lines, f.buffer_mut()))
        .unwrap();
    let screen = rows(term.backend().buffer());
    assert_eq!(screen[3], "❯ ▾ Anthropic");
    for i in 1..=5 {
        assert!(screen[3 + i].starts_with(&format!("    {i}. anthropic-{i} ")));
    }
    assert_eq!(
        screen[9..13],
        ["", "  ▸ OpenAI (3 models)", "", "  ▾ Local"]
    );
    assert!(!has(&screen, "openai-"));
    for i in 1..=4 {
        assert!(screen[12 + i].starts_with(&format!("    {}. local-{i} ", i + 5)));
    }
    for i in 5..=7 {
        assert!(screen[12 + i].starts_with(&format!("       local-{i} ")));
    }
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn an_unavailable_entry_gives_its_reason_and_changes_nothing() {
    let e = env();
    let mut c = without_fable(&e);
    press(&mut c, KeyCode::Up);
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[4].starts_with("❯   1. Fable 5.2"));
    assert_eq!(screen[4].width(), 96);
    assert!(screen[4].ends_with("no price"));
    let y = area(&mut c, 12).y + 4;
    assert!((0..96).all(|x| {
        c.term.backend().buffer()[(x, y)]
            .modifier
            .contains(Modifier::DIM)
    }));
    assert_eq!(
        screen[9],
        "claude-fable-5-2 · no price · add it to ~/.fusor/prices.json"
    );
    let before = c.committed();
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    assert!(c.app.picker.is_some());
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    // Nothing was asked of the session, so it refused nothing and no note was written.
    assert_eq!(c.app.notice, None);
    assert_eq!(c.committed(), before);
    assert_eq!(rendered(&c.app, 100, 12), screen);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints() {
    let e = env();
    let mut c = without_fable(&e);
    for footer in [
        FOOTER,
        "↑↓ move · ←→ fold · 1-9 jump · / filter · esc close",
    ] {
        let screen = rendered(&c.app, 100, 12);
        assert_eq!(screen[11], footer);
        assert!(!screen[11].contains("s this session"));
        c.type_str("sS");
        assert_eq!(rendered(&c.app, 100, 12), screen);
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
        press(&mut c, KeyCode::Up);
    }
    close_picker(&mut c);
    c.quit().await;
}

/// A chat whose first turn left the published size at `LARGE`.
async fn large(e: &Env, limit: crate::CompactAt) -> (Chat<TestBackend>, Arc<FakeProvider>) {
    let mut turn = end("large").unwrap();
    turn.usage.input = 6_000;
    let fake = Arc::new(FakeProvider::new(vec![
        Ok(turn),
        end("summary"),
        end("two"),
    ]));
    let mut l = picker_launch(e, fake.clone());
    l.compact_at = limit;
    let mut c = chat_sized(l, 100, 30);
    c.send("first");
    c.idle().await;
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.size(), LARGE);
    (c, fake)
}

const LARGE: u64 = 6_021;

#[tokio::test]
async fn a_too_large_row_is_tagged_and_keeps_its_enter_hint() {
    let e = env();
    let (mut c, fake) = large(&e, Arc::new(|m| (m.model == SONNET_ID).then_some(5_000))).await;
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[6].ends_with("$2 in / $10 out  too large"));
    assert_eq!(screen[11], FOOTER);
    let detail = "claude-sonnet-5-5 · too large (6,021 of 5,000 tokens) · compacted first";
    assert_eq!(detail_for(&c.app, &model(Anthropic, SONNET_ID)), detail);
    assert_eq!(screen[9], detail);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    c.send("second");
    c.idle().await;
    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].model, OPUS_ID);
    assert_eq!(requests[2].model, SONNET_ID);
    c.quit().await;
}

#[tokio::test]
async fn the_model_in_use_is_never_too_large() {
    let e = env();
    // The lead's own threshold is under the published size: the next request compacts.
    let (mut c, fake) = large(&e, Arc::new(|m| (m.model == OPUS_ID).then_some(5_000))).await;
    c.send("/model");
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[5], ROOMY[5]);
    assert!(!has(&screen, "too large") && !has(&screen, "compacts"));
    assert_eq!(screen[9], ROOMY[9]);
    assert_eq!(screen[11], FOOTER);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(has(
        &c.committed(),
        "model: already anthropic:claude-opus-5-5"
    ));
    assert_eq!(fake.requests().len(), 1);
    c.quit().await;
}

#[tokio::test]
async fn a_limit_equal_to_the_size_is_too_large() {
    let e = env();
    let limit = Arc::new(AtomicU64::new(LARGE));
    let at = limit.clone();
    let compact_at: crate::CompactAt =
        Arc::new(move |m| (m.model == SONNET_ID).then(|| at.load(Ordering::Relaxed)));
    let (mut c, _) = large(&e, compact_at).await;
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[6].ends_with("$2 in / $10 out  too large"));
    assert_eq!(
        screen[9],
        "claude-sonnet-5-5 · too large (6,021 of 6,021 tokens) · compacted first"
    );
    limit.store(LARGE + 1, Ordering::Relaxed);
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[6].ends_with("$2 in / $10 out"));
    assert_eq!(
        screen[9],
        "claude-sonnet-5-5 · sent to Anthropic, as now · 1,000k window"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_waiting_row_that_is_too_large_says_first_that_it_waits() {
    let e = env();
    let (mut c, _) = large(&e, Arc::new(|m| (m.model == SONNET_ID).then_some(5_000))).await;
    c.send("/model claude-sonnet-5-5");
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[6].contains("Sonnet 5.5 →"));
    assert!(screen[6].ends_with("$2 in / $10 out  too large"));
    assert_eq!(
        screen[9],
        "claude-sonnet-5-5 · waits for the next request · too large (6,021 of 5,000 tokens)"
    );
    close_picker(&mut c);
    c.quit().await;
}

const HAIKU_ROUTED: &str = "anthropic/claude-haiku-5.5";

/// The bundled table with the lead at OpenRouter, where the ids are the longest bundled.
fn routed_launch(e: &Env) -> TuiLaunch {
    let mut l = wide_launch(e, &[OpenRouter]);
    l.deps.provider = (l.providers.build)(OpenRouter).unwrap();
    l.cfg.model = model(OpenRouter, "anthropic/claude-opus-5.5");
    l
}

#[tokio::test]
async fn an_alias_row_names_its_vendor() {
    let e = env();
    let mut l = routed_launch(&e);
    let opus = l.cfg.model.clone();
    let price = l.deps.prices.lookup_ref(&opus).unwrap().clone();
    l.cfg.model = model(OpenRouter, "~anthropic/claude-opus-5.5");
    l.deps.prices.models.insert(l.cfg.model.to_string(), price);
    let mut c = opened(l);
    let alias = &c.app.ctl.as_ref().unwrap().model;
    let detail = detail_for(&c.app, alias);
    assert!(
        detail.contains(" · sent to Anthropic through OpenRouter, as now · "),
        "{detail}"
    );
    let screen = rendered(&c.app, 100, 11);
    assert!(screen.contains(&detail));
    assert!(has(&screen, "Opus 5.5"));
    assert!(has(&screen, "GPT-6 Luna"));
    assert_eq!(
        mock_warning(&opus, alias).rows()[6],
        "  Sent to    Anthropic through OpenRouter, as now"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_waiting_row_of_another_destination_says_next_turn() {
    let e = env();
    let mut l = routed_launch(&e);
    l.deps.provider = Arc::new(FakeProvider::new(vec![warning_turn()]).with_id(OpenRouter));
    let mut c = answered(l).await;
    let luna = model(OpenRouter, "openai/gpt-6-luna");
    c.send(&format!("/model {luna}"));
    press(&mut c, KeyCode::Char('c'));
    assert!(c.app.warning.is_some());
    assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), None);
    c.app.pause();
    press(&mut c, KeyCode::Char('c'));
    assert_eq!(
        detail_for(&c.app, &luna),
        "openai/gpt-6-luna · waits for the next turn · sent to OpenAI through OpenRouter · 1,050k window"
    );
    let ctl = c.app.ctl.as_ref().unwrap();
    let mut facts = Facts::new(ctl, ctl.waiting());
    facts.size = 1_100_000;
    assert_eq!(
        facts.detail(&luna),
        "openai/gpt-6-luna · waits for the next turn · too large (1,100,000 of 1,050,000 tokens)"
    );
    assert!(has(
        &c.committed(),
        "model: openrouter:openai/gpt-6-luna from the next turn, after"
    ));
    c.quit().await;
}

#[tokio::test]
async fn the_detail_forms_fit_96_columns_for_the_longest_bundled_id() {
    let longest = catalogue::names().map(|row| row.id.len()).max().unwrap();
    assert_eq!(HAIKU_ROUTED.len(), longest);
    let e = env();
    let mut l = routed_launch(&e);
    l.compact_at = Arc::new(|m| (m.model == HAIKU_ROUTED).then_some(160_000));
    let mut c = opened(l);
    let haiku = model(OpenRouter, HAIKU_ROUTED);
    let ctl = c.app.ctl.as_ref().unwrap();
    let facts = |waiting: Option<&ModelRef>| Facts {
        ctl,
        waiting: waiting.cloned(),
        size: 850_021,
    };
    for (waiting, detail, width) in [
        (
            None,
            "anthropic/claude-haiku-5.5 · too large (850,021 of 160,000 tokens) · compacted first",
            84,
        ),
        (
            Some(&haiku),
            "anthropic/claude-haiku-5.5 · waits for the next request · too large (850,021 of 160,000 tokens)",
            95,
        ),
    ] {
        assert_eq!(facts(waiting).detail(&haiku), detail);
        assert_eq!(detail.width(), width);
    }
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_detail_line_that_cannot_fit_is_cut_with_an_ellipsis() {
    let e = env();
    // In use at OpenRouter: it fits, so nothing is cut.
    let mut c = opened(routed_launch(&e));
    assert_eq!(
        rendered(&c.app, 100, 10)[8],
        "anthropic/claude-opus-5.5 · sent to Anthropic through OpenRouter, as now · 1,000k window"
    );
    close_picker(&mut c);
    // Waiting at OpenRouter: what Enter left waiting is said before the cut.
    c.send(&format!("/model openrouter:{HAIKU_ROUTED}"));
    c.send("/model");
    c.type_str("2");
    let screen = rendered(&c.app, 100, 10);
    assert!(screen[6].contains("Haiku 5.5 →"));
    assert_eq!(
        detail_for(&c.app, &model(OpenRouter, HAIKU_ROUTED)),
        "anthropic/claude-haiku-5.5 · waits for the next request · sent to Anthropic through OpenRouter · 1,000k window"
    );
    assert_eq!(
        screen[8],
        "anthropic/claude-haiku-5.5 · waits for the next request · sent to Anthropic through OpenRouter …"
    );
    assert_eq!(screen[8].width(), 96);
    // A narrower terminal cuts at its own width.
    let narrow = rendered(&c.app, 80, 10);
    assert_eq!(
        narrow[8],
        "anthropic/claude-haiku-5.5 · waits for the next request · sent to Anthropic thr…"
    );
    assert_eq!(narrow[8].width(), 80);
    close_picker(&mut c);
    c.quit().await;

    // A very long id from a person's price file.
    let mut l = picker_launch(&e, Arc::default());
    let id = format!("claude-{}", "long-".repeat(20));
    let price = l.deps.prices.models[OPUS_ID].clone();
    l.deps.prices.models.insert(id.clone(), price);
    l.compact_at = Arc::new(|m| m.model.contains("long").then_some(0));
    let mut c = opened(l);
    c.type_str("5");
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[8].ends_with("$4 in / $20 out  too large"));
    assert_eq!(screen[10], format!("{}…", &id[..95]));
    let whole = detail_for(&c.app, &model(Anthropic, &id));
    assert!(whole.starts_with(&format!("{id} · too large (")), "{whole}");
    assert!(whole.ends_with(" of 0 tokens) · compacted first"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_waiting_change_is_marked_on_its_row() {
    let e = env();
    let mut c = chat_sized(
        picker_launch(&e, Arc::new(FakeProvider::new(vec![end("one")]))),
        100,
        30,
    );
    c.send("/model claude-sonnet-5-5");
    c.send("/model");
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[5].contains("Opus 5.5 ✓"));
    assert!(screen[6].contains("Sonnet 5.5 →"));
    press(&mut c, KeyCode::Down);
    let detail =
        "claude-sonnet-5-5 · waits for the next request · sent to Anthropic · 1,000k window";
    assert_eq!(detail_for(&c.app, &model(Anthropic, SONNET_ID)), detail);
    assert_eq!(rendered(&c.app, 100, 12)[9], detail);
    close_picker(&mut c);
    c.send("hello");
    c.idle().await;
    c.send("/model");
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[6].starts_with("❯   3. Sonnet 5.5 ✓"));
    assert!(!has(&screen[..8], "→"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_short_picker_drops_its_blank_rows_and_then_scrolls() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let short = ROOMY
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let screen = rendered(&c.app, 100, 11);
    assert_eq!(screen[..9], short);
    assert_eq!(screen[9..], ["", ""]);
    assert_eq!(rendered(&c.app, 100, 9), short);
    close_picker(&mut c);
    c.quit().await;

    let mut l = picker_launch(&e, Arc::default());
    for id in ["extra-b", "extra-a"] {
        let price = l.deps.prices.models[OPUS_ID].clone();
        l.deps.prices.models.insert(id.into(), price);
    }
    let mut c = opened(l);
    let mut short = short.into_iter().map(String::from).collect::<Vec<_>>();
    short[0] = format!("Select lead{:>85}", "1-6 of 7");
    short.insert(7, format!("    5. extra-a{:>82}", "$4 in / $20 out"));
    assert_eq!(rendered(&c.app, 100, 10), short);
    for _ in 0..4 {
        press(&mut c, KeyCode::Down);
    }
    let last = rendered(&c.app, 100, 10);
    assert_eq!(
        last,
        [
            format!("Select lead{:>85}", "2-7 of 7"),
            ROOMY[1].to_owned(),
            ROOMY[4].to_owned(),
            ROOMY[5].replace('❯', " "),
            ROOMY[6].to_owned(),
            ROOMY[7].to_owned(),
            format!("    5. extra-a{:>82}", "$4 in / $20 out"),
            format!("❯   6. extra-b{:>82}", "$4 in / $20 out"),
            "extra-b · sent to Anthropic, as now · 1,000k window".to_owned(),
            FOOTER.to_owned(),
        ]
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_picker_is_capped_on_a_terminal_shorter_than_its_list() {
    let e = env();
    let l = picker_launch(&e, Arc::new(FakeProvider::new(vec![end("hello")])));
    let mut c = chat_sized(l, 100, 11);
    c.send("first");
    c.idle().await;
    let before = c.committed();
    assert!(has(&before, "hello"));
    c.send("/model");
    assert_eq!(area(&mut c, 11).y, 0);
    assert_eq!(c.committed(), before);
    assert!(c.live_region().contains("Opus 5.5 ✓"));
    close_picker(&mut c);
    assert_eq!(c.committed(), before);
    c.quit().await;
}

#[tokio::test]
async fn a_digit_moves_the_cursor_and_chooses_nothing() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.type_str("4");
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[7].starts_with("❯   4. Haiku 5.5"));
    assert!(screen[9].starts_with("claude-haiku-5-5 · "));
    for digit in ["9", "0"] {
        c.type_str(digit);
        assert_eq!(rendered(&c.app, 100, 12), screen);
    }
    assert!(c.app.picker.is_some());
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn up_and_down_stop_at_the_ends_and_cross_the_provider_row() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    for i in [4, 3, 3] {
        press(&mut c, KeyCode::Up);
        assert!(rendered(&c.app, 100, 12)[i].starts_with('❯'));
    }
    assert_eq!(rendered(&c.app, 100, 12)[3], "❯ ▾ Anthropic");
    for i in [4, 5, 6, 7, 7] {
        press(&mut c, KeyCode::Down);
        assert!(rendered(&c.app, 100, 12)[i].starts_with('❯'));
    }
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn left_folds_the_provider_and_enter_opens_it() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let original = area(&mut c, 12);
    press(&mut c, KeyCode::Right);
    assert_eq!(rendered(&c.app, 100, 12), ROOMY);
    press(&mut c, KeyCode::Left);
    assert_eq!(area(&mut c, 12), original);
    let folded = rendered(&c.app, 100, 12);
    assert_eq!(folded[3], "❯ ▸ Anthropic (4 models)");
    assert_eq!(folded[5], "Anthropic · 4 models");
    assert_eq!(
        folded[7],
        "↑↓ move · ←→ fold · 1-9 jump · / filter · enter open · esc close"
    );
    assert!(!has(&folded, "Opus"));
    c.type_str("1sS");
    assert_eq!(rendered(&c.app, 100, 12), folded);
    press(&mut c, KeyCode::Enter);
    let open = rendered(&c.app, 100, 12);
    assert_eq!(open[3], "❯ ▾ Anthropic");
    assert!(open[5].contains("Opus 5.5 ✓"));
    assert_eq!(
        open[11],
        "↑↓ move · ←→ fold · 1-9 jump · / filter · enter fold · esc close"
    );
    press(&mut c, KeyCode::Enter);
    assert_eq!(rendered(&c.app, 100, 12), folded);
    press(&mut c, KeyCode::Right);
    assert_eq!(rendered(&c.app, 100, 12), open);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn enter_chooses_the_model_for_the_session() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = opened(picker_launch(&e, fake.clone()));
    press(&mut c, KeyCode::Down);
    // A pick clears an earlier notice, as the typed command does.
    c.app.notice = Some("not switched: an earlier refusal".into());
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(c.app.notice, None);
    assert!(has(
        &c.committed(),
        "model: anthropic:claude-sonnet-5-5 from the next request."
    ));
    assert!(
        c.app
            .status_line()
            .contains("Opus 5.5 (Sonnet 5.5 next request)")
    );
    c.send("hello");
    c.idle().await;
    assert_eq!(fake.requests()[0].model, SONNET_ID);
    c.quit().await;
}

#[tokio::test]
async fn enter_on_the_model_in_use_cancels_a_waiting_change() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(picker_launch(&e, fake.clone()));
    c.send("/model claude-sonnet-5-5");
    c.send("/model");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    let live = c.live_region();
    assert!(
        live.contains("Opus 5.5") && !live.contains("Sonnet") && !live.contains("next request")
    );
    let notes = c.committed().join("\n");
    assert!(notes.contains("staying on anthropic:claude-opus-5-5"));
    assert!(notes.contains("is cancelled"), "{notes}");
    assert_eq!(notes.matches("cached here").count(), 1);
    assert_eq!(
        c.app.ctl.as_ref().unwrap().switch.waiting(),
        Some(model(Anthropic, OPUS_ID))
    );
    c.send("/model");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(has(
        &c.committed(),
        "model: already anthropic:claude-opus-5-5"
    ));
    c.send("hello");
    c.idle().await;
    assert_eq!(fake.requests()[0].model, OPUS_ID);
    let log = e.store.read_log(&c.id).unwrap();
    assert!(
        !log.iter()
            .any(|r| matches!(r.event, fusor_protocol::LogEvent::ModelSwitch { .. }))
    );
    c.quit().await;
}

#[tokio::test]
async fn the_picker_follows_a_change_that_takes_effect_while_it_is_open() {
    let e = env();
    let mut c = chat_sized(picker_launch(&e, Arc::default()), 100, 30);
    c.send("/model claude-sonnet-5-5");
    c.send("/model");
    press(&mut c, KeyCode::Up);
    let before = rendered(&c.app, 100, 12);
    assert!(before[4].starts_with("❯   1. Fable 5.2"));
    assert!(before[5].contains("Opus 5.5 ✓"));
    assert!(before[6].contains("Sonnet 5.5 →"));
    c.on_live(LiveEvent::ModelSwitched {
        from: model(Anthropic, OPUS_ID),
        to: model(Anthropic, SONNET_ID),
        undone: None,
    });
    c.draw().unwrap();
    let after = rendered(&c.app, 100, 12);
    assert_eq!(after[4], before[4]);
    assert!(!after[5].contains('✓'));
    assert!(after[6].contains("Sonnet 5.5 ✓"));
    assert!(!has(&after[..8], "→"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_arrow_is_read_from_the_session_at_each_draw() {
    let e = env();
    let mut c = chat_sized(picker_launch(&e, Arc::default()), 100, 30);
    c.send("/model claude-sonnet-5-5");
    c.send("/model");
    assert!(rendered(&c.app, 100, 12)[6].contains("Sonnet 5.5 →"));
    let ask = |c: &Chat<TestBackend>, id: &str| {
        let ctl = c.app.ctl.as_ref().unwrap();
        let next = model(Anthropic, id);
        let request = SwitchRequest::new(next.clone(), (ctl.cache_intent)(&next), None);
        ctl.switch.request(request).unwrap();
    };
    // The session's handle changes under the open picker, with no key and no event.
    ask(&c, OPUS_ID);
    c.draw().unwrap();
    assert!(!c.live_region().contains(" →"));
    assert!(!has(&rendered(&c.app, 100, 12)[..8], "→"));
    ask(&c, "claude-haiku-5-5");
    c.draw().unwrap();
    assert!(c.live_region().contains("Haiku 5.5 →"));
    assert!(rendered(&c.app, 100, 12)[7].contains("Haiku 5.5 →"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_repeated_enter_as_the_picker_opens_chooses_nothing() {
    let e = env();
    let mut c = chat(picker_launch(&e, Arc::default()));
    c.send("/model claude-sonnet-5-5");
    let before = c.committed();
    c.send("/model");
    // The cursor opens on the model in use, where Enter would cancel the waiting change.
    for _ in 0..2 {
        press(&mut c, KeyCode::Enter);
        assert!(c.app.picker.is_some());
        assert_eq!(
            c.app.ctl.as_ref().unwrap().waiting(),
            Some(model(Anthropic, SONNET_ID))
        );
        assert_eq!(c.committed(), before);
    }
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert!(c.committed().join("\n").contains("is cancelled"));
    assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), None);

    // Any other key ends the wait: the Enter after it is meant.
    c.send("/model");
    press(&mut c, KeyCode::Down);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(
        c.app.ctl.as_ref().unwrap().waiting(),
        Some(model(Anthropic, SONNET_ID))
    );
    c.quit().await;
}

#[tokio::test]
async fn a_repeated_enter_after_a_pick_does_not_reach_the_editor() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let pick = |c: &mut Chat<TestBackend>| {
        c.send("/model");
        press(c, KeyCode::Down);
        press(c, KeyCode::Enter);
        assert!(c.app.picker.is_none());
        // A draft the repeat would send.
        c.app.editor.set("draft");
    };
    let mut c = chat(picker_launch(&e, fake.clone()));
    pick(&mut c);
    for _ in 0..2 {
        press(&mut c, KeyCode::Enter);
        assert_eq!(c.app.editor.text(), "draft");
        assert!(!c.app.busy && fake.requests().is_empty());
    }
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.editor.is_empty() && c.app.busy);
    c.idle().await;
    assert_eq!(fake.requests().len(), 1);

    // Any other key ends the wait: the Enter after it sends.
    pick(&mut c);
    c.type_str("!");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.editor.is_empty() && c.app.busy);
    c.idle().await;
    assert_eq!(fake.requests().len(), 2);
    c.quit().await;
}

#[tokio::test]
async fn a_bare_price_key_with_a_colon_is_listed() {
    let mut prices = picker_prices();
    let price = prices.models[OPUS_ID].clone();
    for key in ["claude-x:1m", "openai:gpt-x", "anthropic:claude-y:1m"] {
        prices.models.insert(key.into(), price.clone());
    }
    let listed = &groups(&prices, &model(Anthropic, OPUS_ID), None)[0].models;
    let ids = listed.iter().map(|m| m.model.as_str()).collect::<Vec<_>>();
    assert_eq!(ids[4..], ["claude-x:1m", "claude-y:1m"]);
    assert!(listed.iter().all(|m| prices.lookup_ref(m).is_some()));

    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    l.deps.prices = prices;
    let mut c = opened(l);
    let screen = rendered(&c.app, 100, 16);
    assert!(screen[9].contains("▸ OpenAI (5 models)"));
    assert!(screen[9].ends_with("no key"));
    assert_eq!(
        screen[7],
        format!("    5. claude-x:1m{:>78}", "$4 in / $20 out")
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_provider_with_one_model_says_1_model() {
    let e = env();
    let mut c = opened(wide_launch(&e, &[OpenAi]));
    c.type_str("/astra");
    press(&mut c, KeyCode::Up);
    let screen = rendered(&c.app, 100, 10);
    assert_eq!(screen[3], "❯ ▾ OpenAI");
    assert_eq!(screen[6], "OpenAI · 1 model");
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

const FILTER_FOOTER: &str = "type to filter · ↑↓ move · enter keep · esc clear";

#[tokio::test]
async fn typing_s_or_a_digit_in_the_filter_chooses_nothing() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let on_opus = |c: &Chat<TestBackend>| {
        let picker = c.app.picker.as_ref().unwrap();
        matches!(&picker.cursor, Cursor::Model(m) if m.model == OPUS_ID)
    };
    // Every row has a 5 in it, so all four are listed and 4 would jump to the last.
    c.type_str("/5");
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[0], format!("Select lead{:>85}", "4 matches"));
    assert_eq!(screen[5], ROOMY[5]);
    assert!(on_opus(&c));
    c.type_str("s");
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('S'),
        KeyModifiers::SHIFT,
    )));
    assert_eq!(rendered(&c.app, 100, 12)[1], "/5sS");
    assert!(on_opus(&c));
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    assert!(c.app.editor.is_empty());
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_repeated_enter_that_keeps_the_filter_chooses_nothing() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let waiting = |c: &Chat<TestBackend>| c.app.ctl.as_ref().unwrap().waiting();
    let before = c.committed();
    c.type_str("/son");
    // A held Enter: the repeat lands on the one row left, which is not the model in use.
    for _ in 0..2 {
        press(&mut c, KeyCode::Enter);
        let picker = c.app.picker.as_ref().unwrap();
        assert!(!picker.filter_open);
        assert_eq!(picker.filter, "son");
        assert!(matches!(&picker.cursor, Cursor::Model(m) if m.model == SONNET_ID));
        assert_eq!(waiting(&c), None);
        assert_eq!(c.committed(), before);
    }
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(waiting(&c), Some(model(Anthropic, SONNET_ID)));

    // Any other key ends the wait: the Enter after it is meant.
    c.send("/model");
    c.type_str("/hai");
    press(&mut c, KeyCode::Enter);
    press(&mut c, KeyCode::Down);
    assert!(c.app.picker.is_some());
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(waiting(&c), Some(model(Anthropic, "claude-haiku-5-5")));
    c.quit().await;
}

#[tokio::test]
async fn a_held_esc_that_clears_the_filter_does_not_interrupt_a_working_lead() {
    let e = env();
    let mut c = working(&e).await;
    c.send("/model");
    c.type_str("/5");
    press(&mut c, KeyCode::Esc);
    let picker = c.app.picker.as_ref().unwrap();
    assert!(!picker.filter_open && picker.filter.is_empty());
    // The repeats: one closes the picker, and the rest are not taken.
    for _ in 0..3 {
        press(&mut c, KeyCode::Esc);
        assert!(c.app.picker.is_none());
        assert!(c.app.busy && !c.app.interrupting && !c.app.quitting);
    }
    c.app.pause();
    c.on_event(key(KeyCode::Esc));
    assert!(c.app.interrupting);
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn the_filter_matches_the_name_and_the_id_in_any_case() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.type_str("/SONNET");
    let one = rendered(&c.app, 100, 12);
    assert_eq!(one[0], format!("Select lead{:>85}", "1 match"));
    assert_eq!(one[1], "/SONNET");
    assert_eq!(one[3], "  ▾ Anthropic");
    assert_eq!(one[4], ROOMY[6].replace("    3.", "❯   1."));
    assert_eq!(one[5], "");
    assert_eq!(
        one[6],
        "claude-sonnet-5-5 · sent to Anthropic, as now · 1,000k window"
    );
    assert_eq!(one[8], FILTER_FOOTER);
    // Only the friendly name contains the space and the decimal point.
    c.type_str(" 5.5");
    assert_eq!(rendered(&c.app, 100, 12)[3..], one[3..]);
    press(&mut c, KeyCode::Esc);
    c.type_str("/5-5");
    let three = rendered(&c.app, 100, 12);
    assert_eq!(three[0], format!("Select lead{:>85}", "3 matches"));
    assert_eq!(three[3], "  ▾ Anthropic");
    assert_eq!(three[4], ROOMY[5].replace("❯   2.", "    1."));
    assert_eq!(three[5], ROOMY[6].replace("    3.", "❯   2."));
    assert_eq!(three[6], ROOMY[7].replacen("4.", "3.", 1));
    assert_eq!(three[7], "");
    press(&mut c, KeyCode::Esc);
    c.type_str("/zzz");
    c.draw().unwrap();
    let none = rendered(&c.app, 100, 12);
    assert_eq!(none[0], format!("Select lead{:>85}", "0 matches"));
    assert_eq!(
        none[1..8],
        ["/zzz", "", "No match", "", "", "", FILTER_FOOTER]
    );
    let y = area(&mut c, 12).y + 3;
    assert!(
        c.term.backend().buffer()[(0, y)]
            .modifier
            .contains(Modifier::DIM)
    );
    press(&mut c, KeyCode::Enter);
    let kept = rendered(&c.app, 100, 12);
    assert_eq!(kept[0], none[0]);
    assert_eq!(kept[1], "Filter: zzz");
    assert_eq!(kept[7], "↑↓ move · 1-9 jump · / filter · esc clear filter");
    for key in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Char('1'),
        KeyCode::Enter,
    ] {
        press(&mut c, key);
        assert_eq!(rendered(&c.app, 100, 12), kept);
    }
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn enter_keeps_the_filter_and_digits_work_again() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.send("/5-5");
    assert!(c.app.picker.is_some());
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[0], format!("Select lead{:>85}", "3 matches"));
    assert_eq!(screen[1], "Filter: 5-5");
    assert_eq!(
        screen[10],
        "↑↓ move · 1-9 jump · / filter · enter use this session · esc clear filter"
    );
    press(&mut c, KeyCode::Left);
    assert_eq!(rendered(&c.app, 100, 12), screen);
    c.type_str("2");
    assert_eq!(
        rendered(&c.app, 100, 12)[5],
        ROOMY[6].replace("    3.", "❯   2.")
    );
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(
        c.app.ctl.as_ref().unwrap().waiting(),
        Some(model(Anthropic, SONNET_ID))
    );
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn esc_clears_the_filter_and_a_second_esc_closes() {
    let e = env();
    for keep in [false, true] {
        let mut c = opened(picker_launch(&e, Arc::default()));
        c.type_str("/5-5");
        if keep {
            press(&mut c, KeyCode::Enter);
        }
        press(&mut c, KeyCode::Esc);
        assert!(c.app.picker.is_some());
        assert_eq!(rendered(&c.app, 100, 12), ROOMY);
        close_picker(&mut c);
        assert!(c.app.editor.is_empty());
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_filter_opens_a_folded_provider_and_the_fold_returns() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let original = area(&mut c, 12);
    press(&mut c, KeyCode::Left);
    let folded = rendered(&c.app, 100, 12);
    c.send("/5-5");
    press(&mut c, KeyCode::Down);
    assert_eq!(rendered(&c.app, 100, 12)[4], ROOMY[5].replace("2.", "1."));
    press(&mut c, KeyCode::Up);
    let open = rendered(&c.app, 100, 12);
    assert_eq!(open[3], "❯ ▾ Anthropic");
    assert_eq!(open[8], "Anthropic · 3 models");
    assert_eq!(open[10], "↑↓ move · 1-9 jump · / filter · esc clear filter");
    for key in [KeyCode::Enter, KeyCode::Left, KeyCode::Right] {
        press(&mut c, key);
        assert_eq!(rendered(&c.app, 100, 12), open);
    }
    press(&mut c, KeyCode::Esc);
    assert_eq!(rendered(&c.app, 100, 12), folded);
    assert_eq!(area(&mut c, 12), original);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn slash_reopens_a_kept_filter_with_its_text() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.send("/5-5");
    assert!(c.app.picker.is_some());
    c.type_str("/");
    assert_eq!(rendered(&c.app, 100, 12)[1], "/5-5");
    c.type_str("x");
    assert_eq!(rendered(&c.app, 100, 12)[1], "/5-5x");
    press(&mut c, KeyCode::Backspace);
    press(&mut c, KeyCode::Down);
    assert_eq!(
        rendered(&c.app, 100, 12)[5],
        ROOMY[6].replace("    3.", "❯   2.")
    );
    press(&mut c, KeyCode::Up);
    assert_eq!(rendered(&c.app, 100, 12)[4], ROOMY[5].replace("2.", "1."));
    press(&mut c, KeyCode::Enter);
    c.on_event(ctrl('c'));
    assert!(c.app.picker.is_none());
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn the_filter_line_shows_the_cursor() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let top = area(&mut c, 12).y;
    c.type_str("/5-5");
    c.draw().unwrap();
    assert_eq!(
        c.term.backend().cursor_position(),
        Position::new(4, top + 1)
    );
    let mut term = ratatui::Terminal::new(TestBackend::new(100, 13)).unwrap();
    term.draw(|f| assert!(crate::render::render_cursor(&c.app, f).is_some()))
        .unwrap();
    press(&mut c, KeyCode::Enter);
    term.draw(|f| assert!(crate::render::render_cursor(&c.app, f).is_none()))
        .unwrap();
    assert_eq!(c.term.backend().cursor_position(), Position::new(0, top));
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn only_printable_text_reaches_the_open_filter() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.type_str("//");
    c.on_event(Event::Paste("S\r\n5\t\u{1b}é".into()));
    for code in [KeyCode::Left, KeyCode::Right, KeyCode::Delete, KeyCode::Tab] {
        c.on_event(key(code));
    }
    c.on_event(ctrl('d'));
    // The screen hides control characters, so the text itself is looked at.
    assert_eq!(c.app.picker.as_ref().unwrap().filter, "/S5é");
    assert_eq!(rendered(&c.app, 100, 13)[1], "//S5é");
    press(&mut c, KeyCode::Backspace);
    let mut rx = ask(&mut c.app);
    c.on_event(Event::Paste("hidden".into()));
    c.app.pause();
    c.type_str("y");
    assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
    assert_eq!(rendered(&c.app, 100, 13)[1], "//S5");
    assert!(c.app.editor.is_empty());
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_filter_does_not_match_the_description() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    assert!(ROOMY[7].contains("Fast and cheap"));
    c.type_str("/fast");
    let screen = rendered(&c.app, 100, 13);
    assert_eq!(screen[0], format!("Select lead{:>85}", "0 matches"));
    assert_eq!(screen[3], "No match");
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_paste_loses_its_padding_and_invisible_characters_are_never_filter_text() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    let filter = |c: &Chat<TestBackend>| c.app.picker.as_ref().unwrap().filter.clone();
    let one = format!("Select lead{:>85}", "1 match");
    c.type_str("/");
    c.on_event(Event::Paste(" claude-sonnet-5-5 \n".into()));
    assert_eq!(filter(&c), SONNET_ID);
    assert_eq!(rendered(&c.app, 100, 13)[0], one);
    press(&mut c, KeyCode::Esc);
    // Zero-width and bidirectional format characters, typed or pasted.
    let hidden = "\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\u{202a}\u{202e}\u{2060}\u{2066}\u{2069}\u{feff}\u{61c}\u{ad}";
    c.type_str("/son");
    c.type_str(hidden);
    c.type_str("net");
    assert_eq!(filter(&c), "sonnet");
    assert_eq!(rendered(&c.app, 100, 13)[0], one);
    press(&mut c, KeyCode::Esc);
    c.type_str("/");
    c.on_event(Event::Paste(format!("\u{feff} son{hidden}net\u{200b} ")));
    assert_eq!(filter(&c), "sonnet");
    // A space typed inside the filter stays: the name has one.
    c.type_str(" 5.5");
    assert_eq!(filter(&c), "sonnet 5.5");
    assert_eq!(rendered(&c.app, 100, 13)[0], one);
    c.on_event(Event::Paste(" x y ".into()));
    assert_eq!(filter(&c), "sonnet 5.5x y");
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_match_count_replaces_the_scrolling_count() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    let price = l.deps.prices.models[OPUS_ID].clone();
    l.deps.prices.models.insert("claude-extra".into(), price);
    let mut c = opened(l);
    c.type_str("/CLAUDE");
    let title = format!("Select lead{:>85}", "5 matches");
    assert_eq!(rendered(&c.app, 100, 9)[0], title);
    for _ in 0..3 {
        press(&mut c, KeyCode::Down);
    }
    let last = rendered(&c.app, 100, 9);
    assert_eq!(last[0], title);
    assert_eq!(
        last[6],
        format!("❯   5. claude-extra{:>77}", "$4 in / $20 out")
    );
    press(&mut c, KeyCode::Esc);
    assert_eq!(
        rendered(&c.app, 100, 9)[0],
        format!("Select lead{:>85}", "2-6 of 6")
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_picker_fits_10_rows_and_keeps_its_choice_keys_at_60_columns() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    assert_eq!(
        rendered(&c.app, 60, 10),
        [
            "Select lead",
            "enter: this session",
            "  ▾ Anthropic",
            "    1. Fable 5.2                             $8 in / $40 out",
            "❯   2. Opus 5.5 ✓                            $4 in / $20 out",
            "    3. Sonnet 5.5                            $2 in / $10 out",
            "    4. Haiku 5.5                        $0.10 in / $0.50 out",
            "claude-opus-5-5 · sent to Anthropic, as now · 1,000k window",
            "↑↓ move · ←→ fold · enter use this session · esc close",
            "",
        ]
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_narrow_picker_drops_the_description_then_the_price() {
    let e = env();
    let mut c = without_fable(&e);
    assert_eq!(
        rendered(&c.app, 67, 10)[3..7],
        [
            "    1. Fable 5.2         Most capable                      no price",
            "❯   2. Opus 5.5 ✓        For long coding work       $4 in / $20 out",
            "    3. Sonnet 5.5        Routine work, lower price  $2 in / $10 out",
            "    4. Haiku 5.5         Fast and cheap        $0.10 in / $0.50 out",
        ]
    );
    assert_eq!(
        rendered(&c.app, 66, 10)[3..7],
        [
            "    1. Fable 5.2                                          no price",
            "❯   2. Opus 5.5 ✓                                  $4 in / $20 out",
            "    3. Sonnet 5.5                                  $2 in / $10 out",
            "    4. Haiku 5.5                              $0.10 in / $0.50 out",
        ]
    );
    assert_eq!(
        rendered(&c.app, 45, 10)[3..8],
        [
            "    1. Fable 5.2                     no price",
            "❯   2. Opus 5.5 ✓             $4 in / $20 out",
            "    3. Sonnet 5.5             $2 in / $10 out",
            "    4. Haiku 5.5         $0.10 in / $0.50 out",
            "claude-opus-5-5 · sent to Anthropic, as now …",
        ]
    );
    assert_eq!(
        rendered(&c.app, 44, 10)[3..8],
        [
            "    1. Fable 5.2                    no price",
            "❯   2. Opus 5.5 ✓",
            "    3. Sonnet 5.5",
            "    4. Haiku 5.5",
            "claude-opus-5-5 · sent to Anthropic, as now…",
        ]
    );
    press(&mut c, KeyCode::Up);
    assert_eq!(
        rendered(&c.app, 44, 10)[7],
        "claude-fable-5-2 · no price · add it to ~/.…"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_narrow_footer_drops_jump_then_filter_then_fold() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    for (width, footer) in [
        (76, FOOTER),
        (
            70,
            "↑↓ move · ←→ fold · / filter · enter use this session · esc close",
        ),
        (60, "↑↓ move · ←→ fold · enter use this session · esc close"),
        (50, "↑↓ move · enter use this session · esc close"),
        (44, "↑↓ move · enter use this session · esc close"),
        (40, "enter use this session · esc close"),
    ] {
        assert_eq!(rendered(&c.app, width, 10)[8], footer, "{width}");
    }
    c.type_str("/5-5");
    assert_eq!(
        rendered(&c.app, 44, 13)[10],
        "↑↓ move · enter keep · esc clear"
    );
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        rendered(&c.app, 44, 13)[10],
        "enter use this session · esc clear filter"
    );
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn under_80_columns_the_subtitle_is_short() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    assert_eq!(rendered(&c.app, 79, 10)[1], "enter: this session");
    assert_eq!(
        rendered(&c.app, 80, 10)[1],
        "Enter uses your pick for this session only."
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_long_name_is_cut_with_an_ellipsis() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    let price = l.deps.prices.models[OPUS_ID].clone();
    l.deps.prices.models.insert("x".repeat(40), price);
    let mut c = opened(l);
    assert_eq!(
        rendered(&c.app, 100, 13)[8],
        format!("    5. {}…{:>57}", "x".repeat(31), "$4 in / $20 out")
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_narrow_picker_keeps_the_too_large_reason() {
    let e = env();
    let (mut c, _) = large(&e, Arc::new(|m| (m.model == SONNET_ID).then_some(5_000))).await;
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 44, 10);
    assert_eq!(screen[5], format!("❯   3. Sonnet 5.5{:>27}", "too large"));
    assert_eq!(screen[7], "claude-sonnet-5-5 · too large (6,021 of 5,0…");
    assert_eq!(screen[8], "↑↓ move · enter use this session · esc close");
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_long_filter_keeps_the_cursor_after_the_last_grapheme() {
    let e = env();
    let mut c = chat_sized(picker_launch(&e, Arc::default()), 44, 13);
    c.send("/model");
    c.type_str("/");
    c.on_event(Event::Paste(format!("{}♥️", "x".repeat(41))));
    c.draw().unwrap();
    let backend = c.term.backend();
    assert_eq!(backend.cursor_position(), Position::new(43, 1));
    assert_eq!(backend.buffer()[(0, 1)].symbol(), "/");
    assert_eq!(backend.buffer()[(41, 1)].symbol(), "♥️");
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_long_name_leaves_space_for_its_reason() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    let price = l.deps.prices.models[OPUS_ID].clone();
    l.deps.prices.models.insert("x".repeat(40), price);
    l.compact_at = Arc::new(|m| m.model.starts_with('x').then_some(0));
    let mut c = opened(l);
    assert_eq!(
        rendered(&c.app, 44, 13)[8],
        format!("    5. {}…  too large", "x".repeat(25))
    );
    close_picker(&mut c);
    c.quit().await;
}

/// The picker's lines before the frame cuts them, which a look at the screen cannot tell
/// from lines that fit.
fn uncut(c: &Chat<TestBackend>, width: u16, height: u16) -> Vec<String> {
    uncut_with(c, c.app.ctl.as_ref().unwrap().waiting(), width, height)
}

/// As drawn with this waiting change, read once for the whole draw.
fn uncut_with(
    c: &Chat<TestBackend>,
    waiting: Option<ModelRef>,
    width: u16,
    height: u16,
) -> Vec<String> {
    let ctl = c.app.ctl.as_ref().unwrap();
    let picker = c.app.picker.as_ref().unwrap();
    let (groups, _) = picker.visible_groups(ctl, waiting.as_ref());
    let facts = Facts::new(ctl, waiting);
    picker
        .lines(&groups, &facts, width, height, Default::default())
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect()
}

#[tokio::test]
async fn under_20_columns_whatever_is_cut_ends_in_an_ellipsis() {
    let e = env();
    let (mut c, _) = large(&e, Arc::new(|m| (m.model == SONNET_ID).then_some(5_000))).await;
    c.send("/model");
    let check = |c: &Chat<TestBackend>, what: &str| {
        for width in 4..=24 {
            for line in uncut(c, width, 12) {
                assert!(
                    line.width() <= usize::from(width),
                    "{what} {width}: {line:?}"
                );
            }
        }
    };
    check(&c, "open");
    assert_eq!(uncut(&c, 19, 12)[1], "enter: this session");
    assert_eq!(uncut(&c, 18, 12)[1], "enter: this sessi…");
    assert_eq!(uncut(&c, 10, 12)[0], "Select le…");
    assert_eq!(
        uncut(&c, 9, 12)[3..8],
        [
            "  ▾ Anth…",
            "    1. F…",
            "❯   2. …",
            "    3. …",
            "    4. H…",
        ]
    );
    assert_eq!(uncut(&c, 8, 12)[4], "    1. …");
    assert_eq!(uncut(&c, 7, 12)[4], "    1.…");
    press(&mut c, KeyCode::Left);
    check(&c, "folded");
    assert_eq!(uncut(&c, 19, 12)[3], "❯ ▸ Anthropic (4 m…");
    press(&mut c, KeyCode::Right);
    c.type_str("/5-5");
    check(&c, "filter open");
    // The count keeps a space before it, or goes.
    assert_eq!(uncut(&c, 21, 12)[0], "Select lead 3 matches");
    assert_eq!(uncut(&c, 20, 12)[0], "Select lead");
    press(&mut c, KeyCode::Enter);
    check(&c, "filter kept");
    assert_eq!(uncut(&c, 20, 12)[0], "Select lead");
    assert_eq!(uncut(&c, 10, 12)[1], "Filter: 5…");
    c.type_str("/zzz");
    check(&c, "no match");
    press(&mut c, KeyCode::Esc);
    // The scrolling count too.
    assert_eq!(uncut(&c, 19, 8)[0], "Select lead");
    assert_eq!(uncut(&c, 20, 8)[0], "Select lead 1-4 of 5");
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_columns_do_not_change_while_a_filter_is_typed() {
    let e = env();
    let mut c = without_fable(&e);
    let all = rendered(&c.app, 66, 10);
    c.type_str("/haiku");
    // Haiku's description would fit beside its price were it measured alone.
    assert_eq!(
        rendered(&c.app, 66, 10)[4],
        all[6].replace("    4.", "❯   1.")
    );
    press(&mut c, KeyCode::Backspace);
    press(&mut c, KeyCode::Backspace);
    c.type_str("x");
    press(&mut c, KeyCode::Backspace);
    let hai = rendered(&c.app, 66, 10);
    assert_eq!(hai[4], all[6].replace("    4.", "❯   1."));
    // The name column is as wide as the longest name in the full list.
    press(&mut c, KeyCode::Esc);
    let mut c2 = {
        let mut l = picker_launch(&e, Arc::default());
        let price = l.deps.prices.models[OPUS_ID].clone();
        l.deps.prices.models.insert("x".repeat(24), price);
        opened(l)
    };
    let wide = rendered(&c2.app, 100, 13);
    c2.type_str("/haiku");
    assert_eq!(
        rendered(&c2.app, 100, 13)[4],
        wide[7].replace("    4.", "❯   1.")
    );
    press(&mut c2, KeyCode::Esc);
    close_picker(&mut c2);
    close_picker(&mut c);
    c.quit().await;
    c2.quit().await;
}

const WARNING: [&str; 10] = [
    "Change the lead to Sonnet 5.5?",
    "Sonnet 5.5 may have no cache here: its first request may re-read everything.",
    "",
    "  History    412,000 tokens at $4.00 per million (1h cache write)",
    "  Estimate   up to about $1.65 to re-read this history, then cached reads",
    "  When       at the next request",
    "  Sent to    Anthropic, as now",
    "  Kept       for this session only",
    "",
    "enter change · c compact first, then change · esc keep Opus 5.5",
];

/// The question when it asks about the lead alone.
impl WarningFacts<'_> {
    fn layout(&self, width: u16, height: u16) -> super::WarningLayout {
        super::layout(&[self.part()], width, height)
    }

    fn rows(&self) -> Vec<String> {
        let rows = self.part().rows.into_iter();
        rows.map(|(_, text)| text).collect()
    }
}

fn warning_rows(facts: &WarningFacts<'_>, width: u16, height: u16) -> Vec<String> {
    let layout = facts.layout(width, height);
    assert!(layout.lines.len() <= usize::from(height));
    assert!(layout.lines.iter().all(|l| l.width() <= usize::from(width)));
    layout.lines.iter().map(ToString::to_string).collect()
}

fn mock_warning<'a>(lead: &'a ModelRef, target: &'a ModelRef) -> WarningFacts<'a> {
    WarningFacts {
        lead,
        target,
        size: 412_000,
        tier: CacheTier::H1,
        estimate: estimate(&picker_prices().models[SONNET_ID], CacheTier::H1, 412_000),
        limit: None,
        waiting: None,
        waits: false,
    }
}

#[test]
fn the_estimate_uses_the_long_prompt_rate_past_its_threshold() {
    let mut price = picker_prices().models.remove(SONNET_ID).unwrap();
    let mut long = price.base.clone();
    long.cache_write.insert(CacheTier::H1, Decimal::from(7));
    price.long_prompt = Some((100, long));
    let base = estimate(&price, CacheTier::H1, 90).unwrap();
    assert_eq!(base.rate, Decimal::from(4));
    assert_eq!(base.dollars, Decimal::new(360, 6));
    assert!(!base.long);
    let high = estimate(&price, CacheTier::H1, 101).unwrap();
    assert_eq!(high.rate, Decimal::from(7));
    assert_eq!(high.dollars, Decimal::new(707, 6));
    assert!(high.long);
    assert!(estimate(&price, CacheTier::Auto, 101).is_none());
    let lead = model(Anthropic, OPUS_ID);
    let target = model(Anthropic, SONNET_ID);
    let mut facts = mock_warning(&lead, &target);
    facts.size = 101;
    facts.estimate = Some(high);
    assert_eq!(
        warning_rows(&facts, 80, 10)[3],
        "  History    101 tokens at $7.00 per million (1h cache write, long prompt)"
    );
}

#[test]
fn the_warning_says_when_a_change_of_destination_takes_effect() {
    let lead = model(OpenRouter, "anthropic/claude-opus-5.5");
    let luna = model(OpenRouter, "openai/gpt-6-luna");
    let haiku = model(OpenRouter, HAIKU_ROUTED);
    // Esc keeps the earlier choice, whose timing can differ from the proposed one.
    let mut facts = mock_warning(&lead, &luna);
    facts.waiting = Some(haiku.clone());
    let rows = warning_rows(&facts, 96, 10);
    assert_eq!(rows[5], "  When       at the start of the next turn");
    assert!(rows[9].ends_with("esc keep Opus 5.5 (Haiku 5.5 next request)"));
    // The rest of the turn is sent first, so the figure is no ceiling and does not say so.
    let estimate = "  Estimate   about $1.65 at this size; more if this turn adds to it";
    assert_eq!(rows[4], estimate);
    // The short form keeps the row, and the narrow one wraps it as it does the others.
    facts.waiting = None;
    assert_eq!(warning_rows(&facts, 80, 8)[3], estimate);
    let narrow = warning_rows(&facts, 60, 10);
    assert_eq!(
        narrow[3..8],
        [
            "  Estimate   about $1.65 at this size; more if this turn add",
            "s to it",
            "  Sent to    OpenAI through OpenRouter as well, from the nex",
            "t turn",
            "  (shown in full above)",
        ]
    );
    facts.estimate.as_mut().unwrap().dollars = Decimal::new(4, 3);
    assert_eq!(
        warning_rows(&facts, 96, 10)[4],
        "  Estimate   under $0.01 at this size; more if this turn adds to it"
    );

    let mut facts = mock_warning(&lead, &haiku);
    facts.waiting = Some(luna);
    let rows = warning_rows(&facts, 96, 10);
    assert_eq!(rows[5], "  When       at the next request");
    assert!(rows[9].ends_with("esc keep Opus 5.5 (GPT-6 Luna next turn)"));
    assert_eq!(rows[4], WARNING[4]);
}

#[test]
fn the_warning_names_a_new_destination() {
    let lead = model(Anthropic, OPUS_ID);
    for (target, sent) in [
        (model(OpenAi, LUNA), "OpenAI as well, from the next turn"),
        (
            model(OpenRouter, "openai/gpt-6-luna"),
            "OpenAI through OpenRouter as well, from the next turn",
        ),
        (model(Anthropic, SONNET_ID), "Anthropic, as now"),
    ] {
        let rows = warning_rows(&mock_warning(&lead, &target), 80, 10);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[6], format!("  Sent to    {sent}"));
        assert!(rows.iter().all(|row| row.width() <= 80));
    }
}

#[test]
fn the_warning_fits_10_rows_and_80_columns() {
    let lead = model(Anthropic, OPUS_ID);
    let target = model(Anthropic, SONNET_ID);
    let mut facts = mock_warning(&lead, &target);
    assert_eq!(warning_rows(&facts, 80, 10), WARNING);
    let dense: Vec<_> = WARNING.into_iter().filter(|s| !s.is_empty()).collect();
    for height in [8, 9] {
        assert_eq!(warning_rows(&facts, 80, height), dense);
    }
    let longer = model(Anthropic, "thirteen-long");
    facts.target = &longer;
    assert_eq!(
        warning_rows(&facts, 80, 10)[1],
        "thirteen-long may have no cache here: its first request may re-read everything."
    );
    let mut price = picker_prices().models.remove(SONNET_ID).unwrap();
    price
        .base
        .cache_write
        .insert(CacheTier::Auto, Decimal::new(125, 3));
    facts.size = 20_000;
    facts.tier = CacheTier::Auto;
    facts.estimate = estimate(&price, facts.tier, facts.size);
    let screen = warning_rows(&facts, 80, 10);
    assert_eq!(
        screen[3],
        "  History    20,000 tokens at $0.125 per million (cache write)"
    );
    assert_eq!(
        screen[4],
        "  Estimate   under $0.01 to re-read this history, then cached reads"
    );

    let routed = model(OpenRouter, "anthropic/claude-opus-5.5");
    for (id, sent) in [
        (
            HAIKU_ROUTED,
            "  Sent to    Anthropic through OpenRouter, as now",
        ),
        (
            "openai/gpt-6-luna",
            "  Sent to    OpenAI through OpenRouter as well, from the next turn",
        ),
    ] {
        let other = model(OpenRouter, id);
        let screen = warning_rows(&mock_warning(&routed, &other), 80, 10);
        assert_eq!(screen[6], sent);
        if id == HAIKU_ROUTED {
            assert!(!has(&screen, "as well"));
        }
    }
}

#[tokio::test]
async fn a_missing_rate_shows_cost_unknown_and_no_number() {
    let lead = model(Anthropic, OPUS_ID);
    let target = model(Anthropic, SONNET_ID);
    let mut facts = mock_warning(&lead, &target);
    let mut price = picker_prices().models.remove(SONNET_ID).unwrap();
    price.base.cache_write.clear();
    facts.estimate = estimate(&price, facts.tier, facts.size);
    let screen = warning_rows(&facts, 80, 10);
    assert_eq!(screen[3], "  History    412,000 tokens");
    assert_eq!(screen[4], "  Estimate   cost unknown");
    assert!(!has(&screen, "$"));

    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn(), end("done")]));
    let mut l = picker_launch(&e, fake);
    l.deps.prices.models.insert(SONNET_ID.into(), price);
    let mut c = answered(l).await;
    c.send(CHANGE);
    let screen = rendered(&c.app, 80, 10);
    assert_eq!(screen[3], "  History    30,021 tokens");
    assert_eq!(screen[4], "  Estimate   cost unknown");
    assert!(!has(&screen, "$"));
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    c.send("second");
    c.idle().await;
    check_record(&e, &c, true, None);
    c.quit().await;
}

#[test]
fn the_too_large_form_offers_compact_first_only() {
    let lead = model(Anthropic, OPUS_ID);
    let target = model(Anthropic, SONNET_ID);
    let mut facts = mock_warning(&lead, &target);
    facts.limit = Some(250_000);
    let mut expected = WARNING;
    expected[1] = "About 412,000 tokens here; Sonnet 5.5 takes 250,000. Compact first.";
    expected[4] = "  Estimate   not shown: the conversation is compacted first";
    expected[9] = "c compact first, then change · esc keep";
    assert_eq!(warning_rows(&facts, 80, 10), expected);
}

fn warning_turn() -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    let mut turn = end("large")?;
    turn.usage.input = 30_000;
    Ok(turn)
}

#[tokio::test]
async fn a_warning_too_tall_for_the_area_is_written_above_it_with_its_answer_row_kept() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn()]));
    let mut c = chat_sized(picker_launch(&e, fake), 80, 6);
    c.send("first");
    c.idle().await;
    c.send(CHANGE);
    c.app.pause();
    for _ in 0..2 {
        c.draw().unwrap();
        let above = c.committed();
        assert_eq!(above.iter().filter(|s| s.trim() == WARNING[0]).count(), 1);
        assert!(above.contains(
            &"    History    30,021 tokens at $4.00 per million (1h cache write)".into()
        ));
        // The figures Enter confirms stay live in the area.
        assert_eq!(
            c.live_region(),
            [
                WARNING[0],
                WARNING[3].replace("412,000", "30,021").as_str(),
                WARNING[4].replace("$1.65", "$0.12").as_str(),
                "  (shown in full above)",
                WARNING[9],
                ""
            ]
            .join("\n")
        );
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

const CHANGE: &str = "/model claude-sonnet-5-5";
const MEASURED: ContextReading = ContextReading {
    tokens: 100,
    estimated: false,
};

async fn answered(l: TuiLaunch) -> Chat<TestBackend> {
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c
}

async fn long_chat(e: &Env) -> Chat<TestBackend> {
    answered(picker_launch(
        e,
        Arc::new(FakeProvider::new(vec![warning_turn()])),
    ))
    .await
}

fn pick_sonnet(c: &mut Chat<TestBackend>) {
    c.send("/model");
    press(c, KeyCode::Down);
    press(c, KeyCode::Enter);
}

fn check_record(e: &Env, c: &Chat<TestBackend>, asked: bool, dollars: Option<Decimal>) {
    let log = e.store.read_log(&c.id).unwrap();
    let changes: Vec<_> = log
        .iter()
        .filter_map(|r| match &r.event {
            LogEvent::ModelSwitch {
                to,
                confirmed,
                estimate_usd,
                ..
            } => Some((to.model.as_str(), *confirmed, *estimate_usd)),
            _ => None,
        })
        .collect();
    assert_eq!(changes, [(SONNET_ID, asked, dollars)]);
}

const TO_LUNA: &str = "/model openai:gpt-6-luna";

#[tokio::test]
async fn astra_can_lead_from_the_list_or_a_typed_id() {
    for list in [true, false] {
        let e = env();
        let mut l = wide_launch(&e, &[Anthropic, OpenAi]);
        let new = Arc::new(FakeProvider::new(vec![end("hello")]).with_id(OpenAi));
        l.providers.add_fake(new.clone());
        let mut c = chat(l);
        if list {
            c.send("/model");
            c.type_str("/astra");
            press(&mut c, KeyCode::Enter);
            assert!(c.live_region().contains("❯   1. GPT-6.3 Astra"));
            c.app.pause();
            press(&mut c, KeyCode::Enter);
        } else {
            c.send("/model openai:gpt-6.3-astra");
        }
        assert!(
            c.live_region()
                .contains("Change the lead to GPT-6.3 Astra?")
        );
        confirm(&mut c);
        c.send("go");
        c.idle().await;
        assert_eq!(new.requests()[0].model, "gpt-6.3-astra");
        assert!(c.app.status_line().contains("Lead: GPT-6.3 Astra"));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_key_change_keeps_the_warning_and_estimate() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    l.deps.provider = Arc::new(FakeProvider::new(vec![warning_turn()]));
    l.providers.add_fake(Arc::new(
        FakeProvider::new(vec![end("second")]).with_id(OpenAi),
    ));
    let mut c = answered(l).await;
    c.send(TO_LUNA);
    c.app.pause();
    assert_eq!(
        rendered(&c.app, 80, 10),
        [
            "Change the lead to GPT-6 Luna?",
            "GPT-6 Luna may have no cache here: its first request may re-read everything.",
            "",
            "  History    30,021 tokens at $0.25 per million (12h cache write)",
            "  Estimate   under $0.01 at this size; more if this turn adds to it",
            "  When       at the start of the next turn",
            SENT_TO_LUNA,
            WARNING[7],
            "",
            WARNING[9],
        ]
    );
    confirm(&mut c);
    assert!(c.app.status_line().contains("GPT-6 Luna next turn"));
    c.send("second");
    c.idle().await;
    assert!(e.store.read_log(&c.id).unwrap().iter().any(|r| matches!(
        &r.event, LogEvent::ModelSwitch { to, confirmed: true, estimate_usd: Some(d), .. }
        if *to == model(OpenAi, LUNA) && *d == Decimal::new(750525, 8)
    )));
    c.quit().await;
}

fn confirm(c: &mut Chat<TestBackend>) {
    assert!(c.app.warning.is_some());
    c.app.pause();
    press(c, KeyCode::Enter);
    assert!(c.app.warning.is_none());
}

#[tokio::test]
async fn a_plan_refusal_applies_to_typed_and_picked_direct_models() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    l.providers.openai_label = crate::OpenAiLabel::Plan;
    l.providers.check_model = Some(Arc::new(|_| Err("not listed".into())));
    let mut c = chat(l);
    c.send(TO_LUNA);
    assert_eq!(c.app.notice.as_deref(), Some("not switched: not listed"));
    c.send("/model");
    c.type_str("8");
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        c.app.picker.as_ref().unwrap().refusal.as_deref(),
        Some("not switched: not listed")
    );
    assert!(c.app.warning.is_none() && c.app.ctl.as_ref().unwrap().waiting().is_none());
    press(&mut c, KeyCode::Esc);
    c.send("/model openrouter:openai/gpt-6-luna");
    assert!(
        c.live_region()
            .contains("OpenAI through OpenRouter as well, from the next turn")
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn switching_from_the_plan_to_anthropic_shows_and_records_the_estimate() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    l.cfg.model = model(OpenAi, LUNA);
    l.deps.provider = Arc::new(
        FakeProvider::new(vec![warning_turn()])
            .with_id(OpenAi)
            .on_plan(),
    );
    l.providers.openai_label = crate::OpenAiLabel::Plan;
    l.providers
        .add_fake(Arc::new(FakeProvider::new(vec![end("second")])));
    let mut c = answered(l).await;
    c.send(CHANGE);
    assert!(
        c.live_region()
            .contains("Estimate   about $0.12 at this size")
    );
    confirm(&mut c);
    c.send("second");
    c.idle().await;
    check_record(&e, &c, true, Some(Decimal::new(120_084, 6)));
    c.quit().await;
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn the_destinations_line_names_the_access() {
    use KeyCode::{Char, Enter, Tab};
    use fusor_protocol::{journal::PlanCause::PlanLimit, task::TaskId};
    for paid in [false, true] {
        let e = env();
        let mut l = wide_launch(&e, &ALL);
        l.deps.provider = Arc::new(FakeProvider::new(vec![warning_turn()]));
        l.providers.add_fake(Arc::new(
            FakeProvider::new(vec![end("plan")])
                .with_id(OpenAi)
                .on_plan(),
        ));
        l.providers.openai_label = crate::OpenAiLabel::Plan;
        l.providers.check_model = Some(Arc::new(move |m| {
            assert!(!paid);
            assert_eq!(*m, model(OpenAi, LUNA));
            Ok(())
        }));
        l.plan_hooks = Some(crate::PlanHooks::new(
            Arc::new(|| None),
            Some(Arc::new(|| {
                Ok(Arc::new(
                    FakeProvider::new(vec![end("paid")]).with_id(OpenAi),
                ))
            })),
        ));
        l.roles = Arc::new(crate::tests::TestRoles {
            client: Arc::new(FakeProvider::default().with_id(OpenAi).on_plan()),
            ..Default::default()
        });
        l.text.destinations = |lead, _, label, critic| {
            let access = critic.unwrap().access;
            format!("{lead} via {label:?}, critic via {access:?}")
        };
        let mut c = answered(l).await;
        c.send("/model critic astra");
        confirm(&mut c);
        if paid {
            c.app.on_plan_stops(fusor_supervisor::PlanStops {
                seq: 1,
                stops: vec![(TaskId(1), PlanLimit)],
                ..Default::default()
            });
            for key in [Tab, Char('k'), Char('y'), Enter] {
                c.app.pause();
                press(&mut c, key);
            }
            assert!(c.app.plan_prompt.key_chosen());
        }
        c.send(TO_LUNA);
        assert!(c.app.ctl.as_ref().unwrap().plan_provider.is_none());
        let warning = c.live_region();
        assert!(warning.contains(SENT_TO_LUNA));
        assert_eq!(warning.contains("cost unknown"), !paid);
        assert_eq!(warning.contains('$'), paid);
        confirm(&mut c);
        let label = if paid { "Key" } else { "Plan" };
        let access = if paid { "Metered" } else { "Plan" };
        let payer = if paid { "API key" } else { "ChatGPT plan" };
        c.send("/status");
        assert!(has(
            &c.committed(),
            &format!("Critic: GPT-6.3 Astra · OpenAI {payer} · context")
        ));
        assert!(has(
            &c.committed(),
            &format!("code will go to: openai:{LUNA} via {label}, critic via {access}")
        ));
        c.send("next");
        c.idle().await;
        c.send("/status");
        assert!(has(
            &c.committed(),
            &format!("code goes to: openai:{LUNA} via {label}, critic via {access}")
        ));
        assert!(e.store.read_log(&c.id).unwrap().iter().any(|r| matches!(
            &r.event, LogEvent::ModelSwitch { confirmed: true, estimate_usd, .. }
            if *estimate_usd == paid.then_some(Decimal::new(750525, 8))
        )));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_new_destination_is_named_before_the_answer_at_any_size() {
    for routed in [false, true] {
        for first in [false, true] {
            let e = env();
            let mut l = wide_launch(&e, &ALL);
            let (target, sent) = if routed {
                l.cfg.model = model(OpenRouter, "anthropic/claude-opus-5.5");
                (
                    model(OpenRouter, "openai/gpt-6-luna"),
                    "OpenAI through OpenRouter",
                )
            } else {
                (model(OpenAi, LUNA), "OpenAI")
            };
            let old =
                Arc::new(FakeProvider::new(vec![end("first reply")]).with_id(l.cfg.model.provider));
            let new =
                Arc::new(FakeProvider::new(vec![end("second reply")]).with_id(target.provider));
            l.deps.provider = old.clone();
            l.providers.add_fake(new.clone());
            // A typed name depends on the builder even when the display set disagrees.
            l.providers.keyed.clear();
            let mut c = if first { answered(l).await } else { chat(l) };
            assert_eq!(c.app.status.context, first.then_some(MEASURED));
            c.send(&format!("/model {target}"));
            let screen = c.live_region();
            assert!(
                screen.contains("  When       at the start of the next turn"),
                "{screen}"
            );
            assert!(screen.contains(&format!("  Sent to    {sent} as well, from the next turn")));
            assert!(c.app.ctl.as_ref().unwrap().waiting().is_none());
            assert_eq!(old.requests().len(), usize::from(first));
            assert!(new.requests().is_empty());
            c.app.pause();
            c.on_event(key(KeyCode::Enter));
            assert!(c.app.warning.is_none());
            assert_eq!(
                c.app.ctl.as_ref().unwrap().waiting().as_ref(),
                Some(&target)
            );
            let note = format!(
                "model: {target} from the next turn. From then this conversation, and the code in it, is sent to {sent}. It may have nothing cached there, so its first request may re-read the whole conversation."
            );
            assert!(
                c.app
                    .transcript
                    .take_pending()
                    .iter()
                    .any(|r| r.text.trim() == note)
            );
            c.send("go");
            c.idle().await;
            assert_eq!(new.requests()[0].model, target.model);
            assert!(e.store.read_log(&c.id).unwrap().iter().any(|r| matches!(&r.event, LogEvent::ModelSwitch { to, confirmed: true, .. } if *to == target)));
            c.quit().await;
        }
    }
}

#[tokio::test]
async fn a_change_inside_the_destination_is_still_not_asked_about_under_20000_tokens() {
    for first in [false, true] {
        let e = env();
        let mut l = wide_launch(&e, &ALL);
        let client = Arc::new(FakeProvider::new(vec![end("new")]));
        l.providers.add_fake(client.clone());
        l.deps.provider = Arc::new(FakeProvider::new(vec![end("first")]));
        let mut c = if first { answered(l).await } else { chat(l) };
        c.send(CHANGE);
        assert!(c.app.warning.is_none());
        c.send("go");
        c.idle().await;
        assert_eq!(client.requests()[0].model, SONNET_ID);
        check_record(&e, &c, false, None);
        c.quit().await;
    }
}

#[tokio::test]
async fn an_enter_typed_with_the_command_does_not_confirm_a_new_destination() {
    let e = env();
    for height in [6, 30] {
        let mut c = chat_sized(wide_launch(&e, &ALL), 80, height);
        c.send(TO_LUNA);
        assert!(has(&visible(&c), SENT_TO_LUNA));
        press(&mut c, KeyCode::Enter);
        c.app.pause();
        c.type_str("xc");
        press(&mut c, KeyCode::Enter);
        unanswered(&c);
        confirm(&mut c);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_new_destination_needs_a_draw_even_after_a_quiet_second() {
    let e = env();
    let mut c = opened(wide_launch(&e, &ALL));
    c.type_str("8");
    assert!(c.app.warning.is_none());
    c.on_event(key(KeyCode::Enter));
    for code in [KeyCode::Enter, KeyCode::Char('c')] {
        c.app.pause();
        c.on_event(key(code));
        unanswered(&c);
    }
    c.app.pause(); // A slow first draw must not admit keys already on their way.
    c.draw().unwrap();
    c.on_event(key(KeyCode::Enter));
    unanswered(&c);
    c.app.pause();
    c.on_event(key(KeyCode::Char('c')));
    assert!(c.app.transcript.take_pending().iter().any(|row| row.text.trim() ==
        "model: openai:gpt-6-luna from the next turn, after the conversation is compacted on anthropic:claude-opus-5-5. From then it is sent to OpenAI."));
    c.quit().await;
}

#[tokio::test]
async fn esc_on_a_new_destination_changes_nothing() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    for decline in [key(KeyCode::Esc), ctrl('c')] {
        c.send(TO_LUNA);
        unanswered(&c);
        c.on_event(decline);
        assert!(c.app.warning.is_none());
        assert!(c.app.ctl.as_ref().unwrap().switch.waiting().is_none());
        assert!(c.app.transcript.take_pending().is_empty());
    }
    c.quit().await;
}

#[tokio::test]
async fn enter_on_another_providers_row_asks_and_then_waits_for_the_next_turn() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    let old = Arc::new(FakeProvider::new(vec![end("first reply")]));
    let new = Arc::new(FakeProvider::new(vec![end("luna")]).with_id(OpenAi));
    l.deps.provider = old.clone();
    l.providers.add_fake(new.clone());
    let mut c = answered(l).await;
    c.send("/model");
    c.type_str("8");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_some() && c.live_region().contains("Change the lead to GPT-6 Luna?"));
    confirm(&mut c);
    assert!(c.app.picker.is_none());
    assert!(
        c.app
            .status_line()
            .contains("Opus 5.5 (GPT-6 Luna next turn)")
    );
    c.send("second");
    c.idle().await;
    assert_eq!(old.requests().len(), 1);
    let requests = new.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model, LUNA);
    assert!(
        requests[0]
            .messages
            .iter()
            .any(|m| m.content == [crate::tests::text("first reply")])
    );
    c.send("/model claude-opus-5-5");
    assert!(
        c.live_region()
            .contains("Anthropic as well, from the next turn")
    );
    unanswered(&c);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_change_back_before_the_switch_event_is_shown_still_asks() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    let new = Arc::new(FakeProvider::new(vec![end("luna")]).with_id(OpenAi));
    l.providers.add_fake(new.clone());
    let mut c = chat(l);
    c.send(TO_LUNA);
    confirm(&mut c);
    c.send("go");
    wait_until("the switched request", || !new.requests().is_empty()).await;
    c.send("/model claude-opus-5-5");
    assert!(
        c.live_region()
            .contains("Anthropic as well, from the next turn")
    );
    unanswered(&c);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_client_that_cannot_be_built_refuses_the_change() {
    let e = env();
    let mut c = chat(wide_launch(&e, &[Anthropic]));
    for waiting in [None, Some(model(Anthropic, SONNET_ID))] {
        if waiting.is_some() {
            c.send(CHANGE);
        }
        c.send("/model openrouter:openai/gpt-6-luna");
        assert_eq!(
            c.app.notice.as_deref(),
            Some(
                "not switched: set OPENROUTER_API_KEY to an OpenRouter API key, or run `fusor setup`"
            )
        );
        assert!(c.app.warning.is_none());
        assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), waiting);
    }
    c.quit().await;

    for after_warning in [false, true] {
        let mut l = wide_launch(&e, &ALL);
        let build = l.providers.build;
        let once = AtomicBool::new(after_warning);
        l.providers.build = Arc::new(move |id| {
            if once.swap(false, Ordering::Relaxed) {
                build(id)
            } else {
                Err("client unavailable".into())
            }
        });
        let mut c = opened(l);
        c.type_str("5");
        press(&mut c, KeyCode::Enter);
        if after_warning {
            confirm(&mut c);
        }
        assert!(c.app.picker.is_some() && c.app.warning.is_none());
        assert!(c.live_region().contains("not switched: client unavailable"));
        assert!(c.app.ctl.as_ref().unwrap().waiting().is_none());
        close_picker(&mut c);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_local_model_is_refused_with_launchs_words() {
    let e = env();
    for priced in [false, true] {
        let mut l = wide_launch(&e, &ALL);
        if priced {
            l.deps.prices.models.insert(
                "local:anything".into(),
                l.deps.prices.models[OPUS_ID].clone(),
            );
        }
        let mut c = chat(l);
        c.send("/model local:anything");
        assert_eq!(
            c.app.notice.as_deref(),
            Some("not switched: provider local is not available yet")
        );
        assert!(c.app.warning.is_none() && c.app.ctl.as_ref().unwrap().waiting().is_none());
        c.quit().await;
    }
}

#[tokio::test]
async fn the_chat_says_where_the_conversation_is_sent_when_the_change_takes_effect() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    let opus = model(Anthropic, OPUS_ID);
    let luna = model(OpenAi, LUNA);
    for class in [
        ErrorClass::ContextOverflow,
        ErrorClass::Invalid,
        ErrorClass::Auth,
        ErrorClass::CreditsExhausted,
        ErrorClass::RetiredModel,
        ErrorClass::SpendCap,
        ErrorClass::SignInEnded,
        ErrorClass::PlanLimit,
    ] {
        c.on_live(LiveEvent::ModelSwitched {
            from: opus.clone(),
            to: luna.clone(),
            undone: None,
        });
        c.on_live(LiveEvent::ModelSwitched {
            from: luna.clone(),
            to: opus.clone(),
            undone: Some(class),
        });
        let notes = c.app.transcript.take_pending();
        assert!(notes.iter().any(|r| r.text.trim()
            == "model: now openai:gpt-6-luna. This conversation is now sent to OpenAI."));
        assert!(notes.iter().any(|r| {
            r.text
                .ends_with(" This conversation is sent to Anthropic again.")
        }));
        assert!(
            notes
                .iter()
                .all(|r| !r.text.contains("Nothing more is sent"))
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn a_change_dropped_for_want_of_a_client_says_so() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    c.send(TO_LUNA);
    confirm(&mut c);
    assert!(c.app.ctl.as_ref().unwrap().switch.cancel());
    c.on_live(LiveEvent::ModelSwitchDropped {
        to: model(OpenAi, LUNA),
        kept: model(Anthropic, OPUS_ID),
        size: 0,
        limit: 0,
        why: fusor_agent::SwitchDrop::NoProvider,
    });
    assert!(!c.app.status_line().contains("next turn"));
    assert!(c.app.transcript.take_pending().iter().any(|r| r.text.trim() == "model: not changed to openai:gpt-6-luna. No client was built for its provider; choose it again."));
    c.quit().await;
}

#[tokio::test]
async fn a_short_history_switches_without_asking() {
    for first in [false, true] {
        let e = env();
        let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
        let mut l = picker_launch(&e, fake);
        // Even a large fixed prefix needs no confirmation before the first reply.
        l.deps.system = Some(vec![fusor_provider::SystemBlock {
            text: "a".repeat(70_000),
            cache: true,
        }]);
        let mut c = chat(l);
        if first {
            c.send("first");
            c.idle().await;
            assert_eq!(c.app.status.context, Some(MEASURED));
        } else {
            assert!(c.app.status.context.is_none());
            assert!(c.app.ctl.as_ref().unwrap().switch.size() >= 20_000);
        }
        c.send(CHANGE);
        assert!(c.app.warning.is_none());
        assert!(c.committed().join("\n").replace("\n  ", " ").contains(
            "model: anthropic:claude-sonnet-5-5 from the next request. It may have nothing cached here, so its first request may re-read the whole conversation."
        ));
        c.send("next");
        c.idle().await;
        check_record(&e, &c, false, None);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_skip_rule_reads_the_sessions_size_and_not_the_last_prompt() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end(&"x".repeat(70_000))]));
    let mut c = answered(picker_launch(&e, fake)).await;
    assert_eq!(c.app.status.context, Some(MEASURED));
    assert!(c.app.ctl.as_ref().unwrap().switch.size() > 20_000);
    c.send(CHANGE);
    assert_eq!(rendered(&c.app, 80, 10)[0], WARNING[0]);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn the_estimate_is_the_history_size_times_the_new_models_write_rate() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn(), end("done")]));
    let mut l = launch(&e, fake.clone(), None);
    l.providers.add_fake(fake.clone());
    let price = l.deps.prices.models[OPUS_ID].clone();
    l.deps.prices = picker_prices();
    l.deps.prices.models.insert(SONNET_ID.into(), price);
    let mut c = answered(l).await;
    let size = c.app.ctl.as_ref().unwrap().switch.size();
    assert_eq!(size, 30_021);
    c.send(CHANGE);
    c.app.pause();
    let dollars = Decimal::from(size) * Decimal::from(10) / Decimal::from(1_000_000);
    let mut expected = WARNING.map(str::to_owned);
    expected[3] = "  History    30,021 tokens at $10.00 per million (1h cache write)".into();
    expected[4] = format!(
        "  Estimate   up to about {} to re-read this history, then cached reads",
        crate::status::usd(dollars)
    );
    assert_eq!(rendered(&c.app, 80, 10), expected);
    let dense: Vec<_> = expected.iter().filter(|s| !s.is_empty()).cloned().collect();
    assert_eq!(rendered(&c.app, 80, 8), dense);
    // The typed form keeps its figures, and both rows of the answer under the pointer.
    assert_eq!(
        rendered(&c.app, 60, 10),
        [
            WARNING[0],
            "  History    30,021 tokens at $10.00 per million (1h cache w",
            "rite)",
            "  Estimate   up to about $0.30 to re-read this history, then",
            " cached reads",
            "  (shown in full above)",
            "enter change · c compact first, then change · esc keep Opus",
            "5.5",
            "",
            "",
        ]
    );
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none());
    assert!(has(
        &c.committed(),
        "model: anthropic:claude-sonnet-5-5 from the next request."
    ));
    c.send("next");
    c.idle().await;
    assert_eq!(fake.requests()[1].model, SONNET_ID);
    check_record(&e, &c, true, Some(dollars));
    c.quit().await;
}

async fn compact_then_switch(e: &Env, mut c: Chat<TestBackend>, fake: &FakeProvider) {
    c.app.pause();
    press(&mut c, KeyCode::Char('c'));
    assert!(c.app.warning.is_none() && c.app.picker.is_none());
    assert!(c.committed().join("\n").replace("\n  ", "").contains(
        "model: anthropic:claude-sonnet-5-5 from the next request, after the conversation is compacted on anthropic:claude-opus-5-5."
    ));
    c.send("second");
    c.idle().await;
    let requests = fake.requests();
    let models: Vec<_> = requests.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, [OPUS_ID, OPUS_ID, SONNET_ID]);
    let log = e.store.read_log(&c.id).unwrap();
    let mut events = log.iter();
    assert!(events.any(|r| matches!(
        r.event,
        LogEvent::CompactionStarted {
            reason: CompactionReason::Requested,
            ..
        }
    )));
    assert!(events.any(|r| matches!(r.event, LogEvent::ModelSwitch { .. })));
    check_record(e, &c, true, None);
    c.quit().await;
}

#[tokio::test]
async fn a_too_large_entry_opens_the_warning_with_compact_first_only() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        warning_turn(),
        end("summary"),
        end("done"),
    ]));
    let mut l = picker_launch(&e, fake.clone());
    l.compact_at = Arc::new(|m| (m.model == SONNET_ID).then_some(25_000));
    let mut c = answered(l).await;
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let picker = rendered(&c.app, 96, 12);
    assert!(picker[6].ends_with("$2 in / $10 out  too large"));
    assert_eq!(
        picker[9],
        "claude-sonnet-5-5 · too large (30,021 of 25,000 tokens) · compacted first"
    );
    let before = area(&mut c, 12);
    press(&mut c, KeyCode::Enter);
    assert_eq!(area(&mut c, 12), before);
    c.app.pause();
    let screen = rendered(&c.app, 80, 12);
    assert_eq!(
        screen[1],
        "About 30,021 tokens here; Sonnet 5.5 takes 25,000. Compact first."
    );
    assert_eq!(
        screen[4],
        "  Estimate   not shown: the conversation is compacted first"
    );
    assert_eq!(screen[9], "c compact first, then change · esc keep");
    press(&mut c, KeyCode::Enter);
    c.app.pause();
    assert_eq!(rendered(&c.app, 80, 12), screen);
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    compact_then_switch(&e, c, &fake).await;
}

#[tokio::test]
async fn c_compacts_first_even_when_the_conversation_fits() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        warning_turn(),
        end("summary"),
        end("done"),
    ]));
    let mut c = answered(picker_launch(&e, fake.clone())).await;
    c.send(CHANGE);
    assert_eq!(
        rendered(&c.app, 80, 10)[4],
        "  Estimate   up to about $0.12 to re-read this history, then cached reads"
    );
    compact_then_switch(&e, c, &fake).await;
}

#[tokio::test]
async fn esc_on_the_warning_returns_to_the_picker_on_the_same_row() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send("/model");
    press(&mut c, KeyCode::Down);
    let before = rendered(&c.app, 80, 12);
    assert!(before[6].starts_with("❯   3. Sonnet 5.5"));
    press(&mut c, KeyCode::Enter);
    assert_eq!(rendered(&c.app, 80, 12)[0], WARNING[0]);
    c.app.pause();
    // With the picker's rows, even the wrapped warning fits without blank rows.
    assert_eq!(
        rendered(&c.app, 60, 12),
        [
            WARNING[0],
            "Sonnet 5.5 may have no cache here: its first request may re-",
            "read everything.",
            "  History    30,021 tokens at $4.00 per million (1h cache wr",
            "ite)",
            "  Estimate   up to about $0.12 to re-read this history, then",
            " cached reads",
            WARNING[5],
            WARNING[6],
            WARNING[7],
            "enter change · c compact first, then change · esc keep Opus",
            "5.5",
        ]
    );
    for _ in 0..2 {
        press(&mut c, KeyCode::Esc);
        assert_eq!(rendered(&c.app, 80, 12), before);
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    }
    c.app.pause();
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn esc_on_a_typed_warning_closes_it_and_changes_nothing() {
    let e = env();
    let mut c = long_chat(&e).await;
    let before = c.committed();
    c.send(CHANGE);
    assert!(c.app.warning.is_some());
    press(&mut c, KeyCode::Esc);
    assert!(c.live_region().contains("Ready · "));
    assert_eq!(c.committed(), before);
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    c.quit().await;
}

#[tokio::test]
async fn a_typed_warning_re_creates_no_area() {
    for (delegating, height) in [(false, 10), (true, 16)] {
        let e = env();
        let mut c = chat(picker_launch(
            &e,
            Arc::new(FakeProvider::new(vec![warning_turn()])),
        ));
        c.app.delegating = delegating;
        c.send("first");
        c.idle().await;
        let before = area(&mut c, height);
        c.send(CHANGE);
        assert!(c.app.warning.is_some());
        assert_eq!(area(&mut c, height), before);
        press(&mut c, KeyCode::Esc);
        assert_eq!(area(&mut c, height), before);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_warning_owns_its_keys() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send(CHANGE);
    let before = rendered(&c.app, 80, 10);
    assert_eq!(before[0], WARNING[0]);
    c.type_str("sx/4");
    c.on_event(Event::Paste("c\n".into()));
    c.on_event(ctrl('d'));
    press(&mut c, KeyCode::Up);
    press(&mut c, KeyCode::Tab);
    assert_eq!(rendered(&c.app, 80, 10), before);
    assert!(c.app.editor.is_empty() && !c.app.quitting);
    let mut rx = ask(&mut c.app);
    c.type_str("c");
    assert!(c.app.editor.is_empty() && c.app.warning.is_some());
    c.app.pause();
    c.draw().unwrap();
    let live = c.live_region();
    assert!(live.contains("Allow Bash?") && !live.contains(WARNING[0]));
    press(&mut c, KeyCode::Char('y'));
    assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
    assert_eq!(rendered(&c.app, 80, 10), before);
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    c.end_run(&Ok(None));
    assert!(c.app.warning.is_none());
    c.app.ending = false;
    c.quit().await;
}

/// The warning is open, its keys alive, while the lead works on a held second request.
async fn held_second(e: &Env) -> (Chat<TestBackend>, Arc<HeldProvider>) {
    let mut larger = warning_turn().unwrap();
    larger.usage.input = 60_000;
    let held = Arc::new(HeldProvider::new(vec![warning_turn(), Ok(larger)]));
    let mut l = launch(e, held.clone(), None);
    l.providers.add_fake(held.clone());
    l.deps.prices = picker_prices();
    l.compact_at = Arc::new(|m| (m.model == SONNET_ID).then_some(50_000));
    held.release();
    let mut c = answered(l).await;
    c.send("second");
    c.pump_until(|_| held.requests().len() == 2).await;
    c.send(CHANGE);
    assert!(c.app.busy && c.app.warning.is_some());
    c.app.pause();
    (c, held)
}

#[tokio::test]
async fn ctrl_c_on_the_warning_only_closes_it_whether_the_lead_is_idle_or_working() {
    let e = env();
    let mut c = long_chat(&e).await;
    pick_sonnet(&mut c);
    assert!(c.app.warning.is_some() && c.app.picker.is_some());
    for _ in 0..2 {
        c.on_event(ctrl('c'));
        assert!(c.app.warning.is_none() && c.app.picker.is_none());
        assert_eq!(c.app.notice, None);
        assert!(!c.app.quitting && !c.app.interrupting);
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    }
    c.quit().await;

    for close in [ctrl('c'), key(KeyCode::Esc)] {
        let (mut c, _held) = held_second(&e).await;
        for _ in 0..2 {
            c.on_event(close.clone());
            assert!(c.app.warning.is_none());
            assert!(c.app.busy && !c.app.interrupting);
            assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
        }
        c.app.pause();
        c.on_event(ctrl('c'));
        assert!(c.app.interrupting);
        c.idle().await;
        c.quit().await;
    }
}

#[tokio::test]
async fn a_resize_under_10_rows_closes_the_picker_and_the_warning_over_it() {
    let e = env();
    let mut c = long_chat(&e).await;
    pick_sonnet(&mut c);
    assert!(c.app.warning.is_some());
    resize(&mut c, 9);
    assert!(c.app.warning.is_none() && c.app.picker.is_none());
    assert_eq!(
        c.committed()
            .join("\n")
            .matches("The picker needs 10 rows; this terminal has 9. Use /model NAME.")
            .count(),
        1
    );
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    c.quit().await;
}

#[tokio::test]
async fn the_warning_follows_the_session() {
    let e = env();
    let (mut c, held) = held_second(&e).await;
    let before = rendered(&c.app, 80, 10);
    assert_eq!(before[9], WARNING[9]);
    let size = c.app.ctl.as_ref().unwrap().switch.size();
    assert_eq!(
        before[3],
        format!(
            "  History    {} tokens at $4.00 per million (1h cache write)",
            super::separated(size)
        )
    );
    held.release();
    c.idle().await;
    let after = rendered(&c.app, 80, 10);
    assert_eq!(
        after[3],
        "  History    60,021 tokens at $4.00 per million (1h cache write)"
    );
    assert_eq!(after[9], "c compact first, then change · esc keep");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    c.app.pause();
    assert_eq!(rendered(&c.app, 80, 10), after);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_repeated_enter_cannot_confirm_a_typed_or_picked_warning_and_c_waits_too() {
    for pick in [false, true] {
        let e = env();
        let mut c = long_chat(&e).await;
        if pick {
            pick_sonnet(&mut c);
        } else {
            c.send(CHANGE);
        }
        for _ in 0..2 {
            press(&mut c, KeyCode::Enter);
            assert_eq!(rendered(&c.app, 80, 10)[0], WARNING[0]);
            assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
        }
        // Another key does not end this wait, as it does the picker's: a `c` straight
        // after an Enter was not pressed to answer.
        press(&mut c, KeyCode::Char('c'));
        assert!(c.app.warning.is_some());
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
        c.app.pause();
        press(&mut c, KeyCode::Char('c'));
        assert!(c.app.warning.is_none() && c.app.picker.is_none());
        assert_eq!(
            c.app.ctl.as_ref().unwrap().waiting(),
            Some(model(Anthropic, SONNET_ID))
        );
        c.quit().await;
    }
}

fn sonnet_waits(c: &Chat<TestBackend>) -> bool {
    c.app.ctl.as_ref().unwrap().waiting() == Some(model(Anthropic, SONNET_ID))
}

#[track_caller]
fn unanswered(c: &Chat<TestBackend>) {
    assert!(c.app.warning.is_some());
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    assert!(c.app.editor.is_empty());
}

#[tokio::test]
async fn typing_on_after_a_typed_change_answers_nothing() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn()]));
    let mut c = answered(picker_launch(&e, fake.clone())).await;
    let before = c.committed();
    // The `c` of "check" is not an answer, and the line's Enter is not one either. The
    // warning swallows every character, as the picker does: none reaches the draft.
    c.send(CHANGE);
    c.send("please check the diff");
    unanswered(&c);
    assert_eq!(c.committed(), before);
    assert!(!c.app.busy);
    assert_eq!(fake.requests().len(), 1);
    press(&mut c, KeyCode::Esc);
    c.app.pause();

    c.send(CHANGE);
    c.send("ok");
    unanswered(&c);
    assert_eq!(c.committed(), before);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none() && sonnet_waits(&c));
    c.quit().await;
}

#[tokio::test]
async fn a_held_enter_never_confirms_the_warning() {
    for pick in [false, true] {
        let e = env();
        let mut c = long_chat(&e).await;
        if pick {
            pick_sonnet(&mut c);
        } else {
            c.send(CHANGE);
        }
        // Twenty repeats 60 ms apart run past the second the warning opened in, and one
        // more comes after it: each restarts the pause an answer needs.
        for _ in 0..21 {
            c.app.age(std::time::Duration::from_millis(60));
            press(&mut c, KeyCode::Enter);
            unanswered(&c);
        }
        c.app.pause();
        press(&mut c, KeyCode::Enter);
        assert!(c.app.warning.is_none() && c.app.picker.is_none());
        assert!(sonnet_waits(&c));
        c.quit().await;
    }
}

#[tokio::test]
async fn an_answer_to_a_prompt_over_the_warning_does_not_answer_the_warning() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send(CHANGE);
    c.app.pause();
    let mut rx = ask(&mut c.app);
    c.type_str("n");
    press(&mut c, KeyCode::Enter);
    assert_eq!(rx.try_recv().unwrap().answer, Answer::No { comment: None });
    // The second of a doubled Enter, and a `c` typed on.
    press(&mut c, KeyCode::Enter);
    unanswered(&c);
    c.type_str("c");
    unanswered(&c);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none() && sonnet_waits(&c));
    c.quit().await;
}

#[tokio::test]
async fn a_prompt_withdrawn_over_the_warning_hands_it_no_key() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send(CHANGE);
    c.app.pause();
    // Withdrawn while its comment is typed: the next letter is the comment's.
    let rx = ask(&mut c.app);
    press(&mut c, KeyCode::Tab);
    c.type_str("be");
    drop(rx);
    assert!(c.app.withdraw());
    c.type_str("c");
    unanswered(&c);

    // Withdrawn under a finger resting on Enter, with No chosen a while ago.
    c.app.pause();
    let rx = ask(&mut c.app);
    c.type_str("n");
    c.app.pause();
    drop(rx);
    assert!(c.app.withdraw());
    press(&mut c, KeyCode::Enter);
    unanswered(&c);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none() && sonnet_waits(&c));
    c.quit().await;
}

/// The lead works on its second request, held, and the warning is open; a third reply is
/// scripted for the request after the change.
async fn held_narrow(e: &Env, cols: u16, rows: u16) -> (Chat<TestBackend>, Arc<HeldProvider>) {
    let mut larger = warning_turn().unwrap();
    larger.usage.input = 60_000;
    let held = Arc::new(HeldProvider::new(vec![
        warning_turn(),
        Ok(larger),
        end("done"),
    ]));
    let mut l = launch(e, held.clone(), None);
    l.providers.add_fake(held.clone());
    l.deps.prices = picker_prices();
    held.release();
    let mut c = chat_sized(l, cols, rows);
    c.send("first");
    c.idle().await;
    c.send("second");
    c.pump_until(|_| held.requests().len() == 2).await;
    c.send(CHANGE);
    assert!(c.app.busy && c.app.warning.is_some());
    (c, held)
}

fn titles(c: &mut Chat<TestBackend>) -> usize {
    let above = c.committed();
    above.iter().filter(|s| s.trim() == WARNING[0]).count()
}

#[tokio::test]
async fn the_short_form_keeps_the_live_figures_and_enter_records_the_one_shown() {
    let e = env();
    let (mut c, held) = held_narrow(&e, 60, 24).await;
    c.app.pause();
    c.draw().unwrap();
    assert_eq!(
        c.live_region(),
        [
            WARNING[0],
            "  History    30,041 tokens at $4.00 per million (1h cache wr",
            "ite)",
            "  Estimate   up to about $0.12 to re-read this history, then",
            " cached reads",
            "  (shown in full above)",
            "enter change · c compact first, then change · esc keep Opus",
            "5.5",
            "",
            "",
        ]
        .join("\n")
    );
    assert_eq!(titles(&mut c), 1);
    held.release();
    c.idle().await;
    let live = c.live_region();
    assert!(live.contains("  History    60,021 tokens"), "{live}");
    assert!(live.contains("  Estimate   up to about $0.24 "), "{live}");
    // The live rows carry the figures, so nothing more is written above.
    assert_eq!(titles(&mut c), 1);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none());
    held.release();
    c.send("next");
    c.idle().await;
    let shown = Decimal::from(60_021) * Decimal::from(4) / Decimal::from(1_000_000);
    assert_eq!(crate::status::usd(shown), "$0.24");
    check_record(&e, &c, true, Some(shown));
    c.quit().await;
}

#[tokio::test]
async fn figures_with_no_room_in_the_area_are_written_above_again_when_they_change() {
    let e = env();
    let (mut c, held) = held_narrow(&e, 40, 4).await;
    c.app.pause();
    c.draw().unwrap();
    assert_eq!(
        c.live_region(),
        [
            WARNING[0],
            "  (shown in full above)",
            "enter change · c compact first, then cha",
            "nge · esc keep Opus 5.5",
        ]
        .join("\n")
    );
    assert_eq!(titles(&mut c), 1);
    assert!(c.committed().join("").contains("up to about $0.12"));
    held.release();
    c.idle().await;
    for _ in 0..2 {
        c.draw().unwrap();
        let above = c.committed().join("");
        assert_eq!(titles(&mut c), 2, "{above}");
        assert!(above.contains("60,021 tokens"), "{above}");
        assert!(above.contains("up to about $0.24"), "{above}");
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[test]
fn the_estimate_uses_the_long_prompt_rate_within_a_tenth_of_its_threshold() {
    // The next request also carries the new message and tool results: just under the
    // threshold, "up to" must already be the long-prompt price.
    let mut price = picker_prices().models.remove(SONNET_ID).unwrap();
    let mut long = price.base.clone();
    long.cache_write.insert(CacheTier::H1, Decimal::from(7));
    price.long_prompt = Some((100, long));
    let base = estimate(&price, CacheTier::H1, 91).unwrap();
    assert_eq!((base.rate, base.long), (Decimal::from(4), false));
    assert_eq!(base.dollars, Decimal::new(364, 6));
    for size in [92, 100] {
        let near = estimate(&price, CacheTier::H1, size).unwrap();
        assert_eq!((near.rate, near.long), (Decimal::from(7), true));
        assert_eq!(near.dollars, Decimal::new(7 * size as i64, 6));
    }
    // A model with no long-prompt tier is priced as before, at any size.
    price.long_prompt = None;
    for size in [92, 100, 101, 1_000_000] {
        let flat = estimate(&price, CacheTier::H1, size).unwrap();
        assert_eq!((flat.rate, flat.long), (Decimal::from(4), false));
        assert_eq!(flat.dollars, Decimal::new(4 * size as i64, 6));
    }
}

#[tokio::test]
async fn the_cache_write_tier_is_the_new_models_and_not_the_leads() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn(), end("done")]));
    let mut l = picker_launch(&e, fake);
    let rate = l.deps.prices.models[SONNET_ID].base.cache_write[&CacheTier::M5];
    assert_ne!(rate, Decimal::from(4));
    l.cache_intent = Arc::new(|m| {
        if m.model == SONNET_ID {
            fusor_protocol::CacheIntent::Short
        } else {
            fusor_protocol::CacheIntent::Long
        }
    });
    let mut c = answered(l).await;
    c.send(CHANGE);
    let history = &rendered(&c.app, 80, 10)[3];
    assert!(
        history.ends_with("per million (5m cache write)"),
        "{history}"
    );
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    c.send("next");
    c.idle().await;
    let dollars = Decimal::from(30_021) * rate / Decimal::from(1_000_000);
    check_record(&e, &c, true, Some(dollars));
    c.quit().await;
}

#[tokio::test]
async fn a_repeat_of_the_answer_key_reaches_nothing_after_the_warning_closes() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send(CHANGE);
    c.app.pause();
    press(&mut c, KeyCode::Char('c'));
    assert!(c.app.warning.is_none() && sonnet_waits(&c));
    // A held `c` does not type into the draft.
    c.type_str("cc");
    assert!(c.app.editor.is_empty());
    c.app.pause();
    c.type_str("c");
    assert_eq!(c.app.editor.text(), "c");
    c.on_event(ctrl('u'));
    c.quit().await;

    let fake = Arc::new(FakeProvider::new(vec![warning_turn(), end("two")]));
    let mut c = answered(picker_launch(&e, fake.clone())).await;
    c.send(CHANGE);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none() && sonnet_waits(&c));
    // A draft the repeat would send.
    c.app.editor.set("draft");
    for _ in 0..2 {
        press(&mut c, KeyCode::Enter);
        assert_eq!(c.app.editor.text(), "draft");
        assert!(!c.app.busy);
    }
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.editor.is_empty() && c.app.busy);
    c.idle().await;
    assert_eq!(fake.requests().len(), 2);
    c.quit().await;
}

#[tokio::test]
async fn the_warning_closes_when_its_model_comes_into_use() {
    for pick in [false, true] {
        let e = env();
        let mut c = long_chat(&e).await;
        if pick {
            pick_sonnet(&mut c);
        } else {
            c.send(CHANGE);
        }
        c.app.pause();
        c.on_live(LiveEvent::ModelSwitched {
            from: model(Anthropic, OPUS_ID),
            to: model(Anthropic, SONNET_ID),
            undone: None,
        });
        c.draw().unwrap();
        assert!(c.app.warning.is_none());
        assert_eq!(c.app.picker.is_some(), pick);
        let above = c.committed().join("\n");
        assert!(
            above.contains("model: anthropic:claude-sonnet-5-5 is in use now, so the question"),
            "{above}"
        );
        // An Enter already on its way for the warning chooses nothing and sends nothing.
        let before = c.committed();
        c.app.editor.set("draft");
        press(&mut c, KeyCode::Enter);
        assert_eq!(c.app.editor.text(), "draft");
        assert_eq!(c.committed(), before);
        assert_eq!(c.app.picker.is_some(), pick);
        c.app.pause();
        if pick {
            close_picker(&mut c);
        }
        c.on_event(ctrl('u'));
        c.quit().await;
    }
}

#[tokio::test]
async fn the_esc_hint_names_a_change_that_stays_waiting() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send("/model claude-fable-5-1");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    let fable = Some(model(Anthropic, FABLE_ID));
    assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), fable);
    c.app.pause();
    c.send(CHANGE);
    c.app.pause();
    assert_eq!(
        rendered(&c.app, 96, 10)[9],
        "enter change · c compact first, then change · esc keep Opus 5.5 (Fable 5.1 next request)"
    );
    // At 80 columns the longer answer row wraps, and the warning still fits its ten rows.
    let narrow = rendered(&c.app, 80, 10);
    assert_eq!(
        &narrow[6..],
        [
            WARNING[7],
            "enter change · c compact first, then change · esc keep Opus 5.5 (Fable 5.1 next",
            "request)",
            "",
        ]
    );
    press(&mut c, KeyCode::Esc);
    assert!(c.app.warning.is_none());
    assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), fable);
    c.quit().await;
}

#[tokio::test]
async fn a_typed_change_is_refused_while_the_session_ends() {
    let e = env();
    let mut c = long_chat(&e).await;
    for quitting in [true, false] {
        c.app.quitting = quitting;
        c.app.ending = !quitting;
        c.send(CHANGE);
        assert!(c.app.warning.is_none());
        assert_eq!(
            c.app.notice.as_deref(),
            Some("not available: the session is ending")
        );
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    }
    c.app.ending = false;
    c.quit().await;
}

#[tokio::test]
async fn c_on_the_too_large_form_compacts_even_if_the_conversation_fits_by_then() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        warning_turn(),
        end("summary"),
        end("done"),
    ]));
    let mut l = picker_launch(&e, fake.clone());
    // The limit is 25,000 up to and including the read that `c` makes for the warning.
    // Every later read finds none, as if the lead's own compaction had landed between
    // the answer and the change: the request then carries no threshold the size passes.
    let armed = Arc::new(AtomicBool::new(false));
    let gone = Arc::new(AtomicBool::new(false));
    let (a, g) = (armed.clone(), gone.clone());
    l.compact_at = Arc::new(move |m| {
        if m.model != SONNET_ID || g.load(Ordering::SeqCst) {
            return None;
        }
        g.store(a.load(Ordering::SeqCst), Ordering::SeqCst);
        Some(25_000)
    });
    let mut c = answered(l).await;
    c.send(CHANGE);
    c.app.pause();
    assert_eq!(
        rendered(&c.app, 80, 10)[9],
        "c compact first, then change · esc keep"
    );
    armed.store(true, Ordering::SeqCst);
    compact_then_switch(&e, c, &fake).await;
}

#[tokio::test]
async fn the_answer_row_says_when_its_keys_wait_and_nothing_moves_when_they_do_not() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send("/model claude-fable-5-1");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    c.app.pause();
    c.send(CHANGE);
    let now = std::time::Instant::now();
    assert!(!c.app.settle(now));
    // Every size: the roomy form, the wrapped answer row, the short form and the bare keys.
    for (width, height) in [(96, 10), (80, 10), (60, 13), (60, 10), (40, 4), (12, 3)] {
        let waiting = rendered(&c.app, width, height);
        c.app.pause();
        let alive = rendered(&c.app, width, height);
        c.type_str("x");
        let (hint, answers): (Vec<_>, Vec<_>) =
            waiting.iter().zip(&alive).filter(|(a, b)| a != b).unzip();
        // Only answer rows differ, and there are as many of them.
        assert!(!hint.is_empty() && hint.len() <= 3, "{waiting:?}");
        assert_eq!(waiting.len(), alive.len());
        let (hint, answers) = (hint[0].as_str(), answers[0].as_str());
        if width == 12 {
            assert_eq!((hint, answers), ("wait · esc", "enter · c ·"));
        } else {
            assert!(hint.starts_with("keys active in a moment · esc"), "{hint}");
            assert!(answers.starts_with("enter change · c compact"), "{answers}");
        }
    }
    assert_eq!(
        rendered(&c.app, 96, 10)[9],
        "keys active in a moment · esc keep Opus 5.5 (Fable 5.1 next request)"
    );
    // The loop's tick redraws once, when the wait ends.
    assert!(!c.app.settle(std::time::Instant::now()));
    c.app.pause();
    assert!(c.app.settle(std::time::Instant::now()));
    assert!(!c.app.settle(std::time::Instant::now()));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn enter_records_the_figure_on_screen_when_the_history_grew_since_the_draw() {
    let e = env();
    let (mut c, held) = held_narrow(&e, 80, 24).await;
    c.app.pause();
    c.draw().unwrap();
    assert!(c.live_region().contains("  History    30,041 tokens"));
    // The session moves on, and the key comes before the chat has drawn the new size.
    held.release();
    let size = || c.app.ctl.as_ref().unwrap().switch.size();
    wait_until("the history size to change", || size() != 30_041).await;
    c.on_event(key(KeyCode::Enter));
    assert!(c.app.warning.is_none());
    c.idle().await;
    held.release();
    c.send("next");
    c.idle().await;
    let shown = Decimal::from(30_041) * Decimal::from(4) / Decimal::from(1_000_000);
    check_record(&e, &c, true, Some(shown));
    c.quit().await;
}

fn listed_ids(prices: &PriceTable, lead: &ModelRef, waiting: Option<&ModelRef>) -> Vec<String> {
    groups(prices, lead, waiting)
        .into_iter()
        .flat_map(|g| g.models)
        .map(|m| m.model)
        .collect()
}

#[test]
fn a_superseded_model_is_not_listed_beside_the_current_one() {
    let prices = picker_prices();
    assert!(prices.models.contains_key(FABLE_ID));
    let current = [FABLE_CURRENT, OPUS_ID, SONNET_ID, "claude-haiku-5-5"];
    for lead in [FABLE_CURRENT, OPUS_ID] {
        assert_eq!(listed_ids(&prices, &model(Anthropic, lead), None), current);
    }
    // Its friendly name stays for the typed form, the notes and the status line.
    assert_eq!(name(&model(Anthropic, FABLE_ID)), "Fable 5.1");
}

#[test]
fn the_price_table_extras_do_not_bring_a_superseded_model_back() {
    let mut prices = picker_prices();
    let price = prices.models[FABLE_ID].clone();
    prices
        .models
        .insert(format!("anthropic:{FABLE_ID}"), price.clone());
    prices.models.insert("claude-unknown-9".into(), price);
    let listed = listed_ids(&prices, &model(Anthropic, OPUS_ID), None);
    assert!(!listed.iter().any(|id| id == FABLE_ID), "{listed:?}");
    assert_eq!(listed.last().map(String::as_str), Some("claude-unknown-9"));
}

#[test]
fn a_superseded_model_is_listed_when_it_is_in_use_or_waits() {
    let prices = picker_prices();
    let fable = model(Anthropic, FABLE_ID);
    let with_it = [
        FABLE_CURRENT,
        FABLE_ID,
        OPUS_ID,
        SONNET_ID,
        "claude-haiku-5-5",
    ];
    assert_eq!(listed_ids(&prices, &fable, None), with_it);
    let opus = model(Anthropic, OPUS_ID);
    assert_eq!(listed_ids(&prices, &opus, Some(&fable)), with_it);
}

#[tokio::test]
async fn a_superseded_lead_has_the_check_mark_and_the_cursor() {
    let e = env();
    let mut l = picker_launch(&e, Arc::default());
    l.cfg.model = model(Anthropic, FABLE_ID);
    let mut c = opened(l);
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(super::picker_rows(ctl), 13);
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[4].starts_with("    1. Fable 5.2 "), "{screen:?}");
    assert!(screen[5].starts_with("❯   2. Fable 5.1 ✓"), "{screen:?}");
    assert!(screen[6].starts_with("    3. Opus 5.5 "), "{screen:?}");
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_change_to_a_superseded_model_that_waits_has_its_row() {
    let e = env();
    let mut c = chat_sized(picker_launch(&e, Arc::default()), 100, 30);
    assert_eq!(super::picker_rows(c.app.ctl.as_ref().unwrap()), 12);
    c.send("/model claude-fable-5-1");
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(ctl.waiting(), Some(model(Anthropic, FABLE_ID)));
    assert_eq!(super::picker_rows(ctl), 13);
    c.send("/model");
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[5].starts_with("    2. Fable 5.1 →"), "{screen:?}");
    assert!(screen[6].starts_with("❯   3. Opus 5.5 ✓"), "{screen:?}");
    // Its number chooses it, as any listed row's does.
    press(&mut c, KeyCode::Char('2'));
    let picker = c.app.picker.as_ref().unwrap();
    assert!(matches!(&picker.cursor, Cursor::Model(m) if m.model == FABLE_ID));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_filter_does_not_find_a_superseded_model_that_is_not_listed() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.type_str("/5.1");
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[0], format!("Select lead{:>85}", "0 matches"));
    assert_eq!(screen[3], "No match");
    press(&mut c, KeyCode::Esc);
    c.type_str("/fable");
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[0], format!("Select lead{:>85}", "1 match"));
    assert!(!has(&screen, "Fable 5.1"));
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_typed_change_to_a_superseded_model_warns_with_its_friendly_name() {
    let e = env();
    let mut c = long_chat(&e).await;
    c.send("/model claude-fable-5-1");
    c.app.pause();
    assert!(c.app.warning.is_some());
    let screen = rendered(&c.app, 96, 10);
    assert_eq!(screen[0], "Change the lead to Fable 5.1?");
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        c.app.ctl.as_ref().unwrap().waiting(),
        Some(model(Anthropic, FABLE_ID))
    );
    c.quit().await;
}

fn cursor_model(c: &Chat<TestBackend>) -> Option<String> {
    match &c.app.picker.as_ref().unwrap().cursor {
        Cursor::Model(m) => Some(m.model.clone()),
        Cursor::Provider(_) => None,
    }
}

/// The lead is Fable 5.1, a change to Opus waits, and the picker is open on Fable 5.1.
fn on_a_superseded_lead_with_opus_waiting(e: &Env) -> Chat<TestBackend> {
    let mut l = picker_launch(e, Arc::default());
    l.cfg.model = model(Anthropic, FABLE_ID);
    let mut c = chat_sized(l, 100, 30);
    c.send("/model claude-opus-5-5");
    assert_eq!(
        c.app.ctl.as_ref().unwrap().waiting(),
        Some(model(Anthropic, OPUS_ID))
    );
    c.send("/model");
    c
}

fn switch_to_opus(c: &mut Chat<TestBackend>) {
    c.on_live(LiveEvent::ModelSwitched {
        from: model(Anthropic, FABLE_ID),
        to: model(Anthropic, OPUS_ID),
        undone: None,
    });
    c.draw().unwrap();
}

/// Enter on the model in use changes nothing.
fn enter_changes_nothing(c: &mut Chat<TestBackend>) {
    c.app.pause();
    press(c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(ctl.model, model(Anthropic, OPUS_ID));
    assert_eq!(ctl.waiting(), None);
}

#[tokio::test]
async fn a_cursor_whose_superseded_row_goes_lands_on_the_model_in_use() {
    let e = env();
    let mut c = on_a_superseded_lead_with_opus_waiting(&e);
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[5].starts_with("❯   2. Fable 5.1 ✓"), "{screen:?}");
    assert!(screen[6].starts_with("    3. Opus 5.5 →"), "{screen:?}");
    switch_to_opus(&mut c);
    let screen = rendered(&c.app, 100, 12);
    assert!(!has(&screen, "Fable 5.1"), "{screen:?}");
    assert!(screen[4].starts_with("    1. Fable 5.2 "), "{screen:?}");
    assert!(screen[5].starts_with("❯   2. Opus 5.5 ✓"), "{screen:?}");
    press(&mut c, KeyCode::Down);
    assert_eq!(cursor_model(&c).as_deref(), Some(SONNET_ID));
    press(&mut c, KeyCode::Up);
    assert_eq!(cursor_model(&c).as_deref(), Some(OPUS_ID));
    enter_changes_nothing(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn under_an_open_filter_the_cursor_lands_on_the_model_in_use() {
    let e = env();
    let mut c = on_a_superseded_lead_with_opus_waiting(&e);
    c.type_str("/5.");
    let screen = rendered(&c.app, 100, 13);
    assert!(screen[5].starts_with("❯   2. Fable 5.1 ✓"), "{screen:?}");
    switch_to_opus(&mut c);
    let screen = rendered(&c.app, 100, 12);
    assert_eq!(screen[0], format!("Select lead{:>85}", "4 matches"));
    assert!(screen[5].starts_with("❯   2. Opus 5.5 ✓"), "{screen:?}");
    // Enter closes the filter, and the next one chooses the row.
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_some());
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[5].starts_with("❯   2. Opus 5.5 ✓"), "{screen:?}");
    enter_changes_nothing(&mut c);

    // With the model in use filtered out too, the first match takes the cursor.
    c.send("/model claude-fable-5-1");
    c.send("/model");
    press(&mut c, KeyCode::Char('2'));
    assert_eq!(cursor_model(&c).as_deref(), Some(FABLE_ID));
    c.type_str("/fable");
    let ctl = c.app.ctl.as_ref().unwrap();
    let sonnet = model(Anthropic, SONNET_ID);
    let request = SwitchRequest::new(sonnet.clone(), (ctl.cache_intent)(&sonnet), None);
    ctl.switch.request(request).unwrap();
    c.draw().unwrap();
    let screen = rendered(&c.app, 100, 12);
    assert!(screen[4].starts_with("❯   1. Fable 5.2"), "{screen:?}");
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_cursor_on_a_waiting_superseded_row_that_is_replaced_lands_on_the_model_in_use() {
    let e = env();
    let mut c = chat_sized(picker_launch(&e, Arc::default()), 100, 30);
    c.send("/model claude-fable-5-1");
    c.send("/model");
    press(&mut c, KeyCode::Char('2'));
    assert!(rendered(&c.app, 100, 13)[5].starts_with("❯   2. Fable 5.1 →"));
    // Another change replaces the waiting one under the open picker.
    let ctl = c.app.ctl.as_ref().unwrap();
    let sonnet = model(Anthropic, SONNET_ID);
    let request = SwitchRequest::new(sonnet.clone(), (ctl.cache_intent)(&sonnet), None);
    ctl.switch.request(request).unwrap();
    c.draw().unwrap();
    let screen = rendered(&c.app, 100, 12);
    assert!(!has(&screen, "Fable 5.1"), "{screen:?}");
    assert!(screen[5].starts_with("❯   2. Opus 5.5 ✓"), "{screen:?}");
    assert!(screen[6].starts_with("    3. Sonnet 5.5 →"), "{screen:?}");
    // Enter there is on the model in use: it cancels the waiting change, as it does on
    // the row the picker opens on.
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(ctl.model, model(Anthropic, OPUS_ID));
    assert_eq!(ctl.waiting(), None);
    c.quit().await;
}

#[tokio::test]
async fn one_draw_lists_the_rows_and_marks_them_from_one_read_of_the_waiting_change() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), None);
    // The row a waiting Fable 5.1 brings back carries its arrow in the same draw, though
    // the session has no change waiting by the time the marks are written.
    let fable = model(Anthropic, FABLE_ID);
    let (groups, height) = {
        let ctl = c.app.ctl.as_ref().unwrap();
        c.app
            .picker
            .as_ref()
            .unwrap()
            .visible_groups(ctl, Some(&fable))
    };
    assert_eq!(height, 13);
    assert_eq!(groups[0].models.len(), 5);
    let lines = uncut_with(&c, Some(fable), 100, height);
    assert!(lines[5].starts_with("    2. Fable 5.1 →"), "{lines:?}");
    assert!(lines[6].starts_with("❯   3. Opus 5.5 ✓"), "{lines:?}");
    close_picker(&mut c);
    c.quit().await;
}

const SENT_TO_LUNA: &str = "  Sent to    OpenAI as well, from the next turn";

/// The rows a person can see: the terminal's buffer, with nothing of its scrollback.
fn visible(c: &Chat<TestBackend>) -> Vec<String> {
    rows(c.term.backend().buffer())
}

/// Wrapped rows joined, to look for a row that a narrow terminal breaks anywhere.
fn joined(rows: &[String]) -> String {
    rows.concat().replace(' ', "")
}

/// Where the short form of the warning is drawn and where nothing of it can be confirmed.
const SHORT_SIZES: [(u16, u16); 7] = [
    (80, 8),
    (80, 7),
    (80, 6),
    (80, 5),
    (80, 3),
    (60, 10),
    (40, 10),
];
const TOO_SMALL: &str = "window too small to confirm · esc keep Opus 5.5";

#[test]
fn the_sent_to_row_of_a_new_destination_is_the_last_row_the_short_form_drops() {
    let lead = model(Anthropic, OPUS_ID);
    let luna = model(OpenAi, LUNA);
    let mut facts = mock_warning(&lead, &luna);
    let title = "Change the lead to GPT-6 Luna?";
    let history = WARNING[3];
    let estimate = "  Estimate   about $1.65 at this size; more if this turn adds to it";
    let pointer = "  (shown in full above)";
    let answers = WARNING[9];
    assert_eq!(
        warning_rows(&facts, 80, 7),
        [title, history, estimate, SENT_TO_LUNA, pointer, answers]
    );
    assert_eq!(
        warning_rows(&facts, 80, 6),
        [title, history, estimate, SENT_TO_LUNA, pointer, answers]
    );
    assert_eq!(
        warning_rows(&facts, 80, 5),
        [title, estimate, SENT_TO_LUNA, pointer, answers]
    );
    // The pointer goes first, then the figures, and the title before `Sent to` does.
    assert_eq!(
        warning_rows(&facts, 80, 4),
        [title, estimate, SENT_TO_LUNA, answers]
    );
    assert_eq!(warning_rows(&facts, 80, 3), [title, SENT_TO_LUNA, answers]);
    for (width, height) in SHORT_SIZES {
        let layout = facts.layout(width, height);
        let rows = warning_rows(&facts, width, height);
        assert!(layout.answerable, "{width}x{height}");
        assert!(
            joined(&rows).contains(&SENT_TO_LUNA.replace(' ', "")),
            "{width}x{height}: {rows:#?}"
        );
        assert!(!has(&rows, "too small"), "{width}x{height}");
    }

    // Title, `Sent to` and the answers do not fit: nothing is offered but Esc.
    assert_eq!(warning_rows(&facts, 80, 2), [SENT_TO_LUNA, TOO_SMALL]);
    assert_eq!(warning_rows(&facts, 80, 1), [TOO_SMALL]);
    assert_eq!(
        warning_rows(&facts, 40, 3),
        [
            "  Sent to    OpenAI as well, from the ne",
            "xt turn",
            "window too small to confirm · esc"
        ]
    );
    assert_eq!(warning_rows(&facts, 20, 1), ["too small · esc"]);
    facts.waiting = Some(model(Anthropic, SONNET_ID));
    assert_eq!(
        warning_rows(&facts, 80, 2)[1],
        "window too small to confirm · esc keep Opus 5.5 (Sonnet 5.5 next request)"
    );
    facts.waiting = None;
    for (width, height) in [(80, 2), (80, 1), (40, 3), (20, 1), (15, 3)] {
        // The hint that the keys wait would promise keys that never come alive.
        for waits in [false, true] {
            facts.waits = waits;
            let layout = facts.layout(width, height);
            let rows = warning_rows(&facts, width, height);
            assert!(!layout.answerable && !layout.live, "{width}x{height}");
            assert!(has(&rows, "too small"), "{width}x{height}: {rows:?}");
            assert!(!has(&rows, "enter") && !has(&rows, "keys active"));
        }
    }
    facts.waits = false;
    facts.limit = Some(250_000);
    assert_eq!(
        warning_rows(&facts, 80, 2),
        [SENT_TO_LUNA, "window too small to confirm · esc keep"]
    );
}

#[test]
fn a_warning_inside_the_destination_can_be_answered_at_every_size() {
    let lead = model(Anthropic, OPUS_ID);
    let sonnet = model(Anthropic, SONNET_ID);
    let facts = mock_warning(&lead, &sonnet);
    for width in [4, 12, 20, 40, 60, 80, 96] {
        for height in 1..=12 {
            let layout = facts.layout(width, height);
            let rows: Vec<_> = layout.lines.iter().map(ToString::to_string).collect();
            assert!(layout.answerable, "{width}x{height}");
            assert!(!has(&rows, "too small"), "{width}x{height}");
        }
    }
    // As before this row was kept for another destination: it goes with the rest.
    assert_eq!(
        warning_rows(&facts, 80, 6),
        [
            WARNING[0],
            WARNING[3],
            WARNING[4],
            "  (shown in full above)",
            WARNING[9]
        ]
    );
    assert_eq!(warning_rows(&facts, 80, 2), [WARNING[0], WARNING[9]]);
}

#[tokio::test]
async fn a_new_destination_is_on_screen_when_it_is_confirmed_at_every_size() {
    let luna = model(OpenAi, LUNA);
    for (width, height) in SHORT_SIZES {
        let e = env();
        let mut c = chat_sized(wide_launch(&e, &ALL), width, height);
        c.send(TO_LUNA);
        let screen = visible(&c);
        assert!(
            joined(&screen).contains(&SENT_TO_LUNA.replace(' ', "")),
            "{width}x{height}: {screen:#?}"
        );
        assert!(c.app.warning.as_ref().unwrap().drawn);
        confirm(&mut c);
        assert_eq!(c.app.ctl.as_ref().unwrap().waiting(), Some(luna.clone()));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_window_too_small_to_show_a_new_destination_cannot_confirm_it() {
    for (width, height) in [(80, 2), (80, 1), (40, 3), (12, 3)] {
        let e = env();
        let mut c = chat_sized(wide_launch(&e, &ALL), width, height);
        c.send(TO_LUNA);
        // Any number of draws, and any wait: the row that names the place is not there.
        for code in [KeyCode::Enter, KeyCode::Char('c'), KeyCode::Char('C')] {
            c.app.pause();
            c.draw().unwrap();
            assert!(!c.app.warning.as_ref().unwrap().drawn);
            let screen = visible(&c);
            // An area of one row draws nothing at all.
            if height > 1 {
                assert!(has(&screen, "too small"), "{width}x{height}: {screen:?}");
            }
            assert!(!has(&screen, "enter") && !has(&screen, "keys active"));
            c.app.pause();
            press(&mut c, code);
            unanswered(&c);
        }
        if (width, height) == (80, 2) {
            assert_eq!(visible(&c), [SENT_TO_LUNA, TOO_SMALL]);
        }
        // A window made large enough shows it, and then the answer is taken.
        c.term.backend_mut().resize(80, 7);
        c.on_event(Event::Resize(80, 7));
        c.draw().unwrap();
        assert!(has(&visible(&c), SENT_TO_LUNA));
        c.on_event(key(KeyCode::Enter));
        unanswered(&c);
        confirm(&mut c);
        c.quit().await;
    }

    // Esc and Ctrl+C still decline.
    let e = env();
    let mut c = chat_sized(wide_launch(&e, &ALL), 80, 2);
    for decline in [key(KeyCode::Esc), ctrl('c')] {
        c.send(TO_LUNA);
        unanswered(&c);
        c.on_event(decline);
        assert!(c.app.warning.is_none());
        assert!(c.app.ctl.as_ref().unwrap().switch.waiting().is_none());
        c.app.pause();
    }
    c.quit().await;
}

fn count_in(rows: &[String], text: &str) -> usize {
    rows.iter().filter(|row| row.trim() == text).count()
}

#[tokio::test]
async fn on_a_one_row_terminal_the_warning_is_written_above_once() {
    let e = env();
    let mut c = chat_sized(wide_launch(&e, &ALL), 80, 1);
    c.send(TO_LUNA);
    for _ in 0..5 {
        c.draw().unwrap();
    }
    let all = everything(c.term.backend());
    assert_eq!(
        count_in(&all, "Change the lead to GPT-6 Luna?"),
        1,
        "{all:#?}"
    );
    assert_eq!(count_in(&all, SENT_TO_LUNA.trim()), 1, "{all:#?}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;

    // Inside the destination too, an area of one row takes no answer.
    let mut c = chat_sized(
        picker_launch(&e, Arc::new(FakeProvider::new(vec![warning_turn()]))),
        80,
        1,
    );
    c.send("first");
    c.idle().await;
    c.send(CHANGE);
    for _ in 0..3 {
        c.app.pause();
        press(&mut c, KeyCode::Enter);
        unanswered(&c);
    }
    assert_eq!(count_in(&everything(c.term.backend()), WARNING[0]), 1);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_resize_makes_the_warning_wait_for_its_next_draw() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    c.send(TO_LUNA);
    assert!(c.app.warning.as_ref().unwrap().drawn);
    c.app.pause();
    // The rows a person read are not the rows on screen now.
    c.on_event(Event::Resize(80, 30));
    c.on_event(key(KeyCode::Enter));
    unanswered(&c);
    c.app.pause();
    c.on_event(key(KeyCode::Char('c')));
    unanswered(&c);
    c.draw().unwrap();
    confirm(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn an_approval_prompt_over_the_warning_makes_it_wait_for_its_next_draw() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    c.send(TO_LUNA);
    c.app.pause();
    let mut rx = ask(&mut c.app);
    c.draw().unwrap();
    assert!(!c.app.warning.as_ref().unwrap().drawn);
    assert!(!has(&visible(&c), "Sent to"));
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
    // However long ago the prompt was answered, the warning has not been drawn since.
    c.app.pause();
    c.on_event(key(KeyCode::Enter));
    unanswered(&c);
    c.draw().unwrap();
    assert!(has(&visible(&c), SENT_TO_LUNA));
    confirm(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_draw_that_fails_writes_the_warning_above_again() {
    let e = env();
    let answers = Arc::new(AtomicU64::new(u64::MAX));
    let backend = Flaky {
        inner: TestBackend::new(60, 30),
        silent: Arc::new(AtomicBool::new(false)),
        answers: answers.clone(),
    };
    let launch = wide_launch(&e, &ALL);
    let Ok(mut c) = Chat::start(launch, backend, false, tokio::sync::watch::channel(None).1) else {
        panic!("start failed");
    };
    for ch in TO_LUNA.chars() {
        c.on_event(key(KeyCode::Char(ch)));
    }
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    // At 60 columns the rows wrap past the area, so the question is written above it.
    // The short form in the area has no `Kept` row.
    let title = "Kept       for this session only";
    assert_eq!(count_in(&everything(&c.term.backend().inner), title), 1);
    assert!(c.app.warning.as_ref().unwrap().drawn);

    // The terminal gets shorter and does not say where its cursor is.
    shorten(&mut c.term.backend_mut().inner, 9);
    answers.store(0, Ordering::Relaxed);
    assert!(c.draw().is_err());
    assert!(!c.app.warning.as_ref().unwrap().drawn);
    c.app.pause();
    c.on_event(key(KeyCode::Enter));
    assert!(c.app.warning.is_some());
    assert_eq!(c.app.ctl.as_ref().unwrap().switch.waiting(), None);
    // What the failed draw wrote above may not have arrived: it is written again.
    answers.store(u64::MAX, Ordering::Relaxed);
    c.draw().unwrap();
    assert_eq!(count_in(&everything(&c.term.backend().inner), title), 2);
    assert!(c.app.warning.as_ref().unwrap().drawn);
    c.on_event(key(KeyCode::Esc));
    c.cancel.cancel();
}

#[tokio::test]
async fn a_lead_that_moves_under_an_open_warning_has_it_written_again_with_the_new_sent_to() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![warning_turn()]));
    let mut c = chat_sized(picker_launch(&e, fake), 80, 6);
    c.send("first");
    c.idle().await;
    c.send(CHANGE);
    c.app.pause();
    c.draw().unwrap();
    assert_eq!(count_in(&c.committed(), WARNING[0]), 1);
    assert_eq!(count_in(&c.committed(), WARNING[6].trim()), 1);
    assert!(!has(&visible(&c), "Sent to"));

    // The lead is now at OpenAI: the same answer would send the conversation to
    // Anthropic as a new destination.
    c.on_live(LiveEvent::ModelSwitched {
        from: model(Anthropic, OPUS_ID),
        to: model(OpenAi, LUNA),
        undone: None,
    });
    let again = "  Sent to    Anthropic as well, from the next turn";
    // The key was on its way to the question as it read before.
    c.on_event(key(KeyCode::Enter));
    unanswered(&c);
    c.draw().unwrap();
    let above = c.committed();
    assert_eq!(count_in(&above, WARNING[0]), 2, "{above:#?}");
    assert_eq!(count_in(&above, again.trim()), 1, "{above:#?}");
    assert!(has(&visible(&c), again));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn the_chat_says_where_the_conversation_is_sent_when_the_openrouter_vendor_changes() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    let opus = model(OpenRouter, "anthropic/claude-opus-5.5");
    let luna = model(OpenRouter, "openai/gpt-6-luna");
    let haiku = model(OpenRouter, HAIKU_ROUTED);
    let switched = |from: &ModelRef, to: &ModelRef, undone| LiveEvent::ModelSwitched {
        from: from.clone(),
        to: to.clone(),
        undone,
    };
    c.on_live(switched(&opus, &luna, None));
    c.on_live(switched(&luna, &opus, Some(ErrorClass::Invalid)));
    // The same vendor: the conversation goes where it went.
    c.on_live(switched(&opus, &haiku, None));
    let notes: Vec<_> = c.app.transcript.take_pending();
    let notes: Vec<_> = notes.iter().map(|r| r.text.trim()).collect();
    let notes: Vec<_> = notes.into_iter().filter(|s| !s.is_empty()).collect();
    assert_eq!(
        notes,
        [
            "model: now openrouter:openai/gpt-6-luna. This conversation is now sent to OpenAI \
             through OpenRouter.",
            "model: back to openrouter:anthropic/claude-opus-5.5. openrouter:openai/gpt-6-luna \
             refused the request as invalid. This conversation is sent to Anthropic through \
             OpenRouter again.",
            "model: now openrouter:anthropic/claude-haiku-5.5",
        ]
    );
    c.quit().await;
}

#[tokio::test]
async fn a_row_at_another_openrouter_vendor_says_from_the_next_turn() {
    let e = env();
    let mut c = opened(routed_launch(&e));
    assert_eq!(
        detail_for(&c.app, &model(OpenRouter, "openai/gpt-6-luna")),
        "openai/gpt-6-luna · sent to OpenAI through OpenRouter, from the next turn · 1,050k window"
    );
    assert_eq!(
        detail_for(&c.app, &model(OpenRouter, HAIKU_ROUTED)),
        "anthropic/claude-haiku-5.5 · sent to Anthropic through OpenRouter, as now · 1,000k window"
    );
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_answer_row_says_its_keys_wait_until_the_warning_is_drawn() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    c.send(TO_LUNA);
    c.app.pause();
    assert!(rendered(&c.app, 80, 10)[9].starts_with("enter change · "));
    // No key came for a long while, but these rows have not reached the screen.
    c.on_event(Event::Resize(80, 30));
    c.app.pause();
    assert_eq!(
        rendered(&c.app, 80, 10)[9],
        "keys active in a moment · esc keep Opus 5.5"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_notice_from_the_session_stays_under_the_picker_and_out_of_it() {
    let e = env();
    let mut c = opened(picker_launch(&e, Arc::default()));
    c.on_live(LiveEvent::Refused {
        texts: vec!["a secret".into()],
        reason: "it holds a known secret".into(),
        waiting: false,
    });
    let notice = Some("not sent: it holds a known secret");
    assert_eq!(rendered(&c.app, 100, 12), ROOMY);
    for code in [KeyCode::Down, KeyCode::Up, KeyCode::Left, KeyCode::Right] {
        press(&mut c, code);
        assert_eq!(c.app.notice.as_deref(), notice);
        assert_eq!(rendered(&c.app, 100, 12)[1], ROOMY[1]);
    }
    // The filter line is the filter's.
    c.type_str("/son");
    assert_eq!(rendered(&c.app, 100, 12)[1], "/son");
    assert_eq!(c.app.notice.as_deref(), notice);
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    assert_eq!(c.app.notice.as_deref(), notice);
    assert!(
        c.live_region()
            .contains("not sent: it holds a known secret")
    );
    c.quit().await;
}

#[tokio::test]
async fn a_refusal_of_a_pick_is_the_pickers_and_goes_at_the_next_key() {
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    l.providers.build = Arc::new(|_| Err("client unavailable".into()));
    let mut c = opened(l);
    c.app.notice = Some("not sent: earlier".into());
    c.type_str("/luna");
    press(&mut c, KeyCode::Enter);
    let before = rendered(&c.app, 100, 14);
    assert_eq!(before[1], "Filter: luna");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_some() && c.app.warning.is_none());
    let refused = rendered(&c.app, 100, 14);
    let at = refused
        .iter()
        .position(|row| row == "not switched: client unavailable")
        .expect("the refusal on the detail line");
    assert!(before[at].starts_with("gpt-6-luna · "), "{before:#?}");
    // Nothing else moved: the kept filter is still on its line.
    for (i, row) in refused.iter().enumerate() {
        if i != at {
            assert_eq!(row, &before[i]);
        }
    }
    assert_eq!(c.app.notice, None);
    press(&mut c, KeyCode::Up);
    press(&mut c, KeyCode::Down);
    assert_eq!(rendered(&c.app, 100, 14), before);
    press(&mut c, KeyCode::Esc);
    close_picker(&mut c);
    assert_eq!(c.app.notice, None);
    c.quit().await;
}

#[tokio::test]
async fn at_80_columns_an_openrouter_row_keeps_where_and_when() {
    let e = env();
    let mut c = opened(wide_launch(&e, &ALL));
    c.type_str("9");
    press(&mut c, KeyCode::Down);
    press(&mut c, KeyCode::Down);
    let screen = rendered(&c.app, 80, 14);
    assert_eq!(
        screen[12],
        "openai/gpt-6-luna · sent to OpenAI through OpenRouter, from the next turn · 1,0…"
    );
    assert_eq!(screen[12].width(), 80);
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn the_picker_is_never_taller_than_14_rows_and_scrolls_to_the_model_in_use() {
    assert_eq!(PICKER_CAP, 14);
    let e = env();
    let mut l = wide_launch(&e, &ALL);
    let price = l.deps.prices.models[OPUS_ID].clone();
    for i in 0..40 {
        l.deps
            .prices
            .models
            .insert(format!("openai:gpt-extra-{i:02}"), price.clone());
    }
    l.cfg.model = model(OpenRouter, "openai/gpt-6-luna");
    l.deps.provider = (l.providers.build)(OpenRouter).unwrap();
    let mut c = opened(l);
    assert_eq!(super::picker_rows(c.app.ctl.as_ref().unwrap()), 14);
    area(&mut c, 14);
    // 3 providers and 4 + 44 + 3 models. The cursor opens on the model in use, the last.
    let screen: Vec<_> = c.live_region().lines().map(str::to_owned).collect();
    assert_eq!(screen[14..].concat(), "");
    assert_eq!(screen[0], format!("Select lead{:>85}", "45-54 of 54"));
    assert!(screen[11].starts_with("❯      GPT-6 Luna ✓"), "{screen:#?}");
    assert!(screen[12].starts_with("openai/gpt-6-luna · sent to OpenAI through"));
    assert_eq!(screen[13], FOOTER);
    close_picker(&mut c);
    area(&mut c, 10);
    c.quit().await;

    // With every bundled provider keyed the list has four more rows than the area shows.
    let mut c = opened(wide_launch(&e, &ALL));
    area(&mut c, 14);
    let screen = c.live_region();
    assert!(screen.starts_with(&format!("Select lead{:>85}", "1-10 of 14")));
    assert!(screen.contains("❯   2. Opus 5.5 ✓"));
    close_picker(&mut c);
    c.quit().await;
}

#[tokio::test]
async fn a_change_dropped_because_nobody_was_asked_says_to_choose_again() {
    let e = env();
    let mut c = chat(wide_launch(&e, &ALL));
    c.on_live(LiveEvent::ModelSwitchDropped {
        to: model(OpenAi, LUNA),
        kept: model(Anthropic, OPUS_ID),
        size: 0,
        limit: 0,
        why: fusor_agent::SwitchDrop::Unconfirmed,
    });
    let notes = c.app.transcript.take_pending();
    assert!(
        notes.iter().any(|r| r.text.trim()
            == "model: not changed to openai:gpt-6-luna. The model in use changed after you \
                chose it, so it would now send this conversation somewhere you were not asked \
                about. Choose GPT-6 Luna again to be asked."),
        "{:?}",
        notes.iter().map(|r| &r.text).collect::<Vec<_>>()
    );
    assert!(!c.app.status_line().contains("next"));
    c.quit().await;
}
