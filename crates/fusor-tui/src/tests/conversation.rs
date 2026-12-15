//! From live events to the styled cells sent to the terminal.
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::Line;

use super::*;

fn take(a: &mut App, width: u16) -> Vec<Line<'static>> {
    row_lines(&a.transcript.take_pending(), width, a)
}

fn screen(lines: &[Line<'_>]) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, lines.len() as u16));
    draw_lines(lines, &mut buf);
    buf
}

fn plain(a: &mut App) -> Vec<String> {
    take(a, 80).iter().map(ToString::to_string).collect()
}

fn run(a: &mut App, name: &str, arg: &str, output: &str, failed: bool) {
    let input = json!({"file_path": arg, "pattern": arg, "url": arg, "command": arg});
    a.on_live(call("id", name, input));
    a.on_live(result("id", output, failed));
}

#[test]
fn prose_is_led_by_a_blue_mark_and_starts_at_column_two() {
    let (mut a, _rx) = app(&env());
    a.true_colour = true;
    a.colour_enabled = true;
    a.on_live(delta("This is **bold**"));
    let mut term = Terminal::new(TestBackend::new(80, LIVE_HEIGHT)).unwrap();
    term.draw(|f| render(&a, f)).unwrap();
    let live = term.backend().buffer();
    let y = rows(live).iter().position(|l| l.contains("This")).unwrap() as u16;
    assert_eq!(rows(live)[usize::from(y)], "● This is bold");
    assert_eq!(live[(0, y)].fg, Color::Rgb(59, 157, 255));
    a.on_live(delta("\nnext"));
    a.on_live(LiveEvent::BlockDone);
    let buf = screen(&take(&mut a, 80));
    assert_eq!(rows(&buf), ["● This is bold", "  next"]);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(59, 157, 255));
    assert_eq!(buf[(2, 0)].fg, Color::Reset);
    assert!(buf[(10, 0)].modifier.contains(Modifier::BOLD));
}

#[test]
fn wrapped_prose_never_returns_to_column_zero() {
    let long = "0123456789".repeat(9);
    for width in [20, 40, 80] {
        for src in [
            long.clone(),
            format!("- {long}"),
            format!("```\n{long}\n```"),
            format!("| x | y |\n|---|---|\n| {long} | z |"),
        ] {
            let (mut a, _rx) = app(&env());
            a.on_live(delta(&src));
            a.on_live(LiveEvent::BlockDone);
            let lines = take(&mut a, width);
            assert!(lines.len() >= 2);
            assert!(lines[0].to_string().starts_with("● "), "{lines:?}");
            assert!(
                lines[1..].iter().all(|l| l.to_string().starts_with("  ")),
                "{lines:?}"
            );
            assert!(lines.iter().all(|l| l.width() <= usize::from(width)));
            let text: String = lines
                .iter()
                .map(|l| l.to_string().chars().skip(2).collect::<String>())
                .collect();
            assert!(text.contains(&long), "{text:?}");
        }
    }
}

#[test]
fn a_users_message_has_a_cyan_mark_and_bold_text() {
    let (mut a, _rx) = app(&env());
    a.colour_enabled = true;
    a.transcript.user("First line\nmore");
    let buf = screen(&take(&mut a, 7));
    assert_eq!(rows(&buf), ["› First", "   line", "  more"]);
    assert_eq!(buf[(0, 0)].fg, Color::Cyan);
    for pos in [(2, 0), (3, 1), (2, 2)] {
        assert_eq!(buf[pos].fg, Color::Reset);
        assert!(buf[pos].modifier.contains(Modifier::BOLD));
    }
}

#[test]
fn notes_start_at_column_two() {
    let (mut a, _rx) = app(&env());
    a.transcript.note("1234567890");
    a.on_tasks(vec![], vec!["landed".into()]);
    let buf = screen(&take(&mut a, 8));
    assert_eq!(rows(&buf), ["  123456", "  7890", "", "  landed"]);
    for y in [0, 1, 3] {
        assert!(buf[(2, y)].modifier.contains(Modifier::DIM));
    }
}

#[test]
fn quiet_calls_fold_into_one_summary() {
    let (mut a, _rx) = app(&env());
    for name in ["Read", "NotebookRead", "Read", "Grep", "Glob", "Read"] {
        run(&mut a, name, "a", "contents", false);
        assert!(plain(&mut a).is_empty());
    }
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    let buf = screen(&take(&mut a, 80));
    assert_eq!(rows(&buf), ["  Read 4 files, searched 2 patterns"]);
    assert!(buf[(2, 0)].modifier.contains(Modifier::DIM));
    for name in ["WebFetch", "Glob", "Read"] {
        run(&mut a, name, "a", "contents", false);
    }
    a.transcript.finish();
    assert_eq!(
        plain(&mut a),
        ["", "  Fetched 1 page, searched 1 pattern, read 1 file"]
    );
}

#[test]
fn a_failed_quiet_call_is_not_folded() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "ok", "ok", false);
    run(&mut a, "Read", "missing", "not found", true);
    run(&mut a, "Read", "other", "ok", false);
    a.transcript.finish();
    let lines = plain(&mut a);
    assert_eq!(lines[..2], ["  Read 1 file", ""]);
    assert!(lines[2].starts_with("✗ Read(missing) · "));
    assert_eq!(lines[3..], ["  └ not found", "", "  Read 1 file"]);
}

#[test]
fn anything_else_closes_the_run() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "a", "", false);
    a.on_live(delta("one"));
    assert_eq!(plain(&mut a), ["  Read 1 file"]);
    run(&mut a, "Read", "b", "", false);
    run(&mut a, "Edit", "x", "", false);
    let lines = plain(&mut a);
    assert_eq!(lines[..5], ["", "● one", "", "  Read 1 file", ""]);
    assert!(lines[5].starts_with("✓ Edit(x) · "));
    run(&mut a, "Grep", "x", "", false);
    a.transcript.aside_note("two");
    assert_eq!(plain(&mut a), ["", "  Searched 1 pattern", "", "  two"]);
    run(&mut a, "WebFetch", "a", "", false);
    a.transcript.prompt_card(&["allow?".into()], vec![]);
    assert_eq!(plain(&mut a), ["", "  Fetched 1 page", "", "? allow?"]);
}

#[test]
fn ctrl_o_shows_folded_calls_one_by_one() {
    for committed in [false, true] {
        let (mut a, _rx) = app(&env());
        run(&mut a, "Read", "a", "contents", false);
        run(&mut a, "Glob", "*.rs", "lib.rs", false);
        if committed {
            a.transcript.finish();
            assert_eq!(plain(&mut a), ["  Read 1 file, searched 1 pattern"]);
        }
        press(&mut a, ctrl('o'));
        run(&mut a, "Grep", "fn", "match", false);
        let lines = plain(&mut a);
        assert!(!lines.iter().any(|l| l.contains("Read 1 file")));
        let calls: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with('✓'))
            .collect();
        assert_eq!(calls.len(), 3, "{lines:?}");
        for ((i, header), (label, out)) in calls.into_iter().zip([
            ("✓ Read(a) · ", "  └ contents"),
            ("✓ Glob(*.rs) · ", "  └ lib.rs"),
            ("✓ Grep(fn) · ", "  └ match"),
        ]) {
            assert!(header.starts_with(label), "{header}");
            assert_eq!(lines[i + 1], out);
        }
        press(&mut a, ctrl('o'));
        press(&mut a, ctrl('o'));
        assert!(!plain(&mut a).iter().any(|l| l.starts_with('✓')));
    }
}

#[test]
fn blocks_are_separated_by_exactly_one_blank_row() {
    let (mut a, _rx) = app(&env());
    a.transcript.user("question");
    a.on_live(delta("\nanswer\n\n- list\n\n"));
    a.on_live(LiveEvent::BlockDone);
    run(&mut a, "Read", "a", "", false);
    a.transcript.note("note");
    a.on_live(delta("done"));
    a.transcript.finish();
    assert_eq!(
        plain(&mut a),
        [
            "› question",
            "",
            "● answer",
            "",
            "  • list",
            "",
            "  Read 1 file",
            "",
            "  note",
            "",
            "● done",
        ]
    );
}

#[test]
fn no_row_has_trailing_spaces() {
    let (mut a, _rx) = app(&env());
    a.transcript.user("trailing  \nnext  ");
    a.on_live(delta(" **a**   \n\n```\nx   \n```\n"));
    run(&mut a, "Bash", "echo", "a   \nb\t \n", false);
    a.transcript.note("note   ");
    for line in take(&mut a, 9) {
        let s = line.to_string();
        assert_eq!(s, s.trim_end());
    }
}

#[tokio::test]
async fn streaming_and_committed_rows_have_the_same_spacing_after_the_banner() {
    let e = env();
    let mut launch = launch(&e, Arc::new(FakeProvider::default()), None);
    launch.banner = Some(Banner::Static);
    let mut c = chat(launch);
    c.draw().unwrap();
    c.app.transcript.user("go");
    c.app.on_live(delta("first\nsecond"));
    c.draw().unwrap();
    let mut transcript = c.committed();
    transcript.extend(c.live_region().lines().map(str::to_owned));
    let start = usize::from(banner::HEIGHT);
    assert_eq!(
        transcript[start..start + 5],
        ["", "› go", "", "● first", "  second"]
    );
    c.app.on_live(LiveEvent::BlockDone);
    run(&mut c.app, "Read", "a", "text", false);
    c.draw().unwrap();
    assert_eq!(c.committed()[start..], transcript[start..start + 5]);
    assert_eq!(
        c.live_region().lines().take(2).collect::<Vec<_>>(),
        ["", "  Read 1 file"]
    );
    run(&mut c.app, "Read", "b", "text", false);
    c.draw().unwrap();
    assert_eq!(c.committed()[start..], transcript[start..start + 5]);
    assert_eq!(
        c.live_region().lines().take(2).collect::<Vec<_>>(),
        ["", "  Read 2 files"]
    );
    c.app.transcript.finish();
    c.draw().unwrap();
    assert_eq!(c.committed()[start + 5..], ["", "  Read 2 files"]);
    c.quit().await;
}

#[test]
fn empty_output_and_prompt_lines_do_not_split_blocks() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Bash", "echo", "one\n\n   \nsecond\n", false);
    a.transcript
        .prompt_card(&["ask".into(), "begin\n\nend".into()], vec![]);
    a.colour_enabled = true;
    let buf = screen(&take(&mut a, 80));
    let lines = rows(&buf);
    assert_eq!(buf[(0, 4)].fg, Color::Yellow);
    assert_eq!(buf[(2, 4)].fg, Color::Reset);
    assert_eq!(buf[(2, 5)].fg, Color::Reset);
    assert_eq!(
        lines[1..],
        ["  └ one", "    second", "", "? ask", "  begin", "  end"]
    );
}

#[test]
fn wrapped_output_and_live_notices_keep_their_indents() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Bash", "echo", "123456789012345678\nnext", false);
    let lines = take(&mut a, 20);
    assert_eq!(
        lines[1..]
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["  └ 1234567890123456", "    78", "    next"]
    );
    a.colour_enabled = true;
    a.on_live(delta("Checking"));
    a.notice = Some("not sent".into());
    let mut term = Terminal::new(TestBackend::new(80, LIVE_HEIGHT)).unwrap();
    term.draw(|f| render(&a, f)).unwrap();
    let buf = term.backend().buffer();
    assert_eq!(rows(buf)[..4], ["", "● Checking", "", "  not sent"]);
    assert_eq!(buf[(2, 3)].fg, Color::Red);
}
