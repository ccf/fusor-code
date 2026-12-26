//! The task panel, the journal's labelled rows and attended delegation, driven by keys on a
//! test terminal: a real supervisor over a fixture repo, with the lead and the sidekick each
//! answered by its own scripted provider.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{
    ChannelApprover, CreatedSession, FakeProvider, HeldProvider, LeadConfig, SIDEKICK_PROMPT,
    ScriptedTurn, SessionDeps, SpendMeter, TurnOutcome,
};
use fusor_config::{ConfigPaths, RuleOrigin, Scope};
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::{HarnessRepo, UserEnv, UserRepo};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay, parse_rule};
use fusor_protocol::CacheTier::{H1, M5};
use fusor_protocol::journal::{JournalEntry, LandMode};
use fusor_protocol::task::{
    AcceptanceCommand, Budget, Capabilities, CheckOutcome, TaskBrief, TaskKind,
};
use fusor_protocol::{
    AgentRole, CacheIntent, ContentBlock, Effort, ModelRef, ProviderId, StopReason, Timestamp,
};
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates};
use fusor_provider::retry::{Clock, FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, Provider, ProviderError, Providers, StreamEvent};
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_supervisor::{Limits, ReloadPolicy, SidekickConfig, Supervisor, SupervisorDeps};
use fusor_tools::envelope::Nonces;
use fusor_tools::{LocalExec, ProcessGroups, StoredBlobs, ToolRegistry};
use futures::stream::BoxStream;
use ratatui::style::{Color, Modifier, Style};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::TuiLaunch;
use crate::tests::{chat, end, env, has, launch, run_to_end, turn, wait_until};

const LEAD: &str = "claude-opus-5-5";
const SIDEKICK: &str = "claude-haiku-5-5";

// ---- the panel on its own ----

fn query_record(seq: u64, entry: JournalEntry) -> JournalRecord {
    JournalRecord {
        seq,
        ts: Timestamp::now(),
        schema: fusor_store::SCHEMA_VERSION,
        entry,
    }
}

fn query_claim(
    seq: u64,
    task: TaskId,
    base_sha: Option<fusor_protocol::task::GitSha>,
) -> JournalRecord {
    use fusor_protocol::task::{PlanRef, StepId, TaskEnvelope};
    query_record(
        seq,
        JournalEntry::TaskClaimed {
            role: None,
            task,
            brief: brief(TaskKind::Query, "When?\x1b[2J\nspoof", &[]),
            envelope: TaskEnvelope {
                task_id: task,
                base_sha,
                plan_ref: PlanRef {
                    step: StepId(1),
                    version: 1,
                },
            },
        },
    )
}

fn query_move(seq: u64, from: TaskState, to: TaskState, event: &str) -> JournalRecord {
    query_record(
        seq,
        JournalEntry::TaskMoved {
            task: TaskId(1),
            from,
            to,
            event: event.into(),
            attempt: 0,
            elapsed: None,
        },
    )
}

#[test]
fn private_parked_and_interrupted_queries_are_not_running_scouts() {
    use fusor_protocol::task::GitSha;
    let base = GitSha::parse(&"a".repeat(40)).unwrap();
    let first = [
        query_claim(1, TaskId(1), Some(base.clone())),
        query_claim(2, TaskId(2), None),
    ];
    let mut progress = crate::QueryProgress::default();
    let notes = progress.print_lines(&first);
    assert!(notes[0].contains("Private query") && notes[0].contains(base.as_str()));
    assert!(notes.iter().all(|line| !line.contains(char::is_control)));
    assert_eq!(progress.active(), 1);
    let parked = query_record(
        3,
        JournalEntry::TaskMoved {
            task: TaskId(2),
            from: TaskState::Running,
            to: TaskState::Parked,
            event: "Park".into(),
            attempt: 0,
            elapsed: None,
        },
    );
    assert_eq!(progress.print_lines(&[parked]), ["Scouts: 0"]);
    assert_eq!(progress.active(), 0);
    let unavailable = query_record(
        4,
        JournalEntry::CopyUnavailable {
            reason: "Insufficient space.\nThe sidekick can still scout.".into(),
        },
    );
    assert_eq!(
        progress.print_lines(&[unavailable]),
        ["Insufficient space.?The sidekick can still scout."]
    );
    // A resume of a journal truncated before the stop must not recreate a live scout.
    let mut replay = crate::QueryProgress::default();
    replay.visit(&first, false, true, |_, _| {});
    assert_eq!(replay.active(), 0);
}

#[test]
fn provider_paused_scout_is_inactive_until_it_runs_again() {
    use TaskState::{Parked, Queued, Running};
    let claim = query_claim(1, TaskId(1), None);
    let mut progress = crate::QueryProgress::default();
    progress.print_lines(&[claim, query_move(2, Queued, Running, "SlotFree")]);
    assert_eq!(progress.active(), 1);
    assert_eq!(
        progress.print_lines(&[query_move(3, Running, Running, "ProviderPause")]),
        ["Scouts: 0"]
    );
    assert_eq!(progress.active(), 0);
    assert!(
        progress
            .print_lines(&[query_move(4, Running, Parked, "RunLimit")])
            .is_empty()
    );
    assert_eq!(
        progress.print_lines(&[query_move(5, Parked, Running, "Restart")]),
        ["Scouts: 1"]
    );
    assert_eq!(progress.active(), 1);
}

#[test]
fn polling_a_scout_mid_delivery_waits_for_the_terminal_marker() {
    use TaskState::{Cancelled, CitationCheck, Delivered, Running};
    let task = TaskId(1);
    let start = [
        query_claim(1, task, None),
        query_move(2, Running, CitationCheck, "ReportDone"),
    ];
    let report = |status: &str| {
        let result = serde_json::from_value(json!({
            "task_id": task, "base_sha": null, "plan_ref": {"step":"s1","version":1},
            "status": status, "checks": {}, "flags": [],
            "review": {"diffstat":[],"hunks":[],"omitted":[],"full":true,"sampled":false,"logs":{}},
            "report": {"claimed_status":status,"open_questions":[],"notes":"","findings":[
                {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"verified quote"}
            ]}
        }))
        .unwrap();
        query_record(4, JournalEntry::TaskResult { task, result })
    };
    let checked = |withdrawn| {
        query_record(
            3,
            JournalEntry::ScoutChecked {
                task,
                sources: vec![],
                dropped: 1,
                withdrawn,
            },
        )
    };
    let delivered = query_move(5, CitationCheck, Delivered, "CitationsChecked");
    let mut progress = crate::QueryProgress::default();
    progress.print_lines(&start);
    let pending = [checked(false), report("done")];
    assert!(progress.print_lines(&pending).is_empty());
    let lines = progress
        .print_lines(std::slice::from_ref(&delivered))
        .join("\n");
    assert!(
        lines.contains("verified quote") && lines.contains("1 dropped"),
        "{lines}"
    );
    for end in [
        checked(true),
        query_move(5, CitationCheck, Cancelled, "Cancel"),
    ] {
        let mut progress = crate::QueryProgress::default();
        progress.print_lines(&start);
        progress.print_lines(&pending);
        let mut lines = progress.print_lines(&[end]);
        lines.extend(progress.print_lines(std::slice::from_ref(&delivered)));
        assert!(!lines.join("\n").contains("verified quote"), "{lines:?}");
    }

    // Older journals entered Delivered first. A blocked report can arrive at any time.
    let mut old = crate::QueryProgress::default();
    old.print_lines(&start);
    old.print_lines(&[delivered]);
    assert!(
        old.print_lines(&pending)
            .join("\n")
            .contains("verified quote")
    );
    let mut blocked = crate::QueryProgress::default();
    blocked.print_lines(&start[..1]);
    assert!(
        blocked
            .print_lines(&[report("blocked")])
            .join("\n")
            .contains("verified quote")
    );
}

pub(crate) fn row(id: u32, state: TaskState) -> TaskRow {
    TaskRow {
        id: TaskId(id),
        title: format!("task number {id}"),
        state,
        model: model(SIDEKICK),
        usage: None,
        spent: Decimal::new(123, 4),
        since: SystemTime::now() - Duration::from_secs(65),
        on_plan: false,
        paused: None,
    }
}

pub(crate) fn full_panel() -> Vec<TaskRow> {
    (1..=6).map(|i| row(i, TaskState::Running)).collect()
}

#[tokio::test]
async fn task_rows_match_the_question_and_following_hold_at_both_widths() {
    use fusor_agent::Asker;
    use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
    use fusor_protocol::task::GitSha;
    use fusor_supervisor::landing::{LandingInfo, LandingState};
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.app.ctl.as_mut().unwrap().stand_in = Some(model(SIDEKICK));
    c.app.status.delegating = true;
    c.app.spark = crate::banner::spark(crate::banner::SPARK_STEP);
    let mut first = row(1, TaskState::MergeQueue);
    let mut second = row(2, TaskState::Running);
    first.title = "Add a Makefile with check and lint targets".into();
    second.title = "Find every caller that sets its own retry policy".into();
    first.spent = Decimal::ZERO;
    second.spent = Decimal::ZERO;
    let mut req = sidekick_req(Path::new("/repo"), "Bash", json!({"command": "make lint"}));
    req.asker = Asker::Runtime { task: TaskId(1) };
    let (tx, rx) = tokio::sync::oneshot::channel();
    c.app.on_request(req, tx);
    for held in [false, true] {
        if held {
            c.app.approvals.clear();
            first.state = TaskState::Merged;
            c.app.on_landings(vec![LandingInfo {
                id: LandingId(1),
                kind: LandingKind::Merge {
                    task: TaskId(1),
                    commit: GitSha::parse(&"a".repeat(40)).unwrap(),
                },
                state: LandingState::Held(HoldReason::Requested),
                flags: vec![],
                landed: vec![],
            }]);
        }
        for width in [100, 60] {
            for height in [14, 30] {
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                let now = SystemTime::now();
                first.since = now - Duration::from_secs(if held { 12 } else { 9 });
                second.since = now - Duration::from_secs(if held { 11 } else { 3 });
                c.app.panel.update(vec![first.clone(), second.clone()], now);
                term.draw(|f| crate::render(&c.app, f)).unwrap();
                let screen = crate::tests::rows(term.backend().buffer());
                let top = usize::from(height) - 5;
                assert_eq!(screen[top + 2], "", "{screen:?}");
                assert_eq!(screen[top + 3..], c.app.status_rows(width), "{screen:?}");
                assert!(!has(&screen, "Task approvals"));
                assert!(!has(&screen, "y allow · Esc deny"));
                if held {
                    assert!(screen[top - 1].starts_with('─'), "{screen:?}");
                    assert_eq!(screen[top - 2], "›", "{screen:?}");
                } else {
                    assert_eq!(screen[top - 1], "", "{screen:?}");
                    assert!(screen[top - 2].starts_with('▌'), "{screen:?}");
                    assert!(has(&screen, "▌   make lint"), "{screen:?}");
                    assert!(
                        has(&screen, "n no") || has(&screen, "▌ n    No"),
                        "{screen:?}"
                    );
                }
                for (i, (mark, task, short)) in [
                    ("?", &first, "Add a Makefile with check and…"),
                    ("✧", &second, "Find every caller that sets its…"),
                ]
                .into_iter()
                .enumerate()
                {
                    let state = match (i, held) {
                        (0, false) => "needs your yes",
                        (0, true) => "not in folder",
                        _ => "running",
                    };
                    let title = if width == 100 { &task.title } else { short };
                    let n = if width == 100 { 68 } else { 35 };
                    let cost = if width == 100 { "  $0.00" } else { "" };
                    let time = clock(elapsed(task, now));
                    assert_eq!(
                        screen[top + i],
                        format!("{mark} {}  {title:n$}{state:14}  {time:>3}{cost}", task.id),
                        "{screen:?}"
                    );
                }
            }
        }
    }
    drop(rx);
    c.app.on_landings(vec![]);
    c.quit().await;
}

#[tokio::test]
async fn running_tasks_advance_the_spark_with_or_without_the_lead() {
    let (mut a, _rx) = bare_app(&env(), true);
    let mut pulse = None;
    let now = tokio::time::Instant::now();
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    crate::sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_some());
    a.busy = true;
    for i in 0..4 {
        a.spark = crate::banner::spark(crate::banner::SPARK_STEP * i);
        let screen = layout(100, 14)(&a);
        assert!(has(&screen, &format!("{} t1  ", a.spark.0)), "{screen:?}");
        assert!(
            has(&screen, &format!("{} Working", a.spark.0)),
            "{screen:?}"
        );
    }
    a.busy = false;
    a.on_tasks(vec![row(1, TaskState::Delivered)], vec![]);
    crate::sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_none());
}

#[test]
fn folder_waits_belong_only_to_their_tasks_and_do_not_claim_a_partial_write_is_absent() {
    use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
    use fusor_protocol::task::GitSha;
    use fusor_supervisor::landing::{LandingInfo, LandingState};
    let (mut a, _rx) = bare_app(&env(), true);
    a.on_tasks((1..=3).map(|i| row(i, TaskState::Merged)).collect(), vec![]);
    let held = |n, written| LandingInfo {
        id: LandingId(n),
        kind: LandingKind::Merge {
            task: TaskId(n),
            commit: GitSha::parse(&"a".repeat(40)).unwrap(),
        },
        state: LandingState::Held(if written {
            HoldReason::WriteFailed {
                error: "full".into(),
                paths: vec!["b".into()],
                landed_paths: vec!["a".into()],
            }
        } else {
            HoldReason::Requested
        }),
        flags: vec![],
        landed: if written { vec!["a".into()] } else { vec![] },
    };
    a.on_landings(vec![held(1, true), held(3, false)]);
    let screen = layout(100, 14)(&a);
    for (mark, id, words) in [
        ("?", 1, "check folder"),
        ("✓", 2, "merged"),
        ("?", 3, "not in folder"),
    ] {
        assert!(
            screen
                .iter()
                .any(|s| s.starts_with(&format!("{mark} t{id}  ")) && s.contains(words)),
            "{screen:?}"
        );
    }
}

#[test]
fn task_list_follows_the_input_rule_and_leaves_a_blank_before_status() {
    let (mut app, _rx) = bare_app(&env(), true);
    let mut screen = layout(80, 24);
    for count in [0, 1, 3, MAX_ROWS + 2] {
        let tasks = (1..=count)
            .map(|i| row(i as u32, TaskState::Running))
            .collect();
        app.on_tasks(tasks, vec![]);
        let rows = screen(&app);
        let top = rows.iter().position(|r| r.starts_with("Ready")).unwrap();
        assert_eq!(rows[top..], app.status_rows(80));
        let bottom = rows.iter().rposition(|r| r.starts_with('─')).unwrap();
        let height = if count == 0 {
            0
        } else {
            1 + count.min(MAX_ROWS)
        };
        assert_eq!(top - bottom - 1, height, "{rows:?}");
        if count > 0 {
            assert_eq!(rows[top - 1], "");
            assert!(rows[bottom + 1].starts_with("⋅ t"));
            assert!(!has(&rows, "Task approvals"));
        }
        if count > MAX_ROWS {
            assert_eq!(rows[top - 2], "… 3 more");
        }
    }
}

#[test]
fn three_tasks_preserve_eight_streaming_rows_at_80_by_24() {
    let (mut app, _rx) = bare_app(&env(), true);
    app.on_tasks(
        (1..=3).map(|i| row(i, TaskState::Running)).collect(),
        vec![],
    );
    let lines: Vec<_> = (1..=9).map(|i| i.to_string().repeat(78)).collect();
    app.transcript.delta(&lines.concat());
    for (rows, n) in [(24, 8), (16, 7)] {
        let screen = layout(80, rows)(&app);
        for line in &lines[lines.len() - n..] {
            assert!(has(&screen, line), "{screen:?}");
        }
        assert_eq!(screen[n + 1], "›");
        assert!(screen[n + 7].starts_with("Ready"));
        assert!(screen[n + 8].starts_with("Default mode"));
        assert!(!has(&screen, "Task approvals"));
        assert!(screen[n + 5].starts_with("⋅ t3"));
    }
}

#[tokio::test]
async fn task_titles_are_literal_and_redacted_in_the_list_handoff_and_replay() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("KEY", "orchard  moonlight");
    let mut c = chat(launch(
        &e,
        Arc::new(FakeProvider::default()),
        Some(scanner.clone()),
    ));
    let mut task = row(1, TaskState::Running);
    task.title = "Re\u{202e}ad  [1]  24 bytes  orchard  moonlight".into();
    let mut claim = query_claim(1, task.id, None);
    let JournalEntry::TaskClaimed { brief, .. } = &mut claim.entry else {
        unreachable!()
    };
    brief.goal = format!("{}\nmore details", task.title);
    let records = [claim];
    let notes = Progress::default()
        .notes(&records, false)
        .into_iter()
        .map(|(_, note)| note)
        .collect();
    c.app.on_tasks(vec![task], notes);
    let expected = "t1  Read  [1]  24 bytes  [redacted: KEY]";
    let list = c.app.panel.lines(100, 1, SystemTime::now(), &c.app);
    assert!(list[0].to_string().starts_with(&format!("⋅ {expected}")));
    let replay = crate::resume::replay(
        &[],
        &e.root,
        &scanner,
        &c.app.palette(),
        Progress::default().notes(&records, true),
    );
    let live = c.app.transcript.take_pending();
    assert_eq!(live, replay);
    assert_eq!(live[0].text, format!("→ {expected}"));
    c.quit().await;
}

#[tokio::test]
async fn task_titles_drop_direction_marks_and_redact_before_shortening() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("KEY", "private-value-for-the-fixture");
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), Some(scanner)));
    let mut task = row(1, TaskState::Running);
    task.title = "private-value-\u{2066}for-the-fixture Re\u{202e}ad 👩‍💻".into();
    c.app.on_tasks(vec![task], vec![]);
    let line = |width| c.app.panel.lines(width, 1, SystemTime::now(), &c.app)[0].to_string();
    let wide = line(100);
    assert!(wide.starts_with("⋅ t1  [redacted: KEY] Read 👩‍💻"), "{wide}");
    let narrow = line(40);
    assert!(narrow.starts_with("⋅ t1  [redacted: KEY]…"), "{narrow}");
    c.quit().await;
}

#[test]
fn the_list_marks_all_live_askers_and_leaves_the_keys_on_the_card() {
    let (mut app, _rx) = bare_app(&env(), true);
    let mut screen = layout(80, 24);
    let mut waits = |a: &crate::app::App| {
        let rows = screen(a);
        assert!(
            !has(&rows, "Task approvals") && !has(&rows, "y allow · Esc deny"),
            "{rows:?}"
        );
        rows.iter()
            .any(|s| s.starts_with("? t1  ") && s.contains("needs your yes"))
    };
    let task = || sidekick_req(Path::new("/repo"), "Bash", json!({"command": "make"}));
    let ask = |a: &mut crate::app::App, req| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        a.on_request(req, tx);
        a.frame_drawn();
        rx
    };
    let key = |a: &mut crate::app::App, code| a.on_key(KeyEvent::new(code, KeyModifiers::NONE));

    let rx = ask(&mut app, task());
    assert!(!waits(&app), "no task on show");
    drop(rx);
    app.withdraw();
    app.on_tasks(
        vec![row(1, TaskState::Running), row(2, TaskState::Running)],
        vec![],
    );
    assert!(!waits(&app), "no approval");

    let mut lead = task();
    lead.asker = fusor_agent::Asker::Lead;
    let _lead = ask(&mut app, lead);
    assert!(!waits(&app), "only the lead is asking");
    let joined = ask(&mut app, task());
    assert!(waits(&app), "a task joined the same prompt");
    app.pause();
    assert!(waits(&app));
    drop(joined);
    app.withdraw();
    app.frame_drawn();
    app.pause();
    assert!(!waits(&app), "the task stopped waiting");
    key(&mut app, KeyCode::Esc);

    let _side = ask(&mut app, task());
    assert!(waits(&app), "still protected against accidental answers");
    app.pause();
    assert!(waits(&app));
    key(&mut app, KeyCode::Tab);
    assert!(waits(&app), "typing a comment");
    key(&mut app, KeyCode::Esc);
    assert!(waits(&app));
    key(&mut app, KeyCode::Char('a'));
    assert!(waits(&app), "choosing the grant scope");
    key(&mut app, KeyCode::Esc);
    let mut behind = task();
    behind.asker = fusor_agent::Asker::Runtime { task: TaskId(2) };
    behind.input = json!({"command":"make lint"});
    let _second = ask(&mut app, behind);
    let queued = layout(80, 24)(&app);
    assert!(
        queued
            .iter()
            .any(|s| s.starts_with("? t2  ") && s.contains("needs your yes")),
        "{queued:?}"
    );
    key(&mut app, KeyCode::Char('y'));
    assert!(!waits(&app), "already answered");
}

#[test]
fn a_small_viewport_sacrifices_tasks_before_status_or_input() {
    let (mut app, _rx) = bare_app(&env(), true);
    app.editor.set("draft");
    app.on_tasks(
        (1..=8).map(|i| row(i, TaskState::Running)).collect(),
        vec![],
    );
    for width in 1..=200 {
        for height in 1..=17 {
            let screen = layout(width, height)(&app);
            if width < 4 || height < 2 {
                continue;
            }
            let editor = screen.iter().position(|s| s.starts_with('›')).unwrap();
            let status = screen.len() - if height >= 3 { 2 } else { 1 };
            assert!(editor < status);
            assert!(screen[status].starts_with('R'), "{screen:?}");
            if height >= 3 {
                assert_eq!(screen[status + 1], app.status_rows(width)[1], "{screen:?}");
            }
            if width >= 8 && (4..=11).contains(&height) {
                let hidden = 8 - height.saturating_sub(5).min(5);
                assert_eq!(
                    screen[status - 1 - usize::from(height >= 5)],
                    format!("… {hidden} more"),
                    "{screen:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_next_task_poll_shows_a_stopped_supervisor_without_changing_routing() {
    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (launch, sup) = delegating(&fx, fake.clone(), fake, None).await;
    let mut c = chat(launch);
    assert!(c.app.status_line().ends_with("Sidekick Haiku 5.5"));
    assert!(c.report("/status").contains("Delegation On"));
    sup.stop_for_tests("journal failed");
    c.poll_tasks();
    assert!(c.app.delegating);
    assert!(c.app.status_line().ends_with("Sidekick Haiku 5.5 · off"));
    assert!(
        c.report("/status")
            .contains("Delegation Off the supervisor stopped")
    );
    c.quit().await;
}

#[test]
fn reported_usage_is_retained_but_not_a_column_in_the_list() {
    use fusor_protocol::Usage;
    let share = SpendMeter::new(None, None);
    let mut task = row(1, TaskState::Running);
    let mut panel = Panel::default();
    for (usage, expected) in [
        (None, None),
        (Some(Usage::default()), None),
        (
            Some(Usage {
                input: 10,
                ..Usage::default()
            }),
            Some(0),
        ),
        (
            Some(Usage {
                output: 12,
                ..Usage::default()
            }),
            Some(12),
        ),
        (Some(Usage::default()), Some(12)),
    ] {
        share.charge_with_usage(Decimal::ZERO, usage.as_ref());
        task.usage = share.totals().2;
        panel.update(vec![task.clone()], SystemTime::now());
        assert_eq!(panel.rows[0].task.usage.map(|u| u.output), expected);
        let line = &texts(&panel, 120)[0];
        assert!(!line.contains('↓') && !line.contains("tokens"), "{line}");
    }
}

#[test]
fn task_elapsed_time_and_cost_do_not_depend_on_the_token_count() {
    let mut panel = Panel::default();
    let (app, _rx) = bare_app(&env(), true);
    for output in [0, 999, 1000, 1234, 120_000, 1_200_000] {
        let mut t = row(1, TaskState::Running);
        t.usage = Some(fusor_protocol::Usage {
            input: 8123,
            output,
            ..Default::default()
        });
        let now = t.since + Duration::from_secs(372);
        panel.update(vec![t], now);
        let s = panel.lines(120, 1, now, &app)[0].to_string();
        assert!(
            s.ends_with("Haiku 5.5  running         6m 12s  $0.01"),
            "{s}"
        );
        assert_eq!(panel.rows[0].task.usage.unwrap().output, output);
    }
    assert_eq!(clock(Duration::from_secs(42)), "42s");
    assert_eq!(clock(Duration::from_secs(3880)), "1h 04m");
}

#[test]
fn a_short_task_prefix_and_title_never_double_the_mark() {
    let mut panel = Panel::default();
    let (app, _rx) = bare_app(&env(), true);
    let mut task = row(123, TaskState::Running);
    task.title = "補助 ｶﾞ text 👩‍💻".repeat(5);
    let now = task.since + Duration::from_secs(42);
    panel.update(vec![task], now);
    for width in 1..=100 {
        let line = &panel.lines(width, 1, now, &app)[0];
        let shown = line.to_string();
        assert!(!shown.contains("……"), "{width}: {shown}");
        assert!(
            crate::words::line_width(line) <= usize::from(width),
            "{width}: {shown}"
        );
        assert!(shown.starts_with('⋅'), "{width}: {shown}");
        if width >= 6 {
            assert!(shown.starts_with("⋅ t123"), "{width}: {shown}");
        }
        if width >= 15 {
            assert!(shown.contains("running"), "{width}: {shown}");
        }
        if width >= 45 {
            assert!(shown.contains("42s"), "{width}: {shown}");
        }
    }
}

#[test]
fn unlike_ids_and_wide_titles_keep_state_time_and_cost_in_their_columns() {
    let (app, _rx) = bare_app(&env(), true);
    let mut panel = Panel::default();
    let mut one = row(1, TaskState::Running);
    let mut two = row(1234, TaskState::Delivered);
    one.title = "今度 ｶﾞ 👩‍💻 ".repeat(6);
    two.title = "check examples".into();
    let now = SystemTime::now();
    one.since = now - Duration::from_secs(5);
    two.since = now - Duration::from_secs(372);
    one.spent = Decimal::new(1, 6);
    two.spent = Decimal::new(123456, 2);
    panel.update(vec![one, two], now);
    for width in [60, 100] {
        let lines = panel.lines(width, 2, now, &app);
        let at = |i: usize, text: &str| {
            let row = lines[i].to_string();
            let (before, _) = row
                .split_once(text)
                .unwrap_or_else(|| panic!("{text} missing from {row}"));
            crate::words::width(before)
        };
        assert_eq!(at(0, "今度"), 9);
        assert_eq!(at(1, "check"), 9);
        assert_eq!(at(0, "running"), at(1, "delivered"));
        assert_eq!(at(0, "5s") + 2, at(1, "6m 12s") + 6);
        assert!(
            lines
                .iter()
                .all(|l| crate::words::line_width(l) == usize::from(width))
        );
        if width == 100 {
            assert_eq!(at(0, "<$0.01"), 94);
            assert_eq!(at(1, "$1234.56"), 92);
        } else {
            assert!(lines.iter().all(|l| !l.to_string().contains('$')));
        }
    }
}

#[test]
fn long_titles_give_up_space_to_keep_the_whole_state() {
    let (app, _rx) = bare_app(&env(), true);
    let mut task = row(3, TaskState::Running);
    task.title = "a".repeat(120);
    task.usage = Some(fusor_protocol::Usage {
        output: 120_000,
        ..Default::default()
    });
    let now = task.since + Duration::from_secs(372);
    let mut panel = Panel::default();
    panel.update(vec![task], now);
    for width in [98, 97, 90, 80, 76, 72, 61, 60, 50, 36] {
        let s = panel.lines(width, 1, now, &app)[0].to_string();
        assert_eq!(s.width(), usize::from(width), "{s}");
        assert_eq!(s.contains('$'), width > 60, "{s}");
        assert_eq!(s.contains("6m 12s"), width >= 50, "{s}");
        let title = s
            .strip_prefix("⋅ t3  ")
            .unwrap()
            .split_once("…  ")
            .unwrap()
            .0;
        assert!(
            title.len() >= 15 && title.chars().all(|ch| ch == 'a'),
            "{s}"
        );
        assert!(s.contains("running"), "{s}");
    }
}

#[test]
fn every_task_state_fits_beside_a_long_title() {
    use TaskState::*;
    let (app, _rx) = bare_app(&env(), true);
    let mut panel = Panel::default();
    for (state, marker, words) in [
        (Queued, "○", "queued"),
        (Setup, "⋅", "setting up"),
        (Running, "⋅", "running"),
        (Gates, "⋅", "checking"),
        (CitationCheck, "⋅", "checking sources"),
        (LeadDecision, "●", "needs the lead"),
        (Review, "●", "in review"),
        (MergeQueue, "○", "merge queued"),
        (Merged, "✓", "merged"),
        (Takeover, "●", "with the lead"),
        (TakeoverGates, "⋅", "checking lead's work"),
        (Waiting, "◷", "waiting"),
        (Parked, "◆", "parked"),
        (Cancelled, "✗", "cancelled"),
        (Abandoned, "✗", "abandoned"),
        (Delivered, "✓", "delivered"),
    ] {
        let mut task = row(3, state);
        task.title = "Wire the shared reader into banner.rs ".repeat(4);
        task.usage = Some(fusor_protocol::Usage {
            output: 120_000,
            ..Default::default()
        });
        let now = task.since + Duration::from_secs(372);
        panel.update(vec![task], now);
        for width in [120, 100, 80, 60] {
            let s = panel.lines(width, 1, now, &app)[0].to_string();
            assert_eq!(s.width(), usize::from(width), "{s}");
            assert!(s.starts_with(&format!("{marker} t3  Wire ")), "{s}");
            assert!(s.contains("…  "), "{s}");
            assert!(s.contains(words), "{s}");
            assert_eq!(
                s.contains("Haiku 5.5"),
                width >= 80 || words.width() <= 17,
                "{s}"
            );
            assert_eq!(s.ends_with("6m 12s  $0.01"), width > 60, "{s}");
            assert_eq!(s.ends_with("6m 12s"), width == 60, "{s}");
            assert!(s.find(words).unwrap() >= 8 + 16, "{s}");
        }
    }
}

#[test]
fn long_models_pause_reasons_and_unknown_usage_shrink_in_order() {
    let (app, _rx) = bare_app(&env(), true);
    let mut task = row(7, TaskState::Running);
    task.model = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "vendor/an-unusually-long-model-for-coding".into(),
    };
    task.title = "Fix the reader for wide text 漢字".repeat(3);
    task.paused = Some(ErrorClass::Auth);
    task.on_plan = true;
    task.spent = Decimal::ZERO;
    let now = task.since + Duration::from_secs(42);
    let mut panel = Panel::default();
    panel.update(vec![task], now);
    for width in 1..=200 {
        let s = panel.lines(width, 1, now, &app)[0].to_string();
        assert!(s.width() <= usize::from(width), "{width}: {s}");
        if width == 32 {
            assert!(
                s.starts_with("‖ t7  Fix the reader") && s.ends_with("paused"),
                "{s}"
            );
        }
        if width >= 60 {
            assert!(s.starts_with("‖ t7  Fix "), "{s}");
            assert!(!s.contains('↓') && !s.contains('$'), "{s}");
            assert!(
                s.contains("42s") && s.contains("paused: the key was refused"),
                "{s}"
            );
            assert_eq!(s.contains("Plan"), width >= 62, "{s}");
        }
        if width >= 110 {
            assert!(
                s.contains("vendor/an-unusually-long-model-for-coding"),
                "{s}"
            );
        }
    }
}

#[test]
fn the_session_list_uses_status_colours_and_bolds_only_a_persons_question() {
    use ratatui::backend::TestBackend;
    let (mut app, _rx) = bare_app(&env(), true);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.on_request(
        sidekick_req(Path::new("/repo"), "Bash", json!({"command": "make"})),
        tx,
    );
    let mut running = row(1, TaskState::Running);
    running.usage = Some(fusor_protocol::Usage {
        output: 1200,
        ..Default::default()
    });
    let mut paused = row(5, TaskState::Running);
    paused.paused = Some(ErrorClass::Auth);
    app.on_tasks(
        vec![
            running,
            row(2, TaskState::Review),
            row(3, TaskState::Parked),
            row(4, TaskState::Running),
            paused,
            row(6, TaskState::Delivered),
        ],
        vec![],
    );
    for (enabled, true_colour, background) in [
        (true, true, crate::palette::Background::Dark),
        (true, true, crate::palette::Background::Light),
        (true, false, crate::palette::Background::Unknown),
        (false, true, crate::palette::Background::Unknown),
    ] {
        app.colour_enabled = enabled;
        app.true_colour = true_colour;
        app.background = background;
        let colours = app.palette();
        let mut term = ratatui::Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|frame| crate::render(&app, frame)).unwrap();
        let buf = term.backend().buffer();
        let screen = crate::tests::rows(buf);
        let check = |y: u16, text: &str, style: Style| {
            let s = &screen[usize::from(y)];
            let x = s[..s
                .find(text)
                .unwrap_or_else(|| panic!("{text} missing in {s}"))]
                .width() as u16;
            let cell = &buf[(x, y)];
            assert_eq!(cell.fg, style.fg.unwrap_or(Color::Reset), "{s}");
            assert_eq!(cell.modifier, style.add_modifier, "{s}");
        };
        for y in 15..=20 {
            check(y, "task number", colours.plain);
            check(y, "Haiku", colours.plain);
            check(y, "1m", colours.muted());
            check(y, "$", colours.plain);
            check(y, &format!("t{}", y - 14), colours.muted());
        }
        check(15, "?", colours.plain.add_modifier(Modifier::BOLD));
        check(
            15,
            "needs your yes",
            colours.plain.add_modifier(Modifier::BOLD),
        );
        check(16, "in review", colours.plain);
        check(17, "parked", colours.plain);
        check(18, "⋅", colours.spark);
        check(18, "running", colours.plain);
        check(19, "paused", colours.plain);
        check(20, "delivered", colours.plain);
        check(
            20,
            "✓",
            if enabled {
                Style::new().fg(Color::Green)
            } else {
                colours.plain
            },
        );
    }
}

fn texts(p: &Panel, width: u16) -> Vec<String> {
    let (app, _rx) = bare_app(&env(), true);
    let now = p.rows[0].task.since + Duration::from_secs(65);
    p.lines(width, p.height(), now, &app)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_row_shows_id_title_state_model_spend_and_time() {
    let mut p = Panel::default();
    p.update(vec![row(1, TaskState::Running)], SystemTime::now());
    let t = texts(&p, 100);
    assert_eq!(t.len(), 1);
    for part in [
        "t1",
        "task number 1",
        "running",
        "Haiku 5.5",
        "$0.01",
        "1m 05s",
    ] {
        assert!(t[0].contains(part), "{part} in {t:?}");
    }
    // Even on a narrow panel the clock stays when a long title is cut.
    let mut long = row(1, TaskState::Running);
    long.title = long.title.repeat(4);
    p.update(vec![long], SystemTime::now());
    let t = texts(&p, 50);
    assert!(t[0].contains('…') && t[0].contains("1m 05s"), "{t:?}");
}

#[test]
fn a_plan_task_row_shows_plan_not_dollars() {
    let mut panel = Panel::default();
    for (spent, on_plan, want) in [
        (Decimal::ZERO, true, "Plan"),
        (Decimal::new(12, 2), true, "$0.12 + Plan"),
        (Decimal::new(123, 4), false, "$0.01"),
    ] {
        let mut t = row(1, TaskState::Running);
        t.spent = spent;
        t.on_plan = on_plan;
        panel.update(vec![t], SystemTime::now());
        let line = &texts(&panel, 100)[0];
        assert!(
            line.ends_with(&format!("Haiku 5.5  running         1m 05s  {want}")),
            "{line}"
        );
        assert_eq!(line.contains('$'), !spent.is_zero());
    }
}

#[test]
fn provider_waits_and_pauses_show_with_their_reason() {
    let mut p = Panel::default();
    let mut waiting = row(1, TaskState::Waiting);
    waiting.paused = Some(fusor_protocol::ErrorClass::RateLimited { retry_after: None });
    let mut paused = row(2, TaskState::Running);
    paused.paused = Some(fusor_protocol::ErrorClass::CreditsExhausted);
    p.update(vec![waiting, paused], SystemTime::now());
    let t = texts(&p, 120);
    assert!(t[0].contains("waiting: rate limit"), "{t:?}");
    assert!(t[1].contains("paused: out of credits"), "{t:?}");
}

#[test]
fn each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key() {
    let mut p = Panel::default();
    let mut ended = row(1, TaskState::Running);
    ended.paused = Some(ErrorClass::SignInEnded);
    let mut limited = row(2, TaskState::Running);
    limited.paused = Some(ErrorClass::PlanLimit);
    p.update(vec![ended, limited], SystemTime::now());
    let t = texts(&p, 120);
    assert!(t[0].contains("paused: ChatGPT sign-in ended"), "{t:?}");
    assert!(t[1].contains("paused: ChatGPT plan limit reached"), "{t:?}");
}

#[test]
fn ended_tasks_drop_off_after_the_next_prompt_and_the_bell_marks_each_stop() {
    let mut p = Panel::default();
    assert!(!p.update(vec![row(1, TaskState::Running)], SystemTime::now()));
    // Ending rings once; the same state again does not.
    assert!(p.update(vec![row(1, TaskState::Delivered)], SystemTime::now()));
    assert!(!p.update(vec![row(1, TaskState::Delivered)], SystemTime::now()));
    // Parked rings, though it is not an end.
    assert!(p.update(
        vec![row(1, TaskState::Delivered), row(2, TaskState::Parked)],
        SystemTime::now()
    ));
    p.prompt_sent();
    // The ended task is gone for good; the parked one stays.
    p.update(
        vec![row(1, TaskState::Delivered), row(2, TaskState::Parked)],
        SystemTime::now(),
    );
    let t = texts(&p, 100);
    assert_eq!(t.len(), 1, "{t:?}");
    assert!(t[0].starts_with("◆ t2"), "{t:?}");
}

#[test]
fn over_six_rows_it_shows_the_five_newest_live_and_a_count() {
    let mut p = Panel::default();
    let mut rows: Vec<TaskRow> = (1..=8).map(|i| row(i, TaskState::Running)).collect();
    rows[7].state = TaskState::Merged;
    p.update(rows, SystemTime::now());
    let t = texts(&p, 100);
    assert_eq!(t.len(), 6, "{t:?}");
    let ids: Vec<&str> = t[..5]
        .iter()
        .map(|l| l.split_whitespace().nth(1).unwrap())
        .collect();
    assert_eq!(ids, ["t3", "t4", "t5", "t6", "t7"], "{t:?}");
    assert!(t[5].contains("… 3 more"), "{t:?}");
    assert_eq!(p.height(), 6);
}

#[tokio::test]
async fn gate_override_shows_as_a_labelled_row() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let meta = lead_cfg(false).meta(
        &e.root,
        &e.root,
        false,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    let (id, lock) = e.store.create_session(&meta).unwrap();
    let mut cursor = JournalCursor::new(e.store.clone(), id);
    assert!(cursor.poll().is_empty());
    let landing = fusor_protocol::journal::LandingId(1);
    let entries = [
        JournalEntry::GateOverride {
            task: TaskId(1),
            reason: "the test is known to flake".into(),
            checks: BTreeMap::from([("cargo test".to_owned(), CheckOutcome::Flaky)]),
        },
        JournalEntry::HumanMessage { text: "hi".into() },
        JournalEntry::RouterOverride {
            step: fusor_protocol::task::StepId(2),
            advice: "the brief names src/auth/login.rs, kept on the lead".into(),
            reason: "a mechanical rename".into(),
        },
        JournalEntry::LandingQueued {
            landing,
            kind: fusor_protocol::journal::LandingKind::Merge {
                task: TaskId(1),
                commit: fusor_protocol::task::GitSha::try_from("ab".repeat(20)).unwrap(),
            },
        },
        JournalEntry::Landed {
            landing,
            fallback: vec![],
            stage_kept: None,
            not_landed: vec![],
        },
    ];
    for en in &entries {
        e.store.journal_append(&lock, en).unwrap();
    }
    let notes: Vec<_> = cursor.poll().into_iter().map(|(_, n)| n).collect();
    assert_eq!(
        notes
            .iter()
            .map(|n| n.draw(&c.app.palette(), None).text)
            .collect::<Vec<_>>(),
        [
            "→ t1  The lead overrode failing checks: the test is known to flake",
            "→ s2  The lead chose to delegate: a mechanical rename (the router said: the brief names src/auth/login.rs, kept on the lead)",
            "✓ t1  L1 applied in your folder",
        ]
    );
    // Read once: the next poll has nothing new.
    assert!(cursor.poll().is_empty());
    c.app.on_tasks(vec![], notes);
    c.draw().unwrap();
    assert!(
        has(&c.committed(), "→ t1  The lead overrode failing checks"),
        "{}",
        c.screen()
    );
    c.quit().await;
}

/// An app on its own, delegating as `delegating` says, with the person's channel.
fn bare_app(
    e: &crate::tests::Env,
    delegating: bool,
) -> (
    crate::app::App,
    tokio::sync::mpsc::UnboundedReceiver<crate::UserInput>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = crate::app::App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        Arc::new(crate::Steering::default()),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        crate::editor::History::load(None),
    );
    a.delegating = delegating;
    (a, rx)
}

fn type_and(a: &mut crate::app::App, s: &str, then: KeyCode) {
    for ch in s.chars() {
        a.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    a.on_key(KeyEvent::new(then, KeyModifiers::NONE));
}

#[test]
fn send_now_dismisses_only_tasks_finished_when_the_person_pressed_the_keys() {
    for pause in [fusor_agent::Pause::EndTurn, fusor_agent::Pause::Interrupted] {
        let (mut app, _rx) = bare_app(&env(), true);
        type_and(&mut app, "first", KeyCode::Enter);
        app.on_tasks(
            vec![row(1, TaskState::Delivered), row(2, TaskState::Running)],
            vec![],
        );
        app.editor.set("replace");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert_eq!(app.panel.height(), 1);
        app.on_tasks(
            vec![row(1, TaskState::Delivered), row(2, TaskState::Delivered)],
            vec![],
        );
        app.on_live(fusor_agent::LiveEvent::Paused(pause));
        assert_eq!(app.panel.height(), 1);
        assert_eq!(app.panel.rows[0].task.id, TaskId(2));
    }
}

#[test]
fn with_delegation_an_interrupt_leaves_queued_messages_for_the_lead() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    type_and(&mut a, "first", KeyCode::Enter);
    type_and(&mut a, "queued", KeyCode::Enter);
    a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    // The app reads the pause before the inbox takes the queue.
    a.on_live(fusor_agent::LiveEvent::Paused(
        fusor_agent::Pause::Interrupted,
    ));
    assert!(a.editor.is_empty(), "{:?}", a.editor.text());
    assert_eq!(a.queued(), ["queued"]);
    assert!(a.busy, "the lead goes on with it");
    // Without delegation it comes back to the editor (Ruling T7).
    let (mut a, _rx) = bare_app(&e, false);
    type_and(&mut a, "first", KeyCode::Enter);
    type_and(&mut a, "queued", KeyCode::Enter);
    a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    a.on_live(fusor_agent::LiveEvent::Paused(
        fusor_agent::Pause::Interrupted,
    ));
    assert_eq!(a.editor.text(), "queued");
    assert!(!a.busy);
}

#[test]
fn a_resume_marks_the_chat_busy_and_a_refusal_hands_the_text_back() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    type_and(&mut a, "first", KeyCode::Enter);
    a.on_live(fusor_agent::LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert!(!a.busy);
    // A task's result resumes the lead, with nothing from the person.
    a.on_live(fusor_agent::LiveEvent::Resumed);
    assert!(a.busy);
    a.on_live(fusor_agent::LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    type_and(&mut a, "a draft", KeyCode::Home);
    a.on_live(fusor_agent::LiveEvent::Refused {
        texts: vec!["use it".into()],
        reason: "it holds MY_TOKEN".into(),
        waiting: true,
        more: false,
    });
    assert_eq!(a.editor.text(), "use it\na draft");
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("MY_TOKEN")));
    assert!(!a.busy);
}

// ---- attended delegation ----

fn git(home: &Path, dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A user repo with one commit, its harness repo and a session store.
pub(crate) struct Fx {
    pub(crate) _tmp: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) fusor: PathBuf,
    pub(crate) user: PathBuf,
    pub(crate) tasks: PathBuf,
    pub(crate) store: Arc<fusor_store::SessionStore>,
    pub(crate) harness: Arc<HarnessRepo>,
    pub(crate) repo: UserRepo,
}

pub(crate) fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (home, fusor, user, tasks) = (
        root.join("home"),
        root.join("fusor"),
        root.join("user"),
        root.join("tasks"),
    );
    fs::create_dir_all(&home).unwrap();
    git(
        &home,
        &root,
        &["init", "-q", "-b", "main", user.to_str().unwrap()],
    );
    fs::write(user.join("README.md"), "hello\n").unwrap();
    git(&home, &user, &["add", "-A"]);
    git(&home, &user, &["commit", "-q", "-m", "first"]);
    let repo = UserRepo::discover_with(&user, UserEnv::isolated(&home)).unwrap();
    let store = Arc::new(fusor_store::SessionStore::open(&fusor).unwrap());
    let harness = Arc::new(HarnessRepo::open_or_create(&fusor, &repo).unwrap());
    Fx {
        _tmp: tmp,
        home,
        fusor,
        user,
        tasks,
        store,
        harness,
        repo,
    }
}

/// Answers the lead and the sidekick each from its own provider.
struct Router {
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
}

#[async_trait]
impl Provider for Router {
    fn id(&self) -> ProviderId {
        self.lead.id()
    }

    /// The lead's access. The method has no request to route by, so it answers for the
    /// lead, the role the session is launched as. Both fakes use the same access.
    fn access(&self) -> fusor_provider::Access {
        self.lead.access()
    }

    /// The lead's check, for the same reason as its access.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        self.lead.check().await
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        if req
            .system
            .first()
            .is_some_and(|b| b.text == SIDEKICK_PROMPT)
        {
            self.sidekick.stream(req).await
        } else {
            self.lead.stream(req).await
        }
    }
}

fn prices() -> PriceTable {
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let price = ModelPrice {
        base: Rates {
            input: d("5"),
            output: d("25"),
            cache_read: d("0.5"),
            cache_write: [(M5, d("6.25")), (H1, d("10"))].into(),
        },
        long_prompt: None,
        context_window: None,
    };
    PriceTable {
        as_of: fusor_protocol::timestamp::parse_date("2026-11-01").unwrap(),
        source: "test".into(),
        models: BTreeMap::from([
            (LEAD.to_owned(), price.clone()),
            (SIDEKICK.to_owned(), price),
        ]),
    }
}

fn model(m: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::Anthropic,
        model: m.into(),
    }
}

fn lead_cfg(delegation: bool) -> LeadConfig {
    LeadConfig {
        model: model(LEAD),
        effort: Effort::Medium,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        cache_intent: CacheIntent::Long,
        max_turns: None,
        budget_usd: None,
        retry: RetryPolicy::default(),
        cap_chars: 30_000,
        final_tool: None,
        role: AgentRole::Lead,
        delegation,
        compact_at: None,
        compact_background: true,
    }
}

pub(crate) fn call(id: &str, name: &str, input: Value) -> Result<ScriptedTurn, ProviderError> {
    turn(
        vec![ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            extra: Map::new(),
        }],
        StopReason::ToolUse,
    )
}

pub(crate) fn report(notes: &str) -> Value {
    json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": notes})
}

pub(crate) fn brief(kind: TaskKind, goal: &str, acceptance: &[&str]) -> TaskBrief {
    TaskBrief {
        kind,
        goal: goal.into(),
        files: vec![],
        constraints: vec![],
        acceptance: acceptance
            .iter()
            .map(|c| AcceptanceCommand {
                command: (*c).into(),
                timeout_s: 30,
            })
            .collect(),
        may_edit_tests: false,
        skip_critic: false,
        capabilities: Capabilities::default(),
        budget: Budget {
            usd_cents: 100,
            wall_clock_s: 600,
        },
        hints: vec![],
        skills: vec![],
    }
}

/// The lead's calls that plan step s1 and delegate `b` on it.
pub(crate) fn delegate(b: &TaskBrief) -> Vec<Result<ScriptedTurn, ProviderError>> {
    vec![
        call("p1", "Plan", json!({"action": "add", "text": "the step"})),
        call(
            "d1",
            "Delegate",
            json!({"action": "start", "step": "s1", "brief": serde_json::to_value(b).unwrap()}),
        ),
    ]
}

/// The chat's launch with delegation on, as `fusor`'s interactive launch builds it: one
/// approver for the lead's and the supervisor's asks, the supervisor's inbox and tools.
/// `sup_scanner` is the supervisor's; the app's has none, so only the supervisor refuses.
pub(crate) async fn delegating(
    fx: &Fx,
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
    sup_scanner: Option<Arc<Scanner>>,
) -> (TuiLaunch, Arc<Supervisor>) {
    delegating_at(fx, lead, sidekick, sup_scanner, None).await
}

pub(crate) async fn delegating_at(
    fx: &Fx,
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
    sup_scanner: Option<Arc<Scanner>>,
    resume: Option<SessionId>,
) -> (TuiLaunch, Arc<Supervisor>) {
    delegating_with(fx, lead, sidekick, sup_scanner, resume, |_| {}).await
}

pub(crate) async fn delegating_with(
    fx: &Fx,
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
    sup_scanner: Option<Arc<Scanner>>,
    resume: Option<SessionId>,
    configure: impl FnOnce(&mut SupervisorDeps),
) -> (TuiLaunch, Arc<Supervisor>) {
    let router: Arc<dyn Provider> = Arc::new(Router { lead, sidekick });
    let mut policy = Policy::new(
        PermissionMode::Default,
        false,
        &fx.user,
        &fx.home,
        &fx.fusor,
    );
    policy.allow.push(
        parse_rule(
            "Bash(test -f done.txt)",
            RuleOrigin {
                scope: Scope::User,
                base_dir: fx.user.clone(),
            },
        )
        .unwrap(),
    );
    let mut cfg = lead_cfg(true);
    let mut side_model = model(SIDEKICK);
    let mut table = prices();
    if router.id() == ProviderId::OpenAi {
        use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
        cfg.model = ModelRef {
            provider: router.id(),
            model: "gpt-6-luna".into(),
        };
        side_model = cfg.model.clone();
        table = load_price_table(BUILTIN_PRICES, None).unwrap();
    }
    let meta = cfg.meta(
        &fx.user,
        &fx.user,
        false,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    let lead_session = match resume {
        Some(id) => CreatedSession::reopen(&fx.store, &id).unwrap(),
        None => CreatedSession::lead(&fx.store, meta).unwrap(),
    };
    let (approver, requests) = ChannelApprover::new();
    let approver: Arc<dyn fusor_agent::Approver> = Arc::new(approver);
    let overlay = Arc::new(PolicyOverlay::new());
    let nonces = Arc::new(Nonces::default());
    let stored = Arc::new(StoredBlobs::default());
    let meter = Arc::new(SpendMeter::new(None, None));
    let cancel = CancellationToken::new();
    let clock = Arc::new(FakeClock::new());
    let p = policy.clone();
    let env: BTreeMap<String, String> = BTreeMap::from([
        ("PATH".into(), std::env::var("PATH").unwrap()),
        ("HOME".into(), fx.home.to_string_lossy().into_owned()),
    ]);
    let mut d = SupervisorDeps {
        attribution: Default::default(),
        store: fx.store.clone(),
        lead: lead_session.clone(),
        harness: Some(fx.harness.clone()),
        user: Some(fx.repo.clone()),
        paths: ConfigPaths {
            home: fx.home.clone(),
            claude_dir: fx.home.join(".claude"),
            fusor_dir: fx.fusor.clone(),
            managed_dir: None,
            cwd: fx.user.clone(),
            project_root: fx.user.clone(),
            tasks_dir: fx.tasks.clone(),
        },
        providers: Providers::new().with(router.clone()),
        prices: table.clone(),
        base_policy: policy.clone(),
        reload_policy: Arc::new(move || Ok(p.clone())) as ReloadPolicy,
        reviewer: None,
        lead_overlay: overlay.clone(),
        approver: approver.clone(),
        exec: Arc::new(LocalExec),
        checkouts: None,
        clock: clock.clone() as Arc<dyn Clock>,
        limits: Limits {
            min_free_bytes: 1,
            ..Limits::default()
        },
        sidekick: SidekickConfig {
            model: side_model,
            effort: Effort::Medium,
            cache_intent: fusor_protocol::CacheIntent::Long,
            keep_remote: false,
        },
        attended: true,
        land: LandMode::Attended,
        approve_exec_config: false,
        nonces: nonces.clone(),
        stored: stored.clone(),
        session_meter: meter.clone(),
        rng_seed: 7,
        cancel: cancel.clone(),
        parent_env: Some(env),
        settings_flag: None,
        scanner: sup_scanner.unwrap_or_else(|| Arc::new(Scanner::empty())),
        fusorignore: Arc::new(
            SessionIgnore::load(
                &fx.user,
                &fx.fusor,
                None,
                Some(&lead_session.id().to_string()),
            )
            .unwrap(),
        ),
    };
    configure(&mut d);
    let (sup, inbox) = match resume {
        Some(id) => Supervisor::resume(d, &fx.store.read_journal(&id).unwrap()).await,
        None => Supervisor::start(d).await,
    }
    .unwrap();
    let deps = SessionDeps {
        provider: router,
        tools: sup
            .lead_tools()
            .into_iter()
            .fold(ToolRegistry::m0_default(), |r, t| r.with(t)),
        policy,
        store: fx.store.clone(),
        prices: table,
        instructions: vec![],
        on_demand: None,
        groups: Arc::new(ProcessGroups::new()),
        clock,
        cwd: fx.user.clone(),
        project_root: fx.user.clone(),
        session: Some(lead_session),
        approver,
        overlay,
        inbox: Some(inbox),
        meter,
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: Some(stored),
        nonces: Some(nonces),
        on_demand_fs: None,
        task_mark: None,
        scanner: None,
        live: None,
        compactor: Some(sup.compactor()),
        interrupt: None,
    };
    let l = TuiLaunch {
        deps,
        cfg,
        model_aliases: Default::default(),
        plan_hooks: None,
        key_before: false,
        providers: crate::tests::no_providers(),
        requests: Some(requests),
        sup: Some(sup.clone()),
        cancel,
        stand_in: None,
        roles: Arc::new(crate::tests::TestRoles::default()),
        fixed: Default::default(),
        critic: crate::CriticChoice::Off("built-in default".into()),
        solo: Arc::new(|_| "generic@2/standard".into()),
        none_chosen: false,
        pair: Arc::new(|_, _| crate::PairProfile {
            label: "generic@2/standard".into(),
            sidekick_effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
        }),
        text: crate::tests::test_text(),
        cache_note: None,
        delegation_off: None,
        cache_intent: Arc::new(|_| fusor_protocol::CacheIntent::Long),
        compact_at: Arc::new(|_| None),
        auto_compact: false,
        resume: resume.map(|_| crate::Resumed::default()),
        update_notice: None,
        version: "test",
        banner: None,
        motion: true,
        fresh_screen: false,
        first_run: Default::default(),
        switch_extension: Arc::new(|_, _| Ok(())),
    };
    (l, sup)
}

pub(crate) fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// The text of every message of `r`, in order.
fn request_text(r: &ModelRequest) -> String {
    let mut out = String::new();
    for m in &r.messages {
        for b in &m.content {
            match b {
                ContentBlock::Text { text, .. } => out.push_str(text),
                ContentBlock::ToolResult { content, .. } => {
                    out.push_str(&format!("{content:?}"));
                }
                _ => {}
            }
            out.push('\n');
        }
    }
    out
}

pub(crate) fn journal(fx: &Fx, sup: &Supervisor) -> Vec<JournalEntry> {
    fx.store
        .read_journal(&sup.session_id().parse().unwrap())
        .unwrap()
        .into_iter()
        .map(|r| r.entry)
        .collect()
}

/// The panel's row for `task`, as drawn.
pub(crate) fn panel_row(
    c: &mut crate::Chat<ratatui::backend::TestBackend>,
    task: &str,
) -> Option<String> {
    let prefix = format!("{task}  ");
    c.live_region()
        .lines()
        .find(|l| {
            l.split_once(' ')
                .is_some_and(|(_, body)| body.starts_with(&prefix))
        })
        .map(str::to_owned)
}

/// Stop driving the UI with t1 still shown running, then let the provider
/// finish so the supervisor has newer state than the panel.
async fn delivered_between_polls(fx: &Fx) -> crate::Chat<ratatui::backend::TestBackend> {
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("looking"), end("found it"), end("welcome")]);
    let side = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (launch, sup) =
        delegating(fx, Arc::new(FakeProvider::new(script)), side.clone(), None).await;
    let mut c = chat(launch);
    c.send("look it up");
    c.pump_until(|c| !c.app.busy && panel_row(c, "t1").is_some_and(|r| r.contains("running")))
        .await;
    side.release();
    wait_until("t1 delivery", || {
        sup.task_state(TaskId(1)) == Some(TaskState::Delivered)
    })
    .await;
    assert_eq!(c.app.panel.live(), 1);
    c
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_prompt_dismisses_a_task_that_ended_between_polls() {
    let fx = fixture();
    let mut c = delivered_between_polls(&fx).await;
    c.send("thanks");
    assert_eq!(c.app.panel.height(), 0);
    c.poll_tasks();
    assert_eq!(c.app.panel.height(), 0);
    c.quit().await;
}

async fn resume_after_delivery(
    fx: &Fx,
    dismiss: bool,
) -> crate::Chat<ratatui::backend::TestBackend> {
    let mut c = delivered_between_polls(fx).await;
    c.pump_until(|c| !c.app.busy && has(&c.committed(), "found it"))
        .await;
    assert!(panel_row(&mut c, "t1").unwrap().contains("delivered"));
    if dismiss {
        c.send("thanks");
        c.pump_until(|c| !c.app.busy && has(&c.committed(), "welcome"))
            .await;
        assert_eq!(c.app.panel.height(), 0);
    }
    reopen_chat(fx, c).await
}

async fn reopen_chat(
    fx: &Fx,
    c: crate::Chat<ratatui::backend::TestBackend>,
) -> crate::Chat<ratatui::backend::TestBackend> {
    let id = c.quit().await.id;
    // The supervisor can still be releasing the lead lock after the chat exits.
    wait_until("release of the lead lock", || {
        fx.store.lock_session(&id).unwrap().is_some()
    })
    .await;
    let fake = Arc::new(FakeProvider::default());
    let (launch, _) = delegating_at(fx, fake.clone(), fake, None, Some(id)).await;
    chat(launch)
}

#[test]
fn summary_is_never_an_inbox_wait() {
    use crate::resume::transcript_tail;
    use crate::tests::text;

    let user = |s| json!({"role":"user", "content":[text(s)]});
    let link = json!({"id":6, "messages":2});
    let summary = json!({
        "type":"model_turn", "model":LEAD, "compaction":link,
        "request":{"effort":"medium", "cache_intent":CacheIntent::Long, "cache_tier":H1,
            "max_tokens":1024, "prefix":{"sha256":"abc", "len":4}, "message_count":3},
        "message":{"role":"assistant","content":[text("hidden summary")]},
        "usage":fusor_protocol::Usage::default(), "cost_usd":"0.1",
        "stop":"end_turn", "duration_ms":3
    });
    let error = json!({
        "type":"provider_error", "class":"overloaded", "attempt":1,
        "model":model(LEAD), "compaction":link
    });
    let install = json!({
        "type":"history_replaced", "id":6, "messages":2, "message":user("replacement")
    });
    let close = json!({"type":"compaction_closed", "id":6, "disposition":"failed"});
    let visible = |log: &[LogRecord]| {
        transcript_tail(
            log,
            Path::new("."),
            &Scanner::empty(),
            &crate::palette::Palette::default(),
        )
        .into_iter()
        .map(|row| row.text)
        .collect::<Vec<_>>()
        .join("\n")
    };
    for (outcome, ending, note) in [
        (summary, install, "\n\n  Conversation compacted"),
        (error, close, ""),
    ] {
        let events = json!([
            {"type":"session_resumed", "model":model(LEAD), "fusor_version":"test"},
            {"type":"history_message", "message":user("check"), "typed":[0]},
            {"type":"tool_call", "id":"a", "name":"Read", "input":{}, "decision":"allow"},
            {"type":"tool_result", "id":"a", "content":"ok", "is_error":false, "duration_ms":1},
            {"type":"history_message", "message":user("result a"), "typed":[]},
            {"type":"compaction_started", "reason":"threshold", "messages":2,
                "model":model(LEAD), "access":"metered", "background":true},
            {"type":"history_message", "message":user("task finished"), "typed":[]},
            outcome,
            {"type":"history_message", "message":user("another task finished"), "typed":[]},
            {"type":"tool_call", "id":"b", "name":"Read", "input":{}, "decision":"allow"},
            {"type":"tool_result", "id":"b", "content":"ok", "is_error":false, "duration_ms":1},
            {"type":"history_message", "message":user("next"), "typed":[0]},
            ending
        ]);
        let log: Vec<_> = serde_json::from_value::<Vec<LogEvent>>(events)
            .unwrap()
            .into_iter()
            .zip(1..)
            .map(|(event, seq)| LogRecord {
                seq,
                ts: (SystemTime::UNIX_EPOCH + Duration::from_secs(seq)).into(),
                // Linked compaction records use schema 4, regardless of the store version.
                schema: 4,
                event,
            })
            .collect();
        // Neither the hidden EndTurn nor the later task establishes an
        // inbox drain. The next prompt could already be queued.
        let boundary = prompt_boundary(&log).unwrap();
        assert_eq!(boundary.before, log[3].ts);
        assert!(boundary.wake.is_none());
        let ordinary = "  resumed\n\n› check\n\n  Read 2 files\n\n› next";
        assert_eq!(visible(&log[..log.len() - 1]), ordinary);
        assert_eq!(visible(&log), format!("{ordinary}{note}"));
    }
}

#[test]
fn a_delivery_does_not_date_the_next_prompt_queued_during_that_flush() {
    use crate::tests::text;

    let record = |seq, event| LogRecord {
        seq,
        ts: (SystemTime::UNIX_EPOCH + Duration::from_secs(seq)).into(),
        schema: fusor_store::SCHEMA_VERSION,
        event,
    };
    let input = |seq, typed| {
        record(
            seq,
            LogEvent::HistoryMessage {
                review: None,
                skill_catalog: None,
                message: fusor_protocol::Message {
                    role: Role::User,
                    content: vec![text("one"), text("two")],
                },
                instructions: None,
                typed,
            },
        )
    };
    let open = record(
        1,
        LogEvent::SessionResumed {
            model: model(LEAD),
            fusor_version: "test".into(),
        },
    );
    let result = record(
        3,
        LogEvent::ToolResult {
            id: "tool".into(),
            content: "done".into(),
            pointer: None,
            pointer_source: None,
            skill_activation: None,
            is_error: false,
            duration_ms: 0,
        },
    );
    let mut log = vec![open, input(2, Some(vec![0])), result];
    // The tool was complete at 3. At 4, after the queue was drained,
    // the person could already have submitted the next two messages.
    log.push(input(5, Some(vec![1])));
    log.push(input(6, Some(vec![0, 1])));
    assert_eq!(prompt_boundary(&log).unwrap().before, log[2].ts);
    // Another flush without an intervening known drain cannot advance
    // the boundary. A legacy record is no evidence of a typed prompt.
    log.push(input(7, Some(vec![0])));
    log.push(input(8, None));
    assert_eq!(prompt_boundary(&log).unwrap().before, log[2].ts);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_queued_before_delivery_keeps_the_finished_row_on_resume() {
    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("looking"), end("saw both")]);
    let lead = Arc::new(HeldProvider::new(script));
    lead.release();
    lead.release();
    let side = Arc::new(HeldProvider::new(vec![call(
        "r",
        "Report",
        report("found"),
    )]));
    let (launch, sup) = delegating(&fx, lead.clone(), side.clone(), None).await;
    let mut c = chat(launch);
    c.send("look it up");
    c.pump_until(|c| lead.requests().len() == 3 && c.app.panel.live() == 1)
        .await;
    c.send("and the guide");
    assert_eq!(c.app.queued(), ["and the guide"]);
    side.release();
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("delivered")))
        .await;
    // The lead is still streaming. Only the first prompt has been journalled.
    assert_eq!(
        journal(&fx, &sup)
            .iter()
            .filter(|e| matches!(e, JournalEntry::HumanMessage { .. }))
            .count(),
        1
    );
    lead.release();
    lead.release();
    c.pump_until(|c| !c.app.busy && has(&c.committed(), "saw both"))
        .await;
    assert!(
        journal(&fx, &sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::HumanMessage { text } if text == "and the guide"))
    );
    assert!(panel_row(&mut c, "t1").unwrap().contains("delivered"));
    drop(sup);
    let mut resumed = reopen_chat(&fx, c).await;
    resumed.poll_tasks();
    resumed.draw().unwrap();
    assert!(
        panel_row(&mut resumed, "t1").is_some_and(|r| r.contains("delivered")),
        "{}",
        resumed.screen()
    );
    resumed.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dismissed_task_stays_gone_on_resume() {
    let fx = fixture();
    let mut c = resume_after_delivery(&fx, true).await;
    assert_eq!(c.app.panel.height(), 0);
    c.poll_tasks();
    assert_eq!(c.app.panel.height(), 0);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_tasks_wakeup_cannot_dismiss_a_concurrent_finish() {
    let fx = fixture();
    let c = resume_after_delivery(&fx, true).await;
    let mut log = fx.store.read_log(&c.id).unwrap();
    // Keep the original times, but model an unrelated event waking the
    // lead. t1 could have finished after that wake drained the queue and
    // before the lead logged the event. Only change this in-memory copy.
    let wake = log
        .iter_mut()
        .rev()
        .find_map(|record| match &mut record.event {
            LogEvent::HistoryMessage {
                message,
                typed: Some(typed),
                ..
            } if typed.is_empty() && message.role == Role::User => Some(message),
            _ => None,
        })
        .unwrap();
    wake.content = vec![crate::tests::text(
        r#"<fusor_event kind="task" task="t2" state="delivered">"#,
    )];
    let mut panel = Panel::default();
    panel.restore(
        c.sup.as_ref().unwrap().task_rows(),
        &mut JournalCursor::new(fx.store.clone(), c.id),
        &log,
    );
    assert_eq!(panel.height(), 1);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_task_stops_at_its_terminal_move() {
    let fx = fixture();
    let mut c = resume_after_delivery(&fx, false).await;
    let end = fx
        .store
        .read_journal(&c.id)
        .unwrap()
        .into_iter()
        .find_map(|r| match r.entry {
            JournalEntry::TaskMoved {
                task: TaskId(1),
                to: TaskState::Delivered,
                ..
            } => Some(r.ts.into()),
            _ => None,
        })
        .unwrap();
    let task = &c.app.panel.rows[0];
    let expected = Some(elapsed(&task.task, end));
    assert_eq!(task.ended, expected);
    c.poll_tasks();
    assert_eq!(c.app.panel.rows[0].ended, expected);
    c.quit().await;
}

#[test]
fn stopped_rows_never_show_a_stale_pause() {
    for state in [
        TaskState::Parked,
        TaskState::Cancelled,
        TaskState::Delivered,
        TaskState::Abandoned,
        TaskState::Merged,
    ] {
        let mut task = row(1, state);
        task.paused = Some(ErrorClass::PlanLimit);
        let mut panel = Panel::default();
        panel.update(vec![task], SystemTime::now());
        for width in [120, 80, 60] {
            let s = &texts(&panel, width)[0];
            assert!(s.contains(&state_name(state)), "{s}");
            assert!(!s.to_lowercase().contains("paused"), "{s}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_task_gets_a_panel_row_that_follows_its_state() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme\nmore detail", &[]));
    lead.extend([
        end("t1 is looking"),
        end("t1 found it"),
        end("you're welcome"),
    ]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("README.md says hello"),
    )]));
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(
        c.live_region().contains("Sidekick Haiku 5.5"),
        "{}",
        c.screen()
    );
    c.send("where is the readme?");
    // The sidekick is held mid-request: its task runs.
    c.pump_until(|c| {
        c.app.panel.scouts == 1 && panel_row(c, "t1").is_some_and(|r| r.contains("running"))
    })
    .await;
    let r = panel_row(&mut c, "t1").unwrap();
    assert!(c.app.status_rows(80)[1].contains("1 scout"));
    assert!(has(&c.committed(), "→ t1  find the readme"));
    assert!(!r.contains("Haiku"), "{r}");
    for part in ["find the readme", "$"] {
        assert!(r.contains(part), "{part} in {r}");
    }
    assert!(!r.contains("more detail"), "{r}");
    sidekick.release();
    // Its result resumes the lead, which works on it while the person waits.
    c.pump_until(|c| c.app.busy).await;
    c.pump_until(|c| {
        panel_row(c, "t1").is_some_and(|r| r.contains("delivered"))
            && has(&c.committed(), "t1 found it")
            && c.app.panel.scouts == 0
            && !c.app.busy
    })
    .await;
    // Ended, it stays until the next prompt, and goes then.
    assert!(!c.app.status_line().contains("1 scout"));
    c.send("thanks");
    c.idle().await;
    assert!(panel_row(&mut c, "t1").is_none(), "{}", c.screen());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_task_panel_shows_each_tasks_own_model() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "first", &[]));
    lead.extend([end("t1 is looking"), end("t1 is paused")]);
    let second = serde_json::to_value(brief(TaskKind::Query, "second", &[])).unwrap();
    lead.extend([
        call(
            "p2",
            "Plan",
            json!({"action": "add", "text": "another step"}),
        ),
        call(
            "d2",
            "Delegate",
            json!({"action": "start", "step": "s2", "brief": second}),
        ),
        end("t2 is looking"),
    ]);
    let paused = Err(ProviderError {
        class: fusor_protocol::ErrorClass::CreditsExhausted,
        status: None,
        message: "no credits".into(),
        usage: None,
    });
    let sidekick = Arc::new(HeldProvider::new(vec![
        paused,
        call("k1", "Report", report("found")),
    ]));
    let (l, sup) = delegating(&fx, Arc::new(FakeProvider::new(lead)), sidekick, None).await;
    let mut c = chat(l);
    c.send("look");
    c.pump_until(|c| {
        panel_row(c, "t1").is_some_and(|r| r.contains("paused"))
            && has(&c.committed(), "t1 is paused")
            && !c.app.busy
    })
    .await;
    sup.change_sidekick(fusor_supervisor::SidekickChange {
        model: model(LEAD),
        lead: model(LEAD),
        provider: None,
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        fusion: None,
        profile: None,
        confirmed: false,
    })
    .unwrap();
    c.send("look again");
    c.pump_until(|c| panel_row(c, "t2").is_some_and(|r| r.contains("running")))
        .await;
    let row = panel_row(&mut c, "t1").unwrap();
    assert!(row.contains("Haiku 5.5"), "{row}");
    let row = panel_row(&mut c, "t2").unwrap();
    assert!(!row.contains("Opus") && !row.contains("Haiku"), "{row}");
    assert!(c.app.status_rows(80)[1].ends_with("Sidekick Opus 5.5"));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scout_shows_the_source_and_checked_quotes_again_on_resume() {
    let fx = fixture();
    fs::write(fx.user.join("live.log"), "ready at noon\nmore\n").unwrap();
    let mut script = delegate(&brief(TaskKind::Query, "When is it ready?", &[]));
    script.extend([end("looking"), end("answered")]);
    let mut result = report("done");
    result["findings"] = json!([
        {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"ready at noon"},
        {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"invented time"}
    ]);
    let side = Arc::new(HeldProvider::new(vec![
        call("read", "Read", json!({"file_path":"live.log","limit":1})),
        call("report", "Report", result),
    ]));
    let (launch, _) = delegating_with(
        &fx,
        Arc::new(FakeProvider::new(script)),
        side.clone(),
        None,
        None,
        |deps| {
            deps.harness = None;
            deps.user = None;
        },
    )
    .await;
    let mut c = chat(launch);
    c.send("check the status");
    c.pump_until(|c| !c.app.busy && has(&c.committed(), "looking"))
        .await;
    side.release();
    side.wait_for(1).await;
    fs::write(fx.user.join("live.log"), "ready later\n").unwrap();
    side.release();
    c.pump_until(|c| !c.app.busy && has(&c.committed(), "answered"))
        .await;
    let check = |lines: Vec<String>| {
        // The absolute source path can wrap the flags across terminal rows.
        let text = lines
            .iter()
            .map(|line| line.trim_start())
            .collect::<String>();
        for expected in [
            "→ t1  When is it ready?",
            "When is it ready?",
            "live.log",
            "stale",
            "incomplete",
            "Checked",
            "1 dropped",
            "t1a1e1",
            "ready at noon",
        ] {
            assert!(text.contains(expected), "{expected} missing in {text}");
        }
        assert_eq!(text.matches("ready at noon").count(), 1);
        assert!(!text.contains("invented time"), "{text}");
    };
    check(c.committed());
    let mut journal = fx.store.read_journal(&c.id).unwrap();
    let date = journal
        .iter()
        .find_map(|r| {
            matches!(r.entry, JournalEntry::TaskResult { .. }).then(|| r.ts.rfc3339_seconds())
        })
        .unwrap();
    let mut withdrawal = journal.last().unwrap().clone();
    withdrawal.entry = JournalEntry::ScoutChecked {
        task: TaskId(1),
        sources: vec![],
        dropped: 1,
        withdrawn: true,
    };
    journal.push(withdrawal);
    let replay = crate::QueryProgress::default()
        .print_lines(&journal)
        .join("\n");
    assert!(replay.contains("result withdrawn") && replay.contains("1 dropped"));
    assert!(!replay.contains("ready at noon"));
    assert!(replay.contains("Scouts: 1") && replay.contains("Scouts: 0"));
    fs::remove_file(fx.user.join("live.log")).unwrap();
    let mut resumed = reopen_chat(&fx, c).await;
    resumed.poll_tasks();
    resumed.draw().unwrap();
    check(resumed.committed());
    assert!(has(&resumed.committed(), &date));
    resumed.quit().await;
    assert!(!fx.tasks.exists());
}

#[cfg(debug_assertions)]
pub(crate) async fn stopped_sidekick(
    fx: &Fx,
    retry: bool,
) -> (
    crate::Chat<ratatui::backend::TestBackend>,
    Arc<Supervisor>,
    Arc<HeldProvider>,
) {
    use crate::tests::limit;
    let b = brief(TaskKind::Query, "read the file", &[]);
    let mut script = delegate(&b);
    script.push(end("Checking files\nI can carry on."));
    if retry {
        let start = json!({"action":"start","step":"s2","brief":b});
        let add = json!({"action":"add","text":"check again"});
        script.push(call("p2", "Plan", add));
        script.push(call("d2", "Delegate", start));
    }
    script.extend([end("waiting"), end("done")]);
    let lead = Arc::new(HeldProvider::new(script));
    // The supervisor's router reports one access. Give the lead its own metered
    // client and let only the sidekick use the router, on the plan.
    let side = Arc::new(FakeProvider::new(vec![limit(), limit()]).on_plan());
    let (mut l, sup) = delegating(fx, side.clone(), side, None).await;
    l.deps.provider = lead.clone();
    let mut c = crate::tests::chat_sized(l, 140, 30);
    lead.release();
    lead.release();
    c.send("check the files");
    // The watcher reads the journal before the task rows. A pause between
    // those reads can leave the scout count a poll behind the paused row.
    c.pump_until(|c| {
        let lines = c.committed();
        has(&lines, "Checking files")
            && has(&lines, "→ t1  read the file")
            && c.app.panel.scouts == 0
            && panel_row(c, "t1").is_some_and(|r| r.contains("paused: ChatGPT plan limit reached"))
            && c.live_region().contains("Tab: [b]uy more usage")
    })
    .await;
    (c, sup, lead)
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn a_task_stopped_on_the_plan_raises_the_row_through_the_poll() {
    let fx = fixture();
    let (mut c, _sup, lead) = stopped_sidekick(&fx, false).await;
    assert!(
        !c.app.status_line().contains("1 scout"),
        "{}",
        c.app.status_line()
    );
    lead.release();
    lead.release();
    c.pump_until(|c| has(&c.committed(), "I can carry on."))
        .await;
    assert!(c.live_region().contains("Tab: [b]uy more usage"));
    c.quit().await;
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again() {
    let fx = fixture();
    let (mut c, sup, lead) = stopped_sidekick(&fx, true).await;
    assert!(!sup.plan_stops().closed.is_empty());
    for code in [KeyCode::Tab, KeyCode::Char('b'), KeyCode::Char('t')] {
        c.app.pause();
        c.on_event(key(code));
    }
    assert!(sup.plan_stops().closed.is_empty());
    assert!(c.app.plan_prompt.row().is_none());
    for _ in 0..5 {
        lead.release();
    }
    c.pump_until(|c| {
        panel_row(c, "t2").is_some_and(|r| r.contains("paused: ChatGPT plan limit reached"))
            && c.live_region().contains("Tab: [b]uy more usage")
    })
    .await;
    assert_eq!(sup.plan_stops().seq, 2);
    assert!(panel_row(&mut c, "t1").unwrap().contains("paused:"));
    c.quit().await;
}

#[cfg(debug_assertions)]
fn confirm_key(c: &mut crate::Chat<ratatui::backend::TestBackend>) {
    for code in [
        KeyCode::Tab,
        KeyCode::Char('k'),
        KeyCode::Char('y'),
        KeyCode::Enter,
    ] {
        c.app.pause();
        c.on_event(key(code));
        c.draw().unwrap();
    }
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn a_refused_key_choice_says_why_and_keeps_the_lead_paused() {
    use crate::tests::limit;
    use fusor_protocol::ProviderId::OpenAi;
    use fusor_protocol::journal::PlanCause::PlanLimit;
    use std::{io::Write, os::unix::fs::PermissionsExt};

    enum Refusal {
        Metered,
        Unpriced,
        Journal,
    }
    use Refusal::*;
    for (case, why) in [
        (Metered, "OpenAI requests already use an API key"),
        (Unpriced, "no price for the OpenAI sidekick model"),
        (
            Journal,
            "the journal write failed and the supervisor stopped",
        ),
    ] {
        let fx = fixture();
        let lead = Arc::new(FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan());
        let paid = Arc::new(FakeProvider::default().with_id(OpenAi));
        // Force mismatches that the normal offer check rules out.
        let (mut l, sup) =
            delegating_with(&fx, lead.clone(), lead, None, None, |deps| match case {
                Metered => deps.providers = Providers::new().with(paid.clone()),
                Unpriced => deps.sidekick.model.model = "unpriced".into(),
                Journal => {}
            })
            .await;
        let price = l.deps.prices.lookup_ref(&l.cfg.model).unwrap().clone();
        l.deps.prices.models.insert("openai:unpriced".into(), price);
        l.plan_hooks = Some(crate::PlanHooks::new(
            Arc::new(|| None),
            Some(Arc::new(move || Ok(paid.clone()))),
        ));
        let mut c = crate::tests::chat(l);
        c.send("start");
        c.pump_until(|c| c.app.plan_prompt.lead_paused() == Some(PlanLimit))
            .await;
        let before = journal(&fx, &sup);
        if matches!(case, Journal) {
            let path = fx.store.log_path(&c.id).with_file_name("journal.jsonl");
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"x")
                .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
        }
        confirm_key(&mut c);
        assert_eq!(
            c.app.notice,
            Some(format!("Could not switch to your API key: {why}."))
        );
        assert_eq!(c.app.plan_prompt.lead_paused(), Some(PlanLimit));
        assert!(c.app.ctl.as_ref().unwrap().openai_key.is_none());
        assert_eq!(journal(&fx, &sup), before);
        c.app.pause();
        c.quit().await;
    }
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn the_key_choice_moves_new_delegation_and_a_paused_lead() {
    use crate::tests::limit;
    use ProviderId::OpenAi;
    use fusor_protocol::journal::{PlanAnswer::UseKey, PlanCause::PlanLimit};

    let fx = fixture();
    let b = brief(TaskKind::Query, "find the readme", &[]);
    let mut script = delegate(&b);
    script.push(limit());
    let lead = Arc::new(FakeProvider::new(script).with_id(OpenAi).on_plan());
    let side = Arc::new(FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan());
    let (mut l, sup) = delegating(&fx, lead.clone(), side.clone(), None).await;
    let add = json!({"action":"add","text":"check again"});
    let start = json!({"action":"start","step":"s2","brief":b});
    let paid = Arc::new(
        FakeProvider::new(vec![
            call("p2", "Plan", add),
            call("d2", "Delegate", start),
            end("looking"),
            end("found"),
        ])
        .with_id(OpenAi),
    );
    let next =
        Arc::new(FakeProvider::new(vec![call("r", "Report", report("done"))]).with_id(OpenAi));
    let client = Arc::new(Router {
        lead: paid.clone(),
        sidekick: next.clone(),
    });
    l.plan_hooks = Some(crate::PlanHooks::new(
        Arc::new(|| None),
        Some(Arc::new(move || Ok(client.clone()))),
    ));
    let mut c = crate::tests::chat_sized(l, 160, 30);
    c.send("check the files");
    c.pump_until(|c| {
        c.app.plan_prompt.lead_paused() == Some(PlanLimit)
            && panel_row(c, "t1").is_some_and(|r| r.contains("paused: ChatGPT plan limit reached"))
            && c.live_region().contains("[k] use my API key")
    })
    .await;
    confirm_key(&mut c);
    c.pump_until(|c| panel_row(c, "t2").is_some_and(|r| r.contains("delivered")))
        .await;
    assert!(
        journal(&fx, &sup).contains(&JournalEntry::PlanAccessAnswer {
            cause: PlanLimit,
            answer: UseKey,
        })
    );
    assert!(has(
        &c.committed(),
        "Task t1 stays paused. The lead may cancel it and delegate again."
    ));
    assert_eq!(
        sup.run_report().paused,
        [(TaskId(1), ErrorClass::PlanLimit)]
    );
    assert_eq!(lead.requests().len(), 3);
    assert_eq!(side.requests().len(), 1);
    assert!(paid.requests().len() >= 2);
    assert_eq!(next.requests().len(), 1);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_message_mid_run_is_journalled_and_reaches_the_lead() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    lead.extend([end("t1 is looking"), end("noted"), end("t1 done")]);
    let lead = Arc::new(FakeProvider::new(lead));
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, sup) = delegating(&fx, lead.clone(), sidekick.clone(), None).await;
    let mut c = chat(l);
    c.send("find the readme");
    // The lead has ended its turn while t1 runs: the person may type.
    c.pump_until(|c| {
        has(&c.committed(), "t1 is looking")
            && !c.app.busy
            && panel_row(c, "t1").is_some_and(|r| r.contains("running"))
    })
    .await;
    let before = lead.requests().len();
    c.send("also check docs/");
    c.pump_until(|c| has(&c.committed(), "noted") && !c.app.busy)
        .await;
    let reqs = lead.requests();
    assert_eq!(
        reqs.len(),
        before + 1,
        "the message resumed the lead at once"
    );
    let sent = request_text(&reqs[before]);
    assert_eq!(sent.matches("also check docs/").count(), 1, "{sent}");
    // Journalled once, through the supervisor.
    let journalled = journal(&fx, &sup)
        .iter()
        .filter(|e| matches!(e, JournalEntry::HumanMessage { text } if text == "also check docs/"))
        .count();
    assert_eq!(journalled, 1);
    assert!(has(&c.committed(), "› also check docs/"), "{}", c.screen());
    sidekick.release();
    c.pump_until(|c| has(&c.committed(), "t1 done") && !c.app.busy)
        .await;
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attended_landing_applies_while_the_lead_waits() {
    let fx = fixture();
    let b = brief(TaskKind::Edit, "write done.txt", &["test -f done.txt"]);
    let mut lead = delegate(&b);
    lead.extend([
        end("waiting for t1"),
        call(
            "r1",
            "TaskReview",
            json!({"action": "accept", "task": "t1"}),
        ),
        end("waiting for the merge"),
        end("t1 is in your tree"),
    ]);
    let sidekick = Arc::new(FakeProvider::new(vec![
        call("k1", "Bash", json!({"command": "make --version"})),
        call(
            "k2",
            "Write",
            json!({"file_path": "done.txt", "content": "done\n"}),
        ),
        call("k3", "Report", report("wrote done.txt")),
    ]));
    let (l, sup) = delegating(&fx, Arc::new(FakeProvider::new(lead)), sidekick, None).await;
    let mut c = chat(l);
    // A slow machine is no reason to call this queue stuck.
    c.journal.as_mut().unwrap().progress.patience =
        crate::delegation::Patience(std::time::Duration::MAX);
    c.send("write done.txt please");
    // The sidekick's command asks the person, naming the task and its model, with the
    // choice of scope.
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(shown.contains("t1 · Haiku 5.5"), "{shown}");
    assert!(
        shown.contains("stop asking about this command. You choose where."),
        "{shown}"
    );
    assert!(shown.contains("make --version"), "{shown}");
    c.on_event(key(KeyCode::Char('a')));
    c.draw().unwrap();
    assert!(c.live_region().contains("❯ in t1 only"));
    c.on_event(key(KeyCode::Enter));
    // Merged and landed while the lead waits at the end of its turn.
    c.pump_until(|c| {
        let lines = c.committed();
        has(&lines, "t1 is in your tree")
            && has(&lines, "✓ t1  L1 applied in your folder")
            && !c.app.busy
    })
    .await;
    assert_eq!(
        fs::read_to_string(fx.user.join("done.txt")).unwrap(),
        "done\n"
    );
    let lines = c.committed();
    for expected in [
        "  Planned 1 step",
        "→ t1  write done.txt",
        "✓ t1  Done, checked and accepted by the lead",
        "✓ t1  Merged in Fusor's private copy",
    ] {
        assert_eq!(
            lines.iter().filter(|s| s.contains(expected)).count(),
            1,
            "{expected} in {lines:#?}"
        );
    }
    assert!(!has(&lines, "Queued L1 for your folder"), "{lines:#?}");
    // The earlier approval was for a command.
    assert!(!has(&lines, "You said yes: merged"), "{lines:#?}");
    assert!(
        has(&lines, "✓ t1  L1 applied in your folder"),
        "{}",
        c.screen()
    );
    assert!(
        has(&lines, "allowed, and not asked again in t1"),
        "{}",
        c.screen()
    );
    let r = panel_row(&mut c, "t1").unwrap();
    assert!(r.contains("merged"), "{r}");
    assert!(
        journal(&fx, &sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::Landed { .. }))
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bell_rings_when_a_task_finishes() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    lead.extend([end("t1 is looking"), end("t1 found it")]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("find the readme");
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("running")))
        .await;
    assert!(!c.app.bell);
    // The person has been away from the keys.
    c.app.away();
    sidekick.release();
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("delivered")))
        .await;
    assert!(c.app.bell, "{}", c.screen());
    c.idle().await;
    c.quit().await;
}

/// The lead's session ends on `--max-turns` while a sidekick works: before the chat closes,
/// the supervisor ends the run as `-p` does, parking the task, and the chat reports it.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_parks_live_tasks_before_the_chat_closes() {
    let fx = fixture();
    let lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("README.md says hello"),
    )]));
    let (mut l, sup) = delegating(&fx, Arc::new(FakeProvider::new(lead)), sidekick, None).await;
    // The lead plans and delegates; its next turn is past the limit, while the sidekick is
    // held mid-request.
    l.cfg.max_turns = Some(2);
    let mut c = chat(l);
    c.send("where is the readme?");
    let ended = run_to_end(c).await;
    assert_eq!(ended.outcome, Some(TurnOutcome::MaxTurns));
    let report = ended.report.expect("the supervisor ended the run");
    assert_eq!(report.parked, [TaskId(1)]);
    assert!(
        journal(&fx, &sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::Parked { task, .. } if *task == TaskId(1))),
        "{:?}",
        journal(&fx, &sup)
    );
}

/// Quitting keeps today's end: the run is not ended for the person (Task 22 decides that).
#[tokio::test(flavor = "multi_thread")]
async fn quitting_leaves_the_run_as_it_is() {
    let fx = fixture();
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(vec![end("hi")])),
        Arc::new(FakeProvider::new(vec![])),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("hello");
    c.idle().await;
    assert!(c.quit().await.report.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_messages_reach_the_lead_after_an_interrupt_with_delegation() {
    let fx = fixture();
    let lead = Arc::new(HeldProvider::new(vec![
        end("a long answer\nthat goes on"),
        end("got the extra"),
    ]));
    let (l, _sup) = delegating(&fx, lead.clone(), Arc::new(FakeProvider::new(vec![])), None).await;
    let mut c = chat(l);
    c.send("start");
    c.pump_until(|c| c.screen().contains("a long answer")).await;
    c.send("and this too");
    assert_eq!(c.app.queued(), ["and this too"]);
    c.on_event(key(KeyCode::Esc));
    // Not taken back: it reaches the lead after the interrupt (Ruling T7).
    lead.release();
    lead.release();
    c.pump_until(|c| has(&c.committed(), "got the extra") && !c.app.busy)
        .await;
    assert!(c.app.editor.is_empty(), "{:?}", c.app.editor.text());
    let reqs = lead.requests();
    assert_eq!(reqs.len(), 2);
    let second = request_text(&reqs[1]);
    assert_eq!(second.matches("and this too").count(), 1, "{second}");
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_waits_for_the_person_before_task_results_restart_the_lead() {
    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("thinking it over\nat length"), end("saw both")]);
    let lead = Arc::new(HeldProvider::new(script));
    // The Plan and Delegate requests go straight through; the answer after them is held.
    lead.release();
    lead.release();
    let sidekick = Arc::new(FakeProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, sup) = delegating(&fx, lead.clone(), sidekick, None).await;
    let mut c = chat(l);
    c.send("find the readme");
    c.pump_until(|c| c.screen().contains("thinking it over"))
        .await;
    // t1's result waits for the lead.
    wait_until("t1 delivery", || {
        sup.task_state(TaskId(1)) == Some(TaskState::Delivered)
    })
    .await;
    c.on_event(key(KeyCode::Esc));
    c.pump_until(|c| !c.app.busy).await;
    // Observe the full window after the interrupt, still processing live events.
    let stopped = std::time::Instant::now();
    c.pump_until(|c| {
        assert_eq!(lead.requests().len(), 3);
        assert!(!c.app.busy);
        stopped.elapsed() >= Duration::from_millis(200)
    })
    .await;
    lead.release();
    c.send("go on");
    c.pump_until(|c| has(&c.committed(), "saw both") && !c.app.busy)
        .await;
    let last = request_text(&lead.requests()[3]);
    assert!(last.contains("go on") && last.contains("t1"), "{last}");
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_supervisor_refuses_goes_back_to_the_editor() {
    let fx = fixture();
    let secret = ["fake-known-", "value-77aa01c3"].concat();
    let scanner = Arc::new(Scanner::new(KnownSecrets::from_env(
        &BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
        &[],
    )));
    let lead = Arc::new(FakeProvider::new(vec![end("first"), end("second")]));
    let (l, _sup) = delegating(
        &fx,
        lead.clone(),
        Arc::new(FakeProvider::new(vec![])),
        Some(scanner),
    )
    .await;
    let mut c = chat(l);
    c.send("hello");
    c.idle().await;
    // The app has no scanner here, so the supervisor is the one that refuses.
    let typed = format!("use {secret}");
    c.send(&typed);
    c.pump_until(|c| c.app.notice.is_some()).await;
    c.pump_until(|c| !c.app.busy).await;
    assert_eq!(c.app.editor.text(), typed);
    let notice = c.app.notice.clone().unwrap();
    assert!(
        notice.contains("not sent") && notice.contains("MY_SECRET_TOKEN"),
        "{notice}"
    );
    assert_eq!(lead.requests().len(), 1);
    // The person can go on.
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.send("never mind");
    c.pump_until(|c| has(&c.committed(), "second") && !c.app.busy)
        .await;
    c.quit().await;
}

// ---- delegation with the markdown answer and the diffs ----

pub(crate) fn sidekick_req(root: &Path, tool: &str, input: Value) -> fusor_agent::ApprovalRequest {
    fusor_agent::ApprovalRequest {
        details: fusor_agent::ApprovalDetails {
            coverage: if tool == "Bash" {
                fusor_agent::ApprovalCoverage::All
            } else {
                Default::default()
            },
            ..Default::default()
        },
        tool: tool.into(),
        input,
        cwd: root.to_path_buf(),
        reason: "it changes files".into(),
        asker: fusor_agent::Asker::Sidekick {
            task: TaskId(1),
            model: SIDEKICK.into(),
        },
        class: fusor_protocol::AskClass::Person,
    }
}

/// The committed rows' text, and whether each is drawn as highlighted code.
fn committed_code(a: &mut crate::app::App) -> Vec<(String, bool)> {
    a.transcript
        .take_pending()
        .into_iter()
        .map(|r| {
            let code = r
                .line
                .as_ref()
                .is_some_and(|l| l.spans.iter().any(|s| s.style.fg.is_some()));
            (r.text, code)
        })
        .collect()
}

/// A task's journal note and a sidekick's prompt arrive while the lead is half way through
/// a line of a code block: they go in above it, and the line and its block go on whole.
#[test]
fn task_notes_and_a_sidekick_prompt_leave_the_lead_s_line_whole() {
    let e = env();
    fs::write(e.root.join("a.txt"), "old\n").unwrap();
    let (mut a, _rx) = bare_app(&e, true);
    a.set_colours(true, true, false);
    a.on_live(fusor_agent::LiveEvent::TextDelta(
        "```rust\nlet half".into(),
    ));
    a.on_tasks(vec![], vec!["merged · t1 into the session".into()]);
    let (tx, _waiter) = tokio::sync::oneshot::channel();
    let edit = json!({"file_path": "a.txt", "old_string": "old", "new_string": "new"});
    a.on_request(sidekick_req(&e.root, "Edit", edit), tx);
    a.announce_prompt(80, false);
    a.on_live(fusor_agent::LiveEvent::TextDelta(
        " line\nlet next\n```\n".into(),
    ));
    a.on_live(fusor_agent::LiveEvent::BlockDone);
    let rows = committed_code(&mut a);
    let at = rows
        .iter()
        .position(|(t, _)| t == "  let half line")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[at].1, "{rows:#?}");
    assert_eq!(rows[at + 1], ("  let next".to_owned(), true), "{rows:#?}");
    let before = |s: &str| rows[..at].iter().any(|(t, _)| t.contains(s));
    assert!(before("  merged · t1"), "{rows:#?}");
    assert!(
        before("  a.txt  +1 -1") && !before("asks to run Edit"),
        "{rows:#?}"
    );
    assert!(rows[..at].iter().any(|(t, _)| t == "  1 +new"), "{rows:#?}");
}

/// A sidekick's prompt for an `Edit` or an `apply_patch` shows the diff the lead's would,
/// against the file in the asker's own folder.
#[test]
fn a_sidekick_prompt_shows_the_same_diff_as_the_lead_s() {
    let e = env();
    fs::write(e.root.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    let styled = |rows: Vec<crate::transcript::Row>| -> Vec<(String, bool)> {
        rows.into_iter()
            .map(|r| (r.text, r.line.is_some()))
            .collect()
    };
    for (tool, input) in [
        (
            "Edit",
            json!({"file_path": "a.rs", "old_string": "fn b() {}", "new_string": "fn c() {}"}),
        ),
        (
            "apply_patch",
            json!({"type": "update_file", "path": "a.rs", "diff": "@@\n fn a() {}\n-fn b() {}\n+fn c() {}\n"}),
        ),
    ] {
        let side = sidekick_req(&e.root, tool, input.clone());
        let lead = fusor_agent::ApprovalRequest {
            asker: fusor_agent::Asker::Lead,
            ..side.clone()
        };
        let side =
            styled(crate::diff::for_request(&side, &crate::palette::Palette::default()).rows);
        assert!(
            side.iter().any(|(t, _)| t.contains("+fn c() {}")),
            "{tool}: {side:#?}"
        );
        // Every diff line is a styled row of its own.
        assert!(side.iter().all(|(_, s)| *s), "{tool}: {side:#?}");
        assert_eq!(
            side,
            styled(crate::diff::for_request(&lead, &crate::palette::Palette::default()).rows),
            "{tool}"
        );
    }
}

/// Draw the inline viewport on a terminal of the given size.
fn layout(cols: u16, rows: u16) -> impl FnMut(&crate::app::App) -> Vec<String> {
    move |a| {
        let area = ratatui::layout::Rect::new(0, 0, cols, rows);
        let height =
            crate::render::approval_height(a, area).unwrap_or_else(|| crate::live_height(rows, a));
        let mut term =
            crate::inline_terminal(ratatui::backend::TestBackend::new(cols, rows), height).unwrap();
        term.draw(|f| crate::render::render(a, f)).unwrap();
        let buf = term.backend().buffer();
        // The viewport is the terminal's top rows.
        (0..height.min(rows))
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }
}

#[test]
fn a_narrow_terminal_keeps_the_quit_choices_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    for (height, tasks) in [(8, 1), (14, 6)] {
        a.on_tasks(
            (1..=tasks).map(|id| row(id, TaskState::Running)).collect(),
            vec![],
        );
        type_and(&mut a, "/quit", KeyCode::Enter);
        let s = layout(30, height)(&a);
        for part in [
            "still running",
            "› Park and quit",
            "Wait",
            "Cancel the tasks",
            "Quit?",
        ] {
            assert!(has(&s, part), "{part} missing in {s:?}");
        }
        a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
}

#[test]
fn a_wrapped_sidekick_heading_leaves_the_command_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    a.on_request(
        sidekick_req(
            Path::new("/repo"),
            "Bash",
            json!({"command": "touch marker"}),
        ),
        tx,
    );
    // The task and answers need more than the old six rows. Keep the
    // command in both compact views and the folder on the full card.
    for (height, detail) in [
        (16, "Folder  /repo"),
        (8, "shown in full above"),
        (7, "shown in full above"),
    ] {
        let s = layout(30, height)(&a);
        for part in [
            "The sidekick on t1",
            "touch marker",
            detail,
            "▌ y yes, once",
        ] {
            assert!(has(&s, part), "{part} missing in {s:?}");
        }
    }
}

#[test]
fn the_quit_dialog_keeps_its_selected_choice_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    a.on_tasks(
        (1..=8).map(|i| row(i, TaskState::Running)).collect(),
        vec![],
    );
    type_and(&mut a, "/quit", KeyCode::Enter);
    // A three-line draft costs two list rows, and a shorter viewport one.
    let labels = ["Park and quit", "Wait", "Cancel the tasks"];
    for (hidden, mode, draft) in [
        (3, PermissionMode::Auto, ""),
        (3, PermissionMode::Default, ""),
        (5, PermissionMode::Default, "a\nb\nc"),
        (5, PermissionMode::Auto, "a\nb\nc"),
    ] {
        a.status.mode = mode;
        a.editor.set(draft);
        for choice in labels {
            for (rows, hidden) in [(24, hidden), (16, hidden + 1)] {
                let s = layout(80, rows)(&a);
                let all = s.join("\n");
                assert!(has(&s, &format!("… {hidden} more")), "{all}");
                assert!(has(&s, &format!("› {choice}")), "{all}");
                assert!(has(&s, "8 tasks are still running"), "{all}");
                for label in labels {
                    assert!(has(&s, label), "{all}");
                }
            }
            a.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
    }
    // A short terminal could give every remaining row to the panel.
    let s = layout(80, 8)(&a);
    assert!(has(&s, "› Park and quit"), "{}", s.join("\n"));
}

/// The terminal has only ten rows. A short command
/// must still be readable while answering, with the full card in scrollback.
#[tokio::test]
async fn a_short_terminal_with_a_full_panel_keeps_the_approval_command() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.term = crate::inline_terminal(
        ratatui::backend::TestBackend::new(120, 10),
        crate::live_height(10, &c.app),
    )
    .unwrap();
    c.app.on_tasks(full_panel(), vec![]);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    // Even the packed answers fit above one task row with a short reason.
    // Make the reason long enough to require the full card in scrollback.
    let mut request = sidekick_req(&e.root, "Bash", json!({"command": "touch marker"}));
    request.reason = format!("{}end of reason", "check this command first. ".repeat(30));
    c.app.on_request(request, tx);
    c.draw().unwrap();
    let committed = c.committed();
    let live = c.live_region();
    assert!(
        has(&committed, "touch marker") && has(&committed, "end of reason"),
        "{committed:?}\n{live}"
    );
    assert!(live.contains("shown in full above"), "{live}");
    assert!(
        live.contains("touch marker") && live.contains("▌ y yes"),
        "{live}"
    );
    c.app.approvals.clear();
    c.quit().await;
}

/// The live region with everything in it at once on an 80x24 terminal: a full panel, a
/// running tool row, a half-streamed answer, a held landing's row, a two-row status line and
/// a four-line draft, then the command popup, then a sidekick's prompt for an edit. The
/// editor, then the prompt's command and its choices, stay in view.
#[test]
fn a_full_live_region_keeps_the_editor_and_the_prompt_in_view() {
    let mut screen = layout(80, 24);
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    let rows: Vec<TaskRow> = (1..=8).map(|i| row(i, TaskState::Running)).collect();
    a.on_tasks(rows, vec![]);
    a.on_live(fusor_agent::LiveEvent::TextDelta(
        "```rust\nlet half".into(),
    ));
    a.on_live(fusor_agent::LiveEvent::ToolCall {
        ts: fusor_protocol::Timestamp::now(),
        id: "b1".into(),
        name: "Bash".into(),
        input: json!({"command": "cargo test --workspace"}),
        decision: fusor_protocol::Decision::Allow,
        before: None,
        existing: false,
    });
    for (i, l) in ["one", "two", "three", "four"].iter().enumerate() {
        if i > 0 {
            a.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        }
        for ch in l.chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
    }
    // A held landing's row too.
    a.on_landings(vec![fusor_supervisor::landing::LandingInfo {
        id: fusor_protocol::journal::LandingId(1),
        kind: fusor_protocol::journal::LandingKind::Merge {
            task: TaskId(1),
            commit: fusor_protocol::task::GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state: fusor_supervisor::landing::LandingState::Held(
            fusor_protocol::journal::HoldReason::Flagged(vec![]),
        ),
        flags: vec![],
        landed: vec![],
    }]);
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "⋅ Bash cargo test --workspace"), "{all}");
    assert!(has(&s, "… 3 more"), "{all}");
    assert!(has(&s, "Held as L1"), "{all}");
    // The editor scrolls to its cursor's line, above the lower rule and two status rows.
    assert_eq!(a.status_rows(80).len(), 2, "{all}");
    let n = s
        .iter()
        .position(|row| row.starts_with("Default mode"))
        .unwrap()
        - 1;
    assert!(
        s[n + 1].ends_with("No sidekick") && s[n + 1].len() == 80,
        "{all}"
    );
    assert_eq!(n + 2, s.len(), "{all}");
    assert_eq!(s[n - 1], "", "{all}");
    assert_eq!(s[n - 2], "… 3 more", "{all}");
    assert!(s[n - 6].starts_with("⋅ t5"), "{all}");
    assert!(s[n - 7].starts_with("⋅ t4"), "{all}");
    let bottom = n - 8;
    assert_eq!(s[bottom], "─".repeat(80), "{all}");
    assert_eq!(s[bottom - 4], "─".repeat(80), "{all}");
    assert_eq!(
        s[bottom - 6],
        "│ This change is not in your folder yet",
        "{all}"
    );
    assert!(s[bottom - 5].starts_with("│ Held as L1"), "{all}");
    assert!(s[bottom - 5].contains("Tab to answer"), "{all}");
    assert!(
        s[bottom - 1].ends_with("four") && s[bottom - 3].ends_with("two"),
        "{all}"
    );
    // At 16 rows the reclaimed gap makes room for all six task rows.
    let compact = layout(80, 16)(&a);
    assert_eq!(compact[12], "… 3 more", "{compact:?}");
    assert!(compact[1].starts_with("│ Held as L1"), "{compact:?}");
    assert!(compact[1].contains("Tab to answer"), "{compact:?}");
    assert!(compact[7].starts_with("⋅ t4"), "{compact:?}");
    assert!(compact[8].starts_with("⋅ t5"), "{compact:?}");
    // One row shorter, the panel and draft both stay.
    let short = layout(80, 15)(&a);
    assert!(!has(&short, "─"), "{short:?}");
    for text in [
        "⋅ Bash cargo test --workspace",
        "… 3 more",
        "Held as L1",
        "Tab to answer",
        "four",
    ] {
        assert!(has(&short, text), "{short:?}");
    }

    // The command popup: it fills the rows above the input, and the editor stays.
    let draft = a.editor.take();
    a.on_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "/quit"), "{all}");
    assert!(has(&s, "… 3 more"), "{all}");
    assert_eq!(s[n - 9], "› /", "{all}");
    let n = s
        .iter()
        .position(|row| row.starts_with("Default mode"))
        .unwrap()
        - 1;
    assert!(
        s[n + 1].ends_with("No sidekick") && s[n + 1].len() == 80,
        "{all}"
    );
    a.editor.set(&draft);

    let (tx, _waiter) = tokio::sync::oneshot::channel();
    // Even the packed answers and a reduced task list cannot fit beside
    // this path. The compact title must still show the start of the path.
    let file = format!("{}/a.txt", "nested".repeat(240));
    let edit = json!({"file_path": file, "old_string": "old", "new_string": "new"});
    a.on_request(sidekick_req(Path::new("/repo"), "Edit", edit), tx);
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "… 3 more"), "{all}");
    // Its card and diff are written above, but a long diff scrolls the card away: the
    // command stays in the live region too.
    assert!(has(&s, "The sidekick on t1 wants to change"), "{all}");
    assert!(has(&s, "nestednested"), "{all}");
    assert!(has(&s, "(shown in full above)"), "{all}");
    assert!(has(&s, "▌ y yes"), "{all}");
    let n = s
        .iter()
        .position(|row| row.starts_with("Default mode"))
        .unwrap()
        - 1;
    assert!(
        s[n + 1].ends_with("No sidekick") && s[n + 1].len() == 80,
        "{all}"
    );
}

#[test]
fn a_snapshot_shows_counts_while_running_and_never_replays_as_active() {
    let records = [query_record(
        1,
        JournalEntry::SnapshotProgress {
            entries: 4200,
            bytes_read: 7 << 20,
        },
    )];
    let mut progress = crate::QueryProgress::default();
    assert_eq!(
        progress.print_lines(&records),
        ["Preparing a private copy · 4200 entries · 7 MiB read"]
    );
    let mut chat = Vec::new();
    progress.visit(&records, false, false, |_, lines| chat.extend(lines));
    assert_eq!(chat, ["Preparing a private copy · 4200 entries"]);
    progress.visit(&records, false, true, |_, lines| assert!(lines.is_empty()));
}
