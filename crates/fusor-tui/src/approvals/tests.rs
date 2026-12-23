//! Approval prompts, answered by keys on a test terminal.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{Answer, Answered, ApprovalRequest, Approver, Asker, FakeProvider};
use fusor_policy::GrantScope;
use fusor_protocol::journal::AnswerSource;
use fusor_protocol::task::TaskId;
use fusor_protocol::{AskClass, ContentBlock, StopReason};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use super::*;
use crate::app::PromptInput;
use crate::tests::{chat, end, env, has, launch, turn};

fn bash(id: &str, cmd: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "Bash".into(),
        input: json!({"command": cmd}),
        extra: Map::new(),
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn req(tool: &str, input: Value, asker: Asker) -> ApprovalRequest {
    ApprovalRequest {
        tool: tool.into(),
        input,
        cwd: PathBuf::from("/repo"),
        reason: "it changes files".into(),
        asker,
        class: AskClass::Person,
    }
}

/// The tool results the model got in the request after the one at `n`.
fn results(fake: &FakeProvider, n: usize) -> Vec<(String, bool)> {
    let reqs = fake.requests();
    let last = reqs[n].messages.last().unwrap();
    last.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((format!("{content:?}"), *is_error)),
            _ => None,
        })
        .collect()
}

/// Asks `approver` for `r` on its own task, which returns the answer.
fn ask(approver: &Arc<dyn Approver>, r: ApprovalRequest) -> JoinHandle<Answered> {
    let a = approver.clone();
    tokio::spawn(async move { a.ask(r).await })
}

fn cmd(c: &str) -> ApprovalRequest {
    req("Bash", json!({"command": c}), Asker::Lead)
}

#[test]
fn a_lead_ask_does_not_swallow_a_scouts_reason_for_the_same_command() {
    let mut queue = ApprovalQueue::default();
    let (first, _lead) = oneshot::channel();
    let (second, _scout) = oneshot::channel();
    queue.push(cmd("tail live.log"), first);
    let mut scout = sidekick("tail live.log", 3);
    scout.reason = "Live scout t3 in /repo. Ask before reading logs.".into();
    queue.push(scout.clone(), second);
    assert_eq!(queue.position(), Some((1, 2)));
    queue.answer(Answer::Yes);
    assert_eq!(queue.current().unwrap().reason, scout.reason);
}

#[tokio::test]
async fn bash_ask_answered_yes_runs() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![bash("b1", "touch made.txt")], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("make it");
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // The message was just sent: the prompt takes its keys once the person pauses.
    c.app.pause();
    let shown = c.live_region();
    assert!(
        shown.contains("Allow Bash?")
            && shown.contains("lead")
            && shown.contains("touch made.txt")
            && shown.contains("why:")
            // The path, which has no spaces here, may wrap.
            && shown
                .split_whitespace()
                .collect::<String>()
                .contains(&format!("in:{}", e.root.display()))
            && shown.contains("[a] yes, don't ask again"),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::Char('y')));
    c.idle().await;
    assert!(e.root.join("made.txt").exists());
    let r = results(&fake, 1);
    assert!(!r[0].1, "the command ran: {r:?}");
    assert!(
        has(&c.committed(), "✓ Bash(touch made.txt) · "),
        "{}",
        c.screen()
    );
    c.quit().await;
}

#[tokio::test]
async fn no_with_comment_reaches_the_model() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![bash("b1", "make test")], StopReason::ToolUse),
        end("ok"),
    ]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("test it");
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // The message was just sent: the prompt takes its keys once the person pauses.
    c.app.pause();
    c.on_event(key(KeyCode::Char('n')));
    // `n` picks No, which Enter sends; Tab adds a comment to it first.
    assert!(c.app.approvals.current().is_some());
    c.on_event(key(KeyCode::Tab));
    c.type_str("use cargo");
    c.draw().unwrap();
    assert!(c.live_region().contains("use cargo"), "{}", c.screen());
    c.on_event(key(KeyCode::Enter));
    c.idle().await;
    let r = results(&fake, 1);
    assert!(r[0].1 && r[0].0.contains("use cargo"), "{r:?}");
    c.quit().await;
}

#[tokio::test]
async fn yes_rule_stops_the_second_ask() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![bash("b1", "touch granted.txt")], StopReason::ToolUse),
        turn(vec![bash("b2", "touch granted.txt")], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("twice");
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // The message was just sent: the prompt takes its keys once the person pauses.
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    c.idle().await;
    assert!(c.app.approvals.is_empty());
    assert_eq!(fake.requests().len(), 3);
    assert!(!results(&fake, 2)[0].1, "the second ran unasked");
    c.quit().await;
}

#[tokio::test]
async fn queue_counts_and_shows_oldest_first() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let asks: Vec<_> = ["echo one", "echo two", "echo three"]
        .into_iter()
        .map(|s| ask(&approver, cmd(s)))
        .collect();
    c.pump_until(|c| c.app.approvals.position() == Some((1, 3)))
        .await;
    let shown = c.live_region();
    assert!(
        shown.contains("1 of 3") && shown.contains("echo one"),
        "{shown}"
    );
    c.on_event(key(KeyCode::Char('y')));
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("2 of 3") && shown.contains("echo two"),
        "{shown}"
    );
    // Each prompt the queue moves on to waits for a pause.
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    for a in asks {
        assert_eq!(a.await.unwrap().answer, Answer::Yes);
    }
    assert!(c.app.approvals.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn identical_pending_asks_are_answered_once() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let first = ask(&approver, cmd("cargo build"));
    let second = ask(
        &approver,
        req(
            "Bash",
            json!({"command": "cargo build"}),
            Asker::Sidekick {
                task: TaskId(3),
                model: "m".into(),
            },
        ),
    );
    // Both arrive; the second joins the first.
    c.pump_until(|c| c.app.approvals.waiting() == 2).await;
    assert_eq!(c.app.approvals.position(), Some((1, 1)));
    c.on_event(key(KeyCode::Char('y')));
    for a in [first, second] {
        assert_eq!(
            a.await.unwrap(),
            Answered {
                answer: Answer::Yes,
                source: AnswerSource::User
            }
        );
    }
    assert!(c.app.approvals.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn closed_ask_is_withdrawn() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let gone = ask(&approver, cmd("echo gone"));
    let stays = ask(&approver, cmd("echo stays"));
    c.pump_until(|c| c.app.approvals.position() == Some((1, 2)))
        .await;
    // The first asker stops waiting, as a cancelled session's ask does.
    gone.abort();
    let _ = gone.await;
    c.pump_until(|c| c.app.approvals.position() == Some((1, 1)))
        .await;
    assert!(c.live_region().contains("echo stays"), "{}", c.screen());
    // It waits for a pause: a key pressed now may be meant for the one withdrawn.
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(stays.await.unwrap().answer, Answer::Yes);
    c.quit().await;
}

#[tokio::test]
async fn esc_denies_only_the_prompt_on_screen() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let first = ask(&approver, cmd("echo one"));
    let second = ask(&approver, cmd("echo two"));
    c.pump_until(|c| c.app.approvals.position() == Some((1, 2)))
        .await;
    c.on_event(key(KeyCode::Esc));
    assert_eq!(
        first.await.unwrap(),
        Answered {
            answer: Answer::No { comment: None },
            source: AnswerSource::User
        }
    );
    c.draw().unwrap();
    assert!(c.live_region().contains("2 of 2"), "{}", c.screen());
    assert!(c.live_region().contains("echo two"), "{}", c.screen());
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(second.await.unwrap().answer, Answer::Yes);
    c.quit().await;
}

#[test]
fn lasting_choice_offered_only_for_bash() {
    assert_eq!(lasting_choice(&cmd("ls")), Some(GrantScope::Session));
    let task = req(
        "Bash",
        json!({"command": "ls"}),
        Asker::Sidekick {
            task: TaskId(3),
            model: "m".into(),
        },
    );
    assert_eq!(lasting_choice(&task), Some(GrantScope::Task(TaskId(3))));
    let write = req("Write", json!({"file_path": "/repo/a"}), Asker::Lead);
    assert_eq!(lasting_choice(&write), None);
    assert_eq!(asker_label(&task.asker), "t3 · m");
    assert_eq!(
        asker_label(&Asker::Runtime { task: TaskId(3) }),
        "runtime · t3"
    );
}

#[tokio::test]
async fn a_write_ask_offers_no_lasting_choice() {
    let e = env();
    fs::create_dir_all(&e.root).unwrap();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let w = ask(
        &approver,
        req("Write", json!({"file_path": "/repo/a.txt"}), Asker::Lead),
    );
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    assert!(!c.live_region().contains("[a]"), "{}", c.screen());
    // `a` does nothing here.
    c.on_event(key(KeyCode::Char('a')));
    assert!(c.app.approvals.current().is_some());
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(w.await.unwrap().answer, Answer::Yes);
    c.quit().await;
}

#[test]
fn bell_rings_only_after_five_quiet_seconds() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    assert!(quiet_long_enough(None, now));
    assert!(!quiet_long_enough(Some(now - Duration::from_secs(1)), now));
    assert!(quiet_long_enough(Some(now - Duration::from_secs(5)), now));
}

#[tokio::test]
async fn a_tall_prompt_is_written_in_full_above() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let long: Vec<String> = (1..=8).map(|i| format!("echo line{i}")).collect();
    let a = ask(&approver, cmd(&long.join("\n")));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // Nobody had typed yet, so the new prompt rings the bell (a test terminal never rings).
    assert!(c.app.bell);
    let above = c.committed();
    for l in &long {
        assert!(has(&above, l), "{}", c.screen());
    }
    let live = c.live_region();
    assert!(
        live.contains("1 of 1") && live.contains("shown in full above") && live.contains("[y]"),
        "{live}"
    );
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(a.await.unwrap().answer, Answer::Yes);
    c.quit().await;
}

#[tokio::test]
async fn no_bell_while_the_person_is_typing() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    c.type_str("draft");
    let a = ask(&approver, cmd("echo hi"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    assert!(!c.app.bell);
    // After a pause the prompt has the keys; the draft waits in the editor.
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(a.await.unwrap().answer, Answer::Yes);
    assert_eq!(c.app.editor.text(), "draft");
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn a_prompt_that_appears_mid_typing_waits_for_a_pause() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    c.type_str("add ");
    let a = ask(&approver, cmd("rm -rf build"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    assert!(
        c.live_region().contains("keys active in a moment"),
        "{}",
        c.screen()
    );
    // The next keys were meant for the draft: they go there, and answer nothing.
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Enter));
    assert!(c.app.approvals.current().is_some());
    assert!(!a.is_finished());
    assert_eq!(c.app.editor.text(), "add a");
    // Once the person pauses, the keys answer the prompt.
    c.app.pause();
    c.draw().unwrap();
    assert!(
        !c.live_region().contains("keys active in a moment"),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(a.await.unwrap().answer, Answer::Yes);
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

/// The window changes size, so the next draws wait.
fn resized(c: &mut crate::Chat<ratatui::backend::TestBackend>) {
    c.on_event(Event::Resize(80, 30));
    assert!(c.redraw(&mut 0), "the draw waits");
}

#[tokio::test]
async fn a_prompt_not_yet_drawn_takes_no_answer() {
    for code in [KeyCode::Char('y'), KeyCode::Char('a')] {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
        c.draw().unwrap();
        resized(&mut c);
        let (tx, mut answer) = oneshot::channel();
        c.on_request(cmd("rm -rf build"), tx);
        assert!(c.redraw(&mut 0));
        c.on_event(key(code));
        assert!(answer.try_recv().is_err(), "{code:?}");
        // It went to the draft, and the prompt waits for a pause as if the person was typing.
        assert_eq!(c.app.editor.take().chars().count(), 1);
        c.draw().unwrap();
        assert!(c.live_region().contains("rm -rf build"));
        c.on_event(key(code));
        assert!(answer.try_recv().is_err(), "{code:?}");
        c.app.editor.take();
        c.app.pause();
        c.on_event(key(code));
        assert!(answer.try_recv().is_ok(), "{code:?}");
        c.quit().await;
    }
}

#[tokio::test]
async fn a_key_for_a_withdrawn_prompt_does_not_answer_the_next_one_undrawn() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let (gone, waiter) = oneshot::channel();
    let (tx, mut next) = oneshot::channel();
    c.on_request(cmd("echo gone"), gone);
    c.on_request(cmd("echo next"), tx);
    c.draw().unwrap();
    resized(&mut c);
    drop(waiter);
    assert!(c.app.withdraw());
    assert!(c.redraw(&mut 0));
    assert!(c.live_region().contains("echo gone"));
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_err());
    assert_eq!(c.app.editor.take(), "y");
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_ok());
    c.quit().await;
}

// The next prompt is drawn before the key arrives. The person had not typed for a while.
#[tokio::test]
async fn a_late_key_for_a_withdrawn_prompt_does_not_answer_the_next_one() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let (gone, waiter) = oneshot::channel();
    let (tx, mut next) = oneshot::channel();
    c.on_request(cmd("echo gone"), gone);
    c.on_request(cmd("echo next"), tx);
    c.draw().unwrap();
    drop(waiter);
    assert!(c.app.withdraw());
    c.draw().unwrap();
    assert!(c.live_region().contains("echo next"));
    assert!(c.live_region().contains("keys active in a moment"));
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_err());
    assert_eq!(c.app.editor.take(), "y");
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_ok());
    c.quit().await;
}

// The second `y` of a doubled one comes after the next prompt was drawn.
#[tokio::test]
async fn a_doubled_answer_does_not_answer_the_next_prompt_once_drawn() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let (tx, mut first) = oneshot::channel();
    c.on_request(cmd("echo first"), tx);
    let (tx, mut next) = oneshot::channel();
    c.on_request(cmd("echo next"), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('y')));
    assert!(first.try_recv().is_ok());
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_err());
    c.app.editor.take();
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('n')));
    c.on_event(key(KeyCode::Enter));
    assert!(next.try_recv().is_ok());
    c.quit().await;
}

// The size changes under a prompt the person has read: the answer is still theirs to give,
// and what they typed of it stays.
#[tokio::test]
async fn a_resize_under_a_drawn_prompt_keeps_its_half_typed_answer() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(cmd("rm -rf build"), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.type_str("not ");
    resized(&mut c);
    c.type_str("that ");
    c.draw().unwrap();
    c.type_str("one");
    assert!(c.app.editor.is_empty());
    c.on_event(key(KeyCode::Enter));
    let comment = Some("not that one".to_owned());
    assert_eq!(answer.try_recv().unwrap().answer, Answer::No { comment });
    c.quit().await;
}

#[tokio::test]
async fn a_withdrawn_prompt_takes_its_comment_with_it() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let gone = ask(&approver, cmd("echo gone"));
    let stays = ask(&approver, cmd("echo stays"));
    c.pump_until(|c| c.app.approvals.position() == Some((1, 2)))
        .await;
    c.on_event(key(KeyCode::Char('n')));
    c.on_event(key(KeyCode::Tab));
    c.type_str("not that one");
    gone.abort();
    let _ = gone.await;
    c.pump_until(|c| c.app.approvals.position() == Some((1, 1)))
        .await;
    assert_eq!(c.app.prompt, PromptInput::Choosing);
    assert!(c.app.editor.is_empty(), "the comment is not a draft");
    // The person was typing when the new prompt took its place, so it waits for a pause.
    c.on_event(key(KeyCode::Char('y')));
    assert!(!stays.is_finished());
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(stays.await.unwrap().answer, Answer::Yes);
    assert_eq!(c.app.editor.text(), "y");
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn a_paste_over_a_prompt_goes_into_the_draft() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let a = ask(&approver, cmd("echo hi"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.on_event(Event::Paste("kept for later".into()));
    assert_eq!(c.app.editor.text(), "kept for later");
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(a.await.unwrap().answer, Answer::Yes);
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn a_long_comment_scrolls_sideways() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let a = ask(&approver, cmd("echo hi"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.on_event(key(KeyCode::Tab));
    let long = format!("{} the end", "x".repeat(200));
    c.type_str(&long);
    c.draw().unwrap();
    assert!(c.live_region().contains("x the end"), "{}", c.screen());
    c.on_event(key(KeyCode::Enter));
    assert_eq!(
        a.await.unwrap().answer,
        Answer::No {
            comment: Some(long)
        }
    );
    c.quit().await;
}

#[tokio::test]
async fn a_paste_counts_as_typing_when_a_prompt_appears() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    c.on_event(Event::Paste("rename the ".into()));
    let a = ask(&approver, cmd("rm -rf build"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // The next key was meant for the pasted draft: it goes there, and answers nothing.
    c.on_event(key(KeyCode::Char('a')));
    assert!(!a.is_finished());
    assert_eq!(c.app.editor.text(), "rename the a");
    // A paste while the prompt waits for a pause goes into the draft too.
    c.on_event(Event::Paste("pp".into()));
    assert_eq!(c.app.editor.text(), "rename the app");
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(a.await.unwrap().answer, Answer::Yes);
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn the_next_queued_prompt_waits_for_a_pause() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let first = ask(&approver, cmd("echo one"));
    let second = ask(&approver, cmd("echo two"));
    c.pump_until(|c| c.app.approvals.position() == Some((1, 2)))
        .await;
    // A held `y` answers the prompt on screen only; the next one waits for a pause.
    c.on_event(key(KeyCode::Char('y')));
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(first.await.unwrap().answer, Answer::Yes);
    assert!(!second.is_finished());
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(second.await.unwrap().answer, Answer::Yes);
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn a_refused_comment_says_why_beside_the_prompt() {
    let e = env();
    let secret = ["fake-known-", "value-3b9f01aa"].concat();
    let scanner = Arc::new(fusor_secrets::Scanner::new(
        fusor_secrets::KnownSecrets::from_env(
            &std::collections::BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
            &[],
        ),
    ));
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), Some(scanner));
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    let a = ask(&approver, cmd("echo hi"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.on_event(key(KeyCode::Tab));
    c.type_str(&format!("use {secret}"));
    c.on_event(key(KeyCode::Enter));
    assert!(!a.is_finished());
    c.draw().unwrap();
    let live = c.live_region();
    assert!(
        live.contains("not sent:") && live.contains("MY_SECRET_TOKEN"),
        "{}",
        c.screen()
    );
    assert!(live.contains("no, because:"), "{}", c.screen());
    c.on_event(key(KeyCode::Esc));
    c.on_event(key(KeyCode::Esc));
    assert_eq!(a.await.unwrap().answer, Answer::No { comment: None });
    c.quit().await;
}

#[tokio::test]
async fn a_refusal_notice_never_pushes_the_heading_out() {
    let e = env();
    let secret = ["fake-known-", "value-3b9f01aa"].concat();
    let scanner = Arc::new(fusor_secrets::Scanner::new(
        fusor_secrets::KnownSecrets::from_env(
            &std::collections::BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
            &[],
        ),
    ));
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), Some(scanner));
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    // Fits the live region by itself: heading, two command lines, why and where.
    let a = ask(&approver, cmd("echo one\necho two"));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.on_event(key(KeyCode::Tab));
    c.type_str(&format!("use {secret} {}", "x".repeat(80)));
    c.on_event(key(KeyCode::Enter));
    c.draw().unwrap();
    let live = c.live_region();
    assert!(live.contains("Allow Bash?"), "{}", c.screen());
    assert!(live.contains("not sent:"), "{}", c.screen());
    assert!(live.contains("no, because:"), "{}", c.screen());
    // The command, if it no longer fits, is written in full above.
    assert!(
        live.contains("echo one") || has(&c.committed(), "echo one"),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::Esc));
    c.on_event(key(KeyCode::Esc));
    assert_eq!(a.await.unwrap().answer, Answer::No { comment: None });
    c.quit().await;
}

fn sidekick(c: &str, task: u32) -> ApprovalRequest {
    req(
        "Bash",
        json!({"command": c}),
        Asker::Sidekick {
            task: TaskId(task),
            model: "claude-haiku-5-5".into(),
        },
    )
}

fn yes_rule(scope: GrantScope) -> Answered {
    Answered {
        answer: Answer::YesRule { scope },
        source: AnswerSource::User,
    }
}

#[tokio::test]
async fn merged_asks_from_different_askers_each_get_their_own_scope() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    // The lead asks first, then t3 asks the same.
    let lead = ask(&approver, cmd("cargo build"));
    c.pump_until(|c| c.app.approvals.waiting() == 1).await;
    let task = ask(&approver, sidekick("cargo build", 3));
    c.pump_until(|c| c.app.approvals.waiting() == 2).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    // The lead's grant is the session's; t3's is its own task's.
    assert_eq!(lead.await.unwrap(), yes_rule(GrantScope::Session));
    assert_eq!(task.await.unwrap(), yes_rule(GrantScope::Task(TaskId(3))));
    c.quit().await;
}

#[tokio::test]
async fn sidekick_ask_offers_task_and_session_scopes() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    // A sidekick's lasting choice is its task by default.
    let first = ask(&approver, sidekick("cargo test", 2));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    let shown = c.live_region();
    assert!(shown.contains("t2 · claude-haiku-5-5"), "{shown}");
    assert!(shown.contains("don't ask again in t2"), "{shown}");
    c.on_event(key(KeyCode::Char('a')));
    c.draw().unwrap();
    // `a` picks the choice; Enter sends it for the task.
    assert!(c.app.approvals.current().is_some());
    let shown = c.live_region();
    assert!(shown.contains("Tab"), "{shown}");
    assert!(
        shown.contains("● in t2") && shown.contains("○ all tasks this session"),
        "{shown}"
    );
    c.on_event(key(KeyCode::Enter));
    assert_eq!(first.await.unwrap(), yes_rule(GrantScope::Task(TaskId(2))));

    // Tab switches it to every task of the session.
    let second = ask(&approver, sidekick("cargo doc", 2));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("○ in t2") && shown.contains("● all tasks this session"),
        "{shown}"
    );
    c.on_event(key(KeyCode::Enter));
    assert_eq!(second.await.unwrap(), yes_rule(GrantScope::Session));

    // Esc goes back to the choices, and nothing is answered.
    let third = ask(&approver, sidekick("cargo fmt", 2));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Esc));
    assert_eq!(c.app.prompt, PromptInput::Choosing);
    assert!(!third.is_finished());
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(third.await.unwrap().answer, Answer::Yes);
    c.quit().await;
}

/// A GPT sidekick's `apply_patch` prompt names the file it changes, as an `Edit`'s does,
/// not the call's input with its whole diff.
#[test]
fn apply_patch_prompt_names_its_file() {
    let input = json!({"type": "update_file", "path": "src/a.rs", "diff": "@@\n-a\n+b\n"});
    let r = req(
        "apply_patch",
        input,
        Asker::Sidekick {
            task: fusor_protocol::task::TaskId(1),
            model: "gpt-5.5".into(),
        },
    );
    assert_eq!(subject(&r), "src/a.rs");
}
