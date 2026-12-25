//! The rows above the area while the menu takes their room.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{Answer, Answered, ApprovalRequest, Asker, FakeProvider};
use ratatui::backend::{Backend, TestBackend};
use serde_json::json;
use tokio::sync::oneshot;

use crate::extensions::tests::{put, with_skills};
use crate::models::tests::{Flaky, everything};
use crate::tests::{Env, chat_sized, env, launch, rows, run_to_end};
use crate::{Chat, TuiLaunch};

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// A chat at the bottom of a full screen, and its rows before any menu.
fn full_screen(e: &Env, width: u16, height: u16) -> (Chat<TestBackend>, String) {
    let launch = launch(e, Arc::<FakeProvider>::default(), None);
    let mut c = chat_sized(launch, width, height);
    fill(&mut c);
    let before = c.screen();
    (c, before)
}

fn fill<B: Backend + Clone>(c: &mut Chat<B>) {
    for i in 1..=30 {
        c.app.transcript.note(&format!("note-{i}."));
    }
    c.draw().unwrap();
}

fn copies(c: &mut Chat<TestBackend>, last: usize) {
    in_order(&c.screen(), last);
}

/// One copy of every row, in order, in the scrollback and on the screen.
#[track_caller]
fn in_order(screen: &str, last: usize) {
    let at: Vec<_> = (1..=last)
        .map(|i| {
            let note = format!("note-{i}.");
            assert_eq!(screen.matches(&note).count(), 1, "{note}\n{screen}");
            screen.find(&note).unwrap()
        })
        .collect();
    assert!(at.is_sorted(), "{screen}");
}

// A terminal cannot pull rows back out of its history, so a tall menu that pushed them there
// would leave as many blank rows under the input.
#[tokio::test]
async fn a_closed_menu_gives_a_full_screen_its_rows_back() {
    for (width, height) in [
        (120, 24),
        (60, 24),
        (100, 18),
        (100, 40),
        (30, 20),
        (100, 12),
    ] {
        let e = env();
        let (mut c, before) = full_screen(&e, width, height);
        for close in [KeyCode::Backspace, KeyCode::Esc] {
            c.type_str("/");
            c.draw().unwrap();
            assert_ne!(c.screen(), before);
            c.on_event(key(close));
            c.draw().unwrap();
            if close == KeyCode::Esc {
                c.on_event(key(KeyCode::Backspace));
                c.draw().unwrap();
            }
            assert_eq!(c.screen(), before, "{width}x{height} {close:?}");
        }
        // The name is finished slowly: a frame between any two letters.
        for letter in "/model".chars() {
            c.type_str(&letter.to_string());
            c.draw().unwrap();
        }
        c.on_event(key(KeyCode::Enter));
        c.draw().unwrap();
        c.on_event(key(KeyCode::Esc));
        c.draw().unwrap();
        let slow = c.screen();
        c.quit().await;
        let e = env();
        let (mut c, _) = full_screen(&e, width, height);
        c.send("/model");
        c.on_event(key(KeyCode::Esc));
        c.draw().unwrap();
        assert_eq!(slow, c.screen(), "{width}x{height}");
        c.quit().await;
    }
}

#[tokio::test]
async fn an_open_menu_shows_the_last_rows_above_it() {
    let e = env();
    let (mut c, _) = full_screen(&e, 100, 24);
    c.type_str("/");
    c.draw().unwrap();
    let top = usize::from(c.term.get_frame().area().y);
    let above = rows(c.term.backend().buffer())[..top].join("\n");
    assert!(top > 1 && above.contains("note-30."), "{above}");
    c.on_event(key(KeyCode::Backspace));
    c.quit().await;
}

#[tokio::test]
async fn rows_that_arrive_under_an_open_menu_are_kept_in_order() {
    for resize in [None, Some((100, 14)), Some((100, 30)), Some((80, 24))] {
        let e = env();
        let (mut c, _) = full_screen(&e, 100, 24);
        c.type_str("/");
        c.draw().unwrap();
        for i in 31..=33 {
            c.app.transcript.note(&format!("note-{i}."));
            c.draw().unwrap();
        }
        let top = usize::from(c.term.get_frame().area().y);
        let above = rows(c.term.backend().buffer())[..top].join("\n");
        assert!(above.contains("note-33."), "{above}");
        if let Some((width, height)) = resize {
            c.term.backend_mut().resize(width, height);
            c.draw().unwrap();
        }
        c.on_event(key(KeyCode::Backspace));
        c.draw().unwrap();
        if resize.is_some_and(|(width, _)| width != 100) {
            // The rows are written again at the new width.
            tokio::time::sleep(Duration::from_millis(150)).await;
            c.draw().unwrap();
        }
        if resize.is_none_or(|(width, _)| width == 100) {
            copies(&mut c, 33);
        }
        if resize.is_none() {
            let area = c.term.get_frame().area();
            assert_eq!(area.bottom(), 24, "{}", c.screen());
        } else {
            // A change of width writes the last rows again.
            let screen = c.screen();
            for i in 1..=33 {
                assert!(screen.contains(&format!("note-{i}.")), "{screen}");
            }
        }
        c.quit().await;
    }
}

// A chat can leave with the menu open, when a signal ends it.
#[tokio::test]
async fn a_chat_that_leaves_under_an_open_menu_keeps_its_rows() {
    let e = env();
    let (mut c, _) = full_screen(&e, 100, 24);
    c.type_str("/");
    c.draw().unwrap();
    c.app.transcript.note("note-31.");
    c.leave_area();
    copies(&mut c, 31);
    let e = env();
    let (mut c, _) = full_screen(&e, 100, 24);
    c.type_str("/");
    c.draw().unwrap();
    let covered: Vec<_> = c.covered.as_ref().unwrap().lines.clone();
    let covered: Vec<_> = covered.iter().map(ToString::to_string).collect();
    c.app.transcript.note("note-31.");
    let left = rows(&c.shutdown_rows(100));
    assert_eq!(left[..covered.len()], covered);
    assert!(left.last().unwrap().contains("note-31."), "{left:?}");
}

/// A question about a command of this many lines.
fn question(
    lines: usize,
) -> (
    ApprovalRequest,
    oneshot::Sender<Answered>,
    oneshot::Receiver<Answered>,
) {
    let command: Vec<_> = (1..=lines).map(|i| format!("step-{i}")).collect();
    let request = ApprovalRequest {
        details: Default::default(),
        tool: "Bash".into(),
        input: json!({"command": command.join("\n")}),
        cwd: "/repo".into(),
        reason: "ask".into(),
        asker: Asker::Lead,
        class: fusor_protocol::AskClass::Person,
    };
    let (tx, rx) = oneshot::channel();
    (request, tx, rx)
}

/// A chat with one command of the person's own that starts with `e`, as two of Fusor's do.
fn with_a_command(e: &Env) -> TuiLaunch {
    put(&e.base, "home/.claude/commands/every.md", "Check it all.");
    with_skills(e, Arc::<FakeProvider>::default())
}

// The rows a menu covers go back before a taller area scrolls the screen, or the painted
// copies above the menu go into the history as well.
#[tokio::test]
async fn a_tall_question_under_an_open_menu_keeps_one_copy_of_every_row() {
    for (height, lines) in [(40, 20), (40, 60), (24, 12), (24, 60), (24, 1)] {
        for late in [0, 3] {
            let case = format!("{height} rows, {lines} lines, {late} late");
            let e = env();
            let (mut c, _) = full_screen(&e, 120, height);
            c.type_str("/");
            c.draw().unwrap();
            assert!(c.covered.is_some(), "{case}");
            for i in 31..31 + late {
                c.app.transcript.note(&format!("note-{i}."));
                c.draw().unwrap();
            }
            let menu = c.height;
            let (request, tx, mut answer) = question(lines);
            c.on_request(request, tx);
            c.draw().unwrap();
            // At 24 rows the menu has nearly the whole screen. Sixty lines do not fit in
            // either window, so the command is written above a short card.
            let taller = lines == 20;
            assert_eq!(c.height > menu, taller, "{case}: {}", c.height);
            copies(&mut c, 30 + late);
            c.app.pause();
            c.on_event(key(KeyCode::Char('y')));
            assert_eq!(answer.try_recv().unwrap().answer, Answer::Yes, "{case}");
            // The draft is still there, and its menu opens again before a key can close it.
            c.draw().unwrap();
            c.on_event(key(KeyCode::Esc));
            c.draw().unwrap();
            copies(&mut c, 30 + late);
            c.on_event(key(KeyCode::Backspace));
            c.quit().await;
        }
    }
}

#[tokio::test]
async fn a_screen_chosen_from_a_narrowed_menu_keeps_one_copy_of_every_row() {
    for (name, title) in [
        ("/extensions", "Skills and commands"),
        ("/effort", "Choose models"),
    ] {
        for (height, late) in [(24, 0), (24, 3), (18, 0), (40, 0)] {
            let case = format!("{name}, {height} rows, {late} late");
            let e = env();
            let mut c = chat_sized(with_a_command(&e), 120, height);
            fill(&mut c);
            c.type_str("/e");
            c.draw().unwrap();
            assert!(c.covered.is_some(), "{case}");
            for i in 31..31 + late {
                c.app.transcript.note(&format!("note-{i}."));
                c.draw().unwrap();
            }
            let menu = c.height;
            for _ in 0..3 {
                if c.live_region().contains(&format!("❯ {name}")) {
                    break;
                }
                c.on_event(key(KeyCode::Down));
                c.draw().unwrap();
            }
            c.on_event(key(KeyCode::Enter));
            c.draw().unwrap();
            assert!(c.live_region().contains(title), "{case}\n{}", c.screen());
            assert!(c.height > menu, "{case}: {} over {menu}", c.height);
            copies(&mut c, 30 + late);
            let open = c.height;
            c.on_event(key(KeyCode::Esc));
            c.draw().unwrap();
            copies(&mut c, 30 + late);
            let blank = height - c.term.get_frame().area().bottom();
            assert_eq!(blank, open - c.height, "{case}\n{}", c.screen());
            c.quit().await;
        }
    }
}

// The rows go back in one step and the area grows in the next. Each asks the terminal for
// its cursor, and either can go without an answer.
#[tokio::test]
async fn a_terminal_that_stops_answering_between_the_two_steps_keeps_every_row() {
    for answered in [0, 1] {
        for picker in [false, true] {
            let case = format!("{answered} answered, picker: {picker}");
            let e = env();
            let answers = Arc::new(AtomicU64::new(u64::MAX));
            let backend = Flaky {
                inner: TestBackend::new(120, 24),
                silent: Arc::new(AtomicBool::new(false)),
                answers: answers.clone(),
            };
            let mut c = Chat::for_test(with_a_command(&e), backend);
            let screen = |c: &Chat<Flaky>| everything(&c.term.backend().inner).join("\n");
            fill(&mut c);
            c.type_str("/e");
            c.draw().unwrap();
            assert!(c.covered.is_some(), "{case}");
            let open = screen(&c);
            let (request, tx, answer) = question(20);
            if picker {
                while !screen(&c).contains("❯ /extensions") {
                    c.on_event(key(KeyCode::Down));
                    c.draw().unwrap();
                }
                c.on_event(key(KeyCode::Enter));
            } else {
                c.on_request(request, tx);
            }
            answers.store(answered, Ordering::Relaxed);
            let drawn = c.draw();
            // The picker closes, and the same draw shows why. A question waits for the next.
            assert_eq!(drawn.is_ok(), picker, "{case}");
            if picker {
                assert!(screen(&c).contains("the picker closed"), "{case}");
            }
            if answered == 0 && !picker {
                assert_eq!(screen(&c), open, "{case}");
            }
            if answered == 1 {
                assert!(c.covered.is_none(), "{case}");
                in_order(&screen(&c), 30);
            }
            answers.store(u64::MAX, Ordering::Relaxed);
            c.app.transcript.note("note-31.");
            c.draw().unwrap();
            in_order(&screen(&c), 31);
            assert!(c.covered.is_none(), "{case}");
            assert_eq!(screen(&c).contains("step-1"), !picker, "{case}");
            drop(answer);
            c.app.withdraw();
            c.draw().unwrap();
            in_order(&screen(&c), 31);
            c.app.editor.set("");
            c.type_str("/quit");
            c.on_event(key(KeyCode::Enter));
            run_to_end(c).await;
        }
    }
}

#[tokio::test]
async fn a_resize_that_gets_no_answer_under_an_open_menu_keeps_every_row() {
    for height in [14, 30] {
        for answered in 0..=2 {
            let case = format!("{height} rows, {answered} answered");
            let e = env();
            let answers = Arc::new(AtomicU64::new(u64::MAX));
            let backend = Flaky {
                inner: TestBackend::new(120, 24),
                silent: Arc::new(AtomicBool::new(false)),
                answers: answers.clone(),
            };
            let mut c = Chat::for_test(with_a_command(&e), backend);
            fill(&mut c);
            c.type_str("/");
            c.draw().unwrap();
            c.term.backend_mut().inner.resize(120, height);
            answers.store(answered, Ordering::Relaxed);
            assert!(c.draw().is_err(), "{case}");
            answers.store(u64::MAX, Ordering::Relaxed);
            c.draw().unwrap();
            c.on_event(key(KeyCode::Backspace));
            c.draw().unwrap();
            assert!(c.covered.is_none(), "{case}");
            in_order(&everything(&c.term.backend().inner).join("\n"), 30);
            c.type_str("/quit");
            c.on_event(key(KeyCode::Enter));
            run_to_end(c).await;
        }
    }
}

#[tokio::test]
async fn a_menu_on_the_opening_screen_gives_the_wordmark_back() {
    for height in [24, 30, 40] {
        let e = env();
        let mut launch = launch(&e, Arc::<FakeProvider>::default(), None);
        launch.banner = Some(crate::Banner::Static);
        let mut c = chat_sized(launch, 100, height);
        c.draw().unwrap();
        let before = c.screen();
        assert!(before.contains("a lead plans"), "{before}");
        c.type_str("/");
        c.draw().unwrap();
        assert_ne!(c.screen(), before);
        c.on_event(key(KeyCode::Backspace));
        c.draw().unwrap();
        assert_eq!(c.screen(), before, "{height}");
        c.quit().await;
    }
}

// More rows than a resize writes again from their source.
#[tokio::test]
async fn rows_under_the_menu_keep_their_ends_in_a_narrower_window() {
    for leaves in [false, true] {
        let e = env();
        let (mut c, _) = full_screen(&e, 120, 24);
        c.type_str("/");
        c.draw().unwrap();
        for i in 1..=300 {
            let long = format!("row-{i} {} end-{i}.", "word ".repeat(18));
            c.app.transcript.note(&long);
        }
        c.draw().unwrap();
        let screen = if leaves {
            rows(&c.shutdown_rows(80)).join("\n")
        } else {
            c.term.backend_mut().resize(80, 24);
            c.draw().unwrap();
            c.on_event(key(KeyCode::Backspace));
            c.draw().unwrap();
            c.screen()
        };
        for i in 1..=300 {
            let end = format!("end-{i}.");
            assert!(screen.contains(&end), "{leaves} {end}");
        }
    }
}
