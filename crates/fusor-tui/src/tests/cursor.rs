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
    for (body, answer) in [
        ("rgb:0/00/0000", Background::Dark),
        ("rgb:FF/FFFF/fFf", Background::Light),
        ("rgba:f/F/fff/ffff", Background::Light),
        ("rgb:0/f/0", Background::Light),
        ("rgb:0/0/f", Background::Dark),
        ("rgb:/ff/ff", Background::Unknown),
        ("rgba:f/f/f", Background::Unknown),
        ("rgb:1/2/3/4", Background::Unknown),
        ("rgb:fffff/0/0", Background::Unknown),
        ("rgb:qq/0/0", Background::Unknown),
    ] {
        for end in [bell(), alt('\\')] {
            let (mut input, tx) = input();
            let start = Instant::now();
            let (got, _) = probe(&mut input, start, vec![(12, osc(body, end))]);
            assert_eq!(got, answer, "{body}");
            drop(tx);
            assert!(reader(&mut input).next().await.is_none());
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
    send(&tx, now, keys("\x1b[1;3R"));
    send(&tx, now, osc("rgb:f/f/f", bell()));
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
    send(&tx, late, keys("b:0/0/0\x1b\\ok"));
    drop(tx);
    let got: Vec<_> = reader(&mut input).map(Result::unwrap).collect().await;
    assert_eq!(got, keys("ok"));
}

#[tokio::test]
async fn background_filter_is_bounded_in_time_and_length() {
    let (mut input, tx) = input();
    let start = Instant::now();
    probe(&mut input, start, vec![]);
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
    assert_eq!(got, keys(&format!("{}done", "x".repeat(36))));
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

#[test]
fn background_polling_returns_the_original_descriptor_flags() {
    use rustix::fs::{OFlags, fcntl_getfl};
    use std::os::unix::net::UnixStream;
    for already_nonblocking in [false, true] {
        let (fd, _other) = UnixStream::pair().unwrap();
        fd.set_nonblocking(already_nonblocking).unwrap();
        let before = fcntl_getfl(&fd).unwrap();
        {
            let _guard = crate::background::Nonblocking::new(&fd).unwrap();
            assert!(fcntl_getfl(&fd).unwrap().contains(OFlags::NONBLOCK));
        }
        assert_eq!(fcntl_getfl(&fd).unwrap(), before);
    }
}
