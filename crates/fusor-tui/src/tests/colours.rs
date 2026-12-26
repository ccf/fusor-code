//! Each colour has one meaning, in wide and narrow windows and on dark and light terminals:
//! orange is something Fusor needs from the person, and blue is where they can act.

use super::*;
use fusor_agent::{ApprovalCoverage, ApprovalDetails, Asker};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

const WIDTHS: [u16; 2] = [100, 60];

/// How a terminal draws, and the orange and blue it gets.
#[derive(Debug, Clone, Copy)]
struct Scheme {
    enabled: bool,
    true_colour: bool,
    light: bool,
    orange: Color,
    blue: Color,
}

const DARK: Scheme = Scheme {
    enabled: true,
    true_colour: true,
    light: false,
    orange: Color::Rgb(255, 154, 60),
    blue: Color::Rgb(59, 157, 255),
};
const LIGHT: Scheme = Scheme {
    light: true,
    orange: Color::Rgb(140, 72, 0),
    blue: Color::Rgb(0, 85, 170),
    ..DARK
};
const SIXTEEN: Scheme = Scheme {
    true_colour: false,
    orange: Color::Yellow,
    blue: Color::Blue,
    ..DARK
};
const NO_COLOR: Scheme = Scheme {
    enabled: false,
    orange: Color::Reset,
    blue: Color::Reset,
    ..DARK
};

const ANSWER: &str = "# Plan\n\n- run `cargo test` on [the docs](https://example.com)\n1. then stop\n\n> quoted\n\n```rust\n// a comment\nlet name = \"text\";\n```\n";

fn app_in(s: Scheme) -> App {
    let (mut a, _rx) = app(&env());
    a.set_colours(s.enabled, s.true_colour, s.light);
    a
}

/// The live region, with room above it for what the chat is saying.
fn live(a: &App, width: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
    term.draw(|f| render(a, f)).unwrap();
    term.backend().buffer().clone()
}

/// The rows that would go to the scrollback.
fn committed(a: &mut App, width: u16) -> Buffer {
    let rows = a.transcript.take_pending();
    let lines = crate::render::row_lines(&rows, width, a);
    let mut buf = Buffer::empty(ratatui::layout::Rect::new(0, 0, width, lines.len() as u16));
    crate::render::draw_lines(&lines, &mut buf);
    buf
}

/// The text drawn in `colour`, one entry for each run of cells.
fn drawn_in(buf: &Buffer, colour: Color) -> Vec<String> {
    let mut out = Vec::new();
    for y in 0..buf.area.height {
        let mut run = String::new();
        for x in 0..=buf.area.width {
            if x < buf.area.width && buf[(x, y)].fg == colour {
                run.push_str(buf[(x, y)].symbol());
            } else if !run.trim().is_empty() {
                out.push(std::mem::take(&mut run).trim().to_owned());
            } else {
                run.clear();
            }
        }
    }
    out
}

fn ask(a: &mut App, width: u16) {
    ask_now(a, "git push", Asker::Lead, ApprovalCoverage::None);
    a.pause();
    a.announce_prompt(width, true);
}

/// A question that appears while the person may be typing.
fn ask_now(a: &mut App, command: &str, asker: Asker, coverage: ApprovalCoverage) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::mem::forget(rx);
    a.on_request(
        fusor_agent::ApprovalRequest {
            details: ApprovalDetails {
                coverage,
                ..Default::default()
            },
            tool: "Bash".into(),
            input: json!({ "command": command }),
            cwd: "/repo".into(),
            reason: "not on the allow list".into(),
            asker,
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
}

fn luminance(colour: Color) -> f64 {
    let Color::Rgb(r, g, b) = colour else {
        panic!("{colour:?} is the terminal's to choose");
    };
    let channel = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

fn contrast(a: f64, b: f64) -> f64 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn nothing_is_orange_until_fusor_needs_the_person() {
    for s in [DARK, LIGHT, SIXTEEN] {
        for width in WIDTHS {
            let mut a = app_in(s);
            a.status.mode = fusor_policy::PermissionMode::Plan;
            a.transcript.user("hello");
            a.on_live(delta(ANSWER));
            a.on_live(LiveEvent::BlockDone);
            let case = format!("{s:?} at {width}");
            assert!(
                drawn_in(&committed(&mut a, width), s.orange).is_empty(),
                "{case}"
            );
            for busy in [false, true] {
                a.busy = busy;
                for ms in [0, 220, 440] {
                    a.spark = banner::spark(Duration::from_millis(ms));
                    let orange = drawn_in(&live(&a, width), s.orange);
                    assert!(orange.is_empty(), "{case}: {orange:?}");
                }
            }

            ask(&mut a, width);
            let title = "The lead wants to run a command";
            for (buf, waiting) in [(committed(&mut a, width), false), (live(&a, width), true)] {
                let screen = rows(&buf);
                let bars = screen
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.starts_with('▌'));
                let mut count = 0;
                for (y, _) in bars {
                    assert_eq!(buf[(0, y as u16)].fg, s.orange, "{case}");
                    count += 1;
                }
                assert!(count > 0, "{case}: {screen:#?}");
                let orange = drawn_in(&buf, s.orange);
                let words: Vec<_> = orange
                    .iter()
                    .map(|s| s.trim_start_matches('▌').trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                let mut expected = vec![title];
                if waiting {
                    expected.push("Waiting for your answer");
                }
                assert_eq!(words, expected, "{case}: {screen:#?}");
            }
        }
    }
}

#[test]
fn blue_is_where_the_person_can_act() {
    for s in [DARK, LIGHT, SIXTEEN] {
        for width in WIDTHS {
            let case = format!("{s:?} at {width}");
            let mut a = app_in(s);
            a.transcript.user("hello");
            assert_eq!(drawn_in(&committed(&mut a, width), s.blue), ["›"], "{case}");
            // Headings, bullets, code and the answer's dot are text. A link can be opened.
            a.on_live(delta(ANSWER));
            a.on_live(LiveEvent::BlockDone);
            assert_eq!(
                drawn_in(&committed(&mut a, width), s.blue),
                ["the docs"],
                "{case}"
            );

            assert_eq!(
                drawn_in(&live(&a, width), s.blue)
                    .first()
                    .map(String::as_str),
                Some("›"),
                "{case}"
            );
            for c in "/mod".chars() {
                a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            let buf = live(&a, width);
            assert_eq!(drawn_in(&buf, s.blue), ["❯", "el", "›"], "{case}");
            let y = rows(&buf)
                .iter()
                .position(|r| r.starts_with("❯ /model "))
                .unwrap() as u16;
            for x in 2..6 {
                assert!(
                    buf[(x, y)]
                        .modifier
                        .contains(Modifier::BOLD | Modifier::UNDERLINED)
                );
                assert_eq!(buf[(x, y)].fg, Color::Reset);
            }

            // Keys that do not act yet are not blue.
            let mut a = app_in(s);
            a.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            ask_now(&mut a, "git push", Asker::Lead, ApprovalCoverage::None);
            let buf = live(&a, width);
            assert!(
                rows(&buf)
                    .iter()
                    .any(|r| r.contains("(keys active in a moment)"))
            );
            assert!(
                !drawn_in(&buf, s.blue).iter().any(|t| t.contains("moment")),
                "{case}"
            );

            let mut a = app_in(s);
            ask_now(
                &mut a,
                "make lint",
                Asker::Sidekick {
                    task: fusor_protocol::task::TaskId(1),
                    model: "claude-haiku-5-5".into(),
                },
                ApprovalCoverage::All,
            );
            a.pause();
            let buf = live(&a, width);
            let blue = drawn_in(&buf, s.blue);
            for key in ["y", "a", "n", "Tab"] {
                assert!(blue.contains(&key.to_owned()), "{case}: {blue:?}");
            }
            assert!(rows(&buf).iter().any(|s| s == "▌ n    No"));
            assert!(drawn_in(&buf, Color::Red).is_empty(), "{case}");
            a.frame_drawn();
            a.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
            a.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            let buf = live(&a, width);
            let screen = rows(&buf);
            let y = screen
                .iter()
                .position(|s| s == "▌ ❯ everywhere in this session")
                .unwrap_or_else(|| panic!("{case}: {screen:#?}")) as u16;
            assert_eq!(buf[(2, y)].fg, s.blue);
            assert!(buf[(4, y)].modifier.contains(Modifier::BOLD));
            assert!(drawn_in(&buf, Color::Green).is_empty(), "{case}");
        }
    }
}

#[test]
fn code_takes_the_terminals_own_text_colour_and_stays_readable() {
    let edit = json!({"file_path": "a.rs", "old_string": "", "new_string": "// a comment\nlet name = \"text\";\n"});
    for (s, paper, least) in [
        (DARK, 0.0, 4.0),
        (LIGHT, 1.0, 5.0),
        (SIXTEEN, 0.0, 0.0),
        (NO_COLOR, 0.0, 0.0),
    ] {
        for width in WIDTHS {
            let case = format!("{s:?} at {width}");
            let mut a = app_in(s);
            a.on_live(delta(ANSWER));
            a.on_live(LiveEvent::BlockDone);
            a.on_live(call("e", "Edit", edit.clone()));
            a.on_live(result("e", "ok", false));
            let buf = committed(&mut a, width);
            let screen = rows(&buf);
            let code: Vec<usize> = (0..screen.len())
                .filter(|y| screen[*y].contains("// a comment") || screen[*y].contains("let name"))
                .collect();
            assert_eq!(code.len(), 4, "{case}: {screen:?}");
            let mut hues = std::collections::HashSet::new();
            for y in code {
                let row = &screen[y];
                let name = row.find("name").map(|i| row[..i].width() as u16);
                if let Some(x) = name {
                    assert_eq!(buf[(x, y as u16)].fg, Color::Reset, "{case}");
                }
                for x in 0..width {
                    let cell = &buf[(x, y as u16)];
                    assert_eq!(cell.bg, Color::Reset, "{case}");
                    if matches!(cell.fg, Color::Rgb(..)) {
                        hues.insert(cell.fg);
                        let ratio = contrast(luminance(cell.fg), paper);
                        assert!(ratio >= least, "{case}: {:?} is {ratio:.2}:1", cell.fg);
                    }
                }
            }
            // The theme's colours need true colour. Elsewhere code is plain.
            assert_eq!(hues.is_empty(), !(s.enabled && s.true_colour), "{case}");
            if hues.is_empty() {
                assert!(drawn_in(&buf, Color::Cyan).is_empty(), "{case}");
            }
        }
    }
}

#[test]
fn the_spark_is_yellow_on_dark_true_colour_and_plain_elsewhere() {
    for (s, plain) in [
        (DARK, false),
        (LIGHT, true),
        (SIXTEEN, true),
        (NO_COLOR, true),
    ] {
        for width in WIDTHS {
            let mut a = app_in(s);
            a.on_live(LiveEvent::Resumed);
            a.on_live(call("r", "Bash", json!({"command": "sleep 1"})));
            for ms in [0, 220, 440] {
                a.spark = banner::spark(Duration::from_millis(ms));
                let buf = live(&a, width);
                let mark = a.spark.0.to_string();
                let sparks: Vec<Color> = (0..24)
                    .filter(|y| buf[(0, *y)].symbol() == mark)
                    .map(|y| buf[(0, y)].fg)
                    .collect();
                assert_eq!(sparks.len(), 2, "{s:?}: {:?}", rows(&buf));
                for fg in sparks {
                    assert_eq!(fg == Color::Reset, plain, "{s:?} at {width}");
                    assert!(plain || fg != s.orange, "{s:?} at {width}");
                }
                let state = rows(&buf)
                    .iter()
                    .position(|r| r.contains("Working"))
                    .unwrap();
                let cell = &buf[(2, state as u16)];
                assert_eq!(cell.fg, Color::Reset, "{s:?} at {width}");
                assert!(cell.modifier.contains(Modifier::BOLD));
            }
        }
    }
}

/// Where colours are few or off, code in a sentence is still told apart by its backticks.
#[test]
fn code_in_a_sentence_keeps_its_backticks() {
    let mut a = app_in(NO_COLOR);
    a.on_live(delta("run `cargo test` or ``a ` b``\n"));
    a.on_live(LiveEvent::BlockDone);
    assert_eq!(
        rows(&committed(&mut a, 60)),
        ["● run `cargo test` or ``a ` b``"]
    );
}

#[test]
fn a_muted_bar_follows_each_wrapped_reason_and_stays_without_colour() {
    use crate::palette::Background;
    for (scheme, bg) in [
        (DARK, Background::Dark),
        (LIGHT, Background::Light),
        (NO_COLOR, Background::Unknown),
        (SIXTEEN, Background::Dark),
    ] {
        let mut a = app_in(scheme);
        a.background = bg;
        a.set_colours(scheme.enabled, scheme.true_colour, scheme.light);
        a.on_live(call("b", "Bash", json!({"command":"check"})));
        let reason = "Your deny rule Bash(git push:*) matches it. It did not run.";
        a.on_live(result("b", reason, true));
        let pending = a.transcript.take_pending();
        for width in [100, 60, 100] {
            let lines = crate::render::row_lines(&pending, width, &a);
            let mut buf = Buffer::empty(ratatui::layout::Rect::new(0, 0, width, 3));
            crate::render::draw_lines(&lines, &mut buf);
            if width == 60 {
                assert_eq!(
                    rows(&buf)[1..],
                    [
                        "  │ Your deny rule Bash(git push:*) matches it. It did not",
                        "  │ run."
                    ]
                );
            } else {
                assert_eq!(rows(&buf)[1], format!("  │ {reason}"));
            }
            for y in 1..lines.len() as u16 {
                let bar = &buf[(2, y)];
                let muted = a.palette().muted();
                assert_eq!(bar.fg, muted.fg.unwrap_or(Color::Reset));
                assert_eq!(bar.modifier, muted.add_modifier);
                assert_eq!(buf[(4, y)].fg, Color::Reset);
                assert_eq!(buf[(4, y)].modifier, Modifier::empty());
            }
        }
    }
}

#[test]
fn a_reported_background_sets_the_accents_and_all_dim_text() {
    use crate::palette::Background;
    for (background, scheme, grey) in [
        (Background::Dark, LIGHT, Color::Rgb(139, 148, 158)),
        (Background::Light, DARK, Color::Rgb(89, 99, 110)),
    ] {
        let mut a = app_in(scheme);
        a.background = background;
        a.set_colours(true, true, scheme.light);
        let accent = if scheme.light { DARK.blue } else { LIGHT.blue };
        assert_eq!(a.palette().act.fg, Some(accent));
        assert_eq!(a.palette().dim.fg, Some(grey));
        assert_eq!(a.palette().muted().fg, Some(grey));
        a.on_live(delta(ANSWER));
        a.on_live(LiveEvent::BlockDone);
        a.on_live(call("r", "Bash", json!({"command": "pwd"})));
        a.on_live(result("r", "some output\nlast line", false));
        let history = committed(&mut a, 100);
        let muted = drawn_in(&history, grey);
        for text in ["(https://example.com)", "│", "some output"] {
            assert!(
                muted.iter().any(|s| s.contains(text)),
                "{text} in {muted:?}"
            );
        }
        assert!(!rows(&history).iter().any(|s| s.contains("```")));
        assert!(rows(&history).iter().any(|s| s == "  │ last line"));
        assert!(!muted.iter().any(|s| s.contains("last line")));
        a.update_notice = Some("update available".to_owned());
        for buf in [&history, &live(&a, 100)] {
            assert!(!drawn_in(buf, grey).is_empty());
            assert!(
                buf.content
                    .iter()
                    .all(|cell| !cell.modifier.contains(Modifier::DIM))
            );
        }
    }
}

#[test]
fn dim_and_tints_need_both_true_colour_and_an_answer() {
    use crate::palette::Background;
    for (scheme, background) in [
        (LIGHT, Background::Unknown),
        (DARK, Background::Unknown),
        (SIXTEEN, Background::Dark),
        (NO_COLOR, Background::Light),
    ] {
        let mut a = app_in(scheme);
        a.background = background;
        let c = a.palette();
        assert_eq!(c.act.fg.unwrap_or(Color::Reset), scheme.blue);
        assert_eq!(c.background, Background::Unknown);
        assert_eq!(c.dim.add_modifier.contains(Modifier::DIM), scheme.enabled);
        assert_eq!(c.dim.fg, None);
        assert!(c.muted().add_modifier.contains(Modifier::DIM));
    }
}

#[test]
fn dim_rows_queued_before_the_background_was_known_use_the_drawn_palette() {
    use crate::palette::Background;
    let mut a = app_in(DARK);
    a.on_live(delta("see [the docs](https://example.com)\n"));
    a.on_live(LiveEvent::BlockDone);
    a.on_live(call("r", "Bash", json!({"command": "pwd"})));
    a.on_live(result("r", "checking\nresult", false));
    a.background = Background::Light;
    let history = committed(&mut a, 100);
    let grey = drawn_in(&history, Color::Rgb(89, 99, 110));
    assert!(grey.iter().any(|s| s.contains("(https://example.com)")));
    assert!(grey.iter().any(|s| s == "│ checking"));
    assert!(!grey.iter().any(|s| s.contains("result")));
    assert!(
        history
            .content()
            .iter()
            .all(|cell| !cell.modifier.contains(Modifier::DIM))
    );
}
