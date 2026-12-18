//! Cursor reports as key events, with the times supplied by the reader.

use super::*;
use futures::FutureExt;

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
