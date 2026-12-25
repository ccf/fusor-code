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
        details: fusor_agent::ApprovalDetails {
            coverage: if tool == "Bash" {
                fusor_agent::ApprovalCoverage::All
            } else {
                Default::default()
            },
            ..Default::default()
        },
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
    let joined = shown
        .replace('▌', "")
        .split_whitespace()
        .collect::<String>();
    assert!(
        shown.contains("The lead wants to run a command")
            && shown.contains("touch made.txt")
            && shown.contains("Why")
            && joined.contains(&format!("Folder{}", e.root.display()))
            && shown.contains("a    Yes, and stop asking about this command this session"),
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
    c.on_event(key(KeyCode::Tab));
    assert!(c.app.approvals.current().is_some());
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
    c.app.pause();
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
    assert_eq!(c.app.approvals.position(), Some((2, 2)));
    assert!(!c.live_region().contains("2 of 2"), "{}", c.screen());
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
    assert!(!c.live_region().contains("▌ a "), "{}", c.screen());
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
    let long: Vec<String> = (1..=40).map(|i| format!("echo line{i}")).collect();
    let a = ask(&approver, cmd(&long.join("\n")));
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    // Nobody had typed yet, so the new prompt rings the bell (a test terminal never rings).
    assert!(c.app.bell);
    let above = c.committed();
    for line in &long {
        assert!(above.contains(&format!("▌   {line}")), "{}", c.screen());
    }
    let live = c.live_region();
    assert!(
        !live.contains("1 of 1") && live.contains("shown in full above") && live.contains("▌ y "),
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
    c.draw().unwrap();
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
    c.draw().unwrap();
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
    assert!(c.app.editor.is_empty());
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('y')));
    assert!(next.try_recv().is_err());
    assert_eq!(c.app.editor.take(), "y");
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
    assert_eq!(
        next.try_recv().unwrap().answer,
        Answer::No { comment: None }
    );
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
    c.draw().unwrap();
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
    c.draw().unwrap();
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
    c.draw().unwrap();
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
    c.draw().unwrap();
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
    assert!(live.contains("No, because:"), "{}", c.screen());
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
    assert!(
        live.contains("The lead wants to run a command"),
        "{}",
        c.screen()
    );
    assert!(live.contains("not sent:"), "{}", c.screen());
    assert!(live.contains("No, because:"), "{}", c.screen());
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

#[test]
fn sidekick_cards_keep_the_same_literal_title_and_scan_as_the_task_list() {
    let (mut app, _rx) = crate::tests::app(&env());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard  moonlight");
    app.scanner = Some(scanner);
    let mut task = crate::panel::tests::row(1, fusor_protocol::task::TaskState::Running);
    task.title = "Re\u{202e}ad  [1].rs  orchard  moonlight".into();
    app.on_tasks(vec![task], vec![]);
    let (tx, _answer) = oneshot::channel();
    app.on_request(sidekick("make lint", 1), tx);
    let card = app.card().unwrap();
    let (_, task) = card.facts.iter().find(|(name, _)| *name == "Task").unwrap();
    assert!(
        task.to_string()
            .ends_with(" · Read  [1].rs  [redacted: TEST]"),
        "{task}"
    );
}

#[test]
fn delegation_cards_scan_literals_before_json_escaping_without_changing_the_request() {
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard\"  moonlight");
    scanner.learn("SHOWN", "orchard?moonlight");
    for request in [
        req(
            "Merge",
            json!({"task":"t1", "paths":["[1]  orchard\"  moonlight.rs", "orchard\u{202e}moonlight"]}),
            Asker::Runtime { task: TaskId(1) },
        ),
        req(
            "Plan",
            json!({"action":"retract", "step":"s1", "reason":"[1]  orchard\"  moonlight"}),
            Asker::Lead,
        ),
    ] {
        let (mut app, _rx) = crate::tests::app(&env());
        app.scanner = Some(scanner.clone());
        let (tx, _answer) = oneshot::channel();
        app.on_request(request.clone(), tx);
        let card = app.card().unwrap();
        let line = if request.tool == "Merge" {
            assert!(card.command.is_empty());
            let facts = card
                .facts
                .iter()
                .map(|(_, row)| row.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(facts.contains("[redacted: SHOWN]"), "{facts}");
            app.announce_prompt(80, false);
            let preview = app.transcript.take_pending();
            assert_eq!(preview.len(), 2);
            assert!(preview[0].text.contains("[1]  [redacted: TEST]"));
            assert!(preview[1].text.contains("[redacted: SHOWN]"));
            facts
        } else {
            card.command[0].to_string()
        };
        assert!(line.contains("[1]  [redacted: TEST]"), "{line}");
        assert_eq!(app.approvals.current(), Some(&request));
    }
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
    assert!(shown.contains("t2 · Haiku 5.5"), "{shown}");
    assert!(
        shown.contains("stop asking about this command. You choose where."),
        "{shown}"
    );
    c.on_event(key(KeyCode::Char('a')));
    c.draw().unwrap();
    // `a` picks the choice; Enter sends it for the task.
    assert!(c.app.approvals.current().is_some());
    let shown = c.live_region();
    assert!(shown.contains("Tab"), "{shown}");
    assert!(
        shown.contains("❯ in t2 only") && shown.contains("▌   everywhere in this session"),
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
        shown.contains("▌   in t2 only") && shown.contains("❯ everywhere in this session"),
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

#[tokio::test]
async fn refusal_is_immediate_but_only_for_a_drawn_and_settled_card() {
    for code in [
        KeyCode::Char('n'),
        KeyCode::Char('N'),
        KeyCode::Esc,
        KeyCode::Tab,
    ] {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        let (tx, mut answer) = oneshot::channel();
        c.on_request(cmd("make lint"), tx);
        c.on_event(key(code));
        assert!(answer.try_recv().is_err());
        assert_eq!(c.app.prompt, PromptInput::Choosing);
        c.draw().unwrap();
        c.on_event(key(code));
        assert!(answer.try_recv().is_err());
        assert_eq!(c.app.prompt, PromptInput::Choosing);
        c.app.editor.take();
        c.app.pause();
        c.on_event(key(code));
        if code == KeyCode::Tab {
            c.draw().unwrap();
            let live = c.live_region();
            assert!(
                live.contains("No, because:") && !live.contains("Folder"),
                "{live}"
            );
            c.on_event(key(KeyCode::Esc));
            assert_eq!(c.app.prompt, PromptInput::Choosing);
            assert!(answer.try_recv().is_err());
            c.on_event(key(KeyCode::Char('n')));
        }
        assert_eq!(
            answer.try_recv().unwrap().answer,
            Answer::No { comment: None }
        );
        c.quit().await;
    }
}

#[tokio::test]
async fn the_command_card_explains_what_will_still_ask_at_both_widths() {
    for (width, height) in [(100, 30), (60, 30), (100, 14), (60, 14)] {
        let e = env();
        let command =
            "git push origin retry-backoff && ./deploy.sh --env staging --region eu-west-1 --wait";
        let fake = Arc::new(FakeProvider::new(vec![
            turn(vec![bash("b1", command)], StopReason::ToolUse),
            end("done"),
        ]));
        let mut c = crate::tests::chat_sized(launch(&e, fake, None), width, height);
        c.send("deploy");
        c.pump_until(|c| c.app.approvals.current().is_some()).await;
        c.app.pause();
        c.draw().unwrap();
        let live = c.live_region();
        assert!(live.contains("▌ The lead wants to run a command"), "{live}");
        let all = c
            .screen()
            .replace('▌', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for part in [
            "git push origin retry-backoff &&",
            "./deploy.sh --env staging",
            "git push always asks first.",
            "Folder",
        ] {
            assert!(all.contains(part), "missing {part} in {all}");
        }
        assert!(!live.contains("1 of 1"));
        if height == 30 {
            assert!(live.contains("▌   ./deploy.sh"), "{live}");
            assert!(all.contains("Yes, run the whole line once"), "{all}");
            assert!(
                all.contains("this ./deploy.sh command this session. git push still asks."),
                "{all}"
            );
            assert!(live.contains("▌ n    No"));
            assert!(live.contains("▌ Tab  No, and say why"));
        } else {
            assert!(all.contains("y yes, once") && all.contains("n no"), "{all}");
        }
        c.on_event(key(KeyCode::Esc));
        c.idle().await;
        c.quit().await;
    }
}

#[tokio::test]
async fn card_text_keeps_line_breaks_but_never_terminal_or_direction_controls() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let mut request = sidekick("printf 'one && two' && make\necho \u{202e}abc\x1b[35m", 1);
    request.cwd = "/tmp/\n\x1b[33mtail".into();
    request.reason = "reason\u{2067}with\rcontrols".into();
    let (tx, _answer) = oneshot::channel();
    c.on_request(request, tx);
    c.draw().unwrap();
    let live = c.live_region();
    // The policy rejects ESC anywhere in a command. No parser-confirmed
    // break exists here, but the explicit newline must still survive.
    assert!(
        live.contains("▌   printf 'one && two' && make\n▌   echo ?abc?[35m"),
        "{live}"
    );
    assert!(live.contains("reason?with?controls"), "{live}");
    assert!(live.contains("/tmp/??[33mtail"), "{live}");
    c.on_event(key(KeyCode::Esc));
    c.quit().await;
}

#[tokio::test]
async fn a_standing_rule_that_asks_never_promises_a_session_grant() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![bash("b1", "touch first")], StopReason::ToolUse),
        turn(vec![bash("b2", "touch first")], StopReason::ToolUse),
        end("done"),
    ]));
    let mut l = launch(&e, fake, None);
    l.deps.policy.ask.push(
        fusor_policy::parse_rule(
            "Bash(touch *)",
            fusor_config::RuleOrigin {
                scope: fusor_config::Scope::FusorUser,
                base_dir: e.base.clone(),
            },
        )
        .unwrap(),
    );
    let mut c = chat(l);
    c.send("twice");
    for _ in 0..2 {
        c.pump_until(|c| c.app.approvals.current().is_some()).await;
        c.app.pause();
        let live = c.live_region();
        assert!(
            live.contains("Your rule Bash(touch *) asks about touch."),
            "{live}"
        );
        assert!(!live.contains("stop asking"));
        c.on_event(key(KeyCode::Char('a')));
        assert!(c.app.approvals.current().is_some());
        c.on_event(key(KeyCode::Char('y')));
    }
    c.idle().await;
    assert!(e.root.join("first").exists());
    c.quit().await;
}

#[test]
fn only_the_proven_command_is_underlined_and_its_operator_stays_plain() {
    use ratatui::style::Modifier;
    for (text, part, rows, underlined) in [
        (
            "echo 'a && b' && make lint",
            Some(1),
            vec!["echo 'a && b' &&", "make lint"],
            "make lint",
        ),
        (
            "git push origin retry && ./deploy",
            Some(0),
            vec!["git push origin retry &&", "./deploy"],
            "git push origin retry",
        ),
        ("echo $(make)", Some(0), vec!["echo $(make)"], ""),
        (
            "make lint && make lint",
            None,
            vec!["make lint &&", "make lint"],
            "",
        ),
    ] {
        let mut req = cmd(text);
        req.details.part = part;
        let lines = super::display::command(&req);
        assert_eq!(
            lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
            rows
        );
        let marked = lines
            .iter()
            .flat_map(|l| &l.spans)
            .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|s| s.content.as_ref())
            .collect::<String>();
        assert_eq!(marked, underlined);
    }
}

#[test]
fn a_task_scope_only_names_the_part_that_can_be_granted() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut req = sidekick("git push && ./deploy.sh", 3);
    req.details.coverage = fusor_agent::ApprovalCoverage::Partial {
        covered: vec!["./deploy.sh".into()],
        still_ask: vec!["git push".into()],
    };
    let (tx, _rx) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let card = a.card().unwrap();
    let text = card
        .layout(&a, 100, 24)
        .lines
        .into_iter()
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("Stop asking about this ./deploy.sh command")
            && text.contains("git push still asks."),
        "{text}"
    );
    assert!(text.contains("in t3 only") && text.contains("everywhere in this session"));
}

#[test]
fn an_acceptance_check_never_promises_a_single_execution_or_a_grant() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut req = cmd("make check");
    req.details.acceptance = true;
    let (tx, _rx) = oneshot::channel();
    a.on_request(req, tx);
    let card = a.card().unwrap();
    assert!(!card.answers.iter().any(|a| a.key == "a"));
    assert!(card.answers[0].text.contains("check"));
    assert!(!card.answers[0].packed.contains("once"));
    assert!(
        card.facts
            .iter()
            .any(|(_, l)| l.to_string().contains("more than once"))
    );
}

#[test]
fn an_edit_shows_counts_and_safe_text_once_even_if_the_card_later_overflows() {
    let e = env();
    let (mut a, _rx) = crate::tests::app(&e);
    let path = "new\u{202e}file\x1b";
    let mut req = req(
        "Write",
        json!({"file_path":path,"content":"a\u{2067}b\nother\n"}),
        Asker::Lead,
    );
    req.cwd = e.root.clone();
    req.details.cause = fusor_agent::ApprovalCause::Edit;
    let (tx, _rx) = oneshot::channel();
    a.on_request(req, tx);
    a.announce_prompt(80, false);
    let rows = a.transcript.take_pending();
    assert_eq!(rows[0].text, "  new?file?  +2 -0");
    assert_eq!(rows[1].text, "  1 +a?b");
    assert_eq!(rows[2].text, "  2 +other");
    assert_eq!(rows.len(), 3);
    a.announce_prompt(24, true);
    let shown = a.transcript.take_pending();
    let text = shown
        .iter()
        .map(|r| r.text.replace('▌', ""))
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        text.contains("wants to create new?file?") && text.contains("Yes, create this file"),
        "{text}"
    );
    assert!(!text.contains("+other"));
    a.announce_prompt(24, true);
    assert!(a.transcript.take_pending().is_empty());
}

#[test]
fn a_joined_scope_cannot_grant_more_than_the_displayed_tasks() {
    let e = env();
    let (mut a, _rx) = crate::tests::app(&e);
    let (first, gone) = oneshot::channel();
    let (second, mut lead) = oneshot::channel();
    a.on_request(sidekick("make", 1), first);
    a.on_request(cmd("make"), second);
    a.frame_drawn();
    let card = a.card().unwrap();
    assert!(card.scopes.unwrap().0.contains("whole session"));
    a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    drop(gone);
    assert!(a.withdraw());
    assert_eq!(a.prompt, PromptInput::Choosing);
    assert_eq!(a.approvals.current().unwrap().asker, Asker::Lead);
    a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(lead.try_recv().is_err());
    a.frame_drawn();
    a.pause();
    a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(lead.try_recv().unwrap(), yes_rule(GrantScope::Session));
}

#[test]
fn an_incompatible_request_waits_behind_the_open_scope_choice() {
    let e = env();
    let (mut a, _rx) = crate::tests::app(&e);
    let (first, mut task) = oneshot::channel();
    a.on_request(sidekick("make", 1), first);
    a.frame_drawn();
    a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let (second, mut lead) = oneshot::channel();
    let mut other = cmd("make");
    other.details.coverage = fusor_agent::ApprovalCoverage::None;
    a.on_request(other, second);
    assert_eq!(a.approvals.position(), Some((1, 2)));
    assert!(a.approvals.offers_grant());
    assert_eq!(a.prompt, PromptInput::Lasting { session: false });
    assert!(lead.try_recv().is_err() && task.try_recv().is_err());
    press_card(&mut a, KeyCode::Enter);
    assert!(lead.try_recv().is_err() && task.try_recv().is_err());
    a.frame_drawn();
    press_card(&mut a, KeyCode::Enter);
    assert_eq!(
        task.try_recv().unwrap(),
        yes_rule(GrantScope::Task(TaskId(1)))
    );
    assert!(lead.try_recv().is_err());
    assert!(!a.approvals.offers_grant());
    assert_eq!(a.prompt, PromptInput::Choosing);
    press_card(&mut a, KeyCode::Enter);
    assert!(lead.try_recv().is_err());
}

#[tokio::test]
async fn a_terminal_too_small_to_draw_a_card_cannot_answer_it() {
    for (width, height) in [(3, 14), (80, 1)] {
        let e = env();
        let mut c = crate::tests::chat_sized(
            launch(&e, Arc::new(FakeProvider::default()), None),
            width,
            height,
        );
        let (tx, mut answer) = oneshot::channel();
        c.on_request(cmd("make"), tx);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char('y')));
        assert!(answer.try_recv().is_err());
        drop(answer);
        c.app.withdraw();
        c.app.editor.take();
        c.quit().await;
    }
}

#[test]
fn a_short_command_name_is_only_emphasised_where_the_reason_names_it() {
    let (mut a, _rx) = crate::tests::app(&env());
    let (tx, _rx) = oneshot::channel();
    let mut request = cmd("a");
    request.details.name = "a".into();
    request.details.cause = fusor_agent::ApprovalCause::Uncovered;
    a.on_request(request, tx);
    let card = a.card().unwrap();
    let why = &card.facts[0].1;
    assert_eq!(why.spans[0].content, "No rule of yours covers ");
    assert_eq!(why.spans[1].content, "a");
}

#[test]
fn a_grant_for_the_whole_line_also_covers_the_commands_separately() {
    let (mut a, _rx) = crate::tests::app(&env());
    let (tx, _rx) = oneshot::channel();
    let mut request = cmd("make && ./deploy.sh");
    request.details.multiple = true;
    a.on_request(request, tx);
    let card = a.card().unwrap();
    assert!(card.answers[1].text.contains("separately"));
    assert!(card.answers[1].packed.contains("each"));
}

#[tokio::test]
async fn approving_a_file_creation_does_not_authorize_the_next_write() {
    let e = env();
    let write = |id: &str| {
        crate::tests::tool(
            id,
            "Write",
            json!({"file_path":"notes.txt","content":"notes\n"}),
        )
    };
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![write("w1")], StopReason::ToolUse),
        turn(vec![write("w2")], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("write the notes twice");
    for (verb, answer) in [("create", 'y'), ("change", 'n')] {
        c.pump_until(|c| c.app.approvals.current().is_some()).await;
        let live = c.live_region();
        assert!(
            live.contains(&format!("The lead wants to {verb} notes.txt")),
            "{live}"
        );
        assert!(!live.contains("▌ a "));
        c.app.pause();
        c.on_event(key(KeyCode::Char(answer)));
    }
    c.idle().await;
    assert!(!results(&fake, 1)[0].1);
    assert!(results(&fake, 2)[0].1);
    assert_eq!(
        fs::read_to_string(e.root.join("notes.txt")).unwrap(),
        "notes\n"
    );
    c.quit().await;
}

#[test]
fn a_task_and_skill_cannot_insert_terminal_controls_into_card_lines() {
    use crate::panel::tests::row;
    use fusor_protocol::task::TaskState;
    let (mut a, _rx) = crate::tests::app(&env());
    let mut task = row(1, TaskState::Running);
    task.title = "some\u{202e}title\nnext".into();
    a.on_tasks(vec![task], vec![]);
    let mut request = sidekick("make", 1);
    request.details.skill = Some(fusor_agent::SkillCommand {
        name: "my\x1b[0mname".into(),
        kind: "skill",
        file: "some\nfile\u{2068}".into(),
        written: "make $0".into(),
        placeholders: vec!["$0".into()],
        project: false,
        lasts: false,
    });
    let (tx, _rx) = oneshot::channel();
    a.on_request(request, tx);
    let rows = a.card().unwrap().full(&a, 80);
    let text = rows
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("my?[0mname skill") && text.contains("some?title?next"),
        "{text}"
    );
    assert!(text.contains("some?file?"), "{text}");
    for line in rows {
        assert!(line.width() <= 80);
        assert_eq!(line.to_string(), crate::shown_safely(&line.to_string()));
    }
}

fn press_card(app: &mut crate::app::App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn a_grant_that_drops_a_wrapper_names_the_saved_command_through_confirmation() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut req = sidekick("timeout 10 make lint", 1);
    req.details.coverage = fusor_agent::ApprovalCoverage::Partial {
        covered: vec!["make lint".into()],
        still_ask: vec![],
    };
    let (tx, mut answer) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    let card = a.card().unwrap();
    for text in [&card.answers[1].text, &card.answers[1].packed] {
        assert!(
            text.contains("make lint") && !text.contains("still ask"),
            "{text}"
        );
    }
    press_card(&mut a, KeyCode::Char('a'));
    let scope = card.layout(&a, 100, 20);
    let text = scope
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(
        text.contains("Stop asking about this make lint command") && !text.contains("still ask"),
        "{text}"
    );
    a.frame_drawn();
    press_card(&mut a, KeyCode::Enter);
    assert_eq!(
        answer.try_recv().unwrap(),
        yes_rule(GrantScope::Task(TaskId(1)))
    );
    let rows = a.transcript.take_pending();
    let note = &rows.last().unwrap().text;
    assert!(
        note.contains("in t1 for make lint") && !note.contains("still ask"),
        "{note}"
    );
}

#[test]
fn keys_read_on_a_withdrawn_card_do_not_reach_the_draft() {
    for code in [KeyCode::Enter, KeyCode::Backspace, KeyCode::Char('y')] {
        for (redraw, joined) in [(false, false), (true, false), (true, true)] {
            let (mut a, mut user) = crate::tests::app(&env());
            a.editor.set("abc");
            let (tx, gone) = oneshot::channel();
            a.on_request(sidekick("make", 1), tx);
            let (tx, mut lead) = oneshot::channel();
            if joined {
                a.on_request(cmd("make"), tx);
            }
            a.frame_drawn();
            press_card(&mut a, KeyCode::Char('a'));
            a.frame_drawn();
            press_card(&mut a, KeyCode::Tab);
            let read = Instant::now();
            drop(gone);
            assert!(a.withdraw());
            if redraw {
                a.frame_drawn();
            }
            a.on_key_at(KeyEvent::new(code, KeyModifiers::NONE), read);
            assert_eq!(a.editor.text(), "abc", "{code:?}, redraw {redraw}");
            assert!(user.try_recv().is_err());
            if joined {
                assert!(lead.try_recv().is_err());
                drop(lead);
                assert!(a.withdraw());
            }
            a.frame_drawn();
            press_card(&mut a, KeyCode::Backspace);
            assert_eq!(a.editor.text(), "ab");
            press_card(&mut a, KeyCode::Enter);
            assert!(
                matches!(user.try_recv().unwrap(), crate::UserInput::Message(text) if text == "ab")
            );
        }
    }
}

#[test]
fn withdrawal_preserves_typing_read_before_the_card_appeared() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut keys = Vec::new();
    for letter in ['a', 'b'] {
        let (tx, gone) = oneshot::channel();
        a.on_request(cmd("make"), tx);
        keys.push((letter, Instant::now()));
        a.frame_drawn();
        keys.push(('y', Instant::now()));
        drop(gone);
        assert!(a.withdraw());
        a.frame_drawn();
    }
    for (letter, read) in keys {
        a.on_key_at(
            KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE),
            read,
        );
    }
    assert_eq!(a.editor.text(), "ab");
}

#[test]
fn keys_read_before_the_scope_redraw_never_edit_the_draft() {
    let (mut a, _rx) = crate::tests::app(&env());
    a.editor.set("abc");
    let (tx, mut answer) = oneshot::channel();
    a.on_request(sidekick("make", 1), tx);
    a.frame_drawn();
    press_card(&mut a, KeyCode::Char('a'));
    a.frame_drawn();
    press_card(&mut a, KeyCode::Tab);
    press_card(&mut a, KeyCode::Backspace);
    let read = Instant::now();
    a.frame_drawn();
    a.on_key_at(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), read);
    a.pause();
    press_card(&mut a, KeyCode::Esc);
    press_card(&mut a, KeyCode::Esc);
    assert_eq!(
        answer.try_recv().unwrap().answer,
        Answer::No { comment: None }
    );
    assert_eq!(a.editor.text(), "abc");
}

#[tokio::test]
async fn the_scope_hint_only_offers_enter_when_the_selected_label_fits() {
    for session_only in [false, true] {
        let e = env();
        let mut c =
            crate::tests::chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 24, 3);
        let (tx, mut answer) = oneshot::channel();
        let mut req = sidekick("make", 1);
        req.details.session_only = session_only;
        c.on_request(req, tx);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char('a')));
        c.draw().unwrap();
        if !session_only {
            assert!(c.live_region().contains("Enter yes"));
            c.on_event(key(KeyCode::Tab));
            c.draw().unwrap();
        }
        let live = c.live_region();
        assert!(
            live.contains("❯ everywhere") && !live.contains("session"),
            "{live}"
        );
        assert!(
            live.contains("Esc back") && !live.contains("Enter"),
            "{live}"
        );
        assert_eq!(live.contains("Tab"), !session_only, "{live}");
        c.on_event(key(KeyCode::Enter));
        assert!(answer.try_recv().is_err());
        c.term.backend_mut().resize(40, 3);
        c.draw().unwrap();
        assert!(c.live_region().contains("Enter"));
        c.on_event(key(KeyCode::Enter));
        assert_eq!(answer.try_recv().unwrap(), yes_rule(GrantScope::Session));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_clipped_scope_cannot_be_confirmed_but_escape_still_works() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(sidekick("make", 1), tx);
    c.draw().unwrap();
    c.term.backend_mut().resize(5, 3);
    c.draw().unwrap();
    for code in [KeyCode::Char('a'), KeyCode::Tab] {
        c.on_event(key(code));
        c.draw().unwrap();
        let live = c.live_region();
        assert!(
            live.contains("▌ ❯") && !live.contains("in t1") && !live.contains("session"),
            "{live}"
        );
        for confirm in [KeyCode::Enter, KeyCode::Char('a')] {
            c.on_event(key(confirm));
            assert!(answer.try_recv().is_err());
        }
    }
    c.on_event(key(KeyCode::Esc));
    assert_eq!(c.app.prompt, PromptInput::Choosing);
    c.on_event(key(KeyCode::Esc));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        Answer::No { comment: None }
    );
    c.quit().await;
}

#[tokio::test]
async fn a_scope_must_be_fully_drawn_after_a_resize_to_accept_enter() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, mut answer) = oneshot::channel();
    c.on_request(sidekick("make", 1), tx);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    assert!(c.live_region().contains("❯ everywhere in this session"));
    c.term.backend_mut().resize(16, 3);
    c.draw().unwrap();
    let live = c.live_region();
    assert!(
        live.contains("❯ everywhere") && !live.contains("session"),
        "{live}"
    );
    c.on_event(key(KeyCode::Enter));
    assert!(answer.try_recv().is_err());
    let read = Instant::now();
    c.term.backend_mut().resize(40, 3);
    c.draw().unwrap();
    assert!(c.live_region().contains("❯ everywhere in this session"));
    c.on_event_at(key(KeyCode::Enter), read);
    assert!(answer.try_recv().is_err());
    c.on_event(key(KeyCode::Enter));
    assert_eq!(answer.try_recv().unwrap(), yes_rule(GrantScope::Session));
    c.quit().await;
}

#[test]
fn switching_scope_waits_for_the_new_choice_to_be_drawn() {
    for session in [true, false] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (tx, mut answer) = oneshot::channel();
        a.on_request(sidekick("make", 1), tx);
        a.frame_drawn();
        press_card(&mut a, KeyCode::Char('a'));
        if !session {
            press_card(&mut a, KeyCode::Tab);
            a.frame_drawn();
        }
        press_card(&mut a, KeyCode::Tab);
        assert_eq!(a.prompt, PromptInput::Lasting { session });
        press_card(&mut a, KeyCode::Enter);
        assert!(answer.try_recv().is_err());
        // An Enter read before the draw can also arrive just after it.
        a.pause();
        let read = Instant::now();
        let lines = a.card().unwrap().layout(&a, 100, 20).lines;
        let (selected, scope) = if session {
            ("❯ everywhere in this session", GrantScope::Session)
        } else {
            ("❯ in t1 only", GrantScope::Task(TaskId(1)))
        };
        assert!(lines.iter().any(|l| l.to_string().contains(selected)));
        a.frame_drawn();
        a.on_key_at(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), read);
        assert!(answer.try_recv().is_err());
        a.pause();
        press_card(&mut a, KeyCode::Enter);
        assert_eq!(answer.try_recv().unwrap(), yes_rule(scope));
    }
}

#[test]
fn a_drawn_scope_cannot_confirm_a_switched_or_reopened_session_scope() {
    for session_only in [false, true] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (tx, mut answer) = oneshot::channel();
        let mut req = sidekick("make", 1);
        req.details.session_only = session_only;
        a.on_request(req, tx);
        a.frame_drawn();
        press_card(&mut a, KeyCode::Char('a'));
        a.frame_drawn();
        if session_only {
            press_card(&mut a, KeyCode::Esc);
            assert_eq!(a.prompt, PromptInput::Choosing);
            a.frame_drawn();
            press_card(&mut a, KeyCode::Char('a'));
        } else {
            press_card(&mut a, KeyCode::Tab);
        }
        assert_eq!(a.prompt, PromptInput::Lasting { session: true });
        press_card(&mut a, KeyCode::Enter);
        assert!(answer.try_recv().is_err());
        a.frame_drawn();
        press_card(&mut a, KeyCode::Enter);
        assert_eq!(answer.try_recv().unwrap(), yes_rule(GrantScope::Session));
    }
}

#[test]
fn a_session_grant_for_the_lead_says_the_task_will_still_ask() {
    for stripped in [false, true] {
        let (mut a, _rx) = crate::tests::app(&env());
        let mut req = sidekick("cargo test --manifest-path /tmp/demo/Cargo.toml", 1);
        req.details.coverage = ApprovalCoverage::LeadOnly { stripped };
        req.details.session_only = true;
        let (tx, mut answer) = oneshot::channel();
        a.on_request(req, tx);
        a.frame_drawn();
        let card = a.card().unwrap();
        assert_eq!(card.answers[1].key, "a");
        assert!(card.answers[1].packed.contains("don't ask the lead"));
        for text in [
            &card.answers[1].text,
            &card.answers[1].packed,
            card.scope_title.as_ref().unwrap(),
        ] {
            assert!(
                text.contains("lead")
                    && text.contains("session")
                    && text.contains("project root")
                    && text.contains("t1 will still ask."),
                "{text}"
            );
            assert_eq!(
                text.contains("Rules omit wrappers, redirects or assignments."),
                stripped,
                "{text}"
            );
        }
        press_card(&mut a, KeyCode::Char('a'));
        let picker = card
            .layout(&a, 100, 20)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<String>();
        assert!(
            picker.contains("❯ everywhere in this session")
                && picker.contains("t1 will still ask.")
                && !picker.contains("Tab"),
            "{picker}"
        );
        a.frame_drawn();
        press_card(&mut a, KeyCode::Tab);
        press_card(&mut a, KeyCode::Char('a'));
        assert!(answer.try_recv().is_err());
        press_card(&mut a, KeyCode::Enter);
        assert_eq!(answer.try_recv().unwrap(), yes_rule(GrantScope::Session));
        let rows = a.transcript.take_pending();
        let note = &rows.last().unwrap().text;
        assert!(
            note.contains("lead")
                && note.contains("session")
                && note.contains("project root")
                && note.contains("t1 will still ask"),
            "{note}"
        );
    }
}

#[test]
fn a_task_that_already_has_the_grant_only_offers_the_session_with_confirmation() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut req = sidekick("touch free && touch guarded", 1);
    req.details.multiple = true;
    req.details.coverage = fusor_agent::ApprovalCoverage::Partial {
        covered: vec!["touch free".into()],
        still_ask: vec!["touch guarded".into()],
    };
    let (tx, mut first) = oneshot::channel();
    a.on_request(req.clone(), tx);
    a.frame_drawn();
    press_card(&mut a, KeyCode::Char('a'));
    press_card(&mut a, KeyCode::Enter);
    assert!(first.try_recv().is_err());
    a.frame_drawn();
    press_card(&mut a, KeyCode::Enter);
    assert_eq!(
        first.try_recv().unwrap(),
        yes_rule(GrantScope::Task(TaskId(1)))
    );

    req.details.session_only = true;
    let (tx, mut second) = oneshot::channel();
    a.on_request(req, tx);
    a.frame_drawn();
    a.pause();
    let card = a.card().unwrap();
    for text in [&card.answers[1].text, &card.answers[1].packed] {
        assert!(
            text.contains("touch free")
                && text.contains("session")
                && !text.contains("choose where"),
            "{text}"
        );
    }
    assert!(card.answers[1].text.contains("touch guarded still asks."));
    assert_eq!(
        lasting_choice(a.approvals.current().unwrap()),
        Some(GrantScope::Session)
    );
    press_card(&mut a, KeyCode::Char('a'));
    a.frame_drawn();
    press_card(&mut a, KeyCode::Tab);
    press_card(&mut a, KeyCode::Char('a'));
    assert!(second.try_recv().is_err());
    let text = card
        .layout(&a, 100, 20)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(
        text.contains("❯ everywhere in this session")
            && !text.contains("only")
            && !text.contains("Tab"),
        "{text}"
    );
    assert!(!a.status_rows(100)[0].contains("Tab"));
    press_card(&mut a, KeyCode::Esc);
    assert_eq!(a.prompt, PromptInput::Choosing);
    press_card(&mut a, KeyCode::Char('a'));
    // The wider scope must also be drawn before accepting confirmation.
    press_card(&mut a, KeyCode::Enter);
    assert!(second.try_recv().is_err());
    a.frame_drawn();
    a.pause();
    press_card(&mut a, KeyCode::Enter);
    assert_eq!(second.try_recv().unwrap(), yes_rule(GrantScope::Session));
}

#[test]
fn different_coverage_cannot_join_or_silently_expose_a_grant() {
    let (mut a, _rx) = crate::tests::app(&env());
    let text = "git push origin retry-backoff && ./deploy.sh --env staging";
    let mut lead = cmd(text);
    lead.details.coverage = fusor_agent::ApprovalCoverage::Partial {
        covered: vec!["./deploy.sh".into()],
        still_ask: vec!["git push".into()],
    };
    let mut worker = sidekick(text, 1);
    worker.details.coverage = fusor_agent::ApprovalCoverage::None;
    let (first, mut lead_answer) = oneshot::channel();
    let (second, gone) = oneshot::channel();
    a.on_request(lead, first);
    a.on_request(worker, second);
    a.frame_drawn();
    assert_eq!(a.approvals.position(), Some((1, 2)));
    assert!(a.approvals.offers_grant());
    drop(gone);
    assert!(a.withdraw());
    assert_eq!(a.approvals.position(), Some((1, 1)));
    assert!(a.approvals.offers_grant());
    press_card(&mut a, KeyCode::Char('a'));
    assert_eq!(
        lead_answer.try_recv().unwrap(),
        yes_rule(GrantScope::Session)
    );
}

#[test]
fn a_scope_join_or_departure_waits_for_a_redraw_and_pause() {
    for departure in [false, true] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (first, mut worker) = oneshot::channel();
        let (second, mut lead) = oneshot::channel();
        a.on_request(sidekick("make", 1), first);
        a.frame_drawn();
        if departure {
            a.on_request(cmd("make"), second);
            a.frame_drawn();
            a.pause();
            press_card(&mut a, KeyCode::Char('a'));
            assert!(matches!(a.prompt, PromptInput::Lasting { .. }));
            lead.close();
            assert!(a.withdraw());
        } else {
            press_card(&mut a, KeyCode::Char('a'));
            assert!(matches!(a.prompt, PromptInput::Lasting { .. }));
            a.on_request(cmd("make"), second);
        }
        assert_eq!(a.prompt, PromptInput::Choosing);
        assert!(a.approvals.unread());
        a.frame_drawn();
        press_card(&mut a, KeyCode::Esc);
        assert!(worker.try_recv().is_err());
        assert!(lead.try_recv().is_err());
        a.pause();
        press_card(&mut a, KeyCode::Char('y'));
        assert_eq!(worker.try_recv().unwrap().answer, Answer::Yes);
        if !departure {
            assert_eq!(lead.try_recv().unwrap().answer, Answer::Yes);
        }
    }
}

#[test]
fn a_join_or_departure_keeps_typing_in_the_open_comment() {
    for departure in [None, Some(0), Some(1)] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (first, mut lead) = oneshot::channel();
        let (second, mut worker) = oneshot::channel();
        a.on_request(cmd("make"), first);
        a.frame_drawn();
        press_card(&mut a, KeyCode::Tab);
        a.frame_drawn();
        for ch in "no".chars() {
            press_card(&mut a, KeyCode::Char(ch));
        }
        a.on_request(sidekick("make", 1), second);
        if let Some(index) = departure {
            if index == 0 {
                lead.close();
            } else {
                worker.close();
            }
            assert!(a.withdraw());
        }
        press_card(&mut a, KeyCode::Char('w'));
        a.frame_drawn();
        press_card(&mut a, KeyCode::Char('!'));
        assert!(a.editor.is_empty(), "draft contains {}", a.editor.text());
        a.pause();
        press_card(&mut a, KeyCode::Enter);
        for (i, mut waiter) in [lead, worker].into_iter().enumerate() {
            if departure != Some(i) {
                assert_eq!(
                    waiter.try_recv().unwrap().answer,
                    Answer::No {
                        comment: Some("now!".into())
                    }
                );
            }
        }
    }
}

#[test]
fn a_delayed_draft_key_does_not_turn_a_withdrawn_answer_into_typing() {
    let (mut a, _rx) = crate::tests::app(&env());
    press_card(&mut a, KeyCode::Char('f'));
    let (tx, gone) = oneshot::channel();
    a.on_request(cmd("make"), tx);
    a.frame_drawn();
    // The first frame was 1,300 ms ago. The reader got 'i' at 100 ms,
    // but it reached the editor at 600 ms, only 700 ms before 'y'.
    let elapsed = Duration::from_millis(1300);
    a.age(elapsed);
    let start = Instant::now() - elapsed;
    let card = a.approvals.items.front_mut().unwrap();
    card.shown = Some(start);
    card.accept_from = Some(start);
    let letter = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE);
    a.on_key_at(letter, start + Duration::from_millis(100));
    assert_eq!(a.editor.text(), "fi");
    a.age(Duration::from_millis(700));
    let read = Instant::now();
    drop(gone);
    assert!(a.withdraw());
    a.frame_drawn();
    a.on_key_at(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), read);
    assert_eq!(a.editor.text(), "fi");
}

#[test]
fn enter_after_the_last_answer_cannot_submit_an_unseen_draft() {
    check_enter_after_answer(|a| {
        a.frame_drawn();
        a.on_paste("unfinished draft");
    });
}

#[test]
fn enter_after_the_last_answer_cannot_submit_a_draft_pasted_before_draw() {
    check_enter_after_answer(|a| {
        a.on_paste("unfinished draft");
        a.frame_drawn();
        a.pause();
    });
}

fn check_enter_after_answer(setup: fn(&mut crate::app::App)) {
    for code in [
        KeyCode::Char('n'),
        KeyCode::Esc,
        KeyCode::Char('y'),
        KeyCode::Char('a'),
        KeyCode::Tab,
    ] {
        let (mut a, mut user) = crate::tests::app(&env());
        let (tx, mut answer) = oneshot::channel();
        a.on_request(cmd("make"), tx);
        setup(&mut a);
        press_card(&mut a, code);
        if code == KeyCode::Tab {
            press_card(&mut a, KeyCode::Enter);
        }
        assert!(answer.try_recv().is_ok());
        press_card(&mut a, KeyCode::Enter);
        assert_eq!(a.editor.text(), "unfinished draft", "{code:?}");
        assert!(user.try_recv().is_err());
        a.frame_drawn();
        press_card(&mut a, KeyCode::Enter);
        assert!(
            matches!(user.try_recv().unwrap(), crate::UserInput::Message(text) if text == "unfinished draft")
        );
    }
}

#[test]
fn leaving_a_comment_after_callers_change_waits_for_draw_and_pause() {
    for departure in [false, true] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (first, mut lead) = oneshot::channel();
        let (second, mut worker) = oneshot::channel();
        a.on_request(cmd("make"), first);
        if departure {
            a.on_request(sidekick("make", 1), second);
            a.frame_drawn();
            press_card(&mut a, KeyCode::Tab);
            worker.close();
            assert!(a.withdraw());
        } else {
            a.frame_drawn();
            press_card(&mut a, KeyCode::Tab);
            a.on_request(sidekick("make", 1), second);
        }
        // A frame showing the comment still hides the changed answer choices.
        press_card(&mut a, KeyCode::Char('x'));
        a.frame_drawn();
        a.pause();
        press_card(&mut a, KeyCode::Esc);
        assert_eq!(a.prompt, PromptInput::Choosing);
        assert!(a.pausing(Instant::now()));
        a.pause();
        press_card(&mut a, KeyCode::Char('a'));
        assert!(lead.try_recv().is_err() && worker.try_recv().is_err());
        a.frame_drawn();
        press_card(&mut a, KeyCode::Char('y'));
        assert!(lead.try_recv().is_err() && worker.try_recv().is_err());
        a.pause();
        press_card(&mut a, KeyCode::Char('a'));
        assert_eq!(lead.try_recv().unwrap(), yes_rule(GrantScope::Session));
        if !departure {
            assert_eq!(
                worker.try_recv().unwrap(),
                yes_rule(GrantScope::Task(TaskId(1)))
            );
        }
    }
}

#[test]
fn names_that_read_alike_after_redaction_stay_off_the_card() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut req = sidekick("first && second", 1);
    req.details.coverage = fusor_agent::ApprovalCoverage::Partial {
        covered: vec!["[redacted: test]".into()],
        still_ask: vec!["[redacted: test]".into()],
    };
    let (tx, _answer) = oneshot::channel();
    a.on_request(req, tx);
    let card = a.card().unwrap();
    for text in [
        &card.answers[1].text,
        &card.answers[1].packed,
        &card.scope_title.unwrap(),
    ] {
        assert!(
            text.contains("Some may still ask.") && !text.contains("redacted"),
            "{text}"
        );
    }
}

#[test]
fn a_delegation_permission_names_the_action_without_echoing_its_payload() {
    for (ch, expected, answer) in [
        (
            'n',
            "✗ t3  Accepting the result · you denied it",
            Answer::No { comment: None },
        ),
        (
            'y',
            "→ t3  Accepting the result · you allowed it",
            Answer::Yes,
        ),
    ] {
        let (mut a, _rx) = crate::tests::app(&env());
        let (tx, mut reply) = oneshot::channel();
        a.on_request(
            req(
                "TaskReview",
                json!({"task":"t3","action":"accept"}),
                Asker::Lead,
            ),
            tx,
        );
        a.frame_drawn();
        press_card(&mut a, KeyCode::Char(ch));
        assert_eq!(reply.try_recv().unwrap().answer, answer);
        assert_eq!(a.transcript.take_pending().last().unwrap().text, expected);
    }
}

#[test]
fn replacing_a_merge_never_shares_the_old_answer_even_when_the_preview_is_unavailable() {
    let (mut app, _rx) = crate::tests::app(&env());
    let request = req(
        "Merge",
        json!({"task":"t1","paths":["Makefile"]}),
        Asker::Runtime { task: TaskId(1) },
    );
    let (first, gone) = oneshot::channel();
    let (second, mut next) = oneshot::channel();
    app.on_request(request.clone(), first);
    app.frame_drawn();
    app.on_request(request, second);
    assert_eq!(app.approvals.position(), Some((1, 2)));
    drop(gone);
    assert!(app.withdraw());
    press_card(&mut app, KeyCode::Char('y'));
    assert!(next.try_recv().is_err());
    app.pause();
    app.frame_drawn();
    press_card(&mut app, KeyCode::Char('n'));
    assert_eq!(
        next.try_recv().unwrap().answer,
        Answer::No { comment: None }
    );
}

fn merge(files: Vec<fusor_agent::approval::MergeFile>) -> ApprovalRequest {
    let mut request = req(
        "Merge",
        json!({"task":"t1","paths":files.iter().map(|f| &f.path).collect::<Vec<_>>()}),
        Asker::Runtime { task: TaskId(1) },
    );
    request.cwd = "/home/me/src/orbit".into();
    request.details.home = "/home/me".into();
    request.details.merge = Some(fusor_agent::approval::MergeDetails {
        title: "Add a Makefile with check and lint targets".into(),
        files,
        other_files: vec![],
    });
    request
}

#[test]
fn merge_explains_a_path_kept_from_an_earlier_version() {
    use fusor_agent::approval::{MergeCause, MergeDiff, MergeFile};
    use fusor_protocol::task::ProtectedClass;
    let (mut app, _rx) = crate::tests::app(&env());
    let request = merge(vec![MergeFile {
        path: "build.rs".into(),
        causes: vec![MergeCause::Protected(ProtectedClass::BuildScripts)],
        before_mode: None,
        after_mode: None,
        diff: MergeDiff::Unavailable,
    }]);
    let (tx, _answer) = oneshot::channel();
    app.on_request(request, tx);
    app.announce_prompt(60, false);
    let preview = app.transcript.take_pending();
    assert!(
        !preview.iter().any(|r| r.text.contains("could not read")),
        "{preview:?}"
    );
    let card = app.card().unwrap();
    let text = card
        .facts
        .iter()
        .map(|(_, l)| l.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    for part in [
        "earlier version",
        "build.rs",
        "can run commands",
        "unchanged",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn private_merge_shows_the_edit_once_and_a_single_question_at_both_widths() {
    use crate::palette::Background::*;
    use fusor_agent::approval::{MergeCause, MergeDiff, MergeFile};
    use fusor_protocol::task::ProtectedClass;
    use ratatui::style::{Color, Modifier};
    for (colour, rgb, background, tint) in [
        (true, true, Dark, Some(Color::Rgb(18, 40, 29))),
        (true, true, Light, Some(Color::Rgb(218, 251, 225))),
        (true, false, Dark, None),
        (false, false, Unknown, None),
    ] {
        let (mut app, _rx) = crate::tests::app(&env());
        app.background = background;
        app.set_colours(colour, rgb, background == Light);
        let request = merge(vec![MergeFile {
            path: "Makefile".into(),
            causes: vec![MergeCause::Protected(ProtectedClass::BuildScripts)],
            before_mode: None,
            after_mode: Some(0o100644),
            diff: MergeDiff::Text {
                before: String::new(),
                after: "check:\n\t./check.sh\nlint:\n\tcargo clippy\n".into(),
            },
        }]);
        let (tx, _answer) = oneshot::channel();
        app.on_request(request, tx);
        app.announce_prompt(100, false);
        let preview = app.transcript.take_pending();
        let shown = crate::render::row_lines(&preview, 100, &app);
        let text: Vec<_> = shown
            .iter()
            .map(|s| s.to_string().trim_end().to_owned())
            .collect();
        assert_eq!(
            text,
            [
                "  Makefile  +4",
                "  1 +check:",
                "  2 +    ./check.sh",
                "  3 +lint:",
                "  4 +    cargo clippy"
            ]
        );
        assert_eq!(shown[1].spans.iter().find_map(|s| s.style.bg), tint);
        let card = app.card().unwrap();
        assert!(card.command.is_empty());
        assert_eq!(card.title, "Fusor wants to merge a sidekick's change");
        assert_eq!(
            card.facts[0].1.to_string(),
            "t1  Add a Makefile with check and lint targets"
        );
        let path = &card.facts[1].1.spans[0];
        assert_eq!(path.content, "Makefile");
        assert!(
            path.style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
        for (width, height) in [(100, 9), (60, 11)] {
            let lines = card.full(&app, width);
            let rows: Vec<_> = lines.iter().filter(|l| !l.spans.is_empty()).collect();
            assert_eq!(rows.len(), height, "{rows:?}");
            assert!(rows.iter().all(|l| l.spans[0].style == app.palette().need));
            assert_eq!(
                rows[0].to_string(),
                "▌ Fusor wants to merge a sidekick's change"
            );
            assert_eq!(
                rows[2].to_string(),
                "▌ Change  t1  Add a Makefile with check and lint targets"
            );
            if width == 100 {
                assert_eq!(
                    rows[3].to_string(),
                    "▌ Why     Makefile can run commands on your computer, so you decide."
                );
                assert_eq!(
                    rows[4].to_string(),
                    "▌ Folder  ~/src/orbit. It stays as it is: this merges in Fusor's private copy."
                );
            } else {
                assert_eq!(rows[4].to_string(), "▌         decide.");
                assert_eq!(rows[6].to_string(), "▌         Fusor's private copy.");
            }
            // The preview is the whole change, so nothing else needs a row.
            assert!(!rows.iter().any(|l| l.to_string().contains("Shown")));
            assert_eq!(rows[height - 3].to_string(), "▌ y    Yes, merge it there");
            assert_eq!(rows[height - 2].to_string(), "▌ n    No");
            assert_eq!(rows[height - 1].to_string(), "▌ Tab  No, and say why");
            let low = card.layout(&app, width, 8);
            assert!(low.fits && low.lines.len() <= 8);
        }
        app.announce_prompt(9, true);
        let copy = app.transcript.take_pending();
        assert!(!copy.is_empty() && copy.iter().all(|row| row.diff.is_none()));
        app.announce_prompt(9, true);
        assert!(app.transcript.take_pending().is_empty());
    }
}

#[test]
fn merge_names_each_actual_cause_and_explains_missing_diffs_without_printing_raw_values() {
    use fusor_agent::approval::{MergeCause::*, MergeDiff::*, MergeFile};
    use fusor_protocol::task::ProtectedClass::*;
    let (mut app, _rx) = crate::tests::app(&env());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard  moonlight");
    scanner.learn("AFTER", "apple?moonlight");
    app.scanner = Some(scanner);
    let file = |path: &str, causes, diff| MergeFile {
        path: path.into(),
        causes,
        before_mode: Some(0o100644),
        after_mode: Some(0o100644),
        diff,
    };
    let mut request = merge(vec![
        file(
            "大  orchard  moonlight",
            vec![Protected(Ci), InTreeProgram("core.hooksPath".into())],
            Text {
                before: "old\n".into(),
                after: "new\norchard  moonlight\napple\u{202e}moonlight\n".into(),
            },
        ),
        file(".agent", vec![Protected(AgentConfig)], Binary),
        file(".gitmodules", vec![Protected(GitMeta)], TooLarge),
        file("settings", vec![Protected(ToolConfig)], Unavailable),
        file("build.rs", vec![Protected(BuildScripts)], Withheld),
    ]);
    request.details.merge.as_mut().unwrap().title = "Write 大  orchard  moonlight".into();
    let (tx, _answer) = oneshot::channel();
    app.on_request(request.clone(), tx);
    app.announce_prompt(60, false);
    let preview = app.transcript.take_pending();
    let shown = preview
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for term in [
        "大  [redacted: TEST]  +3 -1",
        "-old",
        "+new",
        "+[redacted: TEST]",
        "+[redacted: AFTER]",
        ".agent",
        "binary",
        ".gitmodules",
        "too large",
        "settings",
        "could not read",
        "build.rs",
        "withheld",
    ] {
        assert!(shown.contains(term), "{term}: {shown}");
    }
    let card = app.card().unwrap();
    let facts: Vec<_> = card.facts.iter().map(|(_, l)| l.to_string()).collect();
    assert_eq!(facts.len(), 8);
    for (row, term) in facts.iter().zip([
        "Write 大  [redacted: TEST]",
        "automated",
        "core.hooksPath",
        "agent",
        "Git",
        "tools",
        "run commands",
        "private copy",
    ]) {
        assert!(row.contains(term), "{term}: {row}");
    }
    assert!(
        facts[1].starts_with("大  [redacted: TEST]")
            && facts[2].starts_with("大  [redacted: TEST]")
    );
    assert!(!format!("{shown} {facts:?}").contains("moonlight"));
    assert_eq!(app.approvals.current(), Some(&request));
    for width in [4, 7, 12, 60, 100] {
        assert!(
            card.full(&app, width)
                .iter()
                .all(|l| crate::words::line_width(l) <= width.into())
        );
        assert!(
            crate::render::row_lines(&preview, width, &app)
                .iter()
                .all(|l| crate::words::line_width(l) <= width.into())
        );
    }
}

#[test]
fn merge_preview_identifies_link_targets_even_when_the_bytes_match() {
    use fusor_agent::approval::{MergeDiff, MergeFile};
    let (mut app, _rx) = crate::tests::app(&env());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TARGET", "orchard  moonlight");
    scanner.learn("CLEANED", "apple?moonlight");
    app.scanner = Some(scanner);
    let link = Some(0o120000);
    let regular = Some(0o100644);
    let file = |path: &str, before_mode, after_mode, before: &str, after: &str| MergeFile {
        path: path.into(),
        causes: vec![],
        before_mode,
        after_mode,
        diff: MergeDiff::Text {
            before: before.into(),
            after: after.into(),
        },
    };
    let request = merge(vec![
        file("Makefile", link, link, "a.mk", "b.mk"),
        file("same", regular, link, "dest", "dest"),
        file("reverse", link, regular, "here", "here"),
        file("new", None, link, "", "orchard  moonlight"),
        file("old", link, None, "apple\u{202e}moonlight", ""),
        file("script", link, Some(0o100755), "run.sh", "#!/bin/sh\n"),
        file(
            "huge",
            regular,
            link,
            &"line\n".repeat(crate::diff::DIFF_CAP),
            "next",
        ),
        MergeFile {
            diff: MergeDiff::Withheld,
            ..file("secret", link, link, "", "")
        },
    ]);
    let (tx, _answer) = oneshot::channel();
    app.on_request(request.clone(), tx);
    app.announce_prompt(60, false);
    let rows = app.transcript.take_pending();
    let text = rows
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for term in [
        "Makefile  Changes symbolic link from “a.mk” to “b.mk”",
        "same  Replaces file with symbolic link to “dest”",
        "reverse  Replaces symbolic link to “here” with file",
        "new  Creates symbolic link to “[redacted: TARGET]”",
        "old  Deletes symbolic link to “[redacted: CLEANED]”",
        "script  Replaces symbolic link to “run.sh” with executable file",
        "+#!/bin/sh",
        "huge  Replaces file with symbolic link to “next”  The diff is too large",
        "secret  Changes symbolic link  Fusor withheld this diff",
    ] {
        assert!(text.contains(term), "{term}: {text}");
    }
    assert!(!text.contains("moonlight"));
    assert_eq!(app.approvals.current(), Some(&request));
}

#[test]
fn merge_preview_identifies_gitlinks_as_submodules() {
    use fusor_agent::approval::{MergeDiff, MergeFile};
    let (mut app, _rx) = crate::tests::app(&env());
    let submodule = Some(0o160000);
    let file = |path: &str, before_mode, after_mode| MergeFile {
        path: path.into(),
        causes: vec![],
        before_mode,
        after_mode,
        diff: MergeDiff::Unavailable,
    };
    let (tx, _answer) = oneshot::channel();
    app.on_request(
        merge(vec![
            file("module", submodule, submodule),
            file("added", None, submodule),
            file("gone", submodule, None),
            file("ordinary", Some(0o100644), None),
        ]),
        tx,
    );
    app.announce_prompt(60, false);
    let rows = app.transcript.take_pending();
    let text = rows
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for term in [
        "module  Updates Git submodule",
        "added  Creates Git submodule",
        "gone  Deletes Git submodule",
        "ordinary  Deletes the file  Fusor could not read the diff.",
    ] {
        assert!(text.contains(term), "{term}: {text}");
    }
    assert_eq!(text.matches("could not read").count(), 1);
}

#[test]
fn merge_preview_distinguishes_mode_only_empty_deletion_and_too_many_lines() {
    use fusor_agent::approval::{MergeDiff, MergeFile};
    let (mut app, _rx) = crate::tests::app(&env());
    let file = |path: &str, before_mode, after_mode, before: &str, after: &str| MergeFile {
        path: path.into(),
        causes: vec![],
        before_mode,
        after_mode,
        diff: MergeDiff::Text {
            before: before.into(),
            after: after.into(),
        },
    };
    let regular = Some(0o100644);
    let (tx, _answer) = oneshot::channel();
    app.on_request(
        merge(vec![
            file("run", regular, Some(0o100755), "run\n", "run\n"),
            file("empty", None, regular, "", ""),
            file("delete", regular, None, "old\n", ""),
            file(
                "huge",
                None,
                regular,
                "",
                &"huge line\n".repeat(crate::diff::DIFF_CAP + 1),
            ),
        ]),
        tx,
    );
    app.announce_prompt(100, false);
    let shown = app
        .transcript
        .take_pending()
        .iter()
        .map(|r| r.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    for term in [
        "run  Becomes executable",
        "empty  Creates an empty file",
        "delete  -1",
        "Deletes the file",
        "-old",
        "huge  The diff is too large",
    ] {
        assert!(shown.contains(term), "{term}: {shown}");
    }
    assert!(!shown.contains("huge line"));
}

#[test]
fn a_failed_merge_draw_retries_both_the_preview_and_the_overflow_question() {
    let (mut app, _rx) = crate::tests::app(&env());
    let request = req(
        "Merge",
        json!({"task":"t1","paths":["Makefile"]}),
        Asker::Runtime { task: TaskId(1) },
    );
    let (tx, _answer) = oneshot::channel();
    app.on_request(request, tx);
    app.announce_prompt(60, true);
    let first = app.transcript.take_pending();
    assert!(
        first
            .iter()
            .any(|r| r.text.contains("Makefile  Fusor could not read"))
    );
    assert!(
        first
            .iter()
            .any(|r| r.text.contains("Fusor wants to merge"))
    );
    app.card_draw_failed();
    app.announce_prompt(60, true);
    let retry = app.transcript.take_pending();
    assert!(retry.ends_with(&first));
    app.frame_drawn();
    app.announce_prompt(60, true);
    assert!(app.transcript.take_pending().is_empty());
}

#[test]
fn merge_preview_preserves_line_numbers_and_names_a_final_newline_change() {
    use fusor_agent::approval::{MergeDiff, MergeFile};
    let file = |path: &str, before: &str, after: &str| MergeFile {
        path: path.into(),
        causes: vec![],
        before_mode: Some(0o100644),
        after_mode: Some(0o100644),
        diff: MergeDiff::Text {
            before: before.into(),
            after: after.into(),
        },
    };
    let request = merge(vec![
        file("Makefile", "line\n", "line"),
        file("build.rs", "abc\rdef\nbefore", "abc\rdef\nafter\n"),
    ]);
    let (mut a, _rx) = crate::tests::app(&env());
    let (tx, _answer) = oneshot::channel();
    a.on_request(request, tx);
    a.announce_prompt(60, false);
    let rows = a.transcript.take_pending();
    let text = rows
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for part in [
        "Makefile  +1 -1  Removes the final newline",
        "build.rs  +1 -1  Adds a final newline",
        "  1  abc?def",
        "  2 -before",
        "  2 +after",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn merge_counts_all_other_files_and_fits_whole_scanned_names() {
    let (mut app, _rx) = crate::tests::app(&env());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard  moonlight");
    app.scanner = Some(scanner);
    let mut request = merge(vec![]);
    request.details.merge.as_mut().unwrap().other_files = vec![
        "界".repeat(90),
        "done.txt".into(),
        "orchard  moonlight.rs".into(),
    ];
    let (tx, _answer) = oneshot::channel();
    app.on_request(request, tx);
    for width in [60, 100] {
        let rows = app.card().unwrap().full(&app, width);
        assert!(
            rows.iter()
                .any(|row| row.to_string() == "▌ Shown   Files that need your approval.")
        );
        let line = rows
            .iter()
            .map(ToString::to_string)
            .find(|s| s.contains("3 other files"))
            .unwrap();
        assert!(line.contains("done.txt") && line.ends_with('…'), "{line}");
        assert_eq!(line.contains("[redacted: TEST].rs"), width == 100, "{line}");
        assert!(!line.contains("orchard") && !line.contains('界'), "{line}");
        assert!(crate::words::width(&line) <= usize::from(width));
    }
}
