//! Held landings resolved from the chat: a real supervisor over a fixture repo, its lead and
//! sidekick each answered by a scripted provider, keys on a test terminal.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, HeldProvider};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, TaskId, TaskKind};
use fusor_supervisor::Supervisor;
use fusor_supervisor::landing::{LandingInfo, LandingState};
use serde_json::json;

use crate::Chat;
use crate::panel::tests::{Fx, brief, call, delegate, delegating, fixture, journal, key, report};
use crate::tests::{WAIT_LIMIT, chat, end, env, has, run_to_end};
use ratatui::backend::TestBackend;

/// A run whose one task writes `files` and whose lead accepts it, so it merges and its
/// landing runs while the lead waits. The sidekick is held until `go` releases it.
async fn run(
    fx: &Fx,
    files: &[(&str, &str)],
) -> (Chat<TestBackend>, Arc<Supervisor>, Arc<HeldProvider>) {
    let b = brief(TaskKind::Edit, "write the files", &["test -f done.txt"]);
    let mut lead = delegate(&b);
    lead.push(end("waiting for t1"));
    lead.push(call(
        "r1",
        "TaskReview",
        json!({"action": "accept", "task": "t1"}),
    ));
    // The merge, the landing and whatever the supervisor tells the lead of them.
    for i in 0..8 {
        lead.push(end(&format!("noted {i}")));
    }
    let mut side: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(i, (p, c))| {
            call(
                &format!("k{i}"),
                "Write",
                json!({"file_path": p, "content": c}),
            )
        })
        .collect();
    side.push(call("kr", "Report", report("wrote them")));
    let sidekick = Arc::new(HeldProvider::new(side));
    let (l, sup) = delegating(
        fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("write the files please");
    (c, sup, sidekick)
}

/// Releases the sidekick and pumps until a held landing's row shows.
async fn until_held(c: &mut Chat<TestBackend>, sidekick: &HeldProvider) {
    // One release per request: enough for every one of the sidekick's.
    for _ in 0..10 {
        sidekick.release();
    }
    c.pump_until(|c| {
        c.app.approvals.current().is_some()
            || c.app.landings.row().is_some_and(|r| r.contains(" held: "))
    })
    .await;
    if c.app.approvals.current().is_some() {
        c.app.pause();
        c.on_event(key(KeyCode::Char('y')));
        c.pump_until(|c| c.app.landings.row().is_some_and(|r| r.contains(" held: ")))
            .await;
    }
}

/// Waits for the resolve the last key started, and applies its outcome.
async fn resolved(c: &mut Chat<TestBackend>) {
    let done = tokio::time::timeout(WAIT_LIMIT, c.landings.as_mut().expect("delegating").next())
        .await
        .expect("the resolve finished")
        .expect("a resolve was running");
    c.on_resolved(done);
    c.draw().unwrap();
}

fn user_file(fx: &Fx, p: &str) -> Option<String> {
    fs::read_to_string(fx.user.join(p)).ok()
}

/// A build script holds the landing for its flag: the person sees one row naming why.
#[tokio::test(flavor = "multi_thread")]
async fn held_landing_shows_a_prompt_row() {
    let fx = fixture();
    let (mut c, _sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("L1 held: flagged: protected_path \"build.rs\""),
        "{shown}"
    );
    // The keys, which wrap on a narrow test screen.
    let row = c.app.landings.row().unwrap_or_default();
    assert!(
        row.ends_with("Tab: [v]iew [a]pply [r]evert [l]ater"),
        "{row}"
    );
    // Nothing landed yet.
    assert_eq!(user_file(&fx, "build.rs"), None);
    // Tab puts the row in front; `v` writes its reasons in full above.
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    assert!(has(&c.committed(), "L1 (t1) held"), "{}", c.screen());
    assert!(has(&c.committed(), "build.rs"), "{}", c.screen());
    // `l` puts it off: the row goes and the person types freely; /land brings it back.
    c.on_event(key(KeyCode::Char('l')));
    c.draw().unwrap();
    assert!(!c.live_region().contains(" held: "), "{}", c.screen());
    c.type_str("a");
    assert_eq!(c.app.editor.text(), "a");
    c.app.editor.take();
    c.send("/land");
    c.poll_tasks();
    c.draw().unwrap();
    assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
    assert!(!has(&c.committed(), "› /land"));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_lands_and_the_row_clears() {
    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    c.draw().unwrap();
    assert!(c.live_region().contains("L1: applying…"), "{}", c.screen());
    resolved(&mut c).await;
    assert_eq!(
        user_file(&fx, "build.rs").as_deref(),
        Some("fn main() {}\n")
    );
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        has(&c.committed(), "✓ t1  L1 applied in your folder"),
        "{}",
        c.screen()
    );
    assert!(!c.live_region().contains("L1"), "{}", c.screen());
    assert_eq!(sup.landings().list()[0].state, LandingState::Landed);
    assert!(c.quit().await.landing_outcomes.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resolve_in_flight_is_awaited_when_the_chat_ends() {
    let fx = fixture();
    let (mut c, _sup, side) = run(
        &fx,
        &[
            ("done.txt", "done\n"),
            ("build.rs", "fn main() {}\n"),
            ("orchard  moonlight.rs", "hi\n"),
        ],
    )
    .await;
    until_held(&mut c, &side).await;
    // Wait for a turn after the hold. An earlier pause can still be followed by the
    // merge event resuming the lead, whose safe point needs the same lock as resolve.
    c.send("thanks");
    c.pump_until(|c| has(&c.committed(), "› thanks") && !c.app.busy)
        .await;
    let gate = fusor_git::LandingLock::for_tests(&fx.fusor, &fx.repo).unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.type_str("a");
    assert_eq!(c.app.landings.row().as_deref(), Some("L1: applying…"));
    c.send("/clear");
    assert!(c.app.cleared, "{}", c.screen());
    let said_held = has(&c.committed(), "L1 stays held");

    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("TEST", "orchard  moonlight");
    c.app.scanner = Some(Arc::new(scanner));
    let ended = finish_after_apply(&fx, c, gate).await;
    assert!(ended.cleared);
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert_eq!(
        ended.landing_outcomes,
        ["↳ L1 landed in your working tree: build.rs, done.txt, [redacted: TEST].rs"]
    );
    assert!(!said_held, "an apply in progress may still land");
}

async fn finish_after_apply(
    fx: &Fx,
    c: Chat<TestBackend>,
    gate: fusor_git::LandingLock,
) -> crate::Ended {
    // Dropping the key reader tells us the session has ended. The apply still needs the lock.
    let (keys, mut reader) = tokio::sync::mpsc::unbounded_channel();
    let events = futures::stream::poll_fn(move |cx| reader.poll_recv(cx));
    let ending = c.run_loop(events);
    tokio::pin!(ending);
    tokio::select! {
        biased;
        _ = &mut ending => panic!("chat ended while the apply was blocked"),
        closed = tokio::time::timeout(WAIT_LIMIT, keys.closed()) => {
            closed.expect("the session ends and stops reading keys");
        }
    }
    assert_eq!(user_file(fx, "done.txt"), None);
    drop(gate);
    tokio::time::timeout(WAIT_LIMIT, ending)
        .await
        .expect("chat ends once the apply finishes")
}

#[test]
fn landing_outcomes_keep_their_marker() {
    use fusor_supervisor::landing::{LandingError, LandingOutcome, Resolution};

    let (mut app, _rx) = crate::tests::app(&env());
    let landing = LandingId(1);
    app.on_resolved(&(
        landing,
        Resolution::Apply,
        Err(LandingError::Failed("file changed".into())),
    ));
    app.on_resolved(&(
        landing,
        Resolution::Apply,
        Ok(LandingOutcome::Landed {
            landing,
            paths: vec!["done.txt".into()],
            fallback: vec![],
            stage_kept: None,
            not_landed: vec![],
        }),
    ));
    let rows = app.transcript.take_pending();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text, "✗ L1  not applied: file changed");
    assert_eq!(rows[1].text, "✓ L1  landed in your working tree: done.txt");
}

#[test]
fn a_resolve_error_stays_on_one_terminal_line() {
    use fusor_supervisor::landing::{LandingError, Resolution};
    let mut view = super::LandingView::default();
    let error = LandingError::Failed("restore failed\nfile changed".into());
    assert_eq!(
        view.resolved(&(LandingId(1), Resolution::Revert, Err(error))),
        "↳ L1 not reverted: restore failed file changed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_asks_then_restores_the_tree() {
    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    // It asks first, and nothing has run.
    let shown = c.live_region();
    assert!(shown.contains("revert L1?"), "{shown}");
    assert!(shown.contains("[y]es [n]o"), "{shown}");
    // Nothing of it reached the tree, so the question does not promise a restore.
    assert!(!shown.contains("restores"), "{shown}");
    let reverted = |fx: &Fx, sup: &Supervisor| {
        journal(fx, sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingReverted { .. }))
    };
    assert!(!reverted(&fx, &sup));
    // No goes back to the held row; typed keys do nothing while it asks.
    c.on_event(key(KeyCode::Char('n')));
    c.draw().unwrap();
    assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('r')));
    c.on_event(key(KeyCode::Char('x')));
    assert!(c.app.editor.is_empty());
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('y')));
    resolved(&mut c).await;
    assert!(reverted(&fx, &sup));
    assert_eq!(sup.landings().list()[0].state, LandingState::Reverted);
    assert!(
        has(&c.committed(), "✓ t1  L1 reverted in Fusor's private copy"),
        "{}",
        c.screen()
    );
    // The tree is as it was before the task: nothing of it, the person's files untouched.
    assert_eq!(user_file(&fx, "build.rs"), None);
    assert_eq!(user_file(&fx, "done.txt"), None);
    assert_eq!(user_file(&fx, "README.md").as_deref(), Some("hello\n"));
    assert!(!c.live_region().contains("L1"), "{}", c.screen());
    c.quit().await;
}

fn info(id: u32, task: u32, state: LandingState) -> LandingInfo {
    LandingInfo {
        id: LandingId(id),
        kind: LandingKind::Merge {
            task: TaskId(task),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state,
        flags: vec![],
        landed: vec![],
    }
}

#[tokio::test]
async fn an_immediate_apply_that_holds_again_keeps_the_first_hold_note() {
    for queued in [true, false] {
        apply_during_plan_add(queued).await;
    }
}

async fn apply_during_plan_add(queued: bool) {
    use fusor_supervisor::landing::{LandingOutcome, Resolution};

    let fx = fixture();
    let lead = Arc::new(HeldProvider::new(vec![
        call("p", "Plan", json!({"action":"add","text":"check docs"})),
        end("looking"),
    ]));
    let (launch, _) = delegating(&fx, lead.clone(), Arc::new(FakeProvider::default()), None).await;
    let lock = launch.deps.session.as_ref().unwrap().lock().clone();
    let mut c = chat(launch);
    let landing = LandingId(1);
    let hold = |reason| {
        fx.store
            .journal_append(
                &lock,
                &JournalEntry::LandingHeld {
                    landing,
                    reason,
                    stage_kept: None,
                },
            )
            .unwrap();
    };

    // Publish just as the list is read. A journal poll before this read would miss
    // the first hold and leave both notes to be suppressed by the apply outcome.
    c.poll_tasks_with(|_| {
        hold(HoldReason::Requested);
        vec![info(1, 1, LandingState::Held(HoldReason::Requested))]
    });
    c.app.landings.rendered(true);
    c.app.frame_drawn();
    for code in [KeyCode::Tab, KeyCode::Char('a')] {
        c.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    assert_eq!(
        c.app.landings.take_request(),
        Some((landing, Resolution::Apply))
    );
    c.send("look up the docs");
    lead.release();
    lead.wait_for(1).await;
    // A resolve can finish between the plan's journal write and its result,
    // or after both are waiting for the UI.
    let mut delayed = None;
    if !queued {
        while let Ok(event) = c.live.try_recv() {
            if matches!(event, fusor_agent::LiveEvent::ToolResult { .. }) {
                delayed = Some(event);
                break;
            }
            c.on_live(event);
        }
        assert!(delayed.is_some());
    }
    let reason = HoldReason::GateOverride;
    hold(reason.clone());
    c.on_resolved((
        landing,
        Resolution::Apply,
        Ok(LandingOutcome::Held {
            landing,
            reason,
            stage_kept: None,
        }),
    ));
    if let Some(event) = delayed {
        c.on_live(event);
    }
    c.poll_tasks();
    lead.release();
    c.idle().await;
    let notes = c.committed().join("\n");
    assert_eq!(notes.matches("L1 ").count(), 2, "{notes}");
    assert_eq!(notes.matches("L1 still held").count(), 1, "{notes}");
    assert_eq!(notes.matches("L1 held:").count(), 1, "{notes}");
    assert!(notes.contains("L1 held: held as requested"), "{notes}");
    c.quit().await;
}

#[tokio::test]
async fn landing_names_are_literal_and_scanned_on_the_row_in_view_and_in_land() {
    let e = env();
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard  moonlight");
    let mut c = chat(crate::tests::launch(
        &e,
        Arc::new(FakeProvider::default()),
        Some(scanner),
    ));
    c.app.delegating = true;
    let name = "[1]  orchard  moonlight.rs";
    let mut held = info(
        1,
        1,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec![name.into()],
            landed_paths: vec!["already\norchard  moonlight".into()],
        }),
    );
    held.landed.push("a  b\norchard  moonlight".into());
    c.app.on_landings(vec![held]);
    let row = c.app.landings.row().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    let view = c.committed().join("\n");
    c.on_event(key(KeyCode::Esc));
    let before = c.committed().len();
    c.send("/land");
    let listing = c.committed()[before..].join("\n");
    for text in [&row, &view, &listing] {
        assert!(text.contains("[1]  [redacted: TEST].rs"), "{text}");
        assert!(
            !text.contains("orchard") && !text.contains("moonlight"),
            "{text}"
        );
    }
    for text in [&view, &listing] {
        assert!(text.contains("landed already?[redacted: TEST]"), "{text}");
    }
    assert!(view.contains("written a  b?[redacted: TEST]"), "{view}");
    c.quit().await;
}

#[tokio::test]
async fn landing_notices_scan_the_original_name_as_well_as_the_escaped_name() {
    use fusor_supervisor::landing::{LandingOutcome, Resolution};

    let e = env();
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("ORIGINAL", "orchard\nmoonlight");
    scanner.learn("SHOWN", "orchard?moonlight");
    let mut c = chat(crate::tests::launch(
        &e,
        Arc::new(FakeProvider::default()),
        Some(scanner),
    ));
    let landing = LandingId(1);
    let paths = vec![
        "orchard\nmoonlight.rs".into(),
        "orchard\u{202e}moonlight.rs".into(),
    ];
    let note = crate::delegation::Progress::default()
        .note(&JournalEntry::Landed {
            landing,
            fallback: vec![],
            stage_kept: None,
            not_landed: paths.clone(),
        })
        .unwrap();
    c.app.on_tasks(vec![], vec![note]);
    c.app.on_resolved(&(
        landing,
        Resolution::Apply,
        Ok(LandingOutcome::Landed {
            landing,
            paths,
            fallback: vec![],
            stage_kept: None,
            not_landed: vec![],
        }),
    ));
    let rows = c.app.transcript.take_pending();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(
            row.text
                .ends_with("[redacted: ORIGINAL].rs, [redacted: SHOWN].rs"),
            "{}",
            row.text
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn held_rows_scan_before_clipping_and_escaping_flag_names() {
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("TEST", "orchard\"  moonlight");
    let e = env();
    let mut c = chat(crate::tests::launch(
        &e,
        Arc::new(FakeProvider::default()),
        Some(scanner),
    ));
    let flag = Flag::ProtectedPath {
        path: format!("{}orchard\"  moonlight.rs", "a".repeat(85)).into(),
        class: ProtectedClass::BuildScripts,
    };
    c.app.on_landings(vec![info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(vec![flag])),
    )]);
    let row = c.app.landings.row().unwrap();
    assert!(
        row.contains("[redacted:") && !row.contains("orchard"),
        "{row}"
    );
    let listing = c.app.landings.list_lines().join("\n");
    assert_eq!(listing.matches("[redacted: TEST]").count(), 2, "{listing}");
    c.quit().await;
}

#[tokio::test]
async fn land_command_lists_every_landing() {
    let e = env();
    let mut c = chat(crate::tests::launch(
        &e,
        Arc::new(FakeProvider::new(vec![])),
        None,
    ));
    let flag = Flag::ProtectedPath {
        path: "build.rs".into(),
        class: ProtectedClass::BuildScripts,
    };
    let mut held = info(
        2,
        2,
        LandingState::Held(HoldReason::Flagged(vec![flag.clone()])),
    );
    held.flags = vec![flag];
    c.app.delegating = true;
    c.app.on_landings(vec![
        info(1, 1, LandingState::Landed),
        held,
        info(
            3,
            3,
            LandingState::Held(HoldReason::TreeMoved {
                paths: vec![PathBuf::from("done.txt")],
                landed_paths: vec![],
            }),
        ),
        info(4, 4, LandingState::Reverted),
        info(5, 5, LandingState::Queued),
    ]);
    c.send("/land");
    let lines = c.committed();
    assert!(!has(&lines, "› /land"));
    for want in [
        "landings (5):",
        "L1 (t1) landed",
        "L2 (t2) held: flagged: protected_path \"build.rs\"",
        "flag {",
        "L3 (t3) held: the tree changed under it at [\"done.txt\"]",
        "moved done.txt",
        "L4 (t4) reverted",
        "L5 (t5) queued",
        "a held landing's row takes Tab",
    ] {
        assert!(has(&lines, want), "{want} in\n{}", c.screen());
    }
    // Sent nowhere: no session started.
    assert!(c.app.editor.is_empty());
    assert!(!c.app.busy);
    c.quit().await;
}

/// The person's own change moved the tree under the landing; once they move theirs aside,
/// apply takes a fresh snapshot and lands.
#[tokio::test(flavor = "multi_thread")]
async fn tree_moved_landing_can_be_applied_after_a_fresh_snapshot() {
    let fx = fixture();
    let (mut c, _sup, side) = run(&fx, &[("done.txt", "done\n")]).await;
    // The person writes the same file while the task works, after its checkout was made.
    c.pump_until(|c| {
        c.app
            .panel
            .lines(
                80,
                c.app.panel.height(),
                std::time::SystemTime::now(),
                &c.app,
            )
            .iter()
            .any(|l| l.spans.iter().any(|s| s.content.contains("running")))
    })
    .await;
    fs::write(fx.user.join("done.txt"), "mine\n").unwrap();
    until_held(&mut c, &side).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("L1 held: the tree changed under it at [\"done.txt\"]"),
        "{shown}"
    );
    // Applied while the tree is still moved, it holds again and says so.
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert!(has(&c.committed(), "L1 still held"), "{}", c.screen());
    // Said once: the first hold's note, then the outcome line, not the note again.
    let notes = c
        .committed()
        .iter()
        .filter(|l| l.contains("L1 held:"))
        .count();
    assert_eq!(notes, 1, "{}", c.screen());
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("mine\n"));
    // The person moves theirs aside: the next apply lands.
    fs::remove_file(fx.user.join("done.txt")).unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        has(&c.committed(), "✓ t1  L1 applied in your folder: done.txt"),
        "{}",
        c.screen()
    );
    c.quit().await;
}

#[test]
fn a_row_that_appears_while_typing_waits_for_a_pause() {
    let mut v = super::LandingView::default();
    let held = info(
        1,
        1,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec![PathBuf::from("a")],
            landed_paths: vec![],
        }),
    );
    assert!(v.update(vec![held.clone()], Some(std::time::Instant::now())));
    let now = std::time::Instant::now();
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    assert!(!v.takes_key(&tab, now), "typing: the keys go to the draft");
    assert!(v.takes_key(&tab, now + crate::approvals::PAUSE));
    assert!(
        !v.takes_key(&a, now + crate::approvals::PAUSE),
        "not in front"
    );
    // The same row again neither rings nor guards.
    assert!(!v.update(vec![held], None));
    assert!(v.on_key(tab).0);
    assert!(v.takes_key(&a, now));
    let k = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    assert!(!v.on_key(k).0, "other keys go to the editor");
    assert!(!v.takes_key(&a, now), "and back to typing");
}

fn chat_with_held_row(e: &crate::tests::Env) -> Chat<TestBackend> {
    let mut c = chat(crate::tests::launch(
        e,
        Arc::new(FakeProvider::new(vec![])),
        None,
    ));
    c.app.delegating = true;
    c.app.on_landings(vec![info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(vec![])),
    )]);
    c.app.pause();
    c
}

#[tokio::test]
async fn working_hints_follow_the_keys_taken_by_a_held_landing() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.app.busy = true;
    c.type_str("draft");
    c.on_event(key(KeyCode::Tab));
    assert!(c.app.status_rows(100)[0].starts_with("⋅ Working · Esc back · Enter queues  "));
    c.on_event(key(KeyCode::Char('r')));
    assert!(c.app.landings.confirming_revert());
    let line = &c.app.status_rows(100)[0];
    assert!(line.starts_with("⋅ Working · Esc back  "), "{line}");
    assert!(!line.contains("Enter"), "{line}");
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "draft");
    assert!(c.app.queued().is_empty());
    c.on_event(key(KeyCode::Esc));
    assert!(!c.app.landings.confirming_revert());
    assert!(c.app.busy && !c.app.interrupting);
    assert!(c.app.status_rows(100)[0].starts_with("⋅ Working · Esc stops · Enter queues  "));
    assert_eq!(c.app.editor.take(), "draft");
    c.app.busy = false;
    c.quit().await;
}

/// A held row stays up while the person goes on chatting: the letters of a new message go
/// to the draft, not to the row, until they press Tab to act on it.
#[tokio::test]
async fn typing_a_message_under_a_held_row_resolves_nothing() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    for msg in ["add a test", "really yes", "let's go"] {
        c.type_str(msg);
        assert_eq!(c.app.editor.text(), msg);
        assert_eq!(c.app.landings.take_request(), None, "{msg}");
        assert!(
            c.app
                .landings
                .row()
                .is_some_and(|r| r.contains("L1 held: "))
        );
        c.app.editor.take();
    }
    c.draw().unwrap();
    // Tab puts the row in front; then its letters act.
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), fusor_supervisor::landing::Resolution::Apply))
    );
    assert!(c.app.editor.is_empty());
    // While the apply runs, /land only lists results. There is no question.
    c.send("/land");
    assert!(has(&c.committed(), "› /land"));
    c.quit().await;
}

// The draws wait while the window changes size, and the keys do not.
#[tokio::test]
async fn a_landing_question_not_yet_drawn_takes_no_answer() {
    use fusor_supervisor::landing::Resolution;

    let e = env();
    let mut c = chat_with_held_row(&e);
    // The row itself was never on screen.
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('r')));
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    assert!(c.live_region().contains("revert L1?"));
    c.on_event(key(KeyCode::Char('y')));
    let revert = Some((LandingId(1), Resolution::Revert));
    assert_eq!(c.app.landings.take_request(), revert);
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn a_blank_frame_disarms_a_drawn_landing_and_its_revert_question() {
    for (answer, prompt) in [('y', "revert L1?"), ('a', "[a]pply")] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Tab));
        if answer == 'y' {
            c.on_event(key(KeyCode::Char('r')));
        }
        c.draw().unwrap();
        assert!(c.live_region().contains(prompt));
        c.term.backend_mut().resize(80, 1);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char(answer)));
        assert_eq!(c.app.landings.take_request(), None, "{answer}");
        c.term.backend_mut().resize(80, 24);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char(answer)));
        assert!(c.app.landings.take_request().is_some(), "{answer}");
        c.quit().await;
    }
}

// An approval prompt takes the place of the question, which has to be asked for again: a
// late or doubled answer to the prompt must not revert anything.
#[tokio::test]
async fn an_approval_prompt_closes_the_revert_question() {
    for withdrawn in [true, false] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        c.draw().unwrap();
        c.on_event(key(KeyCode::Tab));
        c.on_event(key(KeyCode::Char('r')));
        c.draw().unwrap();
        assert!(c.live_region().contains("revert L1?"));
        let (tx, rx) = tokio::sync::oneshot::channel();
        c.app.on_request(approval_request(), tx);
        c.app.pause();
        c.draw().unwrap();
        if withdrawn {
            drop(rx);
            assert!(c.app.withdraw());
        } else {
            c.on_event(key(KeyCode::Char('y')));
        }
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char('y')));
        assert_eq!(c.app.landings.take_request(), None, "{withdrawn}");
        assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
        assert_eq!(c.app.editor.take(), "y");
        c.quit().await;
    }
}

// In a window that cuts the question, its keys can show without what they would undo.
#[tokio::test]
async fn a_revert_question_that_does_not_fit_can_only_be_closed() {
    for (cols, rows, whole) in [
        (24, 6, true),
        (24, 5, false),
        (24, 3, false),
        (30, 5, true),
        (30, 3, false),
        (80, 2, true),
        (12, 11, true),
        (12, 6, false),
    ] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        c.term.backend_mut().resize(cols, rows);
        c.draw().unwrap();
        c.app.landings.ask_revert();
        c.draw().unwrap();
        let shown = c.live_region();
        let case = format!("{cols}x{rows}:\n{shown}");
        assert_eq!(shown.contains("revert L1?"), whole, "{case}");
        assert_eq!(shown.contains("]o"), whole, "{case}");
        assert_eq!(shown.contains("too small"), !whole, "{case}");
        c.on_event(key(KeyCode::Char('y')));
        assert_eq!(c.app.landings.take_request().is_some(), whole, "{case}");
        if !whole {
            assert!(c.app.landings.confirming_revert(), "{case}");
            c.on_event(key(KeyCode::Esc));
            assert!(!c.app.landings.confirming_revert(), "{case}");
        }
        c.quit().await;
    }
}

// The reason can name every file of a large change. Its row still has to fit, or nothing in the
// chat could apply the landing.
#[tokio::test]
async fn a_landing_held_over_many_files_can_be_applied() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    let paths: Vec<_> = (0..20)
        .map(|n| format!("crates/a-crate/src/some/module/file_{n:02}.rs"))
        .collect();
    let held = HoldReason::TreeMoved {
        paths: paths.iter().map(PathBuf::from).collect(),
        landed_paths: vec![],
    };
    c.app
        .on_landings(vec![info(1, 1, LandingState::Held(held))]);
    "one\ntwo\nthree"
        .chars()
        .for_each(|ch| c.app.editor.insert(ch));
    c.term.backend_mut().resize(80, 24);
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    let shown = c.live_region();
    for part in [
        "L1 held: the tree changed",
        "module/file_00",
        "…",
        "[v]iew [a]pply",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // `v` has them all.
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    let all: String = c.committed().concat().split_whitespace().collect();
    assert!(paths.iter().all(|p| all.contains(p.as_str())), "{all}");
    c.on_event(key(KeyCode::Char('a')));
    assert!(c.app.landings.take_request().is_some());
    c.quit().await;
}

#[tokio::test]
async fn a_paste_returns_the_keys_to_the_draft() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.on_event(key(KeyCode::Tab));
    c.on_event(Event::Paste("draft ".into()));
    c.type_str("avrl");
    assert_eq!(c.app.editor.take(), "draft avrl");
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    c.type_str("a");
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), fusor_supervisor::landing::Resolution::Apply))
    );
    c.quit().await;
}

#[tokio::test]
async fn an_editor_shortcut_returns_the_keys_to_the_draft() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("draft");
    c.on_event(key(KeyCode::Tab));
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::CONTROL,
    )));
    c.type_str("a");
    assert_eq!(c.app.editor.take(), "adraft");
    assert_eq!(c.app.landings.take_request(), None);
    c.quit().await;
}

#[tokio::test]
async fn an_approval_prompt_clears_landing_focus() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.on_event(key(KeyCode::Tab));
    let (tx, rx) = tokio::sync::oneshot::channel();
    c.app.on_request(approval_request(), tx);
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(rx.await.unwrap().answer, fusor_agent::Answer::Yes);
    c.draw().unwrap();
    c.type_str("a");
    assert_eq!(c.app.editor.take(), "a");
    assert_eq!(c.app.landings.take_request(), None);
    c.quit().await;
}

/// A resolve whose task dies without an outcome still reports one, so the row does not
/// read "applying…" for good.
#[tokio::test]
async fn a_resolve_that_panics_reports_an_error() {
    use fusor_supervisor::landing::Resolution;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let _report = super::Report::new(tx, LandingId(1), Resolution::Apply);
        panic!("the resolve broke");
    });
    assert!(task.await.is_err());
    let (id, r, out) = rx.recv().await.expect("an outcome");
    assert_eq!((id, r), (LandingId(1), Resolution::Apply));
    let mut v = super::LandingView::default();
    let line = v.resolved(&(id, r, out));
    assert!(line.starts_with("↳ L1 not applied: "), "{line}");
}

fn approval_request() -> fusor_agent::ApprovalRequest {
    fusor_agent::ApprovalRequest {
        details: fusor_agent::ApprovalDetails {
            coverage: fusor_agent::ApprovalCoverage::All,
            ..Default::default()
        },
        tool: "Bash".into(),
        input: json!({"command": "cargo doc"}),
        cwd: PathBuf::from("/repo"),
        reason: "it runs a command".into(),
        asker: fusor_agent::Asker::Sidekick {
            task: TaskId(2),
            model: "claude-haiku-5-5".into(),
        },
        class: fusor_protocol::AskClass::Person,
    }
}

/// Tab has three users. An approval prompt on screen takes it first (its grant scope);
/// else a command name being typed (the popup completes it); else the held-landing row.
/// Shift+Tab always switches the mode.
#[tokio::test]
async fn tab_goes_to_the_prompt_then_the_popup_then_the_held_row() {
    use fusor_agent::Answer;
    use fusor_policy::{GrantScope, PermissionMode};

    let e = env();
    let l = crate::tests::launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let approver = l.deps.approver.clone();
    let mut c = chat(l);
    c.app.delegating = true;
    c.app.on_landings(vec![info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(vec![])),
    )]);
    c.app.pause();
    let in_front =
        |c: &Chat<TestBackend>| c.app.landings.row().is_some_and(|r| r.contains("[Esc]"));

    // A command name being typed: Tab completes it, and the row stays behind.
    c.type_str("/cl");
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "/clear ");
    assert!(!in_front(&c));
    // Even when nothing completes.
    c.app.editor.set("/zz");
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "/zz");
    assert!(!in_front(&c));
    c.app.editor.take();

    // An approval prompt on screen: Tab switches its grant scope.
    let ask = approval_request();
    let a = approver.clone();
    let answer = tokio::spawn(async move { a.ask(ask).await });
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Tab));
    assert!(!in_front(&c));
    c.draw().unwrap();
    assert!(c.live_region().contains("❯ everywhere in this session"));
    c.on_event(key(KeyCode::Enter));
    assert_eq!(
        answer.await.unwrap().answer,
        Answer::YesRule {
            scope: GrantScope::Session
        }
    );
    assert!(c.app.landings.take_request().is_none());

    // Neither: Tab puts the row in front, and Shift+Tab still switches the mode.
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    assert!(in_front(&c));
    let mode = c.app.status.mode;
    c.on_event(key(KeyCode::BackTab));
    assert_ne!(c.app.status.mode, mode);
    assert!(!in_front(&c));
    assert_eq!(c.app.status.mode, PermissionMode::AcceptEdits);
    assert!(c.app.landings.take_request().is_none());
    c.quit().await;
}

/// `/clear`, `/resume` and `/quit` with a held landing ask first (Ruling T13); Park goes
/// ahead and says it stays held and where to find it once the session has ended.
#[tokio::test]
async fn clear_and_quit_say_a_held_landing_stays_held() {
    for cmd in ["/clear", "/resume", "/quit"] {
        let e = env();
        let mut c = chat(crate::tests::launch(
            &e,
            Arc::new(FakeProvider::new(vec![])),
            None,
        ));
        c.app.delegating = true;
        c.app.on_landings(vec![
            info(1, 1, LandingState::Landed),
            info(2, 2, LandingState::Held(HoldReason::Flagged(vec![]))),
        ]);
        c.send(cmd);
        assert!(c.app.quit_dialog.is_some() && !c.app.quitting, "{cmd}");
        c.on_event(key(KeyCode::Enter));
        c.draw().unwrap();
        assert!(c.app.quitting, "{cmd}");
        assert_eq!(c.app.cleared, cmd == "/clear");
        assert_eq!(c.app.resume, cmd == "/resume");
        let lines = c.committed();
        assert!(!has(&lines, &format!("› {cmd}")));
        assert!(
            has(
                &lines,
                "L2 stays held: once this session ends, `fusor land list` shows it"
            ),
            "{cmd}: {}",
            c.screen()
        );
        assert!(!has(&lines, "L1 stays held"), "{cmd}: {}", c.screen());
        c.quit().await;
    }
}

fn check_held_history(lines: &[String]) {
    let history = lines.join("\n");
    for line in [
        "  Planned 1 step",
        "→ t1  write the files",
        "✓ t1  Done, checked and accepted by the lead",
        "✓ t1  You said yes: merged in Fusor's private copy",
        "→ t1  Queued L1 for your folder",
        "? t1  L1 held:",
    ] {
        assert_eq!(history.matches(line).count(), 1, "{line} in {history}");
    }
    for missing in [
        "allowed · Merge",
        "TaskReview",
        "Delegate ·",
        r#""state":"queued""#,
    ] {
        assert!(!history.contains(missing), "{missing} in {history}");
    }
}

async fn quit_with_held_landing(fx: &Fx) -> fusor_store::SessionId {
    let (mut c, first, side) = run(
        fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.poll_tasks();
    c.draw().unwrap();
    check_held_history(&c.committed());
    let id = c.quit().await.id;
    // The run is over: its supervisor lets go of the session.
    drop(first);
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_chat_offers_and_applies_a_held_landing() {
    let fx = fixture();
    let id = quit_with_held_landing(&fx).await;
    let mut pending = crate::PendingWork::default();
    let work = super::outstanding(&fx.store, &id).unwrap().unwrap();
    pending.remember(id, fx.store.clone(), Some(&work.report));
    assert!(pending.needs_you());
    let fake = Arc::new(FakeProvider::default());
    let (other, _) = delegating(&fx, fake.clone(), fake.clone(), None).await;
    let mut other = chat(other);
    pending.show(other.id, &mut other.app);
    other.draw().unwrap();
    let note = other.committed().join("");
    assert!(note.contains(&format!("{}/L1 held", id.tag())), "{note}");
    assert!(note.contains("fusor land list"), "{note}");
    other.quit().await;
    let (l, sup) =
        crate::panel::tests::delegating_at(&fx, fake.clone(), fake, None, Some(id)).await;
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
    c.poll_tasks();
    c.send("/land");
    let lines = c.committed();
    assert!(has(&lines, "L1 is still held. Press Tab"), "{}", c.screen());
    assert!(has(&lines, "L1 (t1) held: flagged"), "{}", c.screen());
    assert!(has(&lines, "Tab: [v]iew [a]pply"), "{}", c.screen());
    assert!(!has(&lines, "/quit"), "{}", c.screen());
    check_held_history(&lines);

    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert_eq!(sup.landings().list()[0].state, LandingState::Landed);
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        has(&c.committed(), "✓ t1  L1 applied in your folder"),
        "{}",
        c.screen()
    );
    assert_eq!(c.quit().await.code, 0);
    assert!(!pending.needs_you(), "the earlier hold was resolved");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scout_only_resume_lists_an_earlier_held_edit_without_offering_resolution() {
    let mut fx = fixture();
    // Eager setup in this fixture writes SessionInit and the real edit, merge
    // and held landing records, without a ScoutInit, as pre-scout Fusor did.
    let id = quit_with_held_landing(&fx).await;
    let journal = fx.store.read_journal(&id).unwrap();
    assert!(matches!(journal[0].entry, JournalEntry::SessionInit { .. }));
    assert!(journal.iter().all(|r| r.schema <= 4));
    fs::write(fx.fusor.join("store.json"), br#"{"schema":4}"#).unwrap();
    fx.store = Arc::new(fusor_store::SessionStore::open(&fx.fusor).unwrap());
    assert_eq!(fx.store.read_journal(&id).unwrap(), journal);
    let fake = Arc::new(FakeProvider::default());
    let (l, sup) =
        crate::panel::tests::delegating_with(&fx, fake.clone(), fake, None, Some(id), |d| {
            d.paths.tasks_dir = fx.tasks.with_file_name("elsewhere");
            d.user = None;
            d.harness = None;
        })
        .await;
    assert!(sup.private_unavailable());
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(c.app.delegating);
    c.poll_tasks();
    let before = c.committed().len();
    c.send("/land");
    let lines = c.committed()[before..].join(" ");
    assert!(lines.contains("landings (1)"), "{lines}");
    assert!(lines.contains("L1 (t1) held: flagged"), "{lines}");
    assert!(lines.contains("private copy"), "{lines}");
    assert!(
        lines.contains(&format!("fusor land diff {}/L1", id.tag())),
        "{lines}"
    );
    assert!(
        !lines.contains("Tab") && !lines.contains("[a]pply"),
        "{lines}"
    );
    assert!(c.app.landings.row().is_none());
    assert_eq!(c.quit().await.code, 7);
    assert_eq!(user_file(&fx, "done.txt"), None);
}

async fn resumed_without_supervisor(fx: &Fx) -> (Chat<TestBackend>, fusor_store::SessionId) {
    let id = quit_with_held_landing(fx).await;
    let lead = Arc::new(FakeProvider::new(vec![]));
    let (mut l, _sup) = delegating(fx, lead.clone(), lead, None).await;
    l.sup = None;
    l.deps.session = Some(fusor_agent::CreatedSession::reopen(&fx.store, &id).unwrap());
    l.resume = Some(crate::Resumed::default());
    (chat(l), id)
}

#[tokio::test(flavor = "multi_thread")]
async fn land_without_a_supervisor_scans_the_saved_file_names_again() {
    let fx = fixture();
    let (mut c, _) = resumed_without_supervisor(&fx).await;
    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("TEST", "build.rs");
    c.app.scanner = Some(Arc::new(scanner));
    c.draw().unwrap();
    let before = c.committed().len();
    c.send("/land");
    let listing = c.committed()[before..].join("\n");
    assert!(!listing.contains("build.rs"), "{listing}");
    assert!(listing.contains("[redacted: TEST]"), "{listing}");
    c.quit().await;
}

/// Without a live supervisor the resume note names the held landing and `/land` lists it
/// from the journal, with the command that lands it.
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_lists_its_held_landing() {
    let fx = fixture();
    let (mut c, id) = resumed_without_supervisor(&fx).await;
    assert!(!c.app.delegating);
    c.draw().unwrap();
    let tag = id.tag();
    check_held_history(&c.committed());
    assert!(
        has(
            &c.committed(),
            &format!("{tag}/L1 is still held; /land lists it")
        ),
        "{}",
        c.screen()
    );
    c.send("/land");
    let lines = c.committed();
    assert!(has(&lines, "L1 (t1) held: flagged"), "{}", c.screen());
    assert!(
        has(&lines, &format!("`fusor land apply {tag}/L1`")),
        "{}",
        c.screen()
    );
    // Listed, not offered: nothing here could resolve it.
    assert!(c.app.landings.row().is_none());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn land_on_a_resumed_session_without_a_supervisor_says_to_quit_first() {
    let fx = fixture();
    let (mut c, id) = resumed_without_supervisor(&fx).await;
    c.draw().unwrap();
    let before = c.committed().len();
    c.send("/land");
    let lines = c.committed();
    let listing = lines[before..].join("\n");
    assert!(!listing.contains("Tab"), "{listing}");
    let apply = format!("fusor land apply {}/L1", id.tag());
    let revert = format!("fusor land revert {}/L1", id.tag());
    assert!(
        listing.contains(&format!("fusor land diff {}/L1", id.tag())),
        "{listing}"
    );
    let note = lines[..before].join("");
    for (text, cmd) in [(&note, &apply), (&listing, &apply), (&listing, &revert)] {
        let (instructions, _) = text
            .split_once(cmd)
            .unwrap_or_else(|| panic!("{cmd} missing in {text}"));
        assert!(instructions.contains("/quit"), "{text}");
    }
    c.quit().await;
}

/// A resumed session that quits with a landing its journal holds says, as it ends, how to
/// land it from the shell: the resume note told the person to quit first. `/clear` and
/// `/resume` end it the same way.
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_with_held_landings_exits_needs_you() {
    for cmd in ["/quit", "/clear", "/resume"] {
        let fx = fixture();
        let (mut c, id) = resumed_without_supervisor(&fx).await;
        c.draw().unwrap();
        let before = c.committed().len();
        c.send(cmd);
        // Nothing here is live or held by a supervisor: no dialog.
        assert!(c.app.quit_dialog.is_none() && c.app.quitting, "{cmd}");
        c.draw().unwrap();
        // The note follows one blank row and wraps between words.
        let rows = c.committed();
        assert_eq!(rows[before], "");
        let said: String = rows[before + 1..]
            .iter()
            .map(|line| line.strip_prefix("  ").expect("indented note"))
            .collect::<Vec<_>>()
            .join(" ");
        let addr = format!("{}/L1", id.tag());
        assert!(
            said.contains(&format!("{addr} stays held"))
                && said.contains(&format!("`fusor land apply {addr}`")),
            "{cmd}: {said}"
        );
        let ended = run_to_end(c).await;
        assert_eq!(ended.code, 7, "{cmd}");
    }
}

/// The quit dialog's three choices with an apply still running: Park and Cancel end the
/// chat only once the apply has landed, and Wait leaves it running in the chat, whose
/// transcript then reports it (Ruling T13 with the held-landings fix).
#[tokio::test(flavor = "multi_thread")]
async fn each_quit_choice_waits_for_a_resolve_in_flight() {
    for choice in ['p', 'c', 'w'] {
        let fx = fixture();
        let (mut c, _sup, side) = run(
            &fx,
            &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
        )
        .await;
        until_held(&mut c, &side).await;
        c.send("thanks");
        c.pump_until(|c| has(&c.committed(), "› thanks") && !c.app.busy)
            .await;
        let gate = fusor_git::LandingLock::for_tests(&fx.fusor, &fx.repo).unwrap();
        c.app.pause();
        c.on_event(key(KeyCode::Tab));
        c.type_str("a");
        assert_eq!(c.app.landings.row().as_deref(), Some("L1: applying…"));
        // A second landing still held, so the quit asks first.
        let mut list = c.landings.as_ref().expect("delegating").list();
        list.push(info(2, 2, LandingState::Held(HoldReason::Requested)));
        c.app.on_landings(list);
        c.send("/quit");
        assert!(c.app.quit_dialog.is_some(), "{choice}: {}", c.screen());
        c.on_event(key(KeyCode::Char(choice)));
        if choice == 'w' {
            assert!(!c.app.quitting && c.app.quit_dialog.is_none());
            drop(gate);
            resolved(&mut c).await;
            assert!(has(&c.committed(), "✓ t1  L1 applied in your folder"));
            assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
            c.quit().await;
            continue;
        }
        assert!(c.app.quitting, "{choice}");
        let ended = finish_after_apply(&fx, c, gate).await;
        assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
        assert_eq!(
            ended.landing_outcomes,
            ["↳ L1 landed in your working tree: build.rs, done.txt"],
            "{choice}"
        );
    }
}

async fn chat_with_a_held_landing(fx: &Fx) -> Chat<TestBackend> {
    let (mut c, _sup, side) = run(
        fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.send("thanks");
    c.pump_until(|c| has(&c.committed(), "› thanks") && !c.app.busy)
        .await;
    c
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_does_not_repeat_an_apply_already_in_the_journal() {
    let fx = fixture();
    let mut c = chat_with_a_held_landing(&fx).await;
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.type_str("a");
    c.send("/quit");
    let outcome = tokio::time::timeout(WAIT_LIMIT, &mut c.session)
        .await
        .unwrap()
        .unwrap();
    crate::tests::wait_until("L1 applied", || {
        c.landings.as_ref().unwrap().list()[0].state == LandingState::Landed
    })
    .await;
    // Leave the worker completion queued. Only finish reads the journal and the reply.
    let ended = c.finish(outcome, false, None).await;
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        ended.landing_outcomes.is_empty(),
        "{:?}",
        ended.landing_outcomes
    );
}

async fn park_with_a_held_landing(fx: &Fx) -> Chat<TestBackend> {
    let mut c = chat_with_a_held_landing(fx).await;
    c.send("/quit");
    assert!(c.app.quit_dialog.is_some(), "{}", c.screen());
    c.on_event(key(KeyCode::Char('p')));
    c
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_still_held_after_its_apply_finishes_during_quit_exits_needs_you() {
    let fx = fixture();
    let mut c = chat_with_a_held_landing(&fx).await;
    let gate = fusor_git::LandingLock::for_tests(&fx.fusor, &fx.repo).unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.type_str("a");
    assert_eq!(c.app.landings.row().as_deref(), Some("L1: applying…"));
    c.send("/quit");
    assert!(c.app.quitting && c.app.end_choice.is_none());

    // The apply clears the flag but finds the person's edit in its fresh snapshot.
    fs::write(fx.user.join("build.rs"), "mine\n").unwrap();
    let ended = finish_after_apply(&fx, c, gate).await;
    assert!(has(&ended.landing_outcomes, "L1 is still held"));
    assert_eq!(ended.code, 7);
    let report = ended.report.expect("the held landing is reported");
    assert_eq!(report.tree_moved, [LandingId(1)]);
    assert!(report.held.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_exit_code_follows_a_resolve_that_finished_during_quit() {
    let fx = fixture();
    let mut c = park_with_a_held_landing(&fx).await;
    // The landing row still takes keys during shutdown. Block the apply until the
    // supervisor has reported L1 held and the chat has stopped reading keys.
    let gate = fusor_git::LandingLock::for_tests(&fx.fusor, &fx.repo).unwrap();
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    c.type_str("a");
    assert_eq!(c.app.landings.row().as_deref(), Some("L1: applying…"));
    let ended = finish_after_apply(&fx, c, gate).await;
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert_eq!(ended.code, 0);
    assert!(
        !ended
            .report
            .expect("the supervisor ended the run")
            .needs_you()
    );
}

/// Park with a landing held and no task live: the run is left needing the person, so the
/// chat exits with `-p`'s 'needs you' code (7).
#[tokio::test(flavor = "multi_thread")]
async fn park_with_a_held_landing_exits_needs_you() {
    let fx = fixture();
    let c = park_with_a_held_landing(&fx).await;
    let ended = run_to_end(c).await;
    let report = ended.report.expect("the supervisor ended the run");
    assert_eq!(report.held, [LandingId(1)]);
    assert_eq!(ended.code, 7);
}

#[test]
fn a_journal_notice_cannot_hide_revert_instructions_or_a_refusal() {
    use fusor_supervisor::landing::{LandingError, LandingOutcome, Resolution, RevertOutcome};
    let landing = LandingId(1);
    for (result, instruction) in [
        (
            Ok(LandingOutcome::Reverted(RevertOutcome::RevertFirst {
                landing,
                later: vec![LandingId(2)],
                paths: vec!["file".into()],
            })),
            "revert L2 first",
        ),
        (
            Err(LandingError::Refused(
                "close the other session first".into(),
            )),
            "close the other session first",
        ),
    ] {
        let (mut app, _rx) = crate::tests::app(&env());
        app.landings.running = Some((landing, Resolution::Revert));
        let note = crate::delegation::Progress::default()
            .note(&JournalEntry::RevertAbandoned {
                landing,
                reason: "the revert conflicts with later landings".into(),
            })
            .unwrap();
        app.on_tasks(vec![], vec![note]);
        app.on_resolved(&(landing, Resolution::Revert, result));
        let rows = app.transcript.take_pending();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].text.contains(instruction), "{rows:?}");
    }
}

#[test]
fn worker_file_errors_keep_the_exact_name_in_chat_and_at_shutdown() {
    use fusor_supervisor::landing::{LandingOutcome, Resolution, RevertOutcome};
    let landing = LandingId(1);
    let path = "a  b\n[1].rs";
    let error = format!(
        r#"cannot write the directory of {path}: {{"error":"disk full","payload":"hidden"}}"#
    );
    for (action, outcome) in [
        (
            Resolution::Revert,
            LandingOutcome::Reverted(RevertOutcome::RestoreFailed {
                landing,
                superseding: GitSha::parse(&"a".repeat(40)).unwrap(),
                error: error.clone(),
                restored: vec![],
                unrestored: vec![path.into()],
                stage_kept: None,
            }),
        ),
        (
            Resolution::Apply,
            LandingOutcome::Held {
                landing,
                reason: HoldReason::WriteFailed {
                    error,
                    paths: vec![path.into()],
                    landed_paths: vec![],
                },
                stage_kept: None,
            },
        ),
    ] {
        let done = (landing, action, Ok(outcome));
        let (mut app, _rx) = crate::tests::app(&env());
        app.on_resolved(&done);
        let rows = app.transcript.take_pending();
        let shutdown = super::LandingView::default().resolved(&done);
        for line in [&rows[0].text, &shutdown] {
            assert!(
                line.contains("cannot write the directory of a  b?[1].rs: disk full"),
                "{line}"
            );
            assert!(!line.contains("hidden"), "{line}");
        }
    }
}

#[test]
fn an_unjournalled_resolution_preserves_file_names() {
    use fusor_supervisor::landing::{LandingOutcome, Resolution};
    let (mut app, _rx) = crate::tests::app(&env());
    let landing = LandingId(1);
    app.on_resolved(&(
        landing,
        Resolution::Apply,
        Ok(LandingOutcome::Landed {
            landing,
            paths: vec!["a  b.rs".into(), "[1].rs".into(), "a\nb.rs".into()],
            fallback: vec![],
            stage_kept: None,
            not_landed: vec![],
        }),
    ));
    assert_eq!(
        app.transcript.take_pending()[0].text,
        "✓ L1  landed in your working tree: a  b.rs, [1].rs, a?b.rs"
    );
}
