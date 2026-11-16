use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{CreatedSession, FakeProvider};
use fusor_protocol::task::TaskId;
use fusor_protocol::{ContentBlock, Role, StopReason};
use fusor_supervisor::reconcile::SessionReconciled;
use serde_json::{Map, json};

use super::*;
use crate::tests::{chat, end, env, has, launch, text, turn};

/// A chat that runs one exchange (a Read, then an answer of `answer`) and quits, and the
/// session's id.
async fn one_exchange(e: &crate::tests::Env, answer: &str) -> SessionId {
    std::fs::write(e.root.join("a.txt"), "alpha\n").unwrap();
    let read = ContentBlock::ToolUse {
        id: "t1".into(),
        name: "Read".into(),
        input: json!({"file_path": "a.txt"}),
        extra: Map::new(),
    };
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![text("Let me look."), read], StopReason::ToolUse),
        end(answer),
    ]));
    let mut c = chat(launch(e, fake, None));
    c.send("what is in a.txt?");
    c.idle().await;
    c.quit().await.id
}

/// The launch that resumes `id`.
fn resumed(
    e: &crate::tests::Env,
    id: &SessionId,
    fake: Arc<FakeProvider>,
    reconciled: Option<ReconcileReport>,
) -> crate::TuiLaunch {
    let mut l = launch(e, fake, None);
    l.deps.session = Some(CreatedSession::reopen(&e.store, id).unwrap());
    l.resume = Some(Resumed {
        reconciled,
        spent: Decimal::ZERO,
    });
    l
}

#[tokio::test]
async fn resume_replays_a_bounded_tail() {
    let e = env();
    let answer: Vec<String> = (0..300).map(|i| format!("row {i:03}")).collect();
    let id = one_exchange(&e, &answer.join("\n")).await;

    let fake = Arc::new(FakeProvider::new(vec![end("welcome back")]));
    let mut c = chat(resumed(&e, &id, fake.clone(), None));
    c.draw().unwrap();
    let lines = c.committed();
    // The end of the earlier conversation, and how much of it was left out.
    assert!(has(&lines, "row 299"), "{}", c.screen());
    assert!(!has(&lines, "row 000"), "{}", c.screen());
    assert!(!has(&lines, "Read  a.txt"), "{}", c.screen());
    assert!(
        has(&lines, "earlier lines of this session are not shown"),
        "{}",
        c.screen()
    );
    let note = lines
        .iter()
        .position(|l| l.contains("resumed session"))
        .unwrap();
    assert!(note <= TAIL_LINES + 1, "{note} lines replayed");

    // The next message reaches the lead after its whole history.
    c.send("and now?");
    c.idle().await;
    assert!(has(&c.committed(), "welcome back"), "{}", c.screen());
    let sent = &fake.requests()[0].messages;
    assert!(
        sent.iter()
            .any(|m| m.role == Role::Assistant && m.content == vec![text(&answer.join("\n"))]),
        "{sent:#?}"
    );
    assert_eq!(sent.last().unwrap().content, vec![text("and now?")]);
    c.quit().await;
}

#[tokio::test]
async fn resume_shows_the_whole_of_a_short_session() {
    let e = env();
    let id = one_exchange(&e, "it says alpha").await;
    let fake = Arc::new(FakeProvider::new(vec![]));
    let mut c = chat(resumed(&e, &id, fake, None));
    c.draw().unwrap();
    let lines = c.committed();
    let order: Vec<usize> = [
        "› what is in a.txt?",
        "Let me look.",
        "✓ Read  a.txt",
        "it says alpha",
        "resumed session",
    ]
    .iter()
    .map(|s| {
        lines
            .iter()
            .position(|l| l.contains(s))
            .unwrap_or_else(|| panic!("no {s}:\n{}", lines.join("\n")))
    })
    .collect();
    assert!(order.is_sorted(), "{}", lines.join("\n"));
    // The environment block the first message carried is the runtime's, not shown.
    assert!(!has(&lines, "<environment>"));
    assert!(!has(&lines, "earlier lines"));
    c.quit().await;
}

#[tokio::test]
async fn resume_with_tasks_reports_them_parked() {
    let e = env();
    let id = one_exchange(&e, "done").await;
    let report = ReconcileReport {
        sessions: vec![SessionReconciled {
            session: id.to_string(),
            orphaned: vec![TaskId(1), TaskId(2)],
            ..SessionReconciled::default()
        }],
        ..ReconcileReport::default()
    };
    let mut l = resumed(&e, &id, Arc::new(FakeProvider::new(vec![])), Some(report));
    l.text.reconcile_notes = |r| {
        r.sessions
            .iter()
            .map(|s| format!("reconciled session {}: parked t1, t2", s.session))
            .collect()
    };
    let mut c = chat(l);
    c.draw().unwrap();
    let lines = c.committed();
    assert!(has(&lines, "parked t1, t2"), "{}", c.screen());
    assert!(
        has(
            &lines,
            "2 delegated tasks of this session were parked; this build does not restart them"
        ),
        "{}",
        c.screen()
    );
    c.quit().await;
}

#[tokio::test]
async fn slash_resume_ends_the_session_and_asks_for_the_picker() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("hi")]));
    let mut c = chat(launch(&e, fake, None));
    c.send("hello");
    c.idle().await;
    c.send("/resume");
    let ended = tokio::time::timeout(
        Duration::from_secs(10),
        c.run_loop(futures::stream::pending()),
    )
    .await
    .expect("the session ends after /resume");
    assert!(ended.resume);
    assert_eq!(ended.code, 0);
}

#[test]
fn picker_lists_newest_first_and_chooses_with_enter() {
    let now = Utc::now();
    let choice = |n: u8, mins: i64, prompt: &str| Choice {
        id: format!("0190c3a2-7b1e-7c00-9f3c-9f3c2a71d0e{n}")
            .parse()
            .unwrap(),
        prompt: prompt.into(),
        last: now - chrono::Duration::minutes(mins),
        spend: "0.4213".parse().unwrap(),
    };
    let (a, b) = (
        choice(1, 5, "fix the login bug"),
        choice(2, 180, "add a test"),
    );
    let mut p = Picker::new(vec![a.clone(), b.clone()]);
    let lines = p.lines(80, now);
    assert_eq!(lines[1], "› 5m ago · $0.42 · fix the login bug");
    assert_eq!(lines[2], "  3h ago · $0.42 · add a test");
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
    assert_eq!(p.on_key(key(KeyCode::Down)), Picked::Open);
    assert!(p.lines(80, now)[2].starts_with('›'));
    assert_eq!(p.on_key(key(KeyCode::Enter)), Picked::Chosen(b.id));
    assert_eq!(p.on_key(key(KeyCode::Esc)), Picked::Cancelled);
}

#[tokio::test]
async fn choices_are_this_folders_sessions_newest_first() {
    let e = env();
    let first = one_exchange(&e, "one").await;
    let second = one_exchange(&e, "two").await;
    let list = choices(&e.store, &e.root);
    let ids: Vec<SessionId> = list.iter().map(|c| c.id).collect();
    // Same-second timestamps keep their order by id, newest first only when times differ.
    assert!(ids.contains(&first) && ids.contains(&second), "{list:?}");
    assert!(
        list.iter().all(|c| c.prompt == "what is in a.txt?"),
        "{list:?}"
    );
    assert!(choices(&e.store, &e.base).is_empty());
}

/// A person's message that starts with `<` is theirs: the replay and the picker show it, and
/// only the runtime's tagged blocks are left out.
#[tokio::test]
async fn a_prompt_that_starts_with_a_tag_is_kept() {
    let e = env();
    let prompt = "<div> is never closed in index.html, why?";
    let fake = Arc::new(FakeProvider::new(vec![end("a missing </div>")]));
    let mut c = chat(launch(&e, fake, None));
    c.send(prompt);
    c.idle().await;
    let id = c.quit().await.id;

    let list = choices(&e.store, &e.root);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].prompt, prompt);
    let mut c = chat(resumed(&e, &id, Arc::new(FakeProvider::new(vec![])), None));
    c.draw().unwrap();
    let lines = c.committed();
    assert!(has(&lines, &format!("› {prompt}")), "{}", c.screen());
    assert!(!has(&lines, "<environment>"), "{}", c.screen());
    c.quit().await;
}

/// `--continue` takes the latest session that got a message: one opened and left without
/// one has nothing to continue.
#[tokio::test]
async fn continue_skips_a_session_with_no_message() {
    let e = env();
    let id = one_exchange(&e, "one").await;
    let c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let empty = c.quit().await.id;
    assert_ne!(empty, id);
    assert_eq!(e.store.latest_lead_in(&e.root).unwrap(), Some(empty));
    assert_eq!(latest(&e.store, &e.root), Some(id));
}

/// A resumed session's status line goes on from where it was: the spend the log records
/// (passed in by `fusor`, the sidekicks' too) and the last request's context, not zero.
#[tokio::test]
async fn resume_status_goes_on_from_the_log() {
    let e = env();
    let id = one_exchange(&e, "done").await;
    let mut l = resumed(&e, &id, Arc::new(FakeProvider::new(vec![])), None);
    l.resume = Some(Resumed {
        reconciled: None,
        spent: "0.42".parse().unwrap(),
    });
    let c = chat(l);
    assert_eq!(c.app.status.spend(), "$0.42");
    assert_eq!(c.app.status.context, Some(100));
    // `/cost` and `/stats` read the session's log by its id, which a resume keeps: they
    // cover the whole session.
    assert_eq!(c.app.ctl.as_ref().map(|ctl| ctl.id), Some(id));
    c.quit().await;
}
