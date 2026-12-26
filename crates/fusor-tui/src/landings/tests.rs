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

const TAB_HINT: &str = "Tab to answer: view, apply, revert or later";

fn reminder(c: &Chat<TestBackend>) -> String {
    c.app
        .folder_reminder(200)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_card(c: &mut Chat<TestBackend>) {
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    assert!(c.app.folder_card().is_some(), "{}", c.screen());
}

/// Release the sidekick until the merge question or a held change appears.
async fn until_decision(c: &mut Chat<TestBackend>, sidekick: &HeldProvider) {
    // One release per request: enough for every one of the sidekick's.
    for _ in 0..10 {
        sidekick.release();
    }
    c.pump_until(|c| c.app.approvals.current().is_some() || reminder(c).contains("Held as L1"))
        .await;
}

async fn until_held(c: &mut Chat<TestBackend>, sidekick: &HeldProvider) {
    until_decision(c, sidekick).await;
    if c.app.approvals.current().is_some() {
        c.app.pause();
        c.on_event(key(KeyCode::Char('y')));
        c.pump_until(|c| reminder(c).contains("Held as L1")).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn the_merge_previews_only_the_listed_files_and_n_refuses_it_immediately() {
    use fusor_protocol::journal::{AnswerSource, ApprovalRecord, RecordedAnswer};

    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[
            ("done.txt", "unlisted file contents\n"),
            ("build.rs", "fn main() {}\n"),
        ],
    )
    .await;
    until_decision(&mut c, &side).await;
    let req = c.app.approvals.current().unwrap();
    assert_eq!(req.input, json!({"task":"t1", "paths":["build.rs"]}));
    c.app.pause();
    c.draw().unwrap();
    let history = c.committed().join("\n");
    assert!(
        history.contains("  build.rs  +1\n  1 +fn main() {}"),
        "{history}"
    );
    assert_eq!(history.matches("fn main() {}").count(), 1, "{history}");
    assert!(!history.contains("unlisted file contents"), "{history}");
    let card = c.live_region();
    for part in [
        "▌ Fusor wants to merge a sidekick's change",
        "▌ Change  t1  write the files",
        "▌ Why     build.rs",
        "▌ n    No",
    ] {
        assert!(card.contains(part), "{part}: {card}");
    }
    assert!(
        card.contains("1 other file") && card.contains("done.txt") && !card.contains("\"paths\""),
        "{card}"
    );
    assert!(c.app.landings.current().is_none());
    c.on_event(key(KeyCode::Char('n')));
    assert!(c.app.approvals.is_empty());
    c.pump_until(|c| has(&c.committed(), "✗ t1  You declined the merge"))
        .await;
    assert!(journal(&fx, &sup).iter().any(|e| matches!(
        e,
        JournalEntry::Approval {
            task: Some(TaskId(1)),
            command,
            answer: ApprovalRecord { source: AnswerSource::User, answer: RecordedAnswer::No { comment: None } },
            exec_key: Some(_),
        } if command == "build.rs"
    )));
    assert!(sup.landings().list().is_empty());
    assert_eq!(user_file(&fx, "done.txt"), None);
    assert_eq!(user_file(&fx, "build.rs"), None);
    c.quit().await;
}

/// A build script holds the landing. The reminder names its reason.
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
        shown.contains("Held as L1, because build.rs is a protected file."),
        "{shown}"
    );
    assert!(shown.contains(TAB_HINT), "{shown}");
    assert!(!shown.contains("The build.rs change"), "{shown}");
    // Nothing landed yet.
    assert_eq!(user_file(&fx, "build.rs"), None);
    // Tab puts the row in front; `v` writes its reasons in full above.
    open_card(&mut c);
    assert_eq!(
        c.app.folder_card().unwrap().title,
        "Apply this 2-file change to your folder?"
    );
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    assert!(has(&c.committed(), "L1 (t1) held"), "{}", c.screen());
    assert!(has(&c.committed(), "build.rs"), "{}", c.screen());
    for path in ["build.rs", "done.txt"] {
        assert!(
            has(&c.committed(), &format!("To apply: {path}")),
            "{}",
            c.screen()
        );
    }
    // `l` puts it off: the row goes and the person types freely; /land brings it back.
    c.on_event(key(KeyCode::Char('l')));
    c.draw().unwrap();
    assert!(!c.live_region().contains("Held as "), "{}", c.screen());
    c.type_str("a");
    assert_eq!(c.app.editor.text(), "a");
    c.app.editor.take();
    c.send("/land");
    c.poll_tasks();
    c.draw().unwrap();
    assert!(c.live_region().contains("Held as L1"), "{}", c.screen());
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
    open_card(&mut c);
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
    open_card(&mut c);
    c.type_str("a");
    assert_eq!(reminder(&c), "L1: applying…");
    c.draw().unwrap();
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
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    // It asks first, and nothing has run.
    let shown = c.live_region();
    assert!(shown.contains("Revert this change?"), "{shown}");
    assert!(shown.contains("L1 · 1 task (t1)"), "{shown}");
    assert!(shown.contains("▌ y    Yes, revert it"), "{shown}");
    assert!(shown.contains("▌ n    No. Esc does the same."), "{shown}");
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
    assert!(c.live_region().contains("Held as L1"), "{}", c.screen());
    open_card(&mut c);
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
async fn an_immediate_apply_reports_the_new_hold_once_after_the_first_reminder() {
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

    // Publish just as the list is read. Only the first reason belongs
    // to the reminder. The later one is the result of an explicit apply.
    c.poll_tasks_with(|_| {
        hold(HoldReason::Requested);
        (
            vec![info(1, 1, LandingState::Held(HoldReason::Requested))],
            Default::default(),
        )
    });
    assert!(reminder(&c).contains("Held as L1, because a pause before writing was requested."));
    c.app
        .on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    c.app.landings.rendered(true);
    c.app.frame_drawn();
    c.app
        .on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(
        c.app.landings.take_request(),
        Some((landing, Resolution::Apply))
    );
    c.draw().unwrap();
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
    assert_eq!(notes.matches("L1 ").count(), 1, "{notes}");
    assert_eq!(
        notes
            .matches("L1 still held: its checks were overridden")
            .count(),
        1,
        "{notes}"
    );
    assert_eq!(notes.matches("L1 held:").count(), 0, "{notes}");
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
    let row = reminder(&c);
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    let view = c.committed().join("\n");
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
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
    let row = reminder(&c);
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
        "L2 (t2) held: build.rs is a protected file.",
        "Protected file (build scripts): build.rs",
        "L3 (t3) held: done.txt changed in your folder.",
        "Changed in your folder: done.txt",
        "L4 (t4) reverted",
        "L5 (t5) queued",
        TAB_HINT,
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
        shown.contains("Held as L1, because done.txt changed in your folder."),
        "{shown}"
    );
    // Applied while the tree is still moved, it holds again and says so.
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert!(has(&c.committed(), "L1 still held"), "{}", c.screen());
    // The reminder explains the initial hold. Keep only the retry outcome in chat.
    let notes = c
        .committed()
        .iter()
        .filter(|l| l.contains("L1 held:"))
        .count();
    assert_eq!(notes, 0, "{}", c.screen());
    assert_eq!(
        c.committed()
            .iter()
            .filter(|l| l.contains("L1 still held"))
            .count(),
        1
    );
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("mine\n"));
    // The person moves theirs aside: the next apply lands.
    fs::remove_file(fx.user.join("done.txt")).unwrap();
    c.app.pause();
    open_card(&mut c);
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
    assert!(v.on_key(k).0, "no editing while the card is open");
    assert!(v.takes_key(&a, now));
    v.rendered(true);
    v.drawn();
    assert!(v.on_key(tab).0);
    assert!(!v.on_key(k).0, "other keys go to the visible editor");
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
async fn the_slash_menu_gap_follows_the_held_change_and_yields_to_it() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("/");
    c.draw().unwrap();
    let roomy = c.live_region();
    let rule = "─".repeat(80);
    assert!(
        roomy.contains(&format!("{TAB_HINT}\n\n{rule}\n  Fusor")),
        "{roomy}"
    );
    let exact = c.height - 1;
    c.term.backend_mut().resize(80, exact);
    c.draw().unwrap();
    assert_eq!(
        c.live_region().trim_end(),
        roomy
            .trim_end()
            .replace(&format!("\n\n{rule}"), &format!("\n{rule}"))
    );
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn motion_needs_only_one_refresh_when_the_quit_keys_become_ready() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    // Without colour a key that works is bold.
    for colours in [true, false] {
        c.app.set_colours(colours, true, false);
        crate::quit::request(&mut c.app, crate::quit::After::Quit);
        assert!(c.redraw(&mut 0));
        assert!(!c.redraw(&mut 0));
        assert!(!c.activity.spark && c.activity.clock.is_none());
        c.on_event(key(KeyCode::Esc));
    }
    c.app.on_landings(vec![]);
    c.quit().await;
}

#[tokio::test]
async fn motion_belongs_to_the_folder_and_revert_questions_once_each() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    assert!(!c.redraw(&mut 0));
    assert!(!c.bar.active());
    assert!(c.live_region().contains("│ Tab"));
    for first in [true, false] {
        c.on_event(key(KeyCode::Tab));
        assert!(!c.redraw(&mut 0));
        assert_eq!(c.bar.active(), first);
        assert!(c.live_region().contains("Esc  Back to typing"));
        c.on_event(key(KeyCode::Char('r')));
        assert!(!c.redraw(&mut 0));
        assert_eq!(c.bar.active(), first);
        assert!(c.live_region().contains("y    Yes, revert it"));
        c.on_event(key(KeyCode::Char('n')));
        assert!(!c.redraw(&mut 0));
        assert!(!c.bar.active());
        assert!(!c.app.landings.open());
    }
    c.app.on_landings(vec![]);
    c.quit().await;
}

#[tokio::test]
async fn neither_folder_question_lets_keys_or_paste_reach_the_hidden_draft() {
    for confirm in [false, true] {
        for busy in [false, true] {
            let e = env();
            let mut c = chat_with_held_row(&e);
            c.app.busy = busy;
            c.type_str("draft");
            c.on_event(key(KeyCode::Left));
            let draft = c.app.editor.clone();
            open_card(&mut c);
            if confirm {
                c.on_event(key(KeyCode::Char('r')));
                c.draw().unwrap();
            }
            for event in [
                key(KeyCode::Enter),
                key(KeyCode::Char('z')),
                key(KeyCode::Backspace),
                key(KeyCode::Left),
                Event::Paste("another\nline".into()),
                crate::tests::ctrl('u'),
                crate::tests::ctrl('c'),
            ] {
                c.on_event(event.clone());
                assert_eq!(c.app.editor, draft, "{event:?}, confirm={confirm}");
                assert_eq!(c.app.busy, busy);
                assert!(c.app.queued().is_empty());
                assert!(c.app.landings.open(), "{event:?}");
            }
            assert_eq!(c.app.interrupting, busy);
            c.on_event(key(KeyCode::Esc));
            c.draw().unwrap();
            assert!(c.live_region().contains("› draft"));
            c.type_str("!");
            assert_eq!(c.app.editor.take(), "draf!t");
            c.app.busy = false;
            c.quit().await;
        }
    }
}

#[tokio::test]
async fn ctrl_c_can_still_quit_from_a_folder_card_with_a_draft() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("draft");
    open_card(&mut c);
    c.on_event(crate::tests::ctrl('c'));
    c.draw().unwrap();
    assert!(c.live_region().contains("press Ctrl+C again to quit"));
    c.on_event(crate::tests::ctrl('c'));
    c.draw().unwrap();
    assert!(c.app.quit_dialog.is_some());
    assert_eq!(c.app.editor.text(), "draft");
    c.on_event(key(KeyCode::Enter));
    assert!(c.app.quitting);
    run_to_end(c).await;
}

#[tokio::test]
async fn delayed_input_for_a_folder_question_cannot_edit_or_send_the_draft() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("draft");
    open_card(&mut c);
    c.on_event(key(KeyCode::Esc));
    let read = std::time::Instant::now();
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "draft");
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('x')), read);
    c.on_event_at(Event::Paste("not mine".into()), read);
    c.on_event_at(key(KeyCode::Enter), read);
    assert!(!c.app.busy);
    assert_eq!(c.app.editor.take(), "draft");
    c.quit().await;
}

#[tokio::test]
async fn working_hints_follow_the_keys_taken_by_a_held_landing() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.app.busy = true;
    c.type_str("draft");
    open_card(&mut c);
    assert!(c.app.status_rows(100)[0].starts_with("Waiting for your answer  "));
    assert!(c.live_region().contains("Esc  Back to typing"));
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    assert!(c.app.landings.confirming_revert());
    let line = &c.app.status_rows(100)[0];
    assert!(line.starts_with("Waiting for your answer  "), "{line}");
    assert!(!line.contains("Enter"), "{line}");
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "draft");
    assert!(c.app.queued().is_empty());
    c.on_event(key(KeyCode::Esc));
    assert!(!c.app.landings.confirming_revert());
    assert!(c.app.busy && !c.app.interrupting);
    assert!(c.app.status_rows(100)[0].starts_with("1 change waits for you  "));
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
        assert!(reminder(&c).contains("Held as L1"));
        c.app.editor.take();
    }
    c.draw().unwrap();
    // Tab puts the row in front; then its letters act.
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('a')));
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), fusor_supervisor::landing::Resolution::Apply))
    );
    assert!(c.app.editor.is_empty());
    // While the apply runs, /land only lists results. There is no question.
    c.draw().unwrap();
    c.send("/land");
    assert!(has(&c.committed(), "› /land"));
    c.quit().await;
}

#[tokio::test]
async fn a_drawn_reminder_does_not_arm_the_folder_card() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("draft");
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    let history = c.committed();
    for answer in ['v', 'a', 'r', 'l'] {
        c.on_event(key(KeyCode::Char(answer)));
        assert_eq!(c.app.landings.take_request(), None, "{answer}");
        assert!(c.app.landings.open(), "{answer}");
        assert!(!c.app.landings.confirming_revert(), "{answer}");
        assert_eq!(c.app.editor.text(), "draft");
    }
    c.draw().unwrap();
    assert_eq!(c.committed(), history, "view must wait for a draw too");
    c.on_event(key(KeyCode::Char('r')));
    assert!(c.app.landings.confirming_revert());
    c.on_event(key(KeyCode::Char('n')));
    assert!(c.app.landings.confirming_revert());
    c.draw().unwrap();
    c.on_event(key(KeyCode::Char('n')));
    assert!(!c.app.landings.open());
    assert_eq!(c.app.editor.take(), "draft");
    c.quit().await;
}

#[tokio::test]
async fn folder_answers_read_before_their_card_was_drawn_are_discarded() {
    use fusor_supervisor::landing::Resolution;
    use std::time::Instant;

    let e = env();
    let mut c = chat_with_held_row(&e);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    let queued = Instant::now();
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('a')), queued);
    assert_eq!(c.app.landings.take_request(), None);
    c.on_event(key(KeyCode::Char('r')));
    assert!(c.app.landings.confirming_revert());
    let queued = Instant::now();
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('y')), queued);
    assert_eq!(c.app.landings.take_request(), None);
    assert!(c.app.landings.confirming_revert());
    // A redraw of the same question must still accept a key read after its first draw.
    let seen = Instant::now();
    c.draw().unwrap();
    c.on_event_at(key(KeyCode::Char('y')), seen);
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), Resolution::Revert))
    );
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn a_changed_hold_needs_a_fresh_draw_even_with_the_same_id() {
    use fusor_supervisor::landing::Resolution;

    let e = env();
    let mut c = chat_with_held_row(&e);
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    assert!(c.app.landings.confirming_revert());

    let mut updated = info(
        1,
        1,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec!["later.rs".into()],
            landed_paths: vec!["first.rs".into()],
        }),
    );
    updated.landed.push("first.rs".into());
    c.app.on_landings(vec![updated.clone()]);
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(c.app.landings.take_request(), None);
    assert!(c.app.landings.confirming_revert());
    c.draw().unwrap();
    let screen = c.live_region().replace('▌', "");
    let screen = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(screen.contains("try to restore first.rs"), "{screen}");
    assert!(!screen.contains("Nothing was written"), "{screen}");
    assert!(!screen.contains("Nothing from this change"), "{screen}");

    // An ordinary poll of the same facts must not consume a real answer.
    c.app.on_landings(vec![updated]);
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), Resolution::Revert))
    );
    c.quit().await;
}

#[tokio::test]
async fn later_does_not_arm_the_next_change_or_count_an_apply_in_flight() {
    use fusor_supervisor::landing::Resolution;

    let e = env();
    let mut c = chat_with_held_row(&e);
    c.app.on_landings(vec![
        info(1, 1, LandingState::Held(HoldReason::Requested)),
        info(2, 2, LandingState::Held(HoldReason::Requested)),
    ]);
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('l')));
    assert!(c.app.status_rows(100)[0].starts_with("2 changes wait for you"));
    assert!(reminder(&c).contains("Held as L2"));
    c.on_event(key(KeyCode::Tab));
    c.on_event(key(KeyCode::Char('a')));
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    assert!(c.live_region().contains("held as L2"));
    c.on_event(key(KeyCode::Char('a')));
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(2), Resolution::Apply))
    );
    assert!(c.app.status_rows(100)[0].starts_with("1 change waits for you"));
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
    assert!(c.live_region().contains("Revert this change?"));
    c.on_event(key(KeyCode::Char('y')));
    let revert = Some((LandingId(1), Resolution::Revert));
    assert_eq!(c.app.landings.take_request(), revert);
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn a_blank_frame_disarms_a_drawn_landing_and_its_revert_question() {
    for (answer, prompt) in [
        ('y', "Revert this change?"),
        ('a', "Apply it to your folder"),
    ] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        c.draw().unwrap();
        open_card(&mut c);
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
        open_card(&mut c);
        c.on_event(key(KeyCode::Char('r')));
        c.draw().unwrap();
        assert!(c.live_region().contains("Revert this change?"));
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
        assert!(c.live_region().contains("Held as L1"), "{}", c.screen());
        assert_eq!(c.app.editor.take(), "y");
        c.quit().await;
    }
}

#[tokio::test]
async fn a_new_plan_for_the_same_hold_needs_a_fresh_draw() {
    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (launch, _) = delegating(&fx, fake.clone(), fake, None).await;
    let mut c = chat(launch);
    let poll = |c: &mut Chat<TestBackend>, path| {
        let mut files = super::ChatChange::from(vec![chat_file("original")]);
        files.plan = Some(vec![chat_file(path)].into());
        c.poll_tasks_with(|_| {
            (
                vec![info(1, 1, LandingState::Held(HoldReason::Requested))],
                [(LandingId(1), files)].into(),
            )
        });
    };
    poll(&mut c, "first");
    c.app.pause();
    open_card(&mut c);
    poll(&mut c, "next");
    let apply = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    c.app.on_key(apply);
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    assert!(c.live_region().contains("next"), "{}", c.screen());
    poll(&mut c, "next");
    c.app.on_key(apply);
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), super::Resolution::Apply))
    );
    c.quit().await;
}

#[tokio::test]
async fn both_folder_answers_wait_for_each_new_queued_change_and_view_lists_its_files() {
    let e = env();
    for (answer, action) in [
        ('a', super::Resolution::Apply),
        ('y', super::Resolution::Revert),
    ] {
        let mut c = chat_with_held_row(&e);
        let mut list = vec![info(1, 1, LandingState::Held(HoldReason::Requested))];
        c.app.on_landings(list.clone());
        open_card(&mut c);
        let warning = "Other queued changes may now be written.";
        assert!(!c.live_region().contains(warning));
        if answer == 'y' {
            c.on_event(key(KeyCode::Char('r')));
            c.draw().unwrap();
        }
        for n in [2, 3] {
            list.push(info(n, n, LandingState::Queued));
            c.app.on_landings(list.clone());
            c.on_event(key(KeyCode::Char(answer)));
            assert_eq!(c.app.landings.take_request(), None, "L{n}, {answer}");
            c.draw().unwrap();
            assert!(c.live_region().contains(warning), "{}", c.screen());
        }
        if answer == 'a' {
            c.app
                .landings
                .files
                .insert(LandingId(2), vec![chat_file("b.txt")].into());
            list.push(info(4, 4, LandingState::Held(HoldReason::Requested)));
            list.push(info(5, 5, LandingState::Queued));
            c.app.on_landings(list);
            c.draw().unwrap();
            c.on_event(key(KeyCode::Char('v')));
            c.draw().unwrap();
            let view = c.committed().join("\n");
            for term in [
                "L2 (t2) queued",
                "b.txt",
                "L3 (t3) queued",
                "file list is unavailable",
            ] {
                assert!(view.contains(term), "{view}");
            }
            assert!(!view.contains("L5"), "{view}");
        }
        c.on_event(key(KeyCode::Char(answer)));
        assert_eq!(c.app.landings.take_request(), Some((LandingId(1), action)));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_revert_warns_only_about_queued_changes_it_can_release() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    let held = info(1, 1, LandingState::Held(HoldReason::Requested));
    let queued = info(2, 2, LandingState::Queued);
    let warning = "Other queued changes may now be written.";
    for other in [
        vec![],
        vec![info(2, 2, LandingState::Held(HoldReason::Requested))],
        vec![
            info(2, 2, LandingState::Held(HoldReason::Requested)),
            info(3, 3, LandingState::Queued),
        ],
        vec![info(2, 2, LandingState::Landed)],
    ] {
        let mut list = vec![held.clone()];
        list.extend(other);
        c.app.on_landings(list);
        c.app.landings.ask_revert();
        c.draw().unwrap();
        let screen = c.live_region();
        assert!(!screen.contains("stays as it is"), "{screen}");
        assert!(!screen.contains(warning), "{screen}");
        assert!(screen.contains("Nothing from this change"), "{screen}");
    }
    // A change joins the queue while the question is visible. The old
    // question never mentioned the possible write, so wait for the redraw.
    c.app.on_landings(vec![held, queued]);
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    let screen = c.live_region();
    assert!(screen.contains(warning), "{screen}");
    assert!(screen.contains("Nothing from this change"), "{screen}");
    c.on_event(key(KeyCode::Char('y')));
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), super::Resolution::Revert))
    );
    c.quit().await;
}

#[tokio::test]
async fn a_combined_revert_keeps_the_facts_and_both_answers_at_60_by_14() {
    for (count, written, visible) in [(9, false, 1), (1_000, true, 1), (12, true, 12)] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        let mut held = info(
            42,
            1,
            LandingState::Held(HoldReason::SnapshotFailed {
                reason: "disk full".into(),
            }),
        );
        held.kind = LandingKind::Final {
            tip: GitSha::try_from("ab".repeat(20)).unwrap(),
            tasks: (1..=count).map(TaskId).collect(),
        };
        if written {
            held.landed = vec!["界".repeat(200).into(), "other.rs".into()];
        }
        let mut tasks = (1..=visible)
            .map(|i| crate::panel::tests::row(i, fusor_protocol::task::TaskState::Merged))
            .collect::<Vec<_>>();
        tasks[0].title = "界".repeat(200);
        c.app.on_tasks(tasks, vec![]);
        c.app
            .on_landings(vec![held, info(43, 2, LandingState::Queued)]);
        c.term.backend_mut().resize(60, 14);
        open_card(&mut c);
        c.on_event(key(KeyCode::Char('r')));
        c.draw().unwrap();
        let shown = c.live_region();
        let text = shown
            .replace('▌', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for fact in [
            format!("L42 · {count} tasks").as_str(),
            "Undoes the change in Fusor's private copy",
            if written {
                "try to restore the 2 files it wrote"
            } else {
                "No files to restore"
            },
            "Other queued changes may now be written.",
            if visible == 1 {
                "y Yes, revert it"
            } else {
                "y yes, revert"
            },
            if visible == 1 {
                "n No. Esc does the same."
            } else {
                "n no"
            },
        ] {
            assert!(text.contains(fact), "{fact} in {shown}");
        }
        c.on_event(key(KeyCode::Char('y')));
        assert_eq!(
            c.app.landings.take_request(),
            Some((LandingId(42), super::Resolution::Revert))
        );
        c.quit().await;
    }
}

#[tokio::test]
async fn long_paths_leave_room_for_restore_and_queue_facts_at_60_by_14() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.app.ctl.as_mut().unwrap().policy.project_root = format!("/{}", "界".repeat(200)).into();
    let mut held = info(
        42,
        1,
        LandingState::Held(HoldReason::SnapshotFailed {
            reason: "disk full".into(),
        }),
    );
    held.kind = LandingKind::Final {
        tip: GitSha::try_from("ab".repeat(20)).unwrap(),
        tasks: (1..=9).map(TaskId).collect(),
    };
    held.landed = vec![
        "alpha-file.txt".into(),
        "large-tree.txt".into(),
        "gamma-file.txt".into(),
    ];
    c.app
        .on_landings(vec![held, info(43, 2, LandingState::Queued)]);
    c.term.backend_mut().resize(60, 14);
    c.app.landings.ask_revert();
    c.draw().unwrap();
    let screen = c.live_region().replace('▌', "");
    let text = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    for fact in [
        "L42 · 9 tasks",
        "Undoes the change in Fusor's private copy",
        "Fusor will try to restore alpha-file.txt, large-tree.txt, gamma-file.txt.",
        "Other queued changes may now be written.",
        "y Yes, revert it",
        "n No. Esc does the same.",
    ] {
        assert!(text.contains(fact), "{fact} in {screen}");
    }
    c.on_event(key(KeyCode::Char('n')));
    assert!(!c.app.landings.confirming_revert());
    assert_eq!(c.app.landings.take_request(), None);
    c.quit().await;
}

// Keep the original small-window boundaries. A short question must
// still show the person's whole decision, including the folder fact.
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
        let text = shown
            .replace('▌', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(shown.contains("Revert L1?"), whole, "{case}");
        for fact in [
            "1 task in Fusor's private copy.",
            "Not in your folder.",
            "[y]es",
            "[n]o",
        ] {
            assert_eq!(text.contains(fact), whole, "{case}");
        }
        assert_eq!(shown.contains("too small"), !whole, "{case}");
        if cols >= 24 {
            assert!(shown.contains("Waiting for your answer"), "{case}");
            if rows >= 5 {
                assert!(shown.contains("Default mode"), "{case}");
            }
        }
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

#[tokio::test]
async fn a_short_revert_must_never_omit_a_notice_or_a_queued_write() {
    for queued in [false, true] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        if queued {
            c.app.on_landings(vec![
                info(1, 1, LandingState::Held(HoldReason::Requested)),
                info(2, 2, LandingState::Queued),
            ]);
        } else {
            c.app.notice = Some("Check the branch.".into());
        }
        c.term.backend_mut().resize(80, 2);
        c.app.landings.ask_revert();
        c.draw().unwrap();
        assert!(c.live_region().contains("too small"));
        c.on_event(key(KeyCode::Char('y')));
        assert_eq!(c.app.landings.take_request(), None);
        c.on_event(key(KeyCode::Esc));
        c.quit().await;
    }
}

// In a window that cuts the question, never show yes without what it would undo.
#[tokio::test]
async fn a_revert_with_a_prior_write_needs_the_full_question() {
    for (cols, fit, short) in [
        (24, 15, &[6, 5, 3][..]),
        (30, 10, &[5, 3]),
        (60, 8, &[4]),
        (80, 7, &[2]),
        (12, 65, &[11, 6]),
    ] {
        let e = env();
        let mut c = chat_with_held_row(&e);
        // Use the same folder label on every platform.
        c.app.ctl.as_mut().unwrap().policy.project_root = "/src/client".into();
        let mut held = info(
            1,
            1,
            LandingState::Held(HoldReason::SnapshotFailed {
                reason: "disk full".into(),
            }),
        );
        held.landed.push("readme-file.rs".into());
        c.app.on_landings(vec![held]);
        for rows in short.iter().copied().chain([fit - 1, fit]) {
            let whole = rows == fit;
            c.term.backend_mut().resize(cols, rows);
            c.app.landings.ask_revert();
            c.draw().unwrap();
            let shown = c.live_region();
            let case = format!("{cols}x{rows}:\n{shown}");
            let words = shown
                .replace('▌', "")
                .split_whitespace()
                .collect::<String>()
                .to_lowercase();
            assert_eq!(words.contains("revertthischange?"), whole, "{case}");
            assert_eq!(words.contains("folder"), whole, "{case}");
            assert_eq!(words.contains("/src/client"), whole, "{case}");
            assert_eq!(
                words.contains("trytorestorereadme-file.rs"),
                whole,
                "{case}"
            );
            assert_eq!(words.contains("yyes,revert"), whole, "{case}");
            assert_eq!(words.contains("nno"), whole, "{case}");
            assert_eq!(shown.contains("too small"), !whole, "{case}");
            c.on_event(key(KeyCode::Char('y')));
            assert_eq!(c.app.landings.take_request().is_some(), whole, "{case}");
            if !whole {
                assert!(c.app.landings.confirming_revert(), "{case}");
                c.on_event(key(KeyCode::Esc));
                assert!(!c.app.landings.confirming_revert(), "{case}");
            }
        }
        c.quit().await;
    }
}

// Keep every file in the full question and the view. The shorter card still takes apply.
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
    let closed = c.live_region();
    assert!(
        closed.contains("module/file_00") && closed.contains("… and 19 more"),
        "{closed}"
    );
    open_card(&mut c);
    let shown = c.live_region();
    for part in ["(shown in full above)", "v view", "a apply"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    let above = c.committed().join("\n");
    assert!(above.contains("changed in your folder"), "{above}");
    assert!(paths.iter().all(|p| above.contains(p)), "{above}");
    // `v` has them all.
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    let history = c.committed().join("\n");
    let view = history.strip_prefix(&above).unwrap();
    let all: String = view.split_whitespace().collect();
    assert!(paths.iter().all(|p| all.contains(p.as_str())), "{all}");
    c.on_event(key(KeyCode::Char('a')));
    assert!(c.app.landings.take_request().is_some());
    c.quit().await;
}

#[tokio::test]
async fn a_paste_only_reaches_the_draft_after_the_card_closes() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.on_event(key(KeyCode::Tab));
    c.on_event(Event::Paste("draft ".into()));
    c.type_str("avrl");
    assert!(c.app.editor.is_empty());
    assert!(c.app.landings.open());
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    c.on_event(Event::Paste("draft ".into()));
    c.type_str("avrl");
    assert_eq!(c.app.editor.take(), "draft avrl");
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    open_card(&mut c);
    c.type_str("a");
    assert_eq!(
        c.app.landings.take_request(),
        Some((LandingId(1), fusor_supervisor::landing::Resolution::Apply))
    );
    c.quit().await;
}

#[tokio::test]
async fn an_editor_shortcut_only_reaches_the_visible_draft() {
    let e = env();
    let mut c = chat_with_held_row(&e);
    c.type_str("draft");
    c.on_event(key(KeyCode::Tab));
    c.on_event(crate::tests::ctrl('a'));
    c.type_str("a");
    assert_eq!(c.app.editor.text(), "draft");
    assert!(c.app.landings.open());
    assert_eq!(c.app.landings.take_request(), None);
    c.draw().unwrap();
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    c.on_event(crate::tests::ctrl('a'));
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
    let in_front = |c: &Chat<TestBackend>| {
        c.app
            .folder_card()
            .is_some_and(|card| card.answers.iter().any(|choice| choice.key == "Esc"))
    };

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

fn check_held_history(lines: &[String], replay: bool) {
    let history = lines.join("\n");
    for line in [
        "  Planned 1 step",
        "→ t1  write the files",
        "✓ t1  Done, checked and accepted by the lead",
        "✓ t1  You said yes: merged in Fusor's private copy",
    ] {
        assert_eq!(history.matches(line).count(), 1, "{line} in {history}");
    }
    assert_eq!(
        history.matches("? t1  L1 held:").count(),
        usize::from(replay),
        "{history}"
    );
    assert_eq!(
        history
            .matches("? t1  L1 held: build.rs is a protected file.")
            .count(),
        usize::from(replay),
        "{history}"
    );
    for missing in [
        "Queued L1 for your folder",
        "flag to review",
        "flags to review",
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
    check_held_history(&c.committed(), false);
    let id = c.quit().await.id;
    // The run is over: its supervisor lets go of the session.
    drop(first);
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queue_arrival_after_the_last_poll_disarms_both_folder_answers() {
    let fx = fixture();
    let id = quit_with_held_landing(&fx).await;
    let journal = fx.store.read_journal(&id).unwrap();
    let tip = journal
        .iter()
        .find_map(|record| match &record.entry {
            JournalEntry::Merged { commit, .. } => Some(commit.clone()),
            _ => None,
        })
        .unwrap();
    fx.store
        .journal_append(
            &fx.store.lock_session(&id).unwrap().unwrap(),
            &JournalEntry::LandingQueued {
                landing: LandingId(2),
                kind: LandingKind::Final {
                    tip,
                    tasks: vec![TaskId(1)],
                },
            },
        )
        .unwrap();
    let fake = Arc::new(FakeProvider::default());
    let (launch, sup) =
        crate::panel::tests::delegating_at(&fx, fake.clone(), fake, None, Some(id)).await;
    let mut c = chat(launch);
    let list = sup.landings().list();
    assert_eq!(list[1].state, LandingState::Queued);
    c.app.pause();
    open_card(&mut c);
    for answer in ['a', 'y'] {
        if answer == 'y' {
            c.on_event(key(KeyCode::Char('r')));
        }
        // Show exactly the snapshot the poll would have got before L2 joined.
        c.app.on_landings(list[..1].to_vec());
        c.draw().unwrap();
        c.on_event(key(KeyCode::Char(answer)));
        assert!(c.app.landings.open(), "{answer} used the old card");
        assert!(c.app.landings.running.is_none());
        c.draw().unwrap();
        assert!(
            c.live_region().contains("Other queued changes"),
            "{}",
            c.screen()
        );
    }
    assert_eq!(sup.landings().list(), list);
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    c.quit().await;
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
    assert!(c.live_region().contains("Held as L1"), "{}", c.screen());
    c.poll_tasks();
    c.send("/land");
    let lines = c.committed();
    assert!(has(&lines, "L1 is still held. Press Tab"), "{}", c.screen());
    assert!(
        has(&lines, "L1 (t1) held: build.rs is a protected file."),
        "{}",
        c.screen()
    );
    assert!(has(&lines, TAB_HINT), "{}", c.screen());
    assert!(!has(&lines, "/quit"), "{}", c.screen());
    check_held_history(&lines, true);

    c.app.pause();
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    for path in ["build.rs", "done.txt"] {
        assert!(
            has(&c.committed(), &format!("To apply: {path}")),
            "{}",
            c.screen()
        );
    }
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
    check_held_history(&c.committed(), true);
    let before = c.committed().len();
    c.send("/land");
    let lines = c.committed()[before..].join(" ");
    assert!(lines.contains("landings (1)"), "{lines}");
    assert!(
        lines.contains("L1 (t1) held: build.rs is a protected file."),
        "{lines}"
    );
    assert!(lines.contains("private copy"), "{lines}");
    assert!(
        lines.contains(&format!("fusor land diff {}/L1", id.tag())),
        "{lines}"
    );
    assert!(
        !lines.contains("Tab")
            && !lines.contains("[a]pply")
            && !lines.contains("Apply it to your folder"),
        "{lines}"
    );
    assert!(c.app.folder_reminder(100).is_empty());
    assert!(c.app.folder_card().is_none());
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
    check_held_history(&c.committed(), true);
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
    assert!(
        has(&lines, "L1 (t1) held: build.rs is a protected file."),
        "{}",
        c.screen()
    );
    assert!(
        has(&lines, &format!("`fusor land apply {tag}/L1`")),
        "{}",
        c.screen()
    );
    // Listed, not offered: nothing here could resolve it.
    assert!(c.app.folder_reminder(100).is_empty());
    assert!(c.app.folder_card().is_none());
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
        open_card(&mut c);
        c.type_str("a");
        assert_eq!(reminder(&c), "L1: applying…");
        // A second landing still held, so the quit asks first.
        let mut list = c.landings.as_ref().expect("delegating").list();
        list.push(info(2, 2, LandingState::Held(HoldReason::Requested)));
        c.app.on_landings(list);
        c.draw().unwrap();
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
    open_card(&mut c);
    c.type_str("a");
    c.draw().unwrap();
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
    open_card(&mut c);
    c.type_str("a");
    assert_eq!(reminder(&c), "L1: applying…");
    c.draw().unwrap();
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
    open_card(&mut c);
    c.type_str("a");
    assert_eq!(reminder(&c), "L1: applying…");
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

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_that_writes_files_invalidates_an_unpolled_revert_confirmation() {
    use fusor_supervisor::landing::{LandingOutcome, Resolution, Resolver};
    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    open_card(&mut c);
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    assert!(
        c.app.folder_card().unwrap().facts[2]
            .1
            .to_string()
            .contains("Nothing from this change was written here.")
    );
    // Another action completes without a UI poll. This yes must not
    // restore files that weren't written when the question was drawn.
    let id = LandingId(1);
    let out = sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(out, LandingOutcome::Landed { .. }));
    c.on_event(key(KeyCode::Char('y')));
    resolved(&mut c).await;
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert_eq!(sup.landings().list()[0].state, LandingState::Landed);
    assert!(!journal(&fx, &sup).iter().any(|e| matches!(
        e,
        JournalEntry::LandingIntent {
            kind: LandingKind::Revert { .. },
            ..
        }
    )));
    c.quit().await;
}

#[test]
fn full_details_name_the_kind_of_secret_without_raw_rule_ids() {
    let flag = Flag::SecretContent {
        path: "build.rs".into(),
        kind: "aws_access_key_id".into(),
    };
    let held = info(1, 1, LandingState::Held(HoldReason::Flagged(vec![flag])));
    let text = super::details(&held, true, None, None).join("\n");
    assert!(
        text.contains("AWS access key ID") && !text.contains("aws_access_key_id"),
        "{text}"
    );
}

#[test]
fn a_folder_conflict_names_the_files_and_only_known_prerequisites() {
    use fusor_supervisor::landing::{LandingOutcome, Resolution, RevertOutcome};
    let landing = LandingId(1);
    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("TEST", "orchard  moonlight");
    let mut view = super::LandingView::new(Some(&scanner));
    let resolve = |out| {
        (
            landing,
            Resolution::Revert,
            Ok(LandingOutcome::Reverted(out)),
        )
    };
    for later in [vec![], vec![LandingId(2), LandingId(3)]] {
        let text = view.resolved(&resolve(RevertOutcome::RevertFirst {
            landing,
            later: later.clone(),
            paths: vec!["a  b.rs".into(), "orchard  moonlight.rs".into()],
        }));
        assert!(
            text.contains("a  b.rs")
                && text.contains("[redacted: TEST].rs")
                && !text.contains("moonlight"),
            "{text}"
        );
        assert!(
            text.contains("conflict") && !text.contains("revert  first"),
            "{text}"
        );
        assert_eq!(
            text.contains("revert L2, L3 first"),
            !later.is_empty(),
            "{text}"
        );
    }
    let text = view.resolved(&resolve(RevertOutcome::TreeMoved {
        landing,
        superseding: GitSha::parse(&"a".repeat(40)).unwrap(),
        paths: vec!["a.rs".into(), "b.rs".into()],
        stage_kept: None,
    }));
    assert!(
        text.contains("private copy")
            && text.contains("folder or branch")
            && text.contains("a.rs, b.rs"),
        "{text}"
    );
    let text = view.resolved(&resolve(RevertOutcome::RestoreFailed {
        landing,
        superseding: GitSha::parse(&"a".repeat(40)).unwrap(),
        restored: vec!["a.rs".into()],
        unrestored: vec!["b.rs".into()],
        error: "disk full".into(),
        stage_kept: None,
    }));
    assert!(
        text.contains("private copy")
            && text.contains("restored a.rs")
            && text.contains("could not restore b.rs")
            && text.contains("disk full"),
        "{text}"
    );
}

#[test]
fn a_change_held_before_planning_says_that_it_follows_a_rename() {
    let (mut a, _rx) = crate::tests::app(&env());
    let flag = Flag::ProtectedPath {
        path: "AGENTS.md".into(),
        class: ProtectedClass::Instructions,
    };
    let mut held = info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(vec![flag.clone()])),
    );
    held.flags.push(flag);
    a.on_landings(vec![held]);
    a.landings.files.insert(
        LandingId(1),
        vec![chat_file("AGENTS.md"), chat_file("src/old.rs")].into(),
    );
    a.landings.focused = true;
    let facts = a.folder_card().unwrap().facts;
    let at = facts
        .iter()
        .position(|(label, _)| *label == "Files")
        .unwrap();
    assert_eq!(facts[at].1.to_string(), "AGENTS.md, src/old.rs");
    assert_eq!(
        facts[at + 1].1.to_string(),
        "The change follows a file that you renamed."
    );
}

#[test]
fn a_retry_keeps_the_comparison_plan_and_unconfirmed_folder_name_visible() {
    let (mut a, _rx) = crate::tests::app(&env());
    let mut held = info(
        1,
        1,
        LandingState::Held(HoldReason::SnapshotFailed {
            reason: "cannot read folder".into(),
        }),
    );
    held.flags.push(Flag::ProtectedPath {
        path: "AGENTS.md".into(),
        class: ProtectedClass::Instructions,
    });
    // The original flag is absent from the comparison but present in the plan.
    held.flags.push(Flag::ProtectedPath {
        path: "build.rs".into(),
        class: ProtectedClass::BuildScripts,
    });
    a.on_landings(vec![held]);
    a.landings.files.insert(
        LandingId(1),
        super::ChatChange {
            comparison: Some(vec![chat_file("guide.md"), chat_file("matched.txt")].into()),
            plan: Some(vec![chat_file("build.rs")].into()),
        },
    );
    a.landings.focused = true;
    let facts = a
        .folder_card()
        .unwrap()
        .facts
        .into_iter()
        .map(|(_, line)| line.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    a.landings.rendered(true);
    a.landings.drawn();
    let (_, view) = a
        .landings
        .on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    for text in [facts, view.join(" ")] {
        for term in [
            "guide.md",
            "matched.txt",
            "build.rs",
            "AGENTS.md",
            "may have changed",
            "checks again",
        ] {
            assert!(text.contains(term), "{term} absent from {text}");
        }
        assert!(!text.contains("earlier version"), "{text}");
    }
}

#[test]
fn the_resumed_folder_question_keeps_both_possible_names_without_dating_the_flag() {
    let (mut a, _rx) = crate::tests::app(&env());
    let flag = Flag::ProtectedPath {
        path: "AGENTS.md".into(),
        class: ProtectedClass::Instructions,
    };
    let mut held = info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(vec![flag.clone()])),
    );
    held.flags.push(flag);
    a.on_landings(vec![held]);
    a.landings
        .files
        .insert(LandingId(1), vec![chat_file("notes/guide.md")].into());
    let reminder = a
        .folder_reminder(120)
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(
        !reminder.contains("earlier version") && !reminder.contains("The notes/guide.md change"),
        "{reminder}"
    );
    a.landings.focused = true;
    let card = a.folder_card().unwrap();
    let facts = card
        .facts
        .iter()
        .map(|(_, line)| line.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    a.landings.rendered(true);
    a.landings.drawn();
    let (_, view) = a
        .landings
        .on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    for text in [facts, view.join(" ")] {
        for term in [
            "notes/guide.md",
            "AGENTS.md",
            "may have changed",
            "checks again",
        ] {
            assert!(text.contains(term), "{text}");
        }
        assert!(
            !text.contains("earlier version") && !text.contains("To apply: notes/guide.md"),
            "{text}"
        );
    }
}

fn chat_file(path: &str) -> fusor_protocol::journal::FileChange {
    fusor_protocol::journal::FileChange {
        path: path.into(),
        before: None,
        after: Some((0o100644, "a".repeat(40))),
    }
}

#[test]
fn retained_reasons_describe_an_earlier_version_only() {
    use fusor_protocol::journal::FileChange;
    let (mut a, _rx) = crate::tests::app(&env());
    let flags = vec![
        Flag::ModeChange { path: "a".into() },
        Flag::Symlink { path: "b".into() },
        Flag::ProtectedPath {
            path: "Makefile".into(),
            class: ProtectedClass::BuildScripts,
        },
        Flag::Symlink {
            path: "link".into(),
        },
    ];
    a.on_landings(vec![info(
        1,
        1,
        LandingState::Held(HoldReason::Flagged(flags)),
    )]);
    a.landings.files.insert(
        LandingId(1),
        vec![
            FileChange {
                path: "a".into(),
                before: Some((0o100644, "a".repeat(40))),
                after: Some((0o100644, "b".repeat(40))),
            },
            FileChange {
                path: "link".into(),
                before: None,
                after: Some((0o120000, "a".repeat(40))),
            },
        ]
        .into(),
    );
    let why = a
        .folder_reminder(100)
        .into_iter()
        .map(|l| l.to_string())
        .collect::<String>();
    assert!(why.contains("earlier version"), "{why}");
    a.landings.focused = true;
    let card = a.folder_card().unwrap();
    let facts = card
        .facts
        .iter()
        .map(|(_, l)| l.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    for text in [facts, a.landings.list_lines().join(" ")] {
        assert_eq!(text.matches("earlier version").count(), 3, "{text}");
        assert!(
            text.contains("creates or updates a symbolic link at link"),
            "{text}"
        );
        assert!(
            !text.contains("creates or updates a symbolic link at b"),
            "{text}"
        );
    }
}
