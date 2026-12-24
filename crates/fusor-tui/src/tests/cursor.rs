//! Cursor reports as key events, with the times supplied by the reader.

use super::*;
use futures::FutureExt;

use crate::palette::Background;

fn keys(text: &str) -> Vec<Event> {
    text.chars()
        .map(|ch| {
            let code = if ch == '\x1b' {
                KeyCode::Esc
            } else {
                KeyCode::Char(ch)
            };
            let modifiers = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            Event::Key(KeyEvent::new(code, modifiers))
        })
        .collect()
}

fn input() -> (Input, mpsc::Sender<Stamped>) {
    let (tx, rx) = mpsc::channel(64);
    (
        Input {
            events: Some(rx),
            ..Input::default()
        },
        tx,
    )
}

fn reader(input: &mut Input) -> Events<'_> {
    let mut events = input.events();
    // These events come from the channel. The test runner's stdin may be closed.
    events.hangup.reset_after(Duration::from_secs(3600));
    events
}

fn send(tx: &mpsc::Sender<Stamped>, at: Instant, events: Vec<Event>) {
    for event in events {
        tx.try_send((1, at, Ok(event))).unwrap();
    }
}

async fn split_replies(retry_answered: bool) {
    // The UI was busy. All reads are queued, even the last one, so the
    // test never needs to race a timer or schedule the writer promptly.
    for (start, gap) in [(0, 100), (0, 400), (2000, 100)] {
        let (mut input, tx) = input();
        let retry = Instant::now() - Duration::from_secs(40);
        input.cursor.retry(retry - Duration::from_secs(2), retry);
        if retry_answered {
            input.cursor.answered();
        }
        let escape = retry + Duration::from_millis(start);
        send(&tx, escape, keys("a\x1b"));
        let tail = escape + Duration::from_millis(gap);
        send(&tx, tail, keys("[23;45Rb"));
        if !retry_answered {
            send(&tx, tail, keys("\x1b[1;2R"));
        }
        // Once the last reply has arrived this same sequence is real input.
        send(&tx, tail, keys("\x1b[1;2R"));
        let mut events = reader(&mut input);
        for expected in keys("ab\x1b[1;2R") {
            assert_eq!(
                events.next().now_or_never().unwrap().unwrap().unwrap(),
                expected
            );
        }
        assert!(events.next().now_or_never().is_none());
    }
}

#[tokio::test]
async fn split_cursor_reports_after_fallback() {
    split_replies(false).await;
}

#[tokio::test]
async fn split_cursor_report_after_a_successful_retry() {
    split_replies(true).await;
}

#[tokio::test]
async fn a_split_cursor_report_queued_before_retry_is_also_matched() {
    let (mut input, tx) = input();
    let read = Instant::now();
    send(&tx, read, keys("\x1b[1;2Rx"));
    input.cursor.retry(
        read - Duration::from_secs(2),
        read + Duration::from_millis(1),
    );
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("x"));
}

#[tokio::test]
async fn a_resize_between_split_cursor_report_keys_does_not_release_escape() {
    let (mut input, tx) = input();
    let now = Instant::now();
    input.cursor.retry(now - Duration::from_secs(2), now);
    send(&tx, now, keys("\x1b"));
    send(&tx, now, vec![Event::Resize(80, 24)]);
    send(&tx, now, keys("[1;3Rx"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, [Event::Resize(80, 24), keys("x")[0].clone()]);
}

#[tokio::test]
async fn an_unmatched_prefix_is_replayed_unchanged() {
    let (mut input, tx) = input();
    let now = Instant::now();
    input.cursor.retry(now - Duration::from_secs(2), now);
    let mut original = keys("\x1b[1;x\x1b\x1b[;2R\x1b[1;R\x1b[1;");
    original.push(Event::Paste("2R".into()));
    original.push(Event::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    send(&tx, now, original.clone());
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, original);
}

#[tokio::test]
async fn a_person_typing_after_escape_keeps_the_text() {
    let (mut input, tx) = input();
    let now = Instant::now() - Duration::from_secs(3);
    input.cursor.retry(now - Duration::from_secs(2), now);
    send(&tx, now, keys("\x1b"));
    send(&tx, now + Duration::from_secs(2), keys("[1;2R"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("\x1b[1;2R"));
}

#[tokio::test]
async fn a_lone_escape_wakes_the_reader_after_the_bound() {
    let (mut input, tx) = input();
    let now = Instant::now();
    input.cursor.retry(now - Duration::from_secs(2), now);
    send(&tx, now, keys("\x1b"));
    let mut events = reader(&mut input);
    let event = events.next().await.unwrap().unwrap();
    assert_eq!(event, keys("\x1b")[0]);
    assert!(now.elapsed() >= Duration::from_millis(500));
}

#[tokio::test]
async fn escape_is_immediate_without_outstanding_reports() {
    for state in ["never queried", "answered", "expired"] {
        let (mut input, tx) = input();
        let now = Instant::now();
        if state == "expired" {
            input
                .cursor
                .retry(now - Duration::from_secs(32), now - Duration::from_secs(30));
        }
        if state == "answered" {
            input.cursor.retry(now - Duration::from_secs(2), now);
            input.cursor.answered();
            input.cursor.answered();
        }
        send(&tx, now, keys("\x1b"));
        let mut events = reader(&mut input);
        let event = events.next().now_or_never().expect(state);
        assert_eq!(event.unwrap().unwrap(), keys("\x1b")[0]);
    }
}

fn alt(ch: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT))
}

fn bell() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL))
}

fn osc(body: &str, end: Event) -> Vec<Event> {
    let mut events = vec![alt(']')];
    events.extend(keys(&format!("11;{body}")));
    events.push(end);
    events
}

// Simulate the clock advancing during poll, without scheduling a writer or sleeping.
fn probe(input: &mut Input, start: Instant, chunks: Vec<(u64, Vec<Event>)>) -> (Background, u64) {
    let clock = std::cell::Cell::new(start);
    let mut script = chunks.into_iter().flat_map(|(ms, events)| {
        events
            .into_iter()
            .map(move |event| (start + Duration::from_millis(ms), event))
    });
    let mut out = vec![];
    let answer = input.wait_for_background(
        &mut out,
        || clock.get(),
        |timeout| {
            let end = clock.get() + timeout;
            assert!(end <= start + Duration::from_millis(200));
            if let Some((at, event)) = script.next()
                && at <= end
            {
                clock.set(at);
                return Ok(Some(event));
            }
            clock.set(end);
            Ok(None)
        },
    );
    assert_eq!(out, b"\x1b]11;?\x07");
    (answer, clock.get().duration_since(start).as_millis() as u64)
}

#[tokio::test]
async fn background_replies_accept_both_terminators_and_variable_channel_widths() {
    for (body, answer, typed) in [
        ("rgb:0/00/0000", Background::Dark, ""),
        ("rgb:FF/FFFF/fFf", Background::Light, ""),
        ("rgba:f/F/fff/ffff", Background::Light, ""),
        ("rgb:0/f/0", Background::Light, ""),
        ("rgb:0/0/f", Background::Dark, ""),
        ("rgb:/ff/ff", Background::Unknown, "/ff/ff"),
        ("rgba:f/f/f", Background::Unknown, ""),
        ("rgb:1/2/3/4", Background::Unknown, "/4"),
        ("rgb:fffff/0/0", Background::Unknown, "f/0/0"),
        ("rgb:qq/0/0", Background::Unknown, "qq/0/0"),
    ] {
        for end in [bell(), alt('\\')] {
            let (mut input, tx) = input();
            let start = Instant::now();
            let (got, _) = probe(&mut input, start, vec![(12, osc(body, end.clone()))]);
            assert_eq!(got, answer, "{body}");
            drop(tx);
            // The first impossible byte ends the reply. From there even
            // the apparent terminator belongs to the person.
            let mut expected = keys(typed);
            if !typed.is_empty() {
                expected.push(end);
            }
            let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
            assert_eq!(got, expected, "{body}");
        }
    }
}

#[tokio::test]
async fn background_splits_before_and_across_the_deadline_keep_only_the_typing() {
    let report = keys("\x1b]11;rgb:FFFF/FFFF/FFFF\x1b\\");
    for cut in 1..report.len() {
        for late in [false, true] {
            let (mut input, tx) = input();
            let start = Instant::now();
            let mut chunks = vec![
                (0, keys("before")),
                (48, keys("during")),
                (120, report[..cut].to_vec()),
            ];
            let at = if late { 240 } else { 190 };
            let tail = report[cut..].to_vec();
            if late {
                send(&tx, start + Duration::from_millis(at), tail);
            } else {
                chunks.push((at, tail));
            }
            let (got, waited) = probe(&mut input, start, chunks);
            if late {
                assert_eq!((got, waited), (Background::Unknown, 200));
            } else {
                assert_eq!((got, waited), (Background::Light, 190));
            }
            send(&tx, start + Duration::from_millis(250), keys("after"));
            drop(tx);
            let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
            assert_eq!(got, keys("beforeduringafter"), "split {cut}, late {late}");
        }
    }
}

#[tokio::test]
async fn background_timeout_and_late_reply_share_the_cursor_reader() {
    let (mut input, tx) = input();
    let start = Instant::now();
    let mut typed = keys("a\x1bx");
    typed.extend([alt(']'), Event::Paste("\x1b]11;rgb:0/0/0\x07".into())]);
    assert_eq!(
        probe(&mut input, start, vec![(80, typed.clone())]),
        (Background::Unknown, 200)
    );
    let now = start + Duration::from_secs(3);
    input.cursor.retry(start + Duration::from_secs(1), now);
    send(&tx, now, osc("rgb:f/f/f", bell()));
    send(&tx, now, keys("\x1b[1;3R"));
    send(&tx, now, keys("\x1b[2;4R"));
    // Nothing else is owed. Even another apparent report is now typing.
    let rest = osc("rgb:f/f/f", alt('\\'));
    send(&tx, now, rest.clone());
    typed.extend(rest);
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, typed);
}

#[tokio::test]
async fn background_only_holds_an_ambiguous_start_for_half_a_second() {
    for prefix in [
        keys("\x1b"),
        vec![alt(']')],
        keys("\x1b]1"),
        keys("\x1b]11"),
    ] {
        let (mut input, tx) = input();
        let start = Instant::now() - Duration::from_secs(2);
        probe(&mut input, start, vec![(0, prefix.clone())]);
        let mut events = reader(&mut input);
        for key in prefix {
            assert_eq!(events.next().await.unwrap().unwrap(), key);
        }
        assert!(events.next().now_or_never().is_none());
        drop(tx);
    }
}

#[tokio::test]
async fn background_a_certain_prefix_is_never_replayed_even_after_hold() {
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![(110, keys("\x1b]11;rg"))]);
    let late = start + Duration::from_secs(2);
    let typing = keys("b:0/0/0\x1b\\ok");
    send(&tx, late, typing.clone());
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, typing);
}

#[tokio::test]
async fn background_filter_is_bounded_in_time_and_length() {
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![]);
    input.cursor.retry(start, start);
    let later = start + Duration::from_secs(31);
    let typed = osc("rgb:0/0/0", bell());
    send(&tx, later, typed.clone());
    drop(tx);
    assert_eq!(
        reader(&mut input)
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .await,
        typed
    );

    let (mut input, tx) = self::input();
    probe(
        &mut input,
        start,
        vec![(50, keys(&format!("\x1b]11;{}", "x".repeat(60))))],
    );
    send(&tx, start + Duration::from_secs(1), keys(&"x".repeat(40)));
    send(&tx, later, keys("done"));
    drop(tx);
    let got = reader(&mut input)
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(got, keys(&format!("{}done", "x".repeat(100))));
}

#[test]
fn background_query_needs_two_terminals_colours_and_a_suitable_term() {
    use crate::background::can_query;
    for term in [None, Some(""), Some("dumb"), Some("linux")] {
        assert!(!can_query(true, true, true, term));
    }
    let term = Some("xterm-256color");
    assert!(can_query(true, true, true, term));
    assert!(!can_query(false, true, true, term));
    assert!(!can_query(true, false, true, term));
    assert!(!can_query(true, true, false, term));
}

#[tokio::test]
async fn a_background_reply_that_starts_in_time_can_finish_across_the_filter_boundary() {
    for cut in [1, 3, 8] {
        let (mut input, tx) = input();
        let start = Instant::now();
        probe(&mut input, start, vec![]);
        input.cursor.retry(start, start);
        let report = keys("\x1b]11;rgb:0/0/0\x1b\\ok");
        send(
            &tx,
            start + Duration::from_millis(29990),
            report[..cut].to_vec(),
        );
        send(
            &tx,
            start + Duration::from_millis(30010),
            report[cut..].to_vec(),
        );
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("ok"));
    }
}

fn cursor_reply(input: &Input, events: Vec<Event>) {
    let mut queue = events.into_iter();
    input.cursor.drain(true, || Ok(queue.next())).unwrap();
    assert!(
        queue.next().is_none(),
        "the cursor left input for the next screen"
    );
}

#[tokio::test]
async fn enter_and_escape_cancel_each_other_at_the_trust_question() {
    use crate::ask::{Asking, Question, Row, Step};
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![]);
    cursor_reply(&input, vec![]);
    let mut asking = Asking::new(
        Question {
            text: vec![],
            rows: vec![Row {
                label: "Trust".into(),
                detail: None,
                not_offered: None,
            }],
            marked: Some(0),
            footer: String::new(),
        },
        start - Duration::from_secs(2),
    );
    let burst = [
        Event::Key(KeyCode::Enter.into()),
        Event::Key(KeyCode::Esc.into()),
    ];
    send(&tx, start, burst.to_vec());
    let mut events = reader(&mut input);
    for expected in burst {
        let next = events
            .next()
            .now_or_never()
            .expect("both keys are immediate")
            .unwrap()
            .unwrap();
        assert_eq!(next, expected);
        assert_eq!(asking.on_event(&next, start), Step::Wait);
    }
    assert_eq!(
        asking.on_tick(start + Duration::from_millis(100)),
        Step::Wait
    );
}

#[tokio::test]
async fn a_slow_cursor_does_not_expire_either_half_of_the_queued_colour() {
    let report = keys("\x1b]11;rgb:0/0/0\x1b\\");
    for cut in 1..report.len() {
        let (mut input, tx) = input();
        let start = Instant::now() - Duration::from_secs(3);
        let mut first = keys("before");
        first.extend_from_slice(&report[..cut]);
        probe(&mut input, start, vec![(20, first)]);
        let mut rest = report[cut..].to_vec();
        rest.extend(keys("after"));
        cursor_reply(&input, rest);
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("beforeafter"), "cut at {cut}");
    }
}

#[tokio::test]
async fn the_cursor_drain_finishes_before_any_reader_or_hidden_key_prompt() {
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![(10, keys("one"))]);
    let mut queued = keys("two");
    queued.extend(osc("rgb:0/0/0", bell()));
    queued.extend(keys("three"));
    cursor_reply(&input, queued);
    // A hidden prompt cannot see a late tail. The visible reader owns all
    // the non-report events, including those that follow the terminator.
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("onetwothree"));
}

#[tokio::test]
async fn a_screen_handoff_cannot_consume_the_next_screens_typing() {
    for prefix in ["\x1b]11;rgb:0/", "\x1b]1"] {
        let (mut input, tx) = input();
        probe(&mut input, Instant::now(), vec![(10, keys(prefix))]);
        cursor_reply(&input, vec![]);
        drop(reader(&mut input));
        let typed = keys("face\x1b");
        for event in typed.clone() {
            tx.try_send((2, Instant::now(), Ok(event))).unwrap();
        }
        let mut second = reader(&mut input);
        for key in typed {
            assert_eq!(second.next().now_or_never().unwrap().unwrap().unwrap(), key);
        }
    }
}

#[tokio::test]
async fn a_reply_queued_behind_the_previous_screens_enter_can_finish_on_the_next_screen() {
    let mut report = keys("\x1b]11;rgb:0/0/0");
    report.push(bell());
    for cut in 1..report.len() {
        let (mut input, tx) = input();
        let now = Instant::now();
        probe(&mut input, now, vec![]);
        input.cursor.retry(now, now);
        input.cursor.drain(false, || Ok(None)).unwrap();
        let enter = key(KeyCode::Enter);
        send(&tx, now, vec![enter.clone()]);
        send(&tx, now, keys("old"));
        send(&tx, now, report[..cut].to_vec());
        assert_eq!(reader(&mut input).next().await.unwrap().unwrap(), enter);
        for event in &report[cut..] {
            tx.try_send((2, now, Ok(event.clone()))).unwrap();
        }
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert!(got.is_empty(), "split at {cut}: {got:?}");
    }
}

#[tokio::test]
async fn an_unmatched_reply_prefix_only_replays_the_new_screens_keys() {
    for prefix in ["\x1b", "\x1b]1", "\x1b[1;"] {
        let (mut input, tx) = input();
        let now = Instant::now();
        probe(&mut input, now, vec![]);
        input.cursor.retry(now, now);
        send(&tx, now, keys(prefix));
        assert!(reader(&mut input).next().now_or_never().is_none());
        for event in keys("1x") {
            tx.try_send((2, now, Ok(event))).unwrap();
        }
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("1x"), "{prefix:?}");
    }
}

#[tokio::test]
async fn a_confirmed_colour_body_survives_a_screen_handoff_after_cursor_timeout() {
    for split in ["\x1b]11;", "\x1b]11;rgb:0/", "\x1b]11;rgb:0/0/0\x1b"] {
        let (mut input, tx) = input();
        let now = Instant::now();
        probe(&mut input, now, vec![]);
        input.cursor.retry(now, now);
        input.cursor.drain(false, || Ok(None)).unwrap();
        send(&tx, now, keys(split));
        assert!(reader(&mut input).next().now_or_never().is_none());
        let rest = &"\x1b]11;rgb:0/0/0\x1b\\face"[split.len()..];
        for event in keys(rest) {
            tx.try_send((2, now, Ok(event))).unwrap();
        }
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("face"), "{split:?}");
    }
}

#[test]
fn a_read_that_finishes_after_the_frame_is_stamped_after_it() {
    let mut frame = Instant::now();
    let (turn, at, event) = read_stamped(1, |_| {
        // A partial input sequence can block even a zero-time poll.
        std::thread::sleep(Duration::from_millis(1));
        frame = Instant::now();
        Ok(Some(key(KeyCode::Char('y'))))
    })
    .unwrap();
    assert_eq!(turn, 1);
    assert_eq!(event.unwrap(), key(KeyCode::Char('y')));
    assert!(at >= frame);
}

#[tokio::test]
async fn an_old_screens_terminator_or_escape_cannot_change_the_next_screens_keys() {
    for terminated in [true, false] {
        let (mut input, tx) = input();
        let now = Instant::now();
        probe(&mut input, now, vec![]);
        input.cursor.retry(now, now);
        input.cursor.drain(false, || Ok(None)).unwrap();
        send(&tx, now, keys("\x1b]11;rgb:0/0/0"));
        if !terminated {
            send(&tx, now, keys("\x1b"));
        }
        let mut first = reader(&mut input);
        assert!(first.next().now_or_never().is_none());
        if terminated {
            // Read by the thread, but still in the old turn's channel.
            send(&tx, now, vec![bell()]);
        }
        drop(first);
        for event in keys("face") {
            tx.try_send((2, now, Ok(event))).unwrap();
        }
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("face"), "terminated={terminated}");
    }
}

#[tokio::test]
async fn a_real_escape_before_the_late_osc_is_delivered_once() {
    for mut report in [osc("rgb:0/0/0", bell()), keys("\x1b]11;rgb:0/0/0\x1b\\")] {
        let (mut input, tx) = input();
        probe(&mut input, Instant::now(), vec![(10, keys("\x1b"))]);
        report.extend(keys("ok"));
        cursor_reply(&input, report);
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("\x1bok"));
    }
}

#[tokio::test]
async fn a_resize_never_waits_for_a_partial_report() {
    for prefix in ["\x1b", "\x1b[1;", "\x1b]1", "\x1b]11;rgb:0/"] {
        let (mut input, tx) = input();
        let start = Instant::now();
        probe(&mut input, start, vec![]);
        input.cursor.retry(start, start);
        send(&tx, start, keys(prefix));
        send(&tx, start, vec![Event::Resize(90, 20)]);
        let mut events = reader(&mut input);
        assert_eq!(
            events
                .next()
                .now_or_never()
                .expect(prefix)
                .unwrap()
                .unwrap(),
            Event::Resize(90, 20)
        );
    }
}

#[tokio::test]
async fn an_invalid_body_byte_finishes_the_report_and_is_itself_input() {
    let cases = [
        vec![Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ))],
        vec![Event::Key(KeyCode::Enter.into())],
        vec![Event::Key(KeyCode::Left.into())],
        keys("\x1bq"),
        keys("q"),
        keys(" "),
        keys("/"),
        vec![Event::Paste("paste".into())],
    ];
    for typed in cases {
        let (mut input, tx) = input();
        let start = Instant::now();
        probe(&mut input, start, vec![(50, keys("\x1b]11;rgb:0/"))]);
        send(&tx, start + Duration::from_millis(250), typed.clone());
        send(&tx, start + Duration::from_millis(251), keys("abc"));
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, [typed, keys("abc")].concat());
    }
}

#[tokio::test]
async fn a_body_expires_after_half_a_second_without_input_and_gives_back_escape() {
    let (mut input, tx) = input();
    let start = Instant::now() - Duration::from_secs(2);
    probe(&mut input, start, vec![(50, keys("\x1b]11;rgb:f/\x1b"))]);
    let mut events = reader(&mut input);
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(100), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        Event::Key(KeyCode::Esc.into())
    );
    send(&tx, Instant::now(), keys("face"));
    drop(tx);
    let got: Vec<_> = events.map(Result::unwrap).collect().await;
    assert_eq!(got, keys("face"));
}

#[tokio::test]
async fn a_failed_write_or_flush_can_still_leave_a_background_reply() {
    struct Broken(bool);
    impl std::io::Write for Broken {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0 {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(bytes.len())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    for write in [true, false] {
        let (mut input, tx) = input();
        assert_eq!(
            input.wait_for_background(&mut Broken(write), Instant::now, |_| panic!("failed write")),
            Background::Unknown
        );
        send(&tx, Instant::now(), osc("rgb:f/f/f", bell()));
        send(&tx, Instant::now(), keys("ok"));
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        assert_eq!(got, keys("ok"));
    }
}

#[test]
fn the_background_query_never_changes_shared_file_status_flags() {
    let query = include_str!("../background.rs");
    for forbidden in ["OFlags::NONBLOCK", "fcntl_setfl", "ioctl_fionbio"] {
        assert!(!query.contains(forbidden), "{forbidden}");
    }
    let manifest = include_str!("../../Cargo.toml");
    assert!(
        !manifest
            .lines()
            .any(|line| line.starts_with("rustix ") && line.contains("\"fs\""))
    );
}

#[tokio::test]
async fn a_cursor_retry_still_owed_cannot_keep_osc_armed() {
    let (mut input, tx) = input();
    let now = Instant::now();
    probe(&mut input, now, vec![]);
    input.cursor.retry(now, now);
    input.cursor.answered();
    cursor_reply(&input, keys("\x1b"));
    let rest = keys("]11;rgb:0/0/0\x1b\\");
    send(&tx, Instant::now(), rest);
    send(&tx, Instant::now(), keys("\x1b[1;3Rok"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("\x1b]11;rgb:0/0/0\x1b\\ok"));
}

#[tokio::test]
async fn a_split_cursor_after_fallback_also_ends_the_osc_wait() {
    let (mut input, tx) = input();
    let now = Instant::now();
    probe(&mut input, now, vec![]);
    input.cursor.retry(now, now);
    input.cursor.drain(false, || Ok(None)).unwrap();
    send(&tx, now, keys("\x1b[1;2R"));
    let typed = osc("rgb:f/0/f", bell());
    send(&tx, now, typed.clone());
    send(&tx, now, keys("\x1b[2;3R"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, typed);
}

#[tokio::test]
async fn a_colour_body_times_out_between_bytes_only_on_an_idle_gap() {
    let (mut input, tx) = input();
    let now = Instant::now();
    probe(&mut input, now, vec![(50, keys("\x1b]11;r"))]);
    for (i, key) in keys("gb:f/f/").into_iter().enumerate() {
        send(
            &tx,
            now + Duration::from_millis(400 * (1 + i as u64)),
            vec![key],
        );
    }
    send(&tx, now + Duration::from_millis(3301), keys("face"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("face"));
}

#[tokio::test]
async fn a_split_cursor_report_can_interrupt_an_unterminated_colour() {
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![]);
    input.cursor.retry(start, start);
    input.cursor.drain(false, || Ok(None)).unwrap();
    send(&tx, start, keys("\x1b]11;rgb:0/\x1b[1;3Rnext\x1b[2;5R"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("next"));
}

#[tokio::test]
async fn a_cursor_timeout_without_new_bytes_does_not_renew_the_body() {
    for resize in [false, true] {
        let (mut input, tx) = input();
        let start = Instant::now() - Duration::from_secs(4);
        probe(&mut input, start, vec![(10, keys("\x1b]11;rgb:0/"))]);
        input.cursor.retry(start, start + Duration::from_secs(2));
        let mut queued = resize.then_some(Event::Resize(100, 30));
        input.cursor.drain(false, || Ok(queued.take())).unwrap();
        send(&tx, Instant::now(), keys("face"));
        drop(tx);
        let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
        let expected: Vec<_> = resize
            .then_some(Event::Resize(100, 30))
            .into_iter()
            .chain(keys("face"))
            .collect();
        assert_eq!(got, expected);
    }
}
