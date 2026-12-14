//! Quitting with live work (Ruling T13): the dialog on a bare app, then a real supervisor
//! over a fixture repo with a sidekick held mid-task, quit each way the dialog offers.

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, HeldProvider};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskId, TaskKind, TaskState};
use fusor_supervisor::{RunEnd, TaskRow};
use ratatui::backend::TestBackend;

use crate::Chat;
use crate::app::App;
use crate::panel::tests::{Fx, brief, call, delegate, delegating, fixture, journal, key, report};
use crate::tests::{chat, end, env, has};

fn row(id: u32, state: TaskState) -> TaskRow {
    TaskRow {
        id: TaskId(id),
        title: format!("task {id}"),
        state,
        model: fusor_protocol::ModelRef {
            provider: fusor_protocol::ProviderId::Anthropic,
            model: "claude-haiku-5-5".into(),
        },
        spent: rust_decimal::Decimal::ZERO,
        since: std::time::SystemTime::now(),
        paused: None,
    }
}

fn bare(delegating: bool) -> (App, tokio::sync::mpsc::UnboundedReceiver<crate::UserInput>) {
    let e = env();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        Arc::new(crate::Steering::default()),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        crate::editor::History::load(None),
    );
    a.delegating = delegating;
    (a, rx)
}

fn press(a: &mut App, code: KeyCode) {
    a.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn ctrl(a: &mut App, c: char) {
    a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn command(a: &mut App, line: &str) {
    for c in line.chars() {
        press(a, KeyCode::Char(c));
    }
    press(a, KeyCode::Enter);
}

#[test]
fn quit_with_nothing_live_is_immediate() {
    let (mut a, mut rx) = bare(true);
    command(&mut a, "/quit");
    assert!(a.quit_dialog.is_none());
    assert!(a.quitting);
    assert_eq!(a.end_choice, None);
    assert_eq!(rx.try_recv(), Ok(crate::UserInput::Quit));
}

#[test]
fn clear_with_live_tasks_asks_first() {
    let (mut a, mut rx) = bare(true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    command(&mut a, "/clear");
    assert!(
        !a.quitting && !a.cleared,
        "nothing ends before the person chooses"
    );
    let lines = a.quit_dialog.as_ref().expect("the dialog is open").lines();
    let all = lines.join("\n");
    assert!(all.contains("1 task is still running"), "{all}");
    assert!(all.contains("› Park and quit"), "{all}");
    assert!(all.contains("Wait"), "{all}");
    assert!(all.contains("Cancel the tasks"), "{all}");
    assert!(rx.try_recv().is_err());
    // Park is the default: Enter takes it.
    press(&mut a, KeyCode::Enter);
    assert!(a.quit_dialog.is_none());
    assert!(a.cleared && a.quitting);
    assert_eq!(a.end_choice, Some(RunEnd::Quit));
    assert_eq!(rx.try_recv(), Ok(crate::UserInput::Quit));

    // `/resume` asks the same, and `c` cancels the tasks.
    let (mut a, _rx) = bare(true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    command(&mut a, "/resume");
    assert!(a.quit_dialog.is_some() && !a.resume);
    press(&mut a, KeyCode::Char('c'));
    assert!(a.resume && a.quitting);
    assert_eq!(a.end_choice, Some(RunEnd::Interrupted));
}

#[test]
fn wait_returns_to_the_session() {
    for close in [KeyCode::Esc, KeyCode::Char('w')] {
        let (mut a, mut rx) = bare(true);
        a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
        ctrl(&mut a, 'd');
        assert!(a.quit_dialog.is_some(), "Ctrl+D asks too");
        press(&mut a, close);
        assert!(a.quit_dialog.is_none(), "{close:?}");
        assert!(!a.quitting);
        assert_eq!(a.end_choice, None);
        assert!(rx.try_recv().is_err());
        // The person types again.
        press(&mut a, KeyCode::Char('x'));
        assert_eq!(a.editor.text(), "x");
    }
    // Down to Wait, then Enter, does the same.
    let (mut a, _rx) = bare(true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    command(&mut a, "/quit");
    press(&mut a, KeyCode::Down);
    assert!(
        a.quit_dialog
            .as_ref()
            .unwrap()
            .lines()
            .iter()
            .any(|l| l.starts_with("› Wait"))
    );
    press(&mut a, KeyCode::Enter);
    assert!(a.quit_dialog.is_none() && !a.quitting);
}

#[test]
fn ctrl_c_with_the_quit_dialog_open_goes_to_the_dialog() {
    let (mut a, mut rx) = bare(true);
    a.busy = true;
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    for key in [
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    ] {
        command(&mut a, "/quit");
        assert!(a.quit_dialog.is_some());
        a.on_key(key);
        assert!(!a.interrupting, "{key:?} interrupted the lead");
        assert!(a.quit_dialog.is_none() && !a.quitting);
        assert_eq!(a.end_choice, None);
        assert!(rx.try_recv().is_err());
    }
}

/// A paste while the dialog is open goes to the draft and chooses nothing, even when it
/// holds the dialog's letters; Tab moves the dialog's choice, not the draft.
#[test]
fn a_paste_while_the_dialog_is_open_goes_to_the_draft() {
    let (mut a, mut rx) = bare(true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    command(&mut a, "/quit");
    a.on_paste("c\np @src");
    assert!(a.quit_dialog.is_some(), "the dialog stays open");
    assert!(!a.quitting);
    assert_eq!(a.end_choice, None);
    assert!(rx.try_recv().is_err());
    assert_eq!(a.editor.text(), "c\np @src");
    assert!(!a.files.open(), "a paste opens no file list");
    press(&mut a, KeyCode::Tab);
    assert!(
        a.quit_dialog
            .as_ref()
            .unwrap()
            .lines()
            .iter()
            .any(|l| l.starts_with("› Wait"))
    );
    assert_eq!(a.editor.text(), "c\np @src");
    press(&mut a, KeyCode::Esc);
    assert!(a.quit_dialog.is_none() && !a.quitting);
    assert_eq!(a.editor.text(), "c\np @src");
}

/// While the run ends after Park, a second Ctrl+C switches to Cancel.
#[test]
fn ctrl_c_while_parking_switches_to_cancel() {
    let (mut a, _rx) = bare(true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    command(&mut a, "/quit");
    press(&mut a, KeyCode::Enter);
    assert_eq!(a.end_choice, Some(RunEnd::Quit));
    a.ending = true;
    assert!(
        a.status_line()
            .contains("a merge in progress finishes first")
    );
    ctrl(&mut a, 'c');
    assert_eq!(a.end_choice, Some(RunEnd::Interrupted));
    assert!(a.take_cancel_asked());
    assert!(a.status_line().contains("cancelling the tasks"));
}

/// A message typed while the run ends reaches no one: it is refused, and stays in the
/// editor.
#[test]
fn a_message_typed_while_the_run_ends_stays_in_the_editor() {
    for busy in [false, true] {
        let (mut a, mut rx) = bare(true);
        a.busy = busy;
        a.ending = true;
        command(&mut a, "one more thing");
        assert_eq!(a.editor.text(), "one more thing", "busy {busy}");
        assert_eq!(a.notice.as_deref(), Some("not sent: the session is ending"));
        assert!(a.queued().is_empty());
        assert!(rx.try_recv().is_err());
    }
}

// ---- with a supervisor ----

/// A chat whose lead plans and delegates t1, whose sidekick is held mid-request, then ends
/// its turn: t1 is live and the person may type. `lead_held`: the lead's turn after the
/// delegation is held too, so the lead is still working.
async fn with_live_task(fx: &Fx, lead_held: bool) -> (Chat<TestBackend>, Arc<HeldProvider>) {
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("t1 is looking"), end("noted"), end("noted again")]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("README.md says hello"),
    )]));
    let lead: Arc<dyn fusor_provider::Provider> = if lead_held {
        let held = Arc::new(HeldProvider::new(script));
        held.release();
        held.release();
        held
    } else {
        Arc::new(FakeProvider::new(script))
    };
    let (l, _sup) = delegating(fx, lead, sidekick.clone(), None).await;
    let mut c = chat(l);
    c.send("where is the readme?");
    c.pump_until(|c| c.app.panel.live() == 1 && (lead_held || !c.app.busy))
        .await;
    (c, sidekick)
}

async fn run_to_end(c: Chat<TestBackend>) -> crate::Ended {
    tokio::time::timeout(
        Duration::from_secs(60),
        c.run_loop(futures::stream::pending()),
    )
    .await
    .expect("the chat closes once the run has ended")
}

fn parked_reasons(j: &[JournalEntry]) -> Vec<String> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Parked {
                task: TaskId(1),
                reason,
            } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn park_and_quit_parks_live_tasks_and_exits_seven() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, false).await;
    let sup = c.sup.clone().unwrap();
    c.send("/quit");
    assert!(
        c.live_region().contains("› Park and quit"),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::Enter));
    let ended = run_to_end(c).await;
    let report = ended.report.expect("the supervisor ended the run");
    assert_eq!(report.parked, [TaskId(1)]);
    assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert_eq!(parked_reasons(&journal(&fx, &sup)), ["user_quit"]);
    assert_eq!(ended.code, 7);
}

/// Park t1, then open another session in the same project.
#[tokio::test(flavor = "multi_thread")]
async fn parked_work_is_shown_after_clear() {
    for cmd in ["/clear", "/resume"] {
        let fx = fixture();
        let (mut c, _side) = with_live_task(&fx, false).await;
        c.send(cmd);
        assert!(c.app.quit_dialog.is_some());
        c.on_event(key(KeyCode::Char('p')));
        let ended = run_to_end(c).await;
        assert_eq!(ended.cleared, cmd == "/clear");
        assert_eq!(ended.resume, cmd == "/resume");
        assert_eq!(ended.report.as_ref().unwrap().parked, [TaskId(1)]);

        let mut pending = super::PendingWork::default();
        pending.remember(ended.id, fx.store.clone(), ended.report.as_ref());
        let fake = Arc::new(FakeProvider::default());
        let (launch, _) = delegating(&fx, fake.clone(), fake, None).await;
        let mut next = chat(launch);
        pending.show(next.id, &mut next.app);
        next.draw().unwrap();
        let lines = next.committed().join("");
        assert!(lines.contains("t1 parked"), "{lines}");
        assert!(
            lines.contains(&format!("fusor --resume {}", ended.id)),
            "{lines}"
        );
        assert_eq!(next.quit().await.code, 0);
        assert!(pending.needs_you());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_cancels_live_tasks() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, false).await;
    let sup = c.sup.clone().unwrap();
    c.send("/quit");
    c.on_event(key(KeyCode::Char('c')));
    let ended = run_to_end(c).await;
    let report = ended.report.expect("the supervisor ended the run");
    assert!(report.parked.is_empty(), "{report:?}");
    assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(journal(&fx, &sup).iter().any(|e| matches!(
        e,
        JournalEntry::Cancelled { task: TaskId(1), reason } if reason == "interrupted"
    )));
    assert_eq!(ended.code, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_the_lead_is_busy_interrupts_it_and_cancels_the_tasks() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, true).await;
    let sup = c.sup.clone().unwrap();
    // The lead's provider holds the stream after this first delta. Never release it.
    c.pump_until(|c| c.live_region().contains("t1 is looking"))
        .await;
    c.send("/quit");
    c.on_event(key(KeyCode::Char('c')));
    assert!(c.app.interrupting, "Cancel must stop the lead's turn now");
    let ended = run_to_end(c).await;
    assert_eq!(ended.outcome, Some(fusor_agent::TurnOutcome::Interrupted));
    assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert_eq!(ended.code, 0);
}

/// Park is chosen while the lead still works; a second Ctrl+C switches to Cancel, and the
/// lead's turn is interrupted so the session ends now.
#[tokio::test(flavor = "multi_thread")]
async fn second_ctrl_c_while_parking_cancels() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, true).await;
    let sup = c.sup.clone().unwrap();
    assert!(c.app.busy);
    c.send("/quit");
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.end_choice, Some(RunEnd::Quit));
    c.on_event(crossterm::event::Event::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    let ended = run_to_end(c).await;
    assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(parked_reasons(&journal(&fx, &sup)).is_empty());
    assert!(ended.report.is_some_and(|r| r.parked.is_empty()));
}

/// The key and Park's report can both be ready on the same pass through the chat loop.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_as_park_finishes_waits_for_cancellation() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, false).await;
    let sup = c.sup.clone().unwrap();
    c.send("/quit");
    c.on_event(key(KeyCode::Enter));
    let joined = (&mut c.session).await;
    let report = c.end_run(&joined).unwrap().await.unwrap();
    assert_eq!(report.parked, [TaskId(1)]);
    // The loop takes the key before it collects the ready report.
    c.on_event(crossterm::event::Event::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    let ended = c.finish(joined.unwrap(), false, Some(report)).await;
    assert_eq!(ended.code, 0);
    assert_eq!(sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(ended.report.unwrap().parked.is_empty());
}

/// The dialog draws in the live region with the panel's row above the editor.
#[tokio::test(flavor = "multi_thread")]
async fn the_dialog_shows_in_the_live_region() {
    let fx = fixture();
    let (mut c, _side) = with_live_task(&fx, false).await;
    c.send("/quit");
    let shown = c.live_region();
    for part in [
        "1 task is still running",
        "› Park and quit",
        "Wait",
        "Cancel the tasks",
        "Enter chooses",
    ] {
        assert!(shown.contains(part), "{part} in\n{shown}");
    }
    assert!(has(&[shown], "t1  "));
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    assert!(!c.live_region().contains("Park and quit"));
    c.send("/quit");
    c.on_event(key(KeyCode::Char('c')));
    run_to_end(c).await;
}
