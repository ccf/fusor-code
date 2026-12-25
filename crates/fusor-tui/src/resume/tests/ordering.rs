//! Feed the same records to a busy chat and a fresh replay. Keep the result
//! channel under test control so a timer or worker can win the race exactly.
use super::*;
use crate::panel::tests::{Fx, delegating, fixture};
use fusor_agent::LiveEvent;
use fusor_protocol::journal::{JournalEntry, LandingId};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::StepId;
use fusor_store::LiveLock;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

fn check_lines(fx: &Fx, c: &mut crate::Chat<TestBackend>, expected: &[&str]) {
    let log = fx.store.read_log(&c.id).unwrap();
    let notes = crate::panel::JournalCursor::new(fx.store.clone(), c.id).replay();
    let tail = replay(&log, &fx.user, &Scanner::empty(), &c.app.palette(), notes);
    let lines: Vec<_> = tail.into_iter().map(|r| r.text).collect();
    assert_eq!(lines, expected);
    assert_eq!(c.committed(), lines);
}

struct Batch {
    fx: Fx,
    lock: Arc<LiveLock>,
    chat: crate::Chat<TestBackend>,
    tx: mpsc::UnboundedSender<LiveEvent>,
}

impl Batch {
    async fn new() -> Self {
        let fx = fixture();
        let fake = Arc::new(FakeProvider::default());
        let (launch, _) = delegating(&fx, fake.clone(), fake, None).await;
        let lock = launch.deps.session.as_ref().unwrap().lock().clone();
        let mut chat = chat(launch);
        let (tx, rx) = mpsc::unbounded_channel();
        chat.live = rx;
        Self { fx, lock, chat, tx }
    }

    fn journal(&self, entry: JournalEntry) {
        self.fx.store.journal_append(&self.lock, &entry).unwrap();
    }

    fn log(&self, event: LogEvent) -> Timestamp {
        self.fx
            .store
            .append_with_time(&self.lock, &event)
            .unwrap()
            .1
    }

    fn call(&self, name: &str, input: serde_json::Value) {
        let id = "p".to_string();
        let name = name.to_owned();
        let ts = self.log(LogEvent::ToolCall {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
            decision: Decision::Allow,
        });
        self.tx
            .send(LiveEvent::ToolCall {
                ts,
                id,
                name,
                input,
                decision: Decision::Allow,
                before: None,
                existing: false,
            })
            .unwrap();
    }

    fn plan(&self, step: u32, input: serde_json::Value) {
        self.call("Plan", input);
        self.journal(JournalEntry::Plan {
            entry: PlanEntry::Add {
                step: StepId(step),
                text: "new".into(),
                security_sensitive: false,
                lead_owned: false,
            },
        });
    }

    fn result(&self, content: &str) {
        let ts = self.log(LogEvent::ToolResult {
            id: "p".into(),
            content: content.into(),
            pointer: None,
            pointer_source: None,
            skill_activation: None,
            is_error: false,
            duration_ms: 1,
        });
        self.tx
            .send(LiveEvent::ToolResult {
                ts,
                id: "p".into(),
                content: content.into(),
                is_error: false,
            })
            .unwrap();
    }

    fn blocked(&self) {
        self.journal(JournalEntry::TaskMoved {
            task: TaskId(1),
            from: TaskState::Running,
            to: TaskState::LeadDecision,
            event: "ReportBlocked { window: false }".into(),
            attempt: 1,
            elapsed: None,
        });
    }

    fn prompt(&self, prompt: &str) -> Timestamp {
        self.log(LogEvent::HistoryMessage {
            review: None,
            skill_catalog: None,
            message: fusor_protocol::Message {
                role: Role::User,
                content: vec![text(prompt)],
            },
            instructions: None,
            typed: Some(vec![0]),
        })
    }

    async fn check(mut self, expected: &[&str]) {
        let c = &mut self.chat;
        c.drain_before_prompt(crate::Chat::on_live);
        c.poll_tasks();
        c.app.transcript.finish();
        c.draw().unwrap();
        check_lines(&self.fx, c, expected);
        drop(self.tx);
        self.chat.quit().await;
    }
}

const BLOCKED: &str = "→ t1  The sidekick is blocked, waiting for the lead";

#[tokio::test]
async fn incoming_fragments_do_not_extend_the_lookahead() {
    let mut b = Batch::new().await;
    b.blocked();
    let fragment = |s: &str| LiveEvent::TextDelta(s.into());
    b.tx.send(fragment("first ")).unwrap();
    b.tx.send(fragment("answer")).unwrap();
    b.chat.poll_tasks();
    for later in [" more", " still"] {
        let ev = b.chat.live.try_recv().unwrap();
        b.chat.on_live(ev);
        b.tx.send(fragment(later)).unwrap();
    }
    // A draw can drain another batch if the notice is still waiting.
    assert_eq!(b.chat.app.transcript.tail(), "first answer");
    b.chat.draw().unwrap();
    assert_eq!(b.chat.committed(), [BLOCKED]);
    assert!(b.chat.live_region().contains("● first answer"));
    assert_eq!(b.chat.live.len(), 2);
    b.chat.quit().await;
}

#[tokio::test]
async fn a_notice_read_during_lookahead_waits_for_the_newly_queued_turn() {
    let mut b = Batch::new().await;
    let e = env();
    let turn = logged_turn(&e, &quarter_dollar_session(&e).await);
    b.tx.send(LiveEvent::TextDelta("done".into())).unwrap();
    b.tx.send(LiveEvent::BlockDone).unwrap();
    let first = b.chat.live.try_recv().unwrap();
    b.chat.on_live(first);

    // The next turn boundary and prompt were not part of the original queue.
    b.tx.send(LiveEvent::TurnDone {
        ts: b.log(turn),
        usage: Usage::default(),
        cost_usd: Decimal::ZERO,
    })
    .unwrap();
    b.tx.send(LiveEvent::Paused(fusor_agent::Pause::EndTurn))
        .unwrap();
    b.tx.send(LiveEvent::HumanSent {
        ts: b.prompt("next"),
        texts: vec!["next".into()],
    })
    .unwrap();
    b.blocked();
    b.chat.poll_tasks();
    b.check(&["● done", "", "✦ Done", "", "› next", "", BLOCKED])
        .await;
}

#[tokio::test]
async fn a_complete_queued_reply_follows_even_an_unpolled_task_move() {
    let e = env();
    let turn = logged_turn(&e, &quarter_dollar_session(&e).await);
    let b = Batch::new().await;
    b.blocked();
    let ts = b.log(turn);
    b.tx.send(LiveEvent::TextDelta("done".into())).unwrap();
    b.tx.send(LiveEvent::BlockDone).unwrap();
    b.tx.send(LiveEvent::SpendChanged).unwrap();
    b.tx.send(LiveEvent::TurnDone {
        ts,
        usage: Usage::default(),
        cost_usd: Decimal::ZERO,
    })
    .unwrap();
    b.tx.send(LiveEvent::Paused(fusor_agent::Pause::EndTurn))
        .unwrap();
    b.check(&[BLOCKED, "", "● done", "", "✦ Done"]).await;
}

#[tokio::test]
async fn a_released_answer_precedes_a_later_move_even_at_the_end_of_the_queue() {
    let mut b = Batch::new().await;
    let e = env();
    let ts = b.log(logged_turn(&e, &quarter_dollar_session(&e).await));
    b.tx.send(LiveEvent::Released {
        ts,
        text: "done".into(),
    })
    .unwrap();
    b.tx.send(LiveEvent::BlockDone).unwrap();
    b.tx.send(LiveEvent::Paused(fusor_agent::Pause::EndTurn))
        .unwrap();
    b.blocked();
    b.chat.poll_tasks();
    b.check(&["● done", "", "✦ Done", "", BLOCKED]).await;
}

#[tokio::test]
async fn an_ordinary_result_polls_for_an_earlier_task_move() {
    let mut b = Batch::new().await;
    b.call("Bash", json!({"command":"echo done"}));
    b.chat.drain_before_prompt(crate::Chat::on_live);
    b.chat.poll_tasks();
    b.blocked();
    b.result("done");
    b.chat.drain_before_prompt(crate::Chat::on_live);
    b.chat.draw().unwrap();
    let rows = b.chat.committed();
    assert_eq!(rows.first().map(String::as_str), Some(BLOCKED), "{rows:?}");
    assert!(rows[2] == "✓ Bash echo done", "{rows:?}");
    assert_eq!(rows[3], "    done");
    b.chat.quit().await;
}

#[tokio::test]
async fn a_replacement_before_the_first_completed_turn_orders_both_task_moves() {
    // The first request was interrupted. No turn or result precedes the replacement.
    for poll in [false, true] {
        let mut b = Batch::new().await;
        b.prompt("start");
        b.chat.app.transcript.user("start");
        b.blocked();
        let ts = b.prompt("replacement");
        b.tx.send(LiveEvent::HumanSent {
            texts: vec!["replacement".into()],
            ts,
        })
        .unwrap();
        b.blocked();
        if poll {
            b.chat.poll_tasks();
        }
        b.check(&["› start", "", BLOCKED, "", "› replacement", "", BLOCKED])
            .await;
    }
}

#[tokio::test]
async fn a_draw_shows_the_held_notice_even_with_lead_events_queued() {
    use fusor_protocol::journal::HoldReason;
    let mut b = Batch::new().await;
    b.plan(1, json!({"action":"add","text":"new"}));
    b.result("added s1");
    b.journal(JournalEntry::LandingHeld {
        landing: LandingId(1),
        reason: HoldReason::Requested,
        stage_kept: None,
    });
    b.tx.send(LiveEvent::SpendChanged).unwrap();
    b.chat.poll_tasks();
    b.chat.draw().unwrap();
    assert_eq!(
        b.chat.committed(),
        ["  Planned 1 step", "? L1 held: held as requested"]
    );
    b.chat.quit().await;
}

#[tokio::test]
async fn a_missing_sent_echo_cannot_hold_later_notices() {
    let mut b = Batch::new().await;
    b.plan(1, json!({"action":"add","text":"new"}));
    b.result("added s1");
    b.chat.drain_before_prompt(crate::Chat::on_live);
    // A failure writing the skill's system message ends the session before HumanSent.
    b.prompt("/skill");
    b.blocked();
    assert!(b.chat.live.is_empty());
    b.chat.poll_tasks();
    b.chat.draw().unwrap();
    assert_eq!(b.chat.committed(), ["  Planned 1 step", BLOCKED]);
    b.chat.quit().await;
}

#[tokio::test]
async fn a_queued_result_keeps_its_place_when_the_log_is_unavailable() {
    let mut b = Batch::new().await;
    b.plan(1, json!({"action":"add","text":"new"}));
    b.result("added s1");
    b.blocked();
    let path = b.fx.store.log_path(&b.chat.id);
    let saved = path.with_extension("saved");
    std::fs::rename(&path, &saved).unwrap();
    b.chat.poll_tasks();
    std::fs::rename(saved, path).unwrap();
    b.check(&["  Planned 1 step", BLOCKED]).await;
}

fn withdraw(b: &Batch) {
    let task = TaskId(1);
    b.journal(JournalEntry::ScoutChecked {
        task,
        sources: vec![],
        dropped: 1,
        withdrawn: true,
    })
}

fn report(b: &Batch) {
    let task = TaskId(1);
    b.journal(JournalEntry::ScoutChecked {
        task,
        withdrawn: false,
        dropped: 0,
        sources: vec![
            serde_json::from_value(json!({
                "id":"t1a1e1", "source":"hidden source", "time":Timestamp::now(),
                "body":{"sha256":"a".repeat(64),"len":5}, "start_line":1, "end_line":1,
                "cut_after":[], "omissions":[], "stale":false
            }))
            .unwrap(),
        ],
    });
    b.journal(JournalEntry::TaskResult {
        task,
        result: serde_json::from_value(json!({
            "task_id":task, "plan_ref":{"step":"s1","version":1}, "status":"blocked",
            "checks":{}, "flags":[],
            "review":{"diffstat":[],"hunks":[],"omitted":[],"full":true,"sampled":false,"logs":{}},
            "report":{"claimed_status":"blocked","open_questions":[], "notes":"hidden notes",
                      "findings":[{"path":"t1a1e1","start_line":1,"end_line":1,"quote":"hidden quote"}]}
        })).unwrap(),
    });
}

#[tokio::test]
async fn a_scout_stop_hides_the_queued_report_before_the_withdrawal_is_written() {
    for (to, event, outcome) in [
        (TaskState::Cancelled, "Cancel", "✗ t1  Cancelled"),
        (
            TaskState::Abandoned,
            "GiveUp",
            "✗ t1  The lead gave up the task",
        ),
    ] {
        let mut b = Batch::new().await;
        b.blocked();
        report(&b);
        b.chat.poll_tasks();
        assert!(b.chat.app.transcript.has_evidence());
        b.journal(JournalEntry::TaskMoved {
            task: TaskId(1),
            from: TaskState::LeadDecision,
            to,
            event: event.into(),
            attempt: 1,
            elapsed: None,
        });
        // The pre-draw read ends between TaskMoved and ScoutChecked.
        b.chat.draw().unwrap();
        let rows = b.chat.committed();
        assert!(!has(&rows, "hidden"), "{rows:?}");
        let records = b.fx.store.read_journal(&b.chat.id).unwrap();
        let printed = crate::QueryProgress::default().print_lines(&records);
        assert!(has(&printed, "hidden quote"), "{printed:?}");
        b.check(&[BLOCKED, outcome]).await;
    }
}

#[tokio::test]
async fn a_resize_rechecks_evidence_before_an_immediate_replay() {
    let mut b = Batch::new().await;
    report(&b);
    b.chat.poll_tasks();
    b.chat.draw().unwrap();
    assert!(has(&b.chat.committed(), "hidden quote"));
    b.chat.term.backend_mut().resize(70, 24);
    withdraw(&b);
    b.chat.app.transcript.user("next");
    b.chat.draw().unwrap();
    let rows: Vec<_> = b.chat.recent.iter().map(|r| r.text.as_str()).collect();
    assert!(rows.iter().all(|s| !s.contains("hidden")), "{rows:?}");
    assert!(
        rows.iter().any(|s| s.contains("result withdrawn")),
        "{rows:?}"
    );
    b.chat.quit().await;
}

#[tokio::test]
async fn a_failed_journal_check_withholds_pending_evidence_until_a_retry() {
    use std::io::Write;
    let mut b = Batch::new().await;
    report(&b);
    b.chat.poll_tasks();
    assert!(b.chat.app.transcript.has_evidence());
    let path =
        b.fx.store
            .log_path(&b.chat.id)
            .with_file_name("journal.jsonl");
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let end = file.metadata().unwrap().len();
    writeln!(file, "{{}}").unwrap();
    assert!(b.fx.store.read_journal(&b.chat.id).is_err());
    b.chat.draw().unwrap();
    assert!(b.chat.committed().is_empty());
    assert!(b.chat.app.transcript.has_evidence());
    file.set_len(end).unwrap();
    withdraw(&b);
    b.check(&["  Scout · t1 · result withdrawn · 1 dropped"])
        .await;
}

#[tokio::test]
async fn a_failed_resize_replay_check_retries_only_the_evidence() {
    use std::io::Write;
    use std::time::Instant;

    let mut b = Batch::new().await;
    b.chat.app.transcript.user("earlier");
    report(&b);
    b.chat.poll_tasks();
    b.chat.draw().unwrap();
    assert!(has(&b.chat.committed(), "hidden quote"));
    b.chat.term.backend_mut().resize(70, 30);
    b.chat.draw().unwrap();
    let before = b.chat.committed().len();
    *b.chat.replay_at.as_mut().unwrap() = Instant::now() + crate::tests::WAIT_LIMIT;

    let path =
        b.fx.store
            .log_path(&b.chat.id)
            .with_file_name("journal.jsonl");
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let end = file.metadata().unwrap().len();
    writeln!(file, "{{}}").unwrap();
    b.chat.send("/status");
    let shown = &b.chat.committed()[before..];
    assert!(
        has(shown, "› /status") && !has(shown, "hidden"),
        "{shown:?}"
    );

    file.set_len(end).unwrap();
    if let Some(at) = &mut b.chat.replay_at {
        *at = Instant::now();
    }
    b.chat.draw().unwrap();
    let shown = &b.chat.committed()[before..];
    for marker in [
        "› earlier",
        "› /status",
        "hidden quote",
        "hidden source",
        "hidden notes",
    ] {
        assert_eq!(
            shown.iter().filter(|s| s.contains(marker)).count(),
            1,
            "{marker}: {shown:?}"
        );
    }
    b.chat.quit().await;
}

#[tokio::test]
async fn the_final_poll_flushes_a_cancel_without_a_following_reason() {
    let mut b = Batch::new().await;
    b.journal(JournalEntry::TaskMoved {
        task: TaskId(1),
        from: TaskState::Running,
        to: TaskState::Cancelled,
        event: "Cancel".into(),
        attempt: 1,
        elapsed: None,
    });
    b.chat.final_poll();
    assert_eq!(
        crate::tests::rows(&b.chat.shutdown_rows(70)),
        ["✗ t1  Cancelled"]
    );
    b.chat.quit().await;
}

#[tokio::test]
async fn shutdown_after_a_missed_resize_filters_withdrawn_rows() {
    let mut b = Batch::new().await;
    report(&b);
    b.chat.poll_tasks();
    assert!(b.chat.app.transcript.has_evidence());
    b.chat.term.backend_mut().resize(70, 24);
    withdraw(&b);
    b.chat.final_poll();
    let rows = crate::tests::rows(&b.chat.shutdown_rows(70));
    assert_eq!(rows, ["  Scout · t1 · result withdrawn · 1 dropped"]);
    b.chat.quit().await;
}

#[tokio::test]
async fn withdrawn_evidence_across_a_plan_change_matches_replay() {
    for (withdrawal_first, poll_between) in
        [(false, false), (true, false), (true, true), (false, true)]
    {
        let mut b = Batch::new().await;
        if withdrawal_first {
            withdraw(&b)
        } else {
            report(&b)
        }
        if poll_between {
            b.chat.poll_tasks();
        }
        b.plan(2, json!({"action":"add","text":"new"}));
        b.result("added s2");
        if withdrawal_first {
            report(&b)
        } else {
            withdraw(&b)
        }
        if poll_between && !withdrawal_first {
            // The withdrawal is now committed. A redraw can beat the timer.
            b.chat.draw().unwrap();
        }
        b.chat.poll_tasks();
        let mut rows = [
            "  Planned 1 step",
            "  Scout · t1 · result withdrawn · 1 dropped",
        ];
        if withdrawal_first {
            rows.reverse();
        }
        b.check(&rows).await;
    }
}

#[tokio::test]
async fn a_replacement_and_its_task_move_match_replay() {
    let b = Batch::new().await;
    b.plan(
        2,
        json!({"action":"supersede","step":"s1","text":"new","reason":"scope changed"}),
    );
    b.journal(JournalEntry::Plan {
        entry: PlanEntry::Supersede {
            step: StepId(1),
            by: Some(StepId(2)),
            reason: "scope changed".into(),
        },
    });
    b.journal(JournalEntry::TaskMoved {
        task: TaskId(1),
        from: TaskState::Review,
        to: TaskState::LeadDecision,
        event: "Superseded".into(),
        attempt: 1,
        elapsed: None,
    });
    b.result("superseded s1 by s2");
    b.check(&[
        "→ t1  The plan changed, waiting for the lead",
        "  The lead replaced s1 · scope changed",
    ])
    .await;
}

#[tokio::test]
async fn an_apply_racing_a_plan_result_matches_replay_once() {
    use fusor_protocol::journal::{HoldReason, LandingKind};
    use fusor_protocol::task::GitSha;
    use fusor_supervisor::landing::{LandingInfo, LandingOutcome, LandingState, Resolution};
    for (result_first, already_queued) in [(true, false), (false, false), (true, true)] {
        let mut b = Batch::new().await;
        let landing = LandingId(1);
        let kind = LandingKind::Merge {
            task: TaskId(1),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        };
        b.journal(JournalEntry::LandingQueued {
            landing,
            kind: kind.clone(),
        });
        b.chat.poll_tasks_with(|_| {
            (
                vec![LandingInfo {
                    id: landing,
                    kind,
                    state: LandingState::Held(HoldReason::Requested),
                    flags: vec![],
                    landed: vec![],
                }],
                Default::default(),
            )
        });
        b.chat
            .app
            .on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        b.chat.app.landings.rendered(true);
        b.chat.app.frame_drawn();
        b.chat
            .app
            .on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(
            b.chat.app.landings.take_request(),
            Some((landing, Resolution::Apply))
        );
        b.plan(2, json!({"action":"add","text":"new"}));
        // Reproduce a result arriving after the handler measures the
        // queue but before it polls, on either side of the write.
        b.chat.drain_before_prompt(crate::Chat::on_live);
        if result_first {
            b.result("added s2");
        }
        b.journal(JournalEntry::Landed {
            landing,
            fallback: vec![],
            not_landed: vec![],
            stage_kept: None,
        });
        if !result_first {
            b.result("added s2");
        }
        let done = (
            landing,
            Resolution::Apply,
            Ok(LandingOutcome::Landed {
                landing,
                paths: vec![],
                fallback: vec![],
                not_landed: vec![],
                stage_kept: None,
            }),
        );
        if already_queued {
            // The next draw must include the outcome, even if the
            // lead's earlier reply was waiting when the worker finished.
            b.chat.on_resolved(done);
            b.chat.draw().unwrap();
            assert!(has(&b.chat.committed(), "✓ t1  L1 applied in your folder"));
        } else {
            b.chat.poll_tasks();
            b.chat.app.on_resolved(&done);
        }
        let mut rows = ["  Planned 1 step", "✓ t1  L1 applied in your folder"];
        if !result_first {
            rows.swap(0, 1);
        }
        b.check(&rows).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lead_sentence_between_plan_and_handoff_stays_between_them() {
    use crate::panel::tests::{brief, delegate};
    use fusor_protocol::task::TaskKind;
    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "read the docs", &[]));
    script[1]
        .as_mut()
        .unwrap()
        .message
        .content
        .insert(0, text("I'll check."));
    script.push(end("looking"));
    let lead = Arc::new(FakeProvider::new(script));
    let side = Arc::new(HeldProvider::new(vec![end("reading")]));
    let (launch, _) = delegating(&fx, lead.clone(), side, None).await;
    let mut c = chat(launch);
    c.send("look it up");
    wait_until("handoff", || lead.requests().len() == 3).await;
    c.poll_tasks();
    c.idle().await;
    check_lines(
        &fx,
        &mut c,
        &[
            "› look it up",
            "",
            "  Planned 1 step",
            "",
            "● I'll check.",
            "",
            "→ t1  read the docs",
            "",
            "● looking",
            "",
            "✦ Done",
        ],
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_prompt_precedes_a_later_task_move_live_and_on_replay() {
    let fx = fixture();
    let lead = Arc::new(HeldProvider::new(vec![end("ready"), end("noted")]));
    let (launch, _) = delegating(&fx, lead.clone(), Arc::new(FakeProvider::default()), None).await;
    let lock = launch.deps.session.as_ref().unwrap().lock().clone();
    let mut c = chat(launch);
    c.send("start");
    lead.release();
    c.idle().await;
    c.send("next");
    lead.wait_for(1).await;
    fx.store
        .journal_append(
            &lock,
            &JournalEntry::TaskMoved {
                task: TaskId(1),
                from: TaskState::Running,
                to: TaskState::LeadDecision,
                event: "ReportBlocked { window: false }".into(),
                attempt: 1,
                elapsed: None,
            },
        )
        .unwrap();
    c.poll_tasks();
    lead.release();
    c.idle().await;
    check_lines(
        &fx,
        &mut c,
        &[
            "› start",
            "",
            "● ready",
            "",
            "✦ Done",
            "",
            "› next",
            "",
            "→ t1  The sidekick is blocked, waiting for the lead",
            "",
            "● noted",
            "",
            "✦ Done",
        ],
    );
    c.quit().await;
}

#[tokio::test]
async fn withdrawn_evidence_waiting_behind_a_result_does_not_split_the_plan() {
    let mut b = Batch::new().await;
    b.plan(2, json!({"action":"add","text":"new"}));
    b.result("added s2");
    let check = |withdrawn| JournalEntry::ScoutChecked {
        task: TaskId(1),
        sources: vec![],
        dropped: 1,
        withdrawn,
    };
    b.journal(check(false));
    b.chat.poll_tasks();
    b.plan(3, json!({"action":"add","text":"new"}));
    b.result("added s3");
    b.journal(check(true));
    b.check(&[
        "  Planned 2 steps",
        "  Scout · t1 · result withdrawn · 1 dropped",
    ])
    .await;
}

#[test]
fn a_hold_cut_from_replay_keeps_its_reason_until_settled() {
    use fusor_protocol::journal::HoldReason;
    use fusor_protocol::task::{Flag, ProtectedClass};
    let mut progress = crate::delegation::Progress::default();
    let mut notes = vec![];
    let ts = Timestamp::now();
    for n in [1, 2] {
        let note = progress
            .note(&JournalEntry::LandingHeld {
                landing: LandingId(n),
                reason: HoldReason::Flagged(vec![Flag::ProtectedPath {
                    path: "Makefile".into(),
                    class: ProtectedClass::BuildScripts,
                }]),
                stage_kept: None,
            })
            .unwrap();
        notes.push((ts, note));
    }
    notes.push((
        ts,
        progress
            .note(&JournalEntry::Landed {
                landing: LandingId(1),
                fallback: vec![],
                not_landed: vec![],
                stage_kept: None,
            })
            .unwrap(),
    ));
    notes.extend((0..TAIL_LINES).map(|_| (ts, Notice::from("later"))));
    let tail = replay(
        &[],
        Path::new("/repo"),
        &Scanner::empty(),
        &Palette::default(),
        notes,
    );
    let text = tail
        .iter()
        .map(|row| row.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains("L1 held"), "{text}");
    assert_eq!(
        text.matches("L2 held: Makefile is a protected file.")
            .count(),
        1,
        "{text}"
    );
}
