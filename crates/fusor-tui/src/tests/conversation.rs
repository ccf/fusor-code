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
fn prose_is_led_by_a_plain_mark_and_starts_at_column_two() {
    let (mut a, _rx) = app(&env());
    a.true_colour = true;
    a.colour_enabled = true;
    a.on_live(delta("This is **bold**"));
    let mut term = Terminal::new(TestBackend::new(80, LIVE_HEIGHT)).unwrap();
    term.draw(|f| render(&a, f)).unwrap();
    let live = term.backend().buffer();
    let y = rows(live).iter().position(|l| l.contains("This")).unwrap() as u16;
    assert_eq!(rows(live)[usize::from(y)], "● This is bold");
    assert_eq!(live[(0, y)].fg, Color::Reset);
    a.on_live(delta("\nnext"));
    a.on_live(LiveEvent::BlockDone);
    let buf = screen(&take(&mut a, 80));
    assert_eq!(rows(&buf), ["● This is bold", "  next"]);
    assert_eq!(buf[(0, 0)].fg, Color::Reset);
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
            if src.starts_with("```") {
                assert_eq!(lines[0].to_string(), "●");
                assert_eq!(
                    lines[1..].iter().map(Line::to_string).collect::<String>(),
                    format!("  {long}")
                );
                assert!(lines.iter().all(|l| l.width() <= usize::from(width)));
                continue;
            }
            assert!(lines[0].to_string().starts_with("● "), "{lines:?}");
            assert!(
                lines[1..].iter().all(|l| l.to_string().starts_with("  ")),
                "{lines:?}"
            );
            assert!(lines.iter().all(|l| l.width() <= usize::from(width)));
            // A word longer than the row is cut, and its rows are indented alike.
            let text: String = lines
                .iter()
                .flat_map(|l| l.to_string().chars().skip(2).collect::<Vec<_>>())
                .filter(|c| *c != ' ')
                .collect();
            assert!(text.contains(&long), "{text:?}");
        }
    }
}

#[test]
fn code_first_answers_keep_a_single_margin_and_no_continuation_characters() {
    use crate::palette::Background;
    for (bg, indent) in [(Background::Dark, "   "), (Background::Unknown, "  ")] {
        let (mut a, _rx) = app(&env());
        a.background = bg;
        a.set_colours(true, true, false);
        let src = "    print('two  spaces 界')  ";
        a.on_live(delta("```python\nx = 1"));
        let preview = a.transcript.live_rows();
        a.on_live(delta(&format!("\nprint(x)\n{src}\n```")));
        a.on_live(LiveEvent::BlockDone);
        let rows = a.transcript.take_pending();
        assert_eq!(preview, rows[..2]);
        assert_eq!(rows[0].text, "●");
        assert_eq!(rows[1].text, format!("{indent}x = 1"));
        assert_eq!(rows[2].text, format!("{indent}print(x)"));
        for width in [4, 8, 14, 60, 100] {
            let wrapped = row_lines(&rows[3..], width, &a);
            assert!(wrapped.iter().all(|l| l.width() <= usize::from(width)));
            assert_eq!(
                wrapped.iter().map(Line::to_string).collect::<String>(),
                format!("{indent}{src}")
            );
        }
    }
}

#[test]
fn wrapped_code_never_inserts_spaces_into_a_literal() {
    let (mut a, _rx) = app(&env());
    let source = "    print('some   longtext')";
    a.on_live(delta(&format!("Run this\n```\n{source}\n```")));
    a.on_live(LiveEvent::BlockDone);
    let rows = take(&mut a, 12);
    assert_eq!(
        rows[1..].iter().map(Line::to_string).collect::<String>(),
        format!("  {source}")
    );
}

#[test]
fn a_replay_cut_inside_code_keeps_the_margin_clear() {
    let (mut a, _rx) = app(&env());
    let src = "x = 1\n".repeat(crate::resume::TAIL_LINES + 1);
    a.on_live(delta(&format!("```\n{src}```")));
    a.on_live(LiveEvent::BlockDone);
    let mut rows = a.transcript.take_pending();
    crate::resume::retain_tail(&mut rows);
    assert_eq!(rows.len(), crate::resume::TAIL_LINES);
    assert!(rows.iter().all(|row| row.text == "  x = 1"));
}

#[test]
fn a_users_message_has_a_blue_mark_and_bold_text() {
    let (mut a, _rx) = app(&env());
    a.set_colours(true, true, false);
    a.transcript.user("First line\nmore");
    let buf = screen(&take(&mut a, 7));
    assert_eq!(rows(&buf), ["› First", "  line", "  more"]);
    assert_eq!(buf[(0, 0)].fg, a.palette().act.fg.unwrap());
    for pos in [(2, 0), (2, 1), (2, 2)] {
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
fn an_asked_quiet_call_is_never_folded() {
    for (name, arg) in [("Read", ".env"), ("WebFetch", "https://example.org/")] {
        for (failed, mark) in [(false, '✓'), (true, '✗')] {
            let (mut a, _rx) = app(&env());
            run(&mut a, "Read", "a", "", false);
            a.on_live(LiveEvent::ToolCall {
                ts: fusor_protocol::Timestamp::now(),
                id: "asked".into(),
                name: name.into(),
                input: json!({"file_path": arg, "url": arg}),
                decision: fusor_protocol::Decision::Ask {
                    reason: "ask first".into(),
                    class: fusor_protocol::AskClass::Person,
                },
                before: None,
                existing: false,
            });
            a.on_live(result(
                "asked",
                if failed { "denied" } else { "ok" },
                failed,
            ));
            run(&mut a, "Read", "b", "", false);
            a.transcript.finish();
            let lines = plain(&mut a);
            assert_eq!(lines[..2], ["  Read 1 file", ""]);
            let state = if failed { " · failed" } else { "" };
            assert_eq!(lines[2], format!("{mark} {name} {arg}{state}"), "{lines:?}");
            if failed {
                assert_eq!(lines[3..], ["  │ denied", "", "  Read 1 file"]);
            } else {
                assert_eq!(lines[3..], ["", "  Read 1 file"]);
            }
        }
    }
}

#[test]
fn whitespace_between_quiet_calls_keeps_the_run_open() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "a", "", false);
    a.on_live(delta("\n"));
    a.on_live(delta(" \t"));
    a.on_live(LiveEvent::BlockDone);
    run(&mut a, "Read", "b", "", false);
    a.transcript.finish();
    assert_eq!(plain(&mut a), ["  Read 2 files"]);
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
    assert_eq!(lines[2], "✗ Read missing · failed");
    assert_eq!(lines[3..], ["  │ not found", "", "  Read 1 file"]);
}

#[test]
fn a_sidekick_prompt_does_not_split_the_leads_run() {
    for answer in ['y', 'a'] {
        let e = env();
        let (mut a, _rx) = app(&e);
        run(&mut a, "Read", "a", "", false);
        let (tx, _waiter) = oneshot::channel();
        a.on_request(
            ApprovalRequest {
                details: fusor_agent::ApprovalDetails {
                    coverage: fusor_agent::ApprovalCoverage::All,
                    ..Default::default()
                },
                tool: "Bash".into(),
                input: json!({"command": "cargo build"}),
                cwd: e.root.clone(),
                reason: "build".into(),
                asker: fusor_agent::Asker::Sidekick {
                    task: fusor_protocol::task::TaskId(1),
                    model: "test".into(),
                },
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        assert!(plain(&mut a).is_empty());
        a.frame_drawn();
        press(&mut a, key(KeyCode::Char(answer)));
        if answer == 'a' {
            a.frame_drawn();
            press(&mut a, key(KeyCode::Enter));
        }
        run(&mut a, "Read", "b", "", false);
        a.transcript.finish();
        let lines = plain(&mut a);
        assert!(lines[0].starts_with("  allowed"), "{lines:?}");
        assert_eq!(lines[1..], ["", "  Read 2 files"]);
    }
}

/// Hold the second read until the live-only blocks are on screen. Removing just
/// those blocks should leave the lead's replay, including its separators.
async fn between_lead_reads(show: impl FnOnce(&mut Chat<TestBackend>, &Env)) -> Vec<String> {
    let e = env();
    fs::write(e.root.join("a.txt"), "alpha").unwrap();
    let held = Arc::new(HeldProvider::new(vec![
        turn(vec![read_call("r1")], StopReason::ToolUse),
        turn(vec![read_call("r2")], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("check");
    held.release();
    c.pump_until(|c| c.live_region().contains("Read 1 file"))
        .await;
    let start = c.recent.len();
    show(&mut c, &e);
    c.draw().unwrap();
    let end = c.recent.len();
    assert!(c.live_region().contains("Read 1 file"), "{}", c.screen());
    held.release();
    held.release();
    c.idle().await;
    let mut live = c.recent.clone();
    let extra = live.drain(start..end).map(|r| r.text).collect();
    let id = c.quit().await.id;
    let log = e.store.read_log(&id).unwrap();
    assert_eq!(
        live,
        resume::transcript_tail(
            &log,
            &e.root,
            &Scanner::empty(),
            &crate::palette::Palette::default()
        )
    );
    assert_eq!(live[2].text, "  Read 2 files");
    extra
}

#[tokio::test]
async fn a_sidekicks_card_does_not_split_the_leads_run() {
    let rows = between_lead_reads(|c, e| {
        let (tx, mut waiter) = oneshot::channel();
        c.on_request(
            ApprovalRequest {
                details: Default::default(),
                tool: "Edit".into(),
                input: json!({"file_path": "a.txt", "old_string": "alpha", "new_string": "beta"}),
                cwd: e.root.clone(),
                reason: "update".into(),
                asker: fusor_agent::Asker::Sidekick {
                    task: fusor_protocol::task::TaskId(1),
                    model: "test".into(),
                },
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        c.draw().unwrap();
        c.app.pause();
        c.on_event(key(KeyCode::Char('y')));
        assert_eq!(waiter.try_recv().unwrap().answer, fusor_agent::Answer::Yes);
    })
    .await;
    assert_eq!(rows[..2], ["", "  a.txt  +1 -1"]);
    assert_eq!(rows[rows.len() - 2..], ["", "  allowed · Edit a.txt"]);
}

#[tokio::test]
async fn a_task_note_does_not_split_the_leads_run() {
    let rows =
        between_lead_reads(|c, _| c.app.on_tasks(vec![], vec!["task finished".into()])).await;
    assert_eq!(rows, ["", "  task finished"]);
}

#[tokio::test]
async fn a_landing_outcome_does_not_split_the_leads_run() {
    use fusor_protocol::journal::LandingId;
    use fusor_supervisor::landing::{LandingError, Resolution};

    let rows = between_lead_reads(|c, _| {
        c.on_resolved((
            LandingId(1),
            Resolution::Apply,
            Err(LandingError::Failed("file changed".into())),
        ));
    })
    .await;
    assert_eq!(rows, ["", "✗ L1  not applied: file changed"]);
}

#[tokio::test]
async fn a_run_split_is_the_same_live_and_replayed() {
    let e = env();
    fs::write(e.root.join("a"), "alpha").unwrap();
    let read = |id, path: &str| tool(id, "Read", json!({"file_path": path}));
    let grep = tool("g", "Grep", json!({"pattern": "alpha"}));
    let bash = tool("b", "Bash", json!({"command": "touch made.txt"}));
    let fake = Arc::new(FakeProvider::new(vec![
        turn(
            vec![text("Checking."), read("r1", "a"), read("r2", "missing")],
            StopReason::ToolUse,
        ),
        turn(vec![grep, read("r3", "a")], StopReason::ToolUse),
        turn(vec![read("r4", "a")], StopReason::ToolUse),
        turn(vec![bash], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake, None));
    c.send("check");
    // Let the request win the select with the final Read still in the live queue.
    let (req, tx) = tokio::time::timeout(WAIT_LIMIT, recv(&mut c.requests))
        .await
        .unwrap()
        .unwrap();
    c.pump_until(|c| c.live_region().contains("Searched 1 pattern, read 1 file"))
        .await;
    c.on_request(req, tx);
    c.draw().unwrap();
    assert!(has(&c.committed(), "Searched 1 pattern, read 2 files"));
    c.app.pause();
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    let summaries = |rows: &[crate::transcript::Row]| {
        rows.iter()
            .filter(|r| r.text.starts_with("  Read ") || r.text.starts_with("  Searched "))
            .map(|r| r.text.clone())
            .collect::<Vec<_>>()
    };
    let live = summaries(&c.recent);
    let id = c.quit().await.id;
    let log = e.store.read_log(&id).unwrap();
    let replay = resume::transcript_tail(
        &log,
        &e.root,
        &Scanner::empty(),
        &crate::palette::Palette::default(),
    );
    assert_eq!(live, summaries(&replay));
    assert_eq!(
        live,
        ["  Read 1 file", "  Searched 1 pattern, read 2 files"]
    );
}

#[tokio::test]
async fn a_task_result_after_a_silent_turn_starts_a_new_run_on_replay() {
    use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint};
    struct TaskResult(AtomicBool);

    #[async_trait::async_trait]
    impl Inbox for TaskResult {
        async fn at_safe_point(&self) -> SafePoint {
            SafePoint::default()
        }

        async fn wait(&self, _: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
            self.0
                .swap(false, Ordering::Relaxed)
                .then(|| vec![LeadEvent::runtime("task finished")])
        }
    }

    let e = env();
    fs::write(e.root.join("a"), "alpha").unwrap();
    let read = |id| {
        turn(
            vec![tool(id, "Read", json!({"file_path": "a"}))],
            StopReason::ToolUse,
        )
    };
    let fake = Arc::new(FakeProvider::new(vec![
        read("r1"),
        turn(vec![], StopReason::EndTurn),
        read("r2"),
        end("done"),
    ]));
    let mut launch = launch(&e, fake, None);
    launch.deps.inbox = Some(Arc::new(TaskResult(AtomicBool::new(true))));
    let mut c = chat(launch);
    c.send("check");
    c.pump_until(|c| has(&c.committed(), "● done")).await;
    c.idle().await;
    let live = c.recent.clone();
    assert_eq!(live.iter().filter(|r| r.text == "  Read 1 file").count(), 2);
    let id = c.quit().await.id;
    let log = e.store.read_log(&id).unwrap();
    assert_eq!(
        resume::transcript_tail(
            &log,
            &e.root,
            &Scanner::empty(),
            &crate::palette::Palette::default()
        ),
        live
    );
}

#[test]
fn unlogged_events_leave_the_summary_until_the_next_boundary() {
    use fusor_agent::Pause;

    for event in [
        LiveEvent::Paused(Pause::BudgetReached),
        LiveEvent::CompactionDone { accepted: false },
    ] {
        let (mut a, _rx) = app(&env());
        run(&mut a, "Read", "a", "", false);
        a.on_live(event);
        assert_eq!(
            a.transcript.live_rows(),
            [crate::transcript::Row::note("Read 1 file")]
        );
        a.transcript.take_pending();
        a.transcript.user("go on");
        assert!(plain(&mut a).ends_with(&["  Read 1 file".into(), "".into(), "› go on".into()]));
    }
}

#[test]
fn an_interrupt_commits_the_calls_that_ran_before_it() {
    use fusor_agent::Pause;

    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "a", "", false);
    run(&mut a, "Read", "b", "", false);
    a.on_live(LiveEvent::Paused(Pause::Interrupted));
    // Nothing of the run is left in the live region for the idle chat to show.
    assert!(a.transcript.live_rows().is_empty());
    a.transcript.user("next");
    assert_eq!(
        plain(&mut a),
        ["  Read 2 files", "", "  interrupted", "", "› next"]
    );
}

#[test]
fn blank_lines_inside_a_code_fence_are_all_kept() {
    let (mut a, _rx) = app(&env());
    a.on_live(delta(
        "Here:\n\n```sh\ncat <<'EOF'\none\n\n\ntwo\nEOF\n```\n",
    ));
    a.transcript.finish();
    let rows = plain(&mut a);
    let one = rows.iter().position(|r| r.trim() == "one").unwrap();
    let two = rows.iter().position(|r| r.trim() == "two").unwrap();
    assert_eq!(two - one, 3, "{rows:#?}");
    assert!(
        rows[one + 1].is_empty() && rows[one + 2].is_empty(),
        "{rows:#?}"
    );
}

#[test]
fn a_note_drops_its_leading_blank_lines() {
    let (mut a, _rx) = app(&env());
    a.transcript.aside_note("first");
    a.transcript.aside_note("\n\nsecond\n\n");
    assert_eq!(plain(&mut a), ["  first", "", "  second"]);
}

#[test]
fn a_quit_notice_does_not_split_the_leads_run() {
    let (mut a, _rx) = app(&env());
    a.busy = true;
    type_into(&mut a, "later");
    press(&mut a, key(KeyCode::Enter));
    run(&mut a, "Read", "a", "", false);
    a.quit();
    run(&mut a, "Read", "b", "", false);
    a.transcript.finish();
    assert_eq!(
        plain(&mut a),
        [
            "  1 queued message not sent: you quit",
            "",
            "  Read 2 files"
        ]
    );
}

#[test]
fn only_logged_events_close_the_run() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "a", "", false);
    a.on_live(delta("one"));
    assert_eq!(plain(&mut a), ["  Read 1 file"]);
    run(&mut a, "Read", "b", "", false);
    run(&mut a, "Edit", "x", "", false);
    let lines = plain(&mut a);
    assert_eq!(lines[..5], ["", "● one", "", "  Read 1 file", ""]);
    assert_eq!(lines[5], "✓ Edit x");
    run(&mut a, "Grep", "x", "", false);
    a.transcript.aside_note("two");
    assert_eq!(plain(&mut a), ["", "  two"]);
    run(&mut a, "WebFetch", "a", "", false);
    a.transcript.prompt_card(None, vec![Line::from("▌ allow?")]);
    assert_eq!(plain(&mut a), ["", "▌ allow?"]);
    a.transcript.finish();
    assert_eq!(plain(&mut a), ["", "  Searched 1 pattern, fetched 1 page"]);
}

#[test]
fn a_late_expansion_names_the_summary() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Read", "a", "alpha", false);
    a.transcript.note("later");
    assert_eq!(plain(&mut a), ["  Read 1 file", "", "  later"]);
    press(&mut a, ctrl('o'));
    let buf = screen(&take(&mut a, 80));
    let lines = rows(&buf);
    let heading = lines
        .iter()
        .position(|l| l == "  the calls in \"Read 1 file\":")
        .unwrap_or_else(|| panic!("{lines:?}"));
    assert!(buf[(2, heading as u16)].modifier.contains(Modifier::DIM));
    assert_eq!(lines[heading + 2], "✓ Read a");
    assert_eq!(lines[heading + 3], "  │ alpha");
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
        let headings: Vec<_> = lines.iter().filter(|l| l.contains("Read 1 file")).collect();
        if committed {
            assert_eq!(
                headings,
                ["  the calls in \"Read 1 file, searched 1 pattern\":"]
            );
        } else {
            assert!(headings.is_empty());
        }
        let calls: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with('✓'))
            .collect();
        assert_eq!(calls.len(), 3, "{lines:?}");
        for ((i, header), (label, out)) in calls.into_iter().zip([
            ("✓ Read a", "  │ contents"),
            ("✓ Glob *.rs", "  │ lib.rs"),
            ("✓ Grep fn", "  │ match"),
        ]) {
            assert_eq!(header, label);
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
fn trailing_blank_lines_never_double_the_gap() {
    let (mut a, _rx) = app(&env());
    run(&mut a, "Bash", "printf", "a\n\n", false);
    a.transcript.aside_note("x\n\n");
    a.transcript.prompt_card(
        None,
        vec![Line::from("▌ allow?"), Line::default(), Line::default()],
    );
    a.transcript.user("yes\n\n");
    a.transcript.aside_note("   \n\n");
    a.transcript.note("next");
    assert_eq!(
        plain(&mut a)[1..],
        [
            "  │ a",
            "",
            "  x",
            "",
            "▌ allow?",
            "",
            "› yes",
            "",
            "  next"
        ]
    );

    // Ctrl+O reveals the hidden middle once, then shows new calls in full.
    run(&mut a, "Bash", "seq", "1\n2\n3\n4\n5\n6\n\n", false);
    press(&mut a, ctrl('o'));
    a.transcript.note("next");
    assert!(plain(&mut a).ends_with(&["  │ 4".into(), "".into(), "  next".into()]));
    run(&mut a, "Bash", "printf", "a\nb\n\n", false);
    a.transcript.note("next");
    assert_eq!(plain(&mut a)[2..], ["  │ a", "  │ b", "", "  next"]);
}

#[test]
fn only_code_keeps_trailing_spaces() {
    let (mut a, _rx) = app(&env());
    a.transcript.user("trailing  \nnext  ");
    a.on_live(delta(" **a**   \n\n```\nx   \n```\n"));
    run(&mut a, "Bash", "echo", "a   \nb\t \n", false);
    a.transcript.note("note   ");
    let padded: Vec<_> = take(&mut a, 9)
        .iter()
        .map(ToString::to_string)
        .filter(|s| *s != s.trim_end())
        .collect();
    assert_eq!(padded, ["  x   "]);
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
fn the_approval_card_keeps_blank_lines() {
    let (mut a, _rx) = app(&env());
    let (tx, _waiter) = oneshot::channel();
    a.on_request(
        ApprovalRequest {
            tool: "Bash".into(),
            input: json!({"command":"cat > Makefile <<'EOF'\nall:\n\n\techo hi\nEOF"}),
            cwd: "/repo".into(),
            reason: "build".into(),
            asker: fusor_agent::Asker::Lead,
            class: fusor_protocol::AskClass::Person,
            details: Default::default(),
        },
        tx,
    );
    a.announce_prompt(80, true);
    let card = a.transcript.take_pending();
    assert!(
        card.iter()
            .all(|r| r.kind == crate::transcript::Kind::Prompt)
    );
    assert_eq!(
        rows(&screen(&row_lines(&card, 80, &a)))[..9],
        [
            "▌ The lead wants to run a command",
            "▌",
            "▌   cat > Makefile <<'EOF'",
            "▌   all:",
            "▌",
            "▌       echo hi",
            "▌   EOF",
            "▌",
            "▌ Why     build",
        ]
    );
}

#[test]
fn a_user_message_keeps_paragraph_breaks() {
    let (mut a, _rx) = app(&env());
    a.transcript.user("para one\n\npara two");
    assert_eq!(plain(&mut a), ["› para one", "", "  para two"]);
}

#[test]
fn a_multiline_note_keeps_blank_lines() {
    let (mut a, _rx) = app(&env());
    a.transcript.aside_note("stats\n\n   \ntotal");
    assert_eq!(plain(&mut a), ["  stats", "", "", "  total"]);
}

#[test]
fn blank_lines_inside_output_are_kept_as_part_of_the_block() {
    let (mut a, _rx) = app(&env());
    run(
        &mut a,
        "Bash",
        "echo",
        "\n  \none\n\n   \nsecond\n\n",
        false,
    );
    a.colour_enabled = true;
    let card = crate::card::Card {
        title: "ask".into(),
        command: vec![Line::from("begin"), Line::default(), Line::from("end")],
        ..Default::default()
    };
    a.transcript.prompt_card(None, card.full(&a, 80));
    let buf = screen(&take(&mut a, 80));
    let lines = rows(&buf);
    assert_eq!(buf[(0, 6)].fg, a.palette().need.fg.unwrap());
    assert_eq!(buf[(2, 6)].fg, a.palette().need.fg.unwrap());
    assert_eq!(buf[(4, 8)].fg, Color::Reset);
    assert_eq!(
        lines[1..],
        [
            "  │ one",
            "  │",
            "  │",
            "  │ second",
            "",
            "▌ ask",
            "▌",
            "▌   begin",
            "▌",
            "▌   end"
        ]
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
        ["  │ 1234567890123456", "  │ 78", "  │ next"]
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

#[tokio::test]
async fn plan_and_review_rows_redact_the_display_copy_and_stay_together_across_draws() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    let key = "private-value-for-the-fixture";
    scanner.learn("KEY", key);
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), Some(scanner)));
    for n in ["1", "2"] {
        c.on_live(call(n, "Plan", json!({"action":"add","text":key})));
        c.on_live(result(n, &format!("added s{n}"), false));
        c.draw().unwrap();
    }
    c.on_live(call(
        "3",
        "Plan",
        json!({"action":"retract","step":"s1","reason":key}),
    ));
    c.on_live(result("3", "retracted s1", false));
    c.draw().unwrap();
    c.on_live(call("4", "ReadDiff", json!({"task":"t2","path":key})));
    c.on_live(result("4", "diff body", false));
    c.draw().unwrap();
    let text = c.committed().join("\n");
    assert!(!text.contains(key), "{text}");
    assert!(text.contains("  Planned 2 steps\n  The lead withdrew s1 · [redacted: KEY]\n✓ t2  The lead requested the diff for [redacted: KEY]"), "{text}");
    c.quit().await;
}

fn finished_at(ts: fusor_protocol::Timestamp) -> LiveEvent {
    LiveEvent::TurnDone {
        ts,
        usage: Usage::default(),
        cost_usd: Decimal::ZERO,
    }
}

#[test]
fn chat_closes_once_at_the_successful_pause_and_only_times_the_whole_turn() {
    use fusor_agent::Pause;
    use fusor_protocol::Timestamp;

    let start = Timestamp::now();
    for (ms, expected) in [(999, ""), (1000, "✦ Done in 1s"), (4200, "✦ Done in 4s")] {
        let (mut a, _rx) = app(&env());
        a.on_live(LiveEvent::HumanSent {
            ts: start,
            texts: vec!["start".into()],
        });
        a.on_live(delta("checking"));
        a.on_live(LiveEvent::BlockDone);
        a.on_live(finished_at(start));
        run(&mut a, "Read", "file", "data", false);
        a.on_live(delta("## Result\nall good"));
        a.on_live(LiveEvent::BlockDone);
        a.on_live(finished_at(start + time::SignedDuration::milliseconds(ms)));
        assert_eq!(
            plain(&mut a),
            [
                "› start",
                "",
                "● checking",
                "",
                "  Read 1 file",
                "",
                "● Result",
                "  all good"
            ]
        );
        a.on_live(LiveEvent::Paused(Pause::EndTurn));
        if ms < 1000 {
            assert!(plain(&mut a).is_empty());
        } else {
            assert_eq!(plain(&mut a), ["", expected]);
        }
        a.on_live(LiveEvent::Paused(Pause::EndTurn));
        assert!(plain(&mut a).is_empty());
    }
    for why in [
        Pause::Interrupted,
        Pause::BudgetReached,
        Pause::PlanStopped(fusor_protocol::ErrorClass::PlanLimit),
    ] {
        let (mut a, _rx) = app(&env());
        a.on_live(LiveEvent::Resumed);
        a.on_live(LiveEvent::HumanSent {
            ts: start,
            texts: vec!["start".into()],
        });
        a.on_live(delta("partial"));
        a.on_live(finished_at(start + time::SignedDuration::seconds(4)));
        a.on_live(LiveEvent::Paused(why));
        assert!(!plain(&mut a).iter().any(|line| line.contains("Done")));
    }
}

#[tokio::test]
async fn chat_redacts_across_spans_in_preview_scrollback_and_after_resize() {
    use crate::palette::Background;
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("DISPLAY", "orchardmoonlight");
    scanner.learn("CONTROL", "river    island");
    let mut c = chat_sized(
        launch(&e, Arc::new(FakeProvider::default()), Some(scanner.clone())),
        100,
        14,
    );
    c.app.background = Background::Light;
    c.app.set_colours(true, true, true);
    c.on_live(delta("## orchard**moon"));
    c.on_live(delta("light**"));
    c.draw().unwrap();
    assert!(
        c.live_region().contains("● [redacted: DISPLAY]"),
        "{}",
        c.screen()
    );
    c.on_live(delta(
        "\norchard`moonlight`\n```txt\nriver\tisland\n```\nnewly-known",
    ));
    c.on_live(LiveEvent::BlockDone);
    c.draw().unwrap();
    let text = c.committed().join("\n");
    assert_eq!(text.matches("[redacted: DISPLAY]").count(), 2, "{text}");
    assert!(text.contains("[redacted: CONTROL]"), "{text}");
    assert!(
        !text.contains("orchard") && !text.contains("island"),
        "{text}"
    );
    scanner.learn("LATER", "newly-known");
    c.term.backend_mut().resize(60, 14);
    c.draw().unwrap();
    let start = c.committed().len();
    *c.replay_at.as_mut().unwrap() = Instant::now();
    c.draw().unwrap();
    let replay = c.committed()[start..].join("\n");
    assert!(!replay.contains("newly-known"), "{replay}");
    assert_eq!(replay.matches("[redacted: LATER]").count(), 1, "{replay}");
    c.quit().await;
}

#[tokio::test]
async fn chat_streaming_delimiters_keep_their_rows_in_short_windows() {
    for width in [60, 100] {
        let e = env();
        let mut c = chat_sized(
            launch(&e, Arc::new(FakeProvider::default()), None),
            width,
            14,
        );
        for part in [
            "#",
            "#",
            " ",
            "Heading",
            "\n`",
            "`",
            "`rust",
            "\nlet",
            " answer = 42;",
            "\n`",
            "`",
            "`",
            "\n",
        ] {
            c.on_live(delta(part));
            c.draw().unwrap();
            let screen = c.screen();
            assert!(!screen.contains(['#', '`']), "{screen}");
            for word in ["Heading", "answer = 42;"] {
                assert!(screen.matches(word).count() <= 1, "{screen}");
            }
        }
        c.on_live(LiveEvent::BlockDone);
        c.draw().unwrap();
        assert_eq!(c.committed(), ["● Heading", "  let answer = 42;"]);
        assert!(!c.live_region().contains("answer = 42;"));
        c.quit().await;
    }
}

#[test]
fn chat_code_preserves_indentation_spaces_and_wide_characters() {
    use crate::palette::Background;
    for (bg, tint) in [
        (Background::Dark, Color::Rgb(23, 29, 38)),
        (Background::Light, Color::Rgb(243, 245, 248)),
    ] {
        let (mut a, _rx) = app(&env());
        a.background = bg;
        a.set_colours(true, true, bg == Background::Light);
        let start = fusor_protocol::Timestamp::now();
        a.on_live(LiveEvent::HumanSent {
            ts: start,
            texts: vec![],
        });
        a.on_live(delta(
            "## 見出し\nUse `code` here.\n```text\n    界x  \n\nhello\n```",
        ));
        a.on_live(LiveEvent::BlockDone);
        a.on_live(finished_at(start + time::SignedDuration::seconds(4)));
        a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
        let pending = a.transcript.take_pending();
        for width in [100, 60, 8, 5, 4] {
            let lines = row_lines(&pending, width, &a);
            assert!(
                lines
                    .iter()
                    .all(|l| crate::words::line_width(l) <= usize::from(width)),
                "{width}: {lines:?}"
            );
            let shown = lines.iter().map(ToString::to_string).collect::<Vec<_>>();
            assert!(shown.join("").contains('界'), "{width}: {lines:?}");
            if width >= 60 {
                assert_eq!(
                    shown[0..3],
                    ["● 見出し", "  Use code here.", "       界x  "]
                );
                assert!(shown[3].trim().is_empty());
                assert_eq!(shown[4..], ["   hello", "", "✦ Done in 4s"]);
                let buf = screen(&lines);
                assert_eq!(buf[(6, 1)].bg, tint);
                assert_eq!(buf[(2, 2)].bg, tint);
                assert_eq!(buf[(9, 2)].bg, tint);
                assert_eq!(
                    buf[(0, 6)].fg,
                    if bg == Background::Dark {
                        Color::Rgb(255, 209, 102)
                    } else {
                        a.palette().muted().fg.unwrap()
                    }
                );
            }
        }
    }
}

#[test]
fn chat_multiline_secrets_stay_hidden_through_a_split_and_a_release() {
    let scanner = Scanner::empty();
    scanner.learn("LINES", "silver\nbirch");
    for release in [false, true] {
        let (mut a, _rx) = app(&env());
        a.scanner = Some(Arc::new(scanner.clone()));
        a.set_colours(false, false, false);
        if release {
            a.on_live(LiveEvent::Released {
                ts: fusor_protocol::Timestamp::now(),
                text: "heading\nsilver\nbirch\nkept".into(),
            });
        } else {
            a.on_live(delta("heading\nsilver\n"));
            assert!(
                a.transcript
                    .live_rows()
                    .iter()
                    .all(|r| !r.text.contains("silver"))
            );
            a.on_live(delta("birch\nkept"));
            a.on_live(LiveEvent::BlockDone);
        }
        assert_eq!(
            plain(&mut a),
            ["● heading", "  [redacted: LINES]", "  kept"]
        );
    }
}

#[test]
fn chat_an_answer_without_timestamps_omits_the_closing_row() {
    let (mut a, _rx) = app(&env());
    a.on_live(delta("answer"));
    a.on_live(LiveEvent::BlockDone);
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert_eq!(plain(&mut a), ["● answer"]);
}

#[test]
fn closing_row_waits_for_queued_steering_and_times_from_the_first_prompt() {
    use fusor_agent::Pause;
    use fusor_protocol::Timestamp;
    let e = env();
    let (inbox, _tx) = ChatInbox::new(None, None);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut a = App::new(
        Default::default(),
        None,
        tx,
        e.root.clone(),
        inbox.steering(),
        Arc::new(TurnInterrupt::new()),
        History::load(None),
    );
    let at = Timestamp::now();
    a.on_live(LiveEvent::HumanSent {
        ts: at,
        texts: vec!["start".into()],
    });
    inbox.steering().push("one more thing".into());
    a.on_live(finished_at(at + time::SignedDuration::seconds(3)));
    a.on_live(LiveEvent::Paused(Pause::EndTurn));
    assert_eq!(plain(&mut a), ["› start"]);
    assert_eq!(inbox.steering().take_back(), ["one more thing"]);
    a.on_live(LiveEvent::Resumed);
    a.on_live(LiveEvent::HumanSent {
        ts: at + time::SignedDuration::seconds(4),
        texts: vec!["one more thing".into()],
    });
    a.on_live(finished_at(at + time::SignedDuration::seconds(7)));
    a.on_live(LiveEvent::Paused(Pause::EndTurn));
    assert_eq!(plain(&mut a), ["", "› one more thing", "", "✦ Done in 7s"]);
}

#[cfg(all(feature = "test-rig", debug_assertions))]
#[test]
fn closing_row_rig_can_pin_a_slow_turn_to_zero_or_four_seconds() {
    let (mut a, _rx) = app(&env());
    let start = fusor_protocol::Timestamp::now();
    a.on_live(LiveEvent::HumanSent {
        ts: start,
        texts: vec!["start".into()],
    });
    a.on_live(finished_at(start + time::SignedDuration::seconds(19)));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    let expected = match std::env::var("FUSOR_RIG_TURN_SECS").as_deref() {
        Ok("0") => vec!["› start"],
        Ok("4") => vec!["› start", "", "✦ Done in 4s"],
        _ => vec!["› start", "", "✦ Done in 19s"],
    };
    assert_eq!(plain(&mut a), expected);
}

#[test]
fn closing_row_does_not_count_a_wait_for_a_plan_decision() {
    use fusor_agent::Pause;
    let (mut a, _rx) = app(&env());
    let start = fusor_protocol::Timestamp::now();
    a.on_live(LiveEvent::HumanSent {
        ts: start,
        texts: vec!["start".into()],
    });
    a.on_live(LiveEvent::Paused(Pause::PlanStopped(
        fusor_protocol::ErrorClass::PlanLimit,
    )));
    a.on_live(LiveEvent::Resumed);
    a.on_live(delta("resumed answer"));
    a.on_live(finished_at(start + time::SignedDuration::minutes(30)));
    a.on_live(LiveEvent::Paused(Pause::EndTurn));
    let lines = plain(&mut a);
    assert_eq!(lines.last().unwrap(), "● resumed answer");
    assert!(!lines.iter().any(|line| line.starts_with('✦')));
}
