//! Approval regressions across the queue, viewport and input reader.

use super::*;
use fusor_agent::{ApprovalCause, ApprovalCoverage, ApprovalDetails, Asker, SkillCommand};
use fusor_protocol::{AskClass, task::TaskId};
use ratatui::style::Modifier;

pub(super) fn command(text: &str) -> ApprovalRequest {
    ApprovalRequest {
        tool: "Bash".into(),
        input: json!({"command": text}),
        cwd: "/repo".into(),
        reason: "No rule of yours covers make, so Fusor asks you.".into(),
        asker: Asker::Lead,
        class: AskClass::Person,
        details: ApprovalDetails {
            coverage: ApprovalCoverage::All,
            ..Default::default()
        },
    }
}

fn deliver(a: &mut App, input: Event, read: Instant) {
    match input {
        Event::Key(key) => a.on_key_at(key, read),
        Event::Paste(text) => a.on_paste_at(&text, read),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn motion_only_holds_back_the_bar_and_never_an_answer() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 24);
    let (tx, mut answer) = oneshot::channel();
    c.on_request(command("make 大"), tx);
    let before = Instant::now();
    assert!(!c.redraw(&mut 0));
    let first = c.live_region();
    assert!(
        first.contains("▌ The lead wants to run a command"),
        "{first}"
    );
    assert!(first.contains("    make 大"), "{first}");
    assert!(first.contains("  Tab  No, and say why"), "{first}");
    assert!(!first.contains("▌ Tab"), "{first}");
    assert!(c.app.approvals.too_early(before));
    c.on_event(key(KeyCode::Char('n')));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No { comment: None }
    );
    c.quit().await;
}

#[tokio::test]
async fn motion_runs_once_per_front_even_when_the_count_or_view_changes() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 24);
    let ask = |c: &mut Chat<TestBackend>, text: &str| {
        let (tx, answer) = oneshot::channel();
        c.on_request(command(text), tx);
        answer
    };
    let front = ask(&mut c, "make 大");
    assert!(!c.redraw(&mut 0));
    assert!(c.bar.active());
    c.on_event(Event::Resize(60, 14));
    c.term.backend_mut().resize(60, 14);
    c.seen.1 = Instant::now();
    assert!(!c.redraw(&mut 0));
    assert!(!c.bar.active());
    let mut next = ask(&mut c, "make next");
    assert!(!c.redraw(&mut 0));
    assert!(c.live_region().contains("1 of 2"));
    assert!(!c.bar.active());
    let joined = ask(&mut c, "make 大");
    assert!(!c.redraw(&mut 0));
    assert!(!c.bar.active());
    c.app.pause();
    for code in [KeyCode::Tab, KeyCode::Esc] {
        c.on_event(key(code));
        assert!(!c.redraw(&mut 0));
        assert!(!c.bar.active());
    }
    drop((front, joined));
    assert!(c.app.withdraw());
    assert!(!c.redraw(&mut 0));
    assert!(c.bar.active());
    assert!(c.live_region().contains("make next"));
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_err());
    c.app.pause();
    c.on_event(key(KeyCode::Char('n')));
    assert_eq!(
        next.try_recv().unwrap().answer,
        fusor_agent::Answer::No { comment: None }
    );
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn motion_checks_rows_with_the_bar_both_absent_and_present() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("SPACES", "    make me");
    scanner.learn("MARK", "▌   one two");
    scanner.learn("JOINED", "Folder  /repo");
    scanner.learn("WRAPPED", "mock-secret-with-大-in-it");
    let mut c = chat_sized(
        launch(&e, Arc::new(FakeProvider::default()), Some(scanner)),
        100,
        24,
    );
    let (tx, _answer) = oneshot::channel();
    c.on_request(command("make me\none two"), tx);
    assert!(!c.redraw(&mut 0));
    let first = c.live_region();
    assert!(
        !first.contains("make me") && !first.contains("one two"),
        "{first}"
    );
    assert!(!first.contains("Folder  /repo"), "{first}");
    c.bar.finish();
    assert!(!c.redraw(&mut 0));
    let last = c.live_region();
    assert!(
        !last.contains("make me") && !last.contains("one two"),
        "{last}"
    );
    let text = |s: &str| {
        s.replace('▌', " ")
            .lines()
            .map(|row| row.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(text(&first), text(&last));
    c.on_event(key(KeyCode::Tab));
    assert!(!c.redraw(&mut 0));
    let secret = format!("ghp_{}", "b".repeat(36));
    c.on_event(Event::Paste(secret.clone()));
    assert!(!c.redraw(&mut 0));
    assert!(!c.live_region().contains(&secret));
    c.on_event(key(KeyCode::Esc));
    c.on_event(key(KeyCode::Char('n')));
    c.term.backend_mut().resize(10, 14);
    c.draw().unwrap();
    let (tx, _next) = oneshot::channel();
    c.on_request(command("mock-secret-with-大-in-it"), tx);
    c.draw().unwrap();
    assert!(!c.screen().contains("mock-"));
    c.app.pause();
    c.on_event(key(KeyCode::Char('n')));
    c.quit().await;
}

#[tokio::test]
async fn motion_checks_the_fitted_task_and_status_spark_rows() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("WORK", "✦ Working");
    scanner.learn("TASK", "✦ t1  task");
    scanner.learn("CALL", "✦ Read 大");
    scanner.learn("DONE", "✦ Done in 4s");
    let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner));
    l.motion = false;
    let mut c = chat_sized(l, 60, 14);
    c.app.busy = true;
    c.app.on_live(call("r", "Read", json!({"file_path": "大"})));
    c.draw().unwrap();
    assert!(!c.live_region().contains("✦ Read 大"));
    assert!(c.activity.clock.is_some());
    c.app.on_live(result("r", "", false));
    c.app.on_tasks(
        vec![crate::panel::tests::row(
            1,
            fusor_protocol::task::TaskState::Running,
        )],
        vec![],
    );
    assert!(!c.redraw(&mut 0));
    let screen = c.live_region();
    assert!(
        !screen.contains("✦ Working") && !screen.contains("✦ t1  task"),
        "{screen}"
    );
    c.app.busy = false;
    c.app.on_tasks(vec![], vec![]);
    let end = fusor_protocol::Timestamp::now();
    c.app
        .transcript
        .completed(Some((end - time::SignedDuration::seconds(4), end)));
    c.draw().unwrap();
    assert!(!c.screen().contains("✦ Done in 4s"));
    c.quit().await;
}

#[tokio::test]
async fn motion_checks_the_last_visible_status_row_after_the_ellipsis() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner.clone()));
    l.motion = false;
    let mut c = chat_sized(l, 10, 2);
    c.app.busy = true;
    c.draw().unwrap();
    assert!(c.live_region().contains("✦ Working…"));
    scanner.learn("FITTED", "✦ Working…");
    c.draw().unwrap();
    assert!(!c.live_region().contains("✦ Working…"));
    c.app.busy = false;
    c.quit().await;
}

#[tokio::test]
async fn motion_needs_no_pulse_behind_a_question() {
    let (mut a, _rx) = app(&env());
    a.busy = true;
    a.on_live(call("r", "Read", json!({"file_path": "hidden"})));
    let (tx, _answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    let mut pulse = None;
    sync_pulse(&mut pulse, &mut a, tokio::time::Instant::now());
    assert!(pulse.is_none());
}

#[tokio::test]
async fn motion_off_uses_the_resting_spark_everywhere_and_a_complete_bar() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.motion = false;
    let mut c = chat_sized(l, 100, 24);
    c.app.busy = true;
    c.app.on_live(call("r", "Read", json!({"file_path": "大"})));
    c.app.on_tasks(
        vec![crate::panel::tests::row(
            1,
            fusor_protocol::task::TaskState::Running,
        )],
        vec![],
    );
    let mut pulse = None;
    sync_pulse(&mut pulse, &mut c.app, tokio::time::Instant::now());
    assert!(pulse.is_none());
    assert!(!c.redraw(&mut 0));
    let screen = c.live_region();
    for row in ["✦ Working", "✦ Read 大", "✦ t1"] {
        assert!(screen.contains(row), "{screen}");
    }
    assert!(!c.activity.spark);
    assert!(c.activity.clock.is_some());
    let (tx, _answer) = oneshot::channel();
    c.on_request(command("make"), tx);
    assert!(!c.redraw(&mut 0));
    assert!(c.live_region().contains("▌ Tab  No, and say why"));
    assert!(!c.bar.active());
    assert!(!c.activity.spark);
    c.on_event(key(KeyCode::Char('n')));
    c.app.busy = false;
    c.app.on_live(result("r", "", false));
    c.app.on_tasks(vec![], vec![]);
    c.draw().unwrap();
    assert!(c.activity.clock.is_none());
    c.quit().await;
}

#[tokio::test]
async fn motion_stops_for_hidden_sparks_and_unchanged_task_polls() {
    use crate::panel::tests::{delegating, fixture};
    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (l, _) = delegating(&fx, fake.clone(), fake, None).await;
    let mut c = chat_sized(l, 60, 14);
    c.poll_tasks();
    c.draw().unwrap();
    assert!(!c.poll_tasks());
    c.app.busy = true;
    c.draw().unwrap();
    assert!(c.activity.spark);
    c.term.backend_mut().resize(4, 14);
    c.draw().unwrap();
    assert!(!c.activity.spark && c.activity.clock.is_none());
    c.app.busy = false;
    c.term.backend_mut().resize(60, 14);
    c.draw().unwrap();
    c.quit().await;
}

#[tokio::test]
async fn a_question_follows_the_text_queued_when_lookahead_started() {
    use crate::panel::tests::{delegating, fixture};

    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (launch, _) = delegating(&fx, fake.clone(), fake, None).await;
    let mut c = chat_sized(launch, 35, 9);
    let (tx, rx) = mpsc::unbounded_channel();
    c.live = rx;
    tx.send(LiveEvent::SpendChanged).unwrap();
    tx.send(delta("before the question")).unwrap();
    tx.send(LiveEvent::BlockDone).unwrap();
    c.drain_before_prompt(|c, ev| {
        // Arrives after the drain counted its events, before the first fragment.
        if ev == LiveEvent::SpendChanged {
            tx.send(delta("later")).unwrap();
        }
        c.on_live(ev);
    });
    let (answer, _rx) = oneshot::channel();
    c.app.on_request(command("make"), answer);
    c.draw().unwrap();
    let above = c.committed();
    assert!(has(&above, "▌   make"), "{above:?}");
    assert_eq!(
        above.iter().find(|s| !s.is_empty()).map(String::as_str),
        Some("● before the question"),
        "{above:?}"
    );
    assert_eq!(c.live.try_recv(), Ok(delta("later")));
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn a_delayed_letter_of_a_reason_restarts_the_next_cards_pause() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, gone) = oneshot::channel();
    c.on_request(command("make"), tx);
    let (tx, mut next) = oneshot::channel();
    c.on_request(command("make lint"), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    c.on_event(Event::Resize(80, 30));
    drop(gone);
    assert!(c.app.withdraw());
    // The reader got the first letter of “maybe” just before the delayed draw.
    c.app.age(Duration::from_millis(950));
    let read = Instant::now();
    c.draw().unwrap();
    assert!(c.app.approvals.offers_grant());
    c.on_event_at(key(KeyCode::Char('m')), read);
    assert!(c.app.editor.is_empty());
    c.app.age(Duration::from_millis(100));
    c.type_str("a");
    assert!(next.try_recv().is_err());
    c.app.pause();
    c.type_str("n");
    assert!(next.try_recv().is_ok());
    c.draw().unwrap();
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[test]
fn replacing_a_card_does_not_cut_off_a_sentence() {
    for drawn in [false, true] {
        let (mut a, _rx) = app(&env());
        type_into(&mut a, "add ");
        let (tx, gone) = oneshot::channel();
        a.on_request(command("make"), tx);
        let (tx, mut next) = oneshot::channel();
        a.on_request(command("make lint"), tx);
        if drawn {
            a.frame_drawn();
        }
        drop(gone);
        assert!(a.withdraw());
        a.frame_drawn();
        type_into(&mut a, "a");
        a.on_paste(" word");
        assert_eq!(a.editor.text(), "add a word");
        assert!(next.try_recv().is_err());
    }
}

#[test]
fn a_slash_command_read_before_a_card_reaches_the_draft_in_full() {
    let (mut a, _rx) = app(&env());
    let read = Instant::now();
    let (tx, mut answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    for ch in "/help".chars() {
        a.on_key_at(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), read);
    }
    assert_eq!(a.editor.text(), "/help");
    assert!(answer.try_recv().is_err());
}

#[test]
fn a_card_after_ctrl_j_keeps_the_second_line_in_the_draft() {
    let (mut a, _rx) = app(&env());
    type_into(&mut a, "first");
    press(&mut a, ctrl('j'));
    let (tx, mut answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    type_into(&mut a, "second");
    assert_eq!(a.editor.text(), "first\nsecond");
    assert!(answer.try_recv().is_err());
}

#[test]
fn draft_typing_restarts_the_pause_and_survives_a_late_withdrawal() {
    let (mut a, mut user) = app(&env());
    type_into(&mut a, "add ");
    let (tx, mut gone) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    for input in [
        key(KeyCode::Char('n')),
        key(KeyCode::Backspace),
        Event::Paste("a".into()),
        key(KeyCode::Char('y')),
    ] {
        a.age(crate::approvals::PAUSE * 2 / 3);
        deliver(&mut a, input, Instant::now());
        assert!(a.pausing(Instant::now()) && gone.try_recv().is_err());
    }
    assert_eq!(a.editor.text(), "add ay");
    let read = Instant::now();
    assert!(a.lift_guard(read + crate::approvals::PAUSE * 2));
    drop(gone);
    assert!(a.withdraw());
    a.frame_drawn();
    for input in [
        key(KeyCode::Backspace),
        key(KeyCode::Char('n')),
        Event::Paste(" item".into()),
        key(KeyCode::Enter),
    ] {
        deliver(&mut a, input, read);
    }
    assert_eq!(a.editor.text(), "add ay");
    assert!(user.try_recv().is_err());
    press(&mut a, key(KeyCode::Backspace));
    type_into(&mut a, "n");
    a.on_paste(" item");
    assert_eq!(a.editor.text(), "add an item");
}

#[test]
fn enter_before_a_card_cannot_send_the_draft_or_arm_the_card() {
    let (mut a, mut user) = app(&env());
    a.editor.set("draft");
    let (tx, mut answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.editor.text(), "draft");
    a.frame_drawn();
    press(&mut a, key(KeyCode::Char('y')));
    assert_eq!(a.editor.text(), "drafty");
    assert!(answer.try_recv().is_err() && user.try_recv().is_err());

    // Nor can a queued Enter extend typing on a withdrawn card.
    let (mut a, mut user) = app(&env());
    type_into(&mut a, "draft");
    let (tx, gone) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    let read = Instant::now();
    drop(gone);
    assert!(a.withdraw());
    let step = crate::approvals::PAUSE * 2 / 3;
    deliver(&mut a, key(KeyCode::Enter), read + step);
    deliver(&mut a, key(KeyCode::Char('y')), read + step * 2);
    assert_eq!(a.editor.text(), "draft");
    assert!(user.try_recv().is_err());
}

#[test]
fn a_new_card_after_an_answer_discards_input_read_on_the_previous_one() {
    let (mut a, _rx) = app(&env());
    a.editor.set("draft");
    let (tx, mut first) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Char('n')));
    assert!(first.try_recv().is_ok());
    let read = Instant::now();
    assert_eq!(a.editor.text(), "draft");
    a.frame_drawn();
    let (tx, mut next) = oneshot::channel();
    a.on_request(command("make lint"), tx);
    a.frame_drawn();
    deliver(&mut a, key(KeyCode::Backspace), read);
    a.on_paste_at("late", read);
    assert_eq!(a.editor.text(), "draft");
    press(&mut a, key(KeyCode::Backspace));
    a.on_paste("late");
    assert_eq!(a.editor.text(), "draflate");
    assert!(next.try_recv().is_err());
}

#[test]
fn input_read_on_a_withdrawn_card_never_edits_the_draft_or_closes_a_popup() {
    for file in [true, false] {
        let (mut a, _rx) = app(&env());
        let draft = if file { "@" } else { "/mod" };
        type_into(&mut a, draft);
        if file {
            a.files.paths.push("main.rs".into());
        }
        let (tx, gone) = oneshot::channel();
        a.on_request(command("make"), tx);
        a.frame_drawn();
        let read = Instant::now();
        drop(gone);
        assert!(a.withdraw());
        deliver(&mut a, key(KeyCode::Backspace), read);
        a.on_paste_at("hidden", read);
        a.frame_drawn();
        a.pause();
        deliver(&mut a, key(KeyCode::Tab), read);
        deliver(&mut a, key(KeyCode::Char('a')), read);
        a.on_paste_at("still hidden", read);
        assert_eq!(a.editor.text(), draft);
        assert!(a.files.open() || !a.popup().is_empty());
    }
}

#[test]
fn a_withdrawn_reason_cannot_cancel_the_tasks_under_it() {
    let (mut a, mut user) = app(&env());
    a.delegating = true;
    a.on_tasks(
        (1..=2)
            .map(|i| crate::panel::tests::row(i, fusor_protocol::task::TaskState::Running))
            .collect(),
        vec![],
    );
    crate::quit::request(&mut a, crate::quit::After::Quit);
    a.frame_drawn();
    let (tx, gone) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Tab));
    a.frame_drawn();
    let read = Instant::now();
    drop(gone);
    assert!(a.withdraw());
    a.frame_drawn();
    a.on_key_at(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), read);
    assert!(a.quit_dialog.is_some() && !a.quitting && user.try_recv().is_err());
    press(&mut a, key(KeyCode::Char('c')));
    assert_eq!(a.end_choice, Some(fusor_supervisor::RunEnd::Interrupted));
}

#[test]
fn discarded_input_restarts_the_replacement_cards_pause_even_before_draw() {
    for answered in [true, false] {
        for drawn in [false, true] {
            for input in [
                key(KeyCode::Enter),
                key(KeyCode::Char('y')),
                Event::Paste("a".into()),
            ] {
                let (mut a, mut user) = app(&env());
                let (tx, mut first) = oneshot::channel();
                a.on_request(command("make"), tx);
                a.frame_drawn();
                if answered {
                    press(&mut a, key(KeyCode::Char('n')));
                    assert!(first.try_recv().is_ok());
                } else {
                    drop(first);
                    assert!(a.withdraw());
                }
                let read = Instant::now();
                let (tx, mut next) = oneshot::channel();
                a.on_request(command("make lint"), tx);
                if drawn {
                    a.frame_drawn();
                }
                a.pause();
                deliver(&mut a, input, read);
                assert!(a.pausing(Instant::now()));
                assert!(a.editor.is_empty() && user.try_recv().is_err());
                a.frame_drawn();
                press(&mut a, key(KeyCode::Char('a')));
                assert!(next.try_recv().is_err());
            }
        }
    }
}

#[test]
fn an_answer_owns_input_until_the_next_frame_even_if_the_next_card_vanishes() {
    for (queued, reply, next) in [
        (false, 'n', KeyCode::Backspace),
        (true, 'y', KeyCode::Enter),
    ] {
        let (mut a, mut user) = app(&env());
        a.editor.set("abc");
        let (tx, mut answer) = oneshot::channel();
        a.on_request(command("make"), tx);
        let (tx, gone) = oneshot::channel();
        if queued {
            a.on_request(command("make lint"), tx);
        }
        a.frame_drawn();
        press(&mut a, key(KeyCode::Char(reply)));
        assert!(answer.try_recv().is_ok());
        drop(gone);
        assert_eq!(a.withdraw(), queued);
        let read = Instant::now();
        deliver(&mut a, key(next), read);
        assert_eq!(a.editor.text(), "abc");
        a.frame_drawn();
        a.on_key_at(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), read);
        a.on_paste_at("late", read);
        assert_eq!(a.editor.text(), "abc");
        assert!(user.try_recv().is_err());
        a.on_paste("d");
        assert_eq!(a.editor.text(), "abcd");
    }
}

#[test]
fn a_paste_read_on_a_withdrawn_card_leaves_the_plan_prompt_in_front() {
    let (mut a, _rx) = app(&env());
    let (tx, gone) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    let read = Instant::now();
    drop(gone);
    assert!(a.withdraw());
    a.on_plan_stops(fusor_supervisor::PlanStops {
        seq: 1,
        stops: vec![(TaskId(1), fusor_protocol::journal::PlanCause::PlanLimit)],
        ..Default::default()
    });
    a.plan_prompt.come_front();
    a.frame_drawn();
    assert!(a.plan_prompt.in_front());
    a.on_paste_at("late", read);
    assert!(a.plan_prompt.in_front() && a.editor.is_empty());
}

#[test]
fn only_a_paste_read_before_the_withdrawn_card_reaches_the_draft() {
    for code in [None, Some(KeyCode::Tab), Some(KeyCode::Char('a'))] {
        let (mut a, _rx) = app(&env());
        let (tx, gone) = oneshot::channel();
        let mut req = command("make");
        req.asker = Asker::Runtime { task: TaskId(1) };
        let before = Instant::now();
        a.on_request(req, tx);
        a.frame_drawn();
        if let Some(code) = code {
            press(&mut a, key(code));
            a.frame_drawn();
        }
        let during = Instant::now();
        drop(gone);
        assert!(a.withdraw());
        a.on_paste_at("abc", before);
        a.on_paste_at("not yet", during);
        a.frame_drawn();
        a.on_paste_at("late", during);
        assert_eq!(a.editor.text(), "abc");
    }
}

#[tokio::test]
async fn tab_after_answering_a_drawn_reason_waits_for_the_file_popup_to_return() {
    let e = env();
    fs::write(e.root.join("demo.rs"), "").unwrap();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.type_str("@");
    c.pump_until(|c| c.live_region().contains("demo.rs")).await;
    let (tx, mut answer) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    c.on_event(key(KeyCode::Enter));
    assert!(answer.try_recv().is_ok());
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "@");
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "@demo.rs");
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn a_paste_read_in_a_reason_survives_a_blank_frame_before_delivery() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    c.type_str("no ");
    let read = Instant::now();
    c.term.backend_mut().resize(80, 1);
    c.draw().unwrap();
    c.on_event_at(Event::Paste("thanks".into()), read);
    c.term.backend_mut().resize(80, 24);
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some("no thanks".into())
        }
    );
    c.quit().await;
}

#[tokio::test]
async fn a_restored_reason_takes_typing_immediately_after_a_tiny_frame() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    c.type_str("no");
    c.term.backend_mut().resize(80, 1);
    c.draw().unwrap();
    let read = Instant::now();
    c.term.backend_mut().resize(80, 24);
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('x')), read);
    c.on_event_at(Event::Paste(" thanks".into()), read);
    c.type_str(" because");
    c.on_event(Event::Paste(" later".into()));
    assert!(c.app.editor.is_empty());
    c.on_event(key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some("no thanks because later".into())
        }
    );
    // A blank frame cannot hand the keys back to the draft.
    c.term.backend_mut().resize(80, 1);
    c.draw().unwrap();
    c.type_str("x");
    assert!(c.app.editor.is_empty());
    c.term.backend_mut().resize(80, 24);
    c.draw().unwrap();
    c.quit().await;
}

#[test]
fn ctrl_c_still_interrupts_between_an_answer_and_the_redraw() {
    let (mut a, _rx) = app(&env());
    a.busy = true;
    let (tx, _answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Char('n')));
    press(&mut a, ctrl('c'));
    assert!(a.interrupting);
}

#[test]
fn only_unmodified_or_shifted_keys_answer_a_card_scope_or_reason() {
    for (code, task) in [
        (KeyCode::Char('y'), false),
        (KeyCode::Char('a'), false),
        (KeyCode::Char('n'), false),
        (KeyCode::Char('a'), true),
        (KeyCode::Tab, false),
    ] {
        let (mut a, _rx) = app(&env());
        let (tx, mut answer) = oneshot::channel();
        let mut req = command("make");
        if task {
            req.asker = Asker::Runtime { task: TaskId(1) };
        }
        a.on_request(req, tx);
        a.frame_drawn();
        let check = |a: &mut App, key| {
            let prompt = a.prompt.clone();
            for modifier in (KeyModifiers::all() - KeyModifiers::SHIFT).iter() {
                a.on_key(KeyEvent::new(key, modifier));
                a.on_key(KeyEvent::new(key, modifier | KeyModifiers::SHIFT));
                assert_eq!(a.prompt, prompt);
                assert!(!a.approvals.is_empty(), "{key:?} {modifier:?}");
            }
        };
        check(&mut a, code);
        a.on_key(KeyEvent::new(code, KeyModifiers::SHIFT));
        if task || code == KeyCode::Tab {
            a.frame_drawn();
            if task {
                check(&mut a, code);
            }
            check(&mut a, KeyCode::Enter);
            a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        }
        assert!(answer.try_recv().is_ok());
    }
}

#[tokio::test]
async fn keys_already_read_when_the_first_card_frame_finishes_cannot_answer() {
    let e = env();
    for code in [
        KeyCode::Char('a'),
        KeyCode::Char('y'),
        KeyCode::Char('n'),
        KeyCode::Esc,
        KeyCode::Tab,
    ] {
        let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 30);
        c.draw().unwrap();
        let (tx, mut answer) = oneshot::channel();
        c.on_request(command("make"), tx);
        let read = Instant::now();
        c.app.age(Duration::from_millis(1300));
        c.draw().unwrap();
        c.on_event_at(key(code), read);
        assert!(answer.try_recv().is_err(), "{code:?}");
        assert_eq!(c.app.prompt, crate::app::PromptInput::Choosing);
        if let KeyCode::Char(ch) = code {
            assert_eq!(c.app.editor.take(), ch.to_string());
        }
        c.app.pause();
        c.on_event(key(KeyCode::Esc));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_rebuild_drains_the_cursor_readers_typeahead_in_order() {
    let (tx, rx) = mpsc::channel(64);
    let mut input = Input {
        events: Some(rx),
        ..Input::default()
    };
    let cursor = input.cursor.clone();
    let mut events = input.events();
    events.hangup.reset_after(Duration::from_secs(60));
    tx.try_send((1, Instant::now(), Ok(key(KeyCode::Char('x')))))
        .unwrap();
    let mut queued = [key(KeyCode::Char('a')), Event::Paste("next".into())].into_iter();
    cursor.drain(true, || Ok(queued.next())).unwrap();
    let drawn = Instant::now();
    assert!(queued.next().is_none());
    // This test supplies the channel, so do the reader's next iteration.
    for event in cursor.reading.lock().unwrap().drain(..) {
        assert!(event.1 <= drawn);
        tx.try_send(event).unwrap();
    }
    assert_eq!(
        events.next().await.unwrap().unwrap(),
        key(KeyCode::Char('x'))
    );
    drop(tx);
    assert_eq!(
        events.next().await.unwrap().unwrap(),
        key(KeyCode::Char('a'))
    );
    assert_eq!(
        events.next().await.unwrap().unwrap(),
        Event::Paste("next".into())
    );
}

#[tokio::test]
async fn a_question_leaves_one_blank_after_a_tool_result_and_before_the_list() {
    use crate::panel::tests::row;
    use fusor_protocol::task::TaskState;

    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 30);
    c.app.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    c.on_live(call("b1", "Bash", json!({"command": "echo done"})));
    c.on_live(result("b1", "finished command", false));
    c.draw().unwrap();
    let (tx, _rx) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    let screen = rows(c.term.backend().buffer());
    let result = screen
        .iter()
        .position(|s| s.contains("finished command"))
        .unwrap();
    let card = screen.iter().position(|s| s.starts_with("▌")).unwrap();
    let end = screen.iter().rposition(|s| s.starts_with("▌")).unwrap();
    assert_eq!(card, result + 2, "{screen:?}");
    assert_eq!(screen[result + 1], "");
    assert_eq!(screen[end + 1], "");
    assert!(screen[end + 2].contains("task number 1"), "{screen:?}");
    c.on_event(key(KeyCode::Esc));
    c.app.panel.update(vec![], std::time::SystemTime::now());
    c.quit().await;
}

#[tokio::test]
async fn an_untouched_card_accepts_its_first_key_immediately_after_drawing() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('y')), Instant::now());
    assert_eq!(answer.try_recv().unwrap().answer, fusor_agent::Answer::Yes);
    c.quit().await;
}

#[tokio::test]
async fn the_full_card_includes_the_command_after_65536_newlines() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 20, 8);
    let (tx, _rx) = oneshot::channel();
    c.on_request(
        command(&format!("make{}touch trailing", "\n".repeat(65536))),
        tx,
    );
    c.draw().unwrap();
    assert!(c.height < 8);
    assert!(has(&c.committed(), "touch trailing"));
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn the_end_of_a_line_wrapped_over_65535_diff_rows_reaches_scrollback() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 8, 18);
    let text = format!("{}END", "abc".repeat(65536));
    let changes = crate::diff::unified("", &text);
    c.app
        .transcript
        .block(crate::diff::all_rows("x", &changes, &c.app.palette()));
    c.draw().unwrap();
    assert!(has(&c.committed(), "END"));
    c.quit().await;
}

#[tokio::test]
async fn a_delete_preview_reads_the_file_at_the_first_draw() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let path = e.root.join("a.txt");
    fs::write(&path, "old\n").unwrap();
    let (tx, _rx) = oneshot::channel();
    let mut req = command("");
    req.tool = "apply_patch".into();
    req.input = json!({"type": "delete_file","path":"a.txt"});
    req.cwd = e.root.clone();
    c.on_request(req, tx);
    fs::write(&path, "new\n").unwrap();
    c.draw().unwrap();
    let above = c.committed();
    assert!(has(&above, "-new") && !has(&above, "-old"), "{above:?}");
    fs::write(&path, "later\n").unwrap();
    c.draw().unwrap();
    assert_eq!(above, c.committed());
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn a_resize_that_overflows_a_card_writes_its_full_copy_once() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 30);
    c.app.transcript.user("earlier");
    let (tx, _rx) = oneshot::channel();
    c.on_request(command("make"), tx);
    c.draw().unwrap();
    c.term.backend_mut().resize(35, 9);
    c.draw().unwrap();
    assert!(c.live_region().contains("shown in full above"));
    if let Some(at) = &mut c.replay_at {
        *at = Instant::now();
    }
    c.draw().unwrap();
    let above = c.committed();
    assert_eq!(
        above.iter().filter(|l| l.contains("▌   make")).count(),
        1,
        "{above:?}"
    );
    assert!(has(&above, "earlier"));
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn an_overflowing_skill_keeps_one_redacted_prompt_row_on_resize() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("PRIVATE", "orchard moonlight");
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), Some(scanner)));
    let mut req = command("make");
    req.details.typed = Some("/ship orchard\nmoonlight and the rest of the release".into());
    let (tx, rx) = oneshot::channel();
    c.on_request(req, tx);
    c.app.announce_prompt(24, true);
    let card = c.app.transcript.take_pending();
    assert!(
        card.iter()
            .all(|r| r.kind == crate::transcript::Kind::Prompt)
    );
    for width in [16, 24, 100] {
        let lines = row_lines(&card, width, &c.app);
        let text = lines[0].to_string();
        if width == 100 {
            assert_eq!(
                text,
                "› /ship [redacted: PRIVATE] and the rest of the release"
            );
        } else {
            assert!(text.ends_with('…'), "{text}");
        }
        assert!(lines[1].to_string().is_empty());
        assert!(lines[2].to_string().starts_with('▌'));
    }
    drop(rx);
    c.app.withdraw();
    c.quit().await;
}

#[test]
fn the_typed_line_never_costs_a_card_any_of_its_rows_or_spacing() {
    let (mut a, _rx) = app(&env());
    let mut req = command("make");
    req.details.typed = Some("/ship".into());
    let (tx, _rx) = oneshot::channel();
    a.on_request(req, tx);
    for width in [100, 60] {
        let mut term = Terminal::new(TestBackend::new(width, 30)).unwrap();
        let mut draw = |height| {
            term.backend_mut().resize(width, height);
            term.draw(|frame| render(&a, frame)).unwrap();
            rows(term.backend().buffer())
        };
        let full = draw(30);
        let start = full.iter().position(|r| r == "› /ship").unwrap();
        let required = (full.len() - start + 1) as u16;
        for height in 4..required {
            let rows = draw(height);
            assert!(!has(&rows, "› /ship"), "{width}×{height}: {rows:?}");
        }
        assert_eq!(draw(required), full[start - 1..]);
    }
}

#[test]
fn why_underlines_the_command_even_when_it_starts_the_word_fusor() {
    let (mut a, _rx) = app(&env());
    let mut req = command("EDITOR=vi F");
    req.details.cause = ApprovalCause::DeniedClass(
        "a variable that makes a program run an editor, pager or other program",
    );
    req.details.name = "F".into();
    let (tx, _rx) = oneshot::channel();
    a.on_request(req, tx);
    let card = a.card().unwrap();
    let why = &card.facts[0].1;
    let marked: Vec<_> = why
        .spans
        .iter()
        .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
        .collect();
    assert_eq!(marked.len(), 1);
    assert!(why.spans[0].content.starts_with("Fusor asks"), "{why:?}");
    assert_eq!(marked[0].content, "F");
}

#[test]
fn unnamed_grants_keep_the_key_and_the_caveat_in_both_scopes() {
    for asker in [
        Asker::Lead,
        Asker::Sidekick {
            task: TaskId(1),
            model: "worker".into(),
        },
    ] {
        let (mut a, _rx) = app(&env());
        let mut req = command("LANG=C make lint; make verify");
        req.asker = asker.clone();
        req.details.coverage = ApprovalCoverage::Unnamed;
        let (tx, _rx) = oneshot::channel();
        a.on_request(req, tx);
        let card = a.card().unwrap();
        let grant = card.answers.iter().find(|c| c.key == "a").unwrap();
        assert!(grant.text.contains("Some may still ask."));
        assert!(grant.packed.contains("may still ask"));
        assert!(!grant.text.contains("make"));
        if asker == Asker::Lead {
            assert_eq!(
                grant.text,
                "Yes, and allow each command on this line from now on this session. Some may still ask."
            );
        } else {
            assert!(grant.text.contains("choose where"));
            assert!(card.scope_title.unwrap().contains("Some may still ask."));
        }
    }
}

#[tokio::test]
async fn project_only_trust_without_a_general_allow_explains_the_limit() {
    let e = env();
    for (written, expanded, placeholders, caveat, short) in [
        (
            "touch $0",
            "touch 'one'",
            vec!["$0".into()],
            "Other values of $0 may still ask.",
            "Other $0 values may ask.",
        ),
        (
            "touch $0 $1 $0",
            "touch 'one' 'two' 'one'",
            vec!["$0".into(), "$1".into()],
            "Other values of $0, $1 may still ask.",
            "Other $0, $1 values may ask.",
        ),
        (
            "touch 'one'",
            "touch 'one'",
            vec![],
            "It may still ask next time.",
            "It may still ask next time.",
        ),
    ] {
        let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 60, 14);
        let mut req = command(expanded);
        req.details.cause = ApprovalCause::Project;
        req.details.coverage = ApprovalCoverage::None;
        req.details.skill = Some(SkillCommand {
            name: "notes".into(),
            kind: "command",
            file: "notes.md".into(),
            written: written.into(),
            placeholders,
            project: true,
            lasts: false,
        });
        let (tx, _rx) = oneshot::channel();
        c.on_request(req, tx);
        c.draw().unwrap();
        let card = c.app.card().unwrap();
        assert_eq!(
            card.answers[0].text,
            format!("Yes, and approve this project's command until that file changes. {caveat}")
        );
        let packed = format!("approve until file changes. {short}");
        assert_eq!(card.answers[0].packed, packed);
        let live = c.live_region();
        assert!(live.contains(&format!("▌ y {packed}")), "{live}");
        assert!(!card.facts[0].1.to_string().contains("whatever"));
        assert!(!card.answers.iter().any(|a| a.key == "a"));
        c.on_event(key(KeyCode::Esc));
        c.quit().await;
    }
}

#[test]
fn a_key_read_during_the_join_pause_cannot_answer_after_it_lifts() {
    let (mut a, _rx) = app(&env());
    let mut req = command("make");
    req.asker = Asker::Sidekick {
        task: TaskId(1),
        model: "worker".into(),
    };
    let (tx, mut task) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let (tx, mut lead) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    let read = Instant::now();
    assert!(a.lift_guard(read + Duration::from_secs(2)));
    a.on_key_at(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), read);
    assert!(task.try_recv().is_err() && lead.try_recv().is_err());
}

#[tokio::test]
async fn a_spare_cursor_reply_does_not_hide_a_key_during_a_rebuild() {
    let (tx, rx) = mpsc::channel(64);
    let mut input = Input {
        events: Some(rx),
        ..Input::default()
    };
    let cursor = input.cursor.clone();
    let mut events = input.events();
    events.hangup.reset_after(Duration::from_secs(60));
    let now = Instant::now();
    cursor.retry(now, now);
    cursor.answered();
    // A zero-time poll can see a private cursor event and report no key.
    let mut queue = [None, Some(key(KeyCode::Char('a')))].into_iter();
    cursor.drain(true, || Ok(queue.next().flatten())).unwrap();
    let drawn = Instant::now();
    for event in cursor.reading.lock().unwrap().drain(..) {
        tx.try_send(event).unwrap();
    }
    drop(tx);
    let (read, event) = futures::future::poll_fn(|cx| events.poll_timed(cx))
        .await
        .unwrap();
    assert!(read <= drawn);
    assert_eq!(event.unwrap(), key(KeyCode::Char('a')));
}

#[test]
fn a_queued_enter_still_cannot_send_the_draft_after_the_next_frame() {
    check_queued_enter(|a| {
        a.frame_drawn();
        a.on_paste("unfinished draft");
    });
}

#[test]
fn a_queued_enter_cannot_send_a_draft_pasted_before_draw() {
    check_queued_enter(|a| {
        a.on_paste("unfinished draft");
        a.frame_drawn();
        a.pause();
    });
}

fn check_queued_enter(setup: fn(&mut App)) {
    let (mut a, mut rx) = app(&env());
    let (tx, mut answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    setup(&mut a);
    // The cursor drain timestamps the entire batch together. The frame
    // reaches the terminal between delivery of the two queued keys.
    let read = Instant::now();
    a.on_key_at(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), read);
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No { comment: None }
    );
    a.frame_drawn();
    a.on_key_at(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), read);
    assert_eq!(a.editor.text(), "unfinished draft");
    assert!(rx.try_recv().is_err());
}

#[test]
fn an_updated_notice_is_included_even_after_the_first_card_was_written() {
    let (mut a, _rx) = app(&env());
    let (tx, _answer) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.announce_prompt(24, true);
    assert!(!a.transcript.take_pending().is_empty());
    for last in ["reason", "replacement"] {
        a.notice = Some(format!("A notice too long for one row with a new {last}"));
        a.announce_prompt(24, true);
        let rows = a.transcript.take_pending();
        assert!(rows.iter().any(|row| row.text.contains(last)));
        a.announce_prompt(24, true);
        assert!(a.transcript.take_pending().is_empty());
    }
}

#[test]
fn a_preview_header_keeps_the_entire_wide_file_name() {
    let e = env();
    let (a, _rx) = app(&e);
    let mut req = command("");
    req.cwd = e.root.clone();
    req.tool = "Write".into();
    req.input = json!({"file_path":"ｶﾞabcdeZ", "content":"first\n"});
    let preview = crate::diff::for_request(&req, &a.palette());
    let lines = row_lines(&preview.rows[..1], 10, &a);
    assert!(lines.iter().any(|line| line.to_string().contains('Z')));
    assert!(
        lines.iter().all(|line| words::line_width(line) <= 10),
        "{lines:?}"
    );
}

#[test]
fn deleting_a_symlink_previews_only_the_link_and_its_destination() {
    let e = env();
    for (path, cause, location) in [
        ("alias.txt", ApprovalCause::Edit, "in"),
        ("../alias.txt", ApprovalCause::Outside, "outside"),
    ] {
        let (mut a, _rx) = app(&e);
        let target = "re\x1b\u{202e}al.txt";
        fs::write(e.root.join(path).with_file_name(target), "first\nsecond\n").unwrap();
        std::os::unix::fs::symlink(target, e.root.join(path)).unwrap();
        let mut req = command("");
        req.cwd = e.root.clone();
        req.tool = "apply_patch".into();
        req.input = json!({"type":"delete_file","path":path});
        req.details.cause = cause;
        let (tx, _answer) = oneshot::channel();
        a.on_request(req, tx);
        a.announce_prompt(80, false);
        let rows = a.transcript.take_pending();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].text,
            format!("  {path}  Delete symlink to re??al.txt")
        );
        let card = a.card().unwrap();
        assert_eq!(
            card.title,
            format!("The lead wants to delete the symlink {path}")
        );
        assert_eq!(
            card.facts[0].1.to_string(),
            format!("It deletes a symlink {location} your folder. The change is above.")
        );
        assert_eq!(card.answers[0].text, "Yes, delete this symlink");
    }
}

#[test]
fn refusal_comment_is_masked_and_reported_once() {
    let secret = format!("ghp_{}", "a".repeat(36));
    let (mut a, _rx) = app(&env());
    a.scanner = Some(Arc::new(Scanner::empty()));
    a.set_colours(false, false, false);
    let req = command("make test");
    let mut ev = call("t", "Bash", req.input.clone());
    if let LiveEvent::ToolCall { decision, .. } = &mut ev {
        *decision = fusor_protocol::Decision::Ask {
            class: req.class,
            reason: req.reason.clone(),
        };
    }
    a.on_live(ev);
    let (tx, mut answer) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Tab));
    a.on_paste(&secret);
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some(secret.clone())
        }
    );
    a.on_live(result(
        "t",
        &format!("denied by the user: {secret}; do not retry this command"),
        true,
    ));
    let rows = a.transcript.take_pending();
    let shown = rows
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!shown.contains(&secret));
    assert_eq!(shown.matches("make test").count(), 1);
    assert_eq!(shown.matches("blocked").count(), 1);
    assert_eq!(
        shown
            .matches("You declined it: [redacted: github_token]")
            .count(),
        1
    );
    assert_eq!(shown.matches("[redacted:").count(), 1);
}

#[test]
fn delegation_refusal_comment_is_shown_once_with_the_result() {
    let (mut a, _rx) = app(&env());
    a.scanner = Some(Arc::new(Scanner::empty()));
    a.set_colours(false, false, false);
    a.on_live(call("d", "Delegate", json!({"action":"start","step":"s1"})));
    let (tx, mut answer) = oneshot::channel();
    a.on_request(command("make test"), tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Tab));
    let note = format!("Limit is 512 MiB  for {}", "f".repeat(40));
    let comment = format!("{note} ghp_{}", "a".repeat(36));
    a.on_paste(&comment);
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some(comment.clone())
        }
    );
    let why = "acceptance command `make test` was not approved";
    a.on_live(result(
        "d",
        &format!("Delegate start refused: {why}: {comment}"),
        true,
    ));
    let rows = a.transcript.take_pending();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].text,
        format!("✗ s1  Handing over a task failed · {why}: {note} [redacted: github_token]")
    );
}

#[test]
fn refusal_comment_in_a_sidekick_note_is_scanned_after_formatting() {
    let (mut a, _rx) = app(&env());
    let scanner = Scanner::empty();
    scanner.learn("JOINED", "later · Bash make");
    a.scanner = Some(Arc::new(scanner));
    let mut req = command("make");
    req.asker = Asker::Sidekick {
        task: TaskId(1),
        model: "test".into(),
    };
    let (tx, mut answer) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Tab));
    a.on_paste("later");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some("later".into())
        }
    );
    assert_eq!(
        a.transcript.take_pending().last().unwrap().text,
        "  denied: [redacted: JOINED]"
    );
}

#[test]
fn refusal_comment_uses_format_rules_without_a_known_value_list() {
    let (mut a, _rx) = app(&env());
    let mut req = command("make");
    req.asker = Asker::Sidekick {
        task: TaskId(1),
        model: "test".into(),
    };
    let (tx, mut answer) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    press(&mut a, key(KeyCode::Tab));
    let secret = format!("ghp_{}", "b".repeat(36));
    a.on_paste(&secret);
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No {
            comment: Some(secret)
        }
    );
    assert_eq!(
        a.transcript.take_pending().last().unwrap().text,
        "  denied: [redacted: github_token] · Bash make"
    );
}
