//! Approval regressions across the queue, viewport and input reader.

use super::*;
use fusor_agent::{ApprovalCause, ApprovalCoverage, ApprovalDetails, Asker, SkillCommand};
use fusor_protocol::{AskClass, task::TaskId};
use ratatui::style::Modifier;

fn command(text: &str) -> ApprovalRequest {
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
    let (mut a, mut rx) = app(&env());
    let (tx, _ans) = oneshot::channel();
    a.on_request(command("make"), tx);
    a.frame_drawn();
    a.on_paste("unfinished draft");
    // The cursor drain timestamps the entire batch together. The frame
    // reaches the terminal between delivery of the two queued keys.
    let read = Instant::now();
    a.on_key_at(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), read);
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
