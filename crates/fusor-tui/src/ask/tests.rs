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
    assert_eq!(shown_safely("a\u{200b}β"), "a\u{200b}β");
}

#[test]
fn a_rule_is_cut_at_80_characters_and_a_path_is_never_cut() {
    let prefix = "界".repeat(79);
    let text = format!("{prefix}\nend");
    assert_eq!(shown_rule(&text), format!("{prefix}?"));
    assert_eq!(shown_safely(&text), format!("{prefix}?end"));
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
