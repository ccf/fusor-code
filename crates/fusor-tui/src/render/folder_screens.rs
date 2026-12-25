use super::*;
use crate::tests::{app, env, rows};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, TaskId, TaskState};
use fusor_supervisor::landing::{LandingInfo, LandingState};
use ratatui::backend::TestBackend;

fn held(id: u32) -> LandingInfo {
    let flags = vec![Flag::ProtectedPath {
        path: "Makefile".into(),
        class: ProtectedClass::BuildScripts,
    }];
    LandingInfo {
        id: LandingId(id),
        kind: LandingKind::Merge {
            task: TaskId(1),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state: LandingState::Held(HoldReason::Flagged(flags.clone())),
        flags,
        landed: vec![],
    }
}

fn frame(a: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|frame| render(a, frame)).unwrap();
    a.frame_drawn();
    term.backend().buffer().clone()
}

fn press(a: &mut App, code: KeyCode) {
    a.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn the_reminder_has_one_blank_row_on_each_side_when_there_is_room() {
    for width in [60, 100] {
        let (mut a, _rx) = app(&env());
        a.on_tasks(
            vec![
                crate::panel::tests::row(1, TaskState::Merged),
                crate::panel::tests::row(2, TaskState::Running),
            ],
            vec![],
        );
        a.on_landings(vec![held(1)]);
        a.editor.set("draft");
        let height = crate::live_height(30, &a);
        let screen = rows(&frame(&mut a, width, height));
        assert_eq!(screen[0], "", "{screen:?}");
        assert!(screen[1].starts_with("│ "), "{screen:?}");
        assert!(screen[2].starts_with("│ Held as L1"), "{screen:?}");
        assert!(screen[3].starts_with("│ Tab to answer"), "{screen:?}");
        assert_eq!(screen[4], "", "{screen:?}");
        assert_eq!(screen[5], "─".repeat(width.into()));
        assert_eq!(screen[6], "› draft");

        // The spaces go before the hint or a task does.
        let screen = rows(&frame(&mut a, width, 9));
        assert!(screen[0].starts_with("│ "), "{screen:?}");
        assert!(screen[1].starts_with("│ Held as L1"), "{screen:?}");
        assert!(screen[2].starts_with("│ Tab to answer"), "{screen:?}");
        assert_eq!(screen[3], "› draft");
        assert!(
            screen[4].contains("t1") && screen[5].contains("t2"),
            "{screen:?}"
        );
    }
}

#[test]
fn a_change_waits_above_the_draft_then_takes_its_place_until_escape() {
    for width in [60, 100] {
        let (mut a, _rx) = app(&env());
        let mut task = crate::panel::tests::row(1, TaskState::Merged);
        task.title = "Add a Makefile with check and lint targets".into();
        a.on_tasks(vec![task], vec![]);
        a.on_landings(vec![held(1)]);
        a.landings.files.insert(
            LandingId(1),
            vec![fusor_protocol::journal::FileChange {
                path: "Makefile".into(),
                before: None,
                after: Some((0o100644, "a".repeat(40))),
            }]
            .into(),
        );
        a.editor.set("draft 草");
        let closed = rows(&frame(&mut a, width, 14));
        assert!(
            closed[12].starts_with("1 change waits for you"),
            "{closed:?}"
        );
        let first = closed
            .iter()
            .position(|s| s.starts_with("│ The Makefile change is not in your folder yet"))
            .unwrap();
        assert_eq!(
            closed[first + 1],
            "│ Held as L1, because Makefile is a protected file."
        );
        assert_eq!(
            closed[first + 2],
            "│ Tab to answer: view, apply, revert or later"
        );
        assert!(closed.contains(&"› draft 草".to_owned()));
        press(&mut a, KeyCode::Tab);
        let open = rows(&frame(&mut a, width, 24));
        let title = open
            .iter()
            .position(|s| s == "▌ Put the Makefile change in your folder?")
            .unwrap();
        assert_eq!(
            open[title + 2],
            "▌ Change  t1  Add a Makefile with check and lint targets"
        );
        for key in [
            "v    View",
            "a    Apply",
            "r    Revert",
            "l    Later",
            "Esc  Back",
        ] {
            assert!(
                open.iter().any(|s| s.starts_with(&format!("▌ {key}"))),
                "{open:?}"
            );
        }
        assert!(!open.iter().any(|s| s.contains("draft 草")));
        assert!(open[22].starts_with("Waiting for your answer"));
        assert!(open[20].contains("not in folder"));
        let low = rows(&frame(&mut a, width, 14));
        assert!(
            low.iter().any(|s| s.contains("Makefile is a protected")),
            "{low:?}"
        );
        assert!(low[12].starts_with("Waiting for your answer"));
        press(&mut a, KeyCode::Char('r'));
        let second = rows(&frame(&mut a, width, 14));
        assert!(
            second.iter().any(|s| s == "▌ Revert the Makefile change?"),
            "{second:?}"
        );
        assert!(
            second
                .iter()
                .any(|s| s.contains("Undoes the merge in Fusor's private copy"))
        );
        assert!(second.iter().any(|s| s.contains("No. Esc does the same.")));
        press(&mut a, KeyCode::Esc);
        assert!(rows(&frame(&mut a, width, 14)).contains(&"› draft 草".to_owned()));
    }
}

#[test]
fn deferred_changes_keep_the_count_and_task_name_without_reopening_the_list() {
    let (mut a, _rx) = app(&env());
    let mut task = crate::panel::tests::row(1, TaskState::Merged);
    task.title = "Build 大".into();
    a.on_tasks(vec![task], vec![]);
    a.panel.prompt_sent();
    assert_eq!(a.panel.height(), 0);
    a.on_landings(vec![held(1), held(2)]);
    for remaining in [2, 1] {
        let screen = rows(&frame(&mut a, 100, 14));
        assert!(screen[12].starts_with("2 changes wait for you"));
        press(&mut a, KeyCode::Tab);
        let screen = rows(&frame(&mut a, 100, 24));
        assert!(
            screen.iter().any(|s| s == "▌ Change  t1  Build 大"),
            "{screen:?}"
        );
        assert!(
            screen
                .iter()
                .any(|s| s.contains(&format!("held as L{}", 3 - remaining))),
            "{screen:?}"
        );
        press(&mut a, KeyCode::Char('l'));
        assert_eq!(a.panel.height(), 0);
    }
    assert!(a.landings.current().is_none());
    assert!(a.status_rows(60)[0].starts_with("2 changes wait for you"));
}

#[test]
fn a_tight_reminder_never_duplicates_a_wrapped_reason_or_hides_tab() {
    let (mut a, _rx) = app(&env());
    let mut info = held(1);
    info.state = LandingState::Held(HoldReason::SnapshotFailed {
        reason: "the folder changed while checking the last file".into(),
    });
    a.on_landings(vec![info]);
    for width in [4, 8, 12, 24, 60, 100] {
        for height in 1..=4 {
            let lines = a.reminder_in(width, height);
            let text = lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                lines.len() <= height && lines.iter().all(|l| words::line_width(l) <= width.into()),
                "{text}"
            );
            assert!(
                text.contains("Tab") && text.matches("Held as").count() <= 1,
                "{text}"
            );
        }
    }
}

#[test]
fn only_the_waiting_status_and_bar_need_attention() {
    use crate::palette::Background::*;
    use ratatui::style::Color;
    for (enabled, rgb, background) in [
        (true, true, Light),
        (true, true, Dark),
        (true, false, Dark),
        (false, false, Unknown),
    ] {
        let (mut a, _rx) = app(&env());
        a.background = background;
        a.set_colours(enabled, rgb, background == Light);
        let c = a.palette();
        a.on_landings(vec![held(1)]);
        a.landings.files.insert(
            LandingId(1),
            vec![fusor_protocol::journal::FileChange {
                path: "Makefile".into(),
                before: None,
                after: Some((0o100644, "a".repeat(40))),
            }]
            .into(),
        );
        for width in [60, 100] {
            let buf = frame(&mut a, width, 14);
            let top = rows(&buf)
                .iter()
                .position(|r| r.starts_with("│ The"))
                .unwrap() as u16;
            for (x, y) in [(0, top), (0, top + 1), (0, top + 2), (0, 12)] {
                assert_eq!(buf[(x, y)].fg, c.need.fg.unwrap_or(Color::Reset));
            }
            assert_eq!(buf[(2, top + 2)].fg, c.act.fg.unwrap_or(Color::Reset));
            assert!(buf[(0, 12)].modifier.contains(Modifier::BOLD));
            assert_eq!(buf[(width - 1, 12)].fg, Color::Reset);
            assert!(!buf[(width - 1, 12)].modifier.contains(Modifier::BOLD));
        }
    }
}

#[test]
fn a_retained_flag_alone_cannot_name_a_rebased_change() {
    let (mut a, _rx) = app(&env());
    a.on_landings(vec![held(1)]);
    let text = rows(&frame(&mut a, 100, 14)).join("\n");
    assert!(
        text.contains("This change is not in your folder yet")
            && text.contains("Makefile is a protected file."),
        "{text}"
    );
    press(&mut a, KeyCode::Tab);
    assert_eq!(
        a.folder_card().unwrap().title,
        "Put this change in your folder?"
    );
}

#[test]
fn an_overflow_pointer_alone_cannot_approve_undelivered_details() {
    let (mut a, _rx) = app(&env());
    let mut info = held(1);
    info.state = LandingState::Held(HoldReason::TreeMoved {
        paths: (0..45).map(|n| format!("long/path/{n}").into()).collect(),
        landed_paths: vec![],
    });
    a.on_landings(vec![info]);
    press(&mut a, KeyCode::Tab);
    // As in a resize during drawing, the live card got less room
    // than the preflight expected. The copy above is still missing.
    let screen = rows(&frame(&mut a, 60, 8));
    press(&mut a, KeyCode::Char('a'));
    assert_eq!(a.landings.take_request(), None, "{screen:?}");
    a.announce_prompt(60, true);
    assert!(!a.transcript.take_pending().is_empty());
    let screen = rows(&frame(&mut a, 60, 8));
    assert!(
        screen.iter().any(|s| s.contains("shown in full above")),
        "{screen:?}"
    );
    press(&mut a, KeyCode::Char('a'));
    assert!(a.landings.take_request().is_some());
}

#[test]
fn a_queued_escape_never_dismisses_an_unseen_folder_question() {
    let (mut a, _rx) = app(&env());
    a.on_landings(vec![held(1)]);
    press(&mut a, KeyCode::Tab);
    press(&mut a, KeyCode::Esc);
    assert!(a.landings.open());
    frame(&mut a, 60, 24);
    press(&mut a, KeyCode::Char('r'));
    press(&mut a, KeyCode::Esc);
    assert!(a.landings.confirming_revert());
    frame(&mut a, 60, 14);
    press(&mut a, KeyCode::Esc);
    assert!(!a.landings.open());
}
