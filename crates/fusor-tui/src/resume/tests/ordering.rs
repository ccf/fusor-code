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

    fn log(&self, event: LogEvent) {
        self.fx.store.append(&self.lock, &event).unwrap();
    }

    fn plan(&self, step: u32, input: serde_json::Value) {
        let id = "p".to_string();
        let name = "Plan".to_string();
        self.log(LogEvent::ToolCall {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
            decision: Decision::Allow,
        });
        self.tx
            .send(LiveEvent::ToolCall {
                id,
                name,
                input,
                decision: Decision::Allow,
                before: None,
                existing: false,
            })
            .unwrap();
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
        self.log(LogEvent::ToolResult {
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
                id: "p".into(),
                content: content.into(),
                is_error: false,
            })
            .unwrap();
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

#[tokio::test]
async fn withdrawn_evidence_across_a_plan_change_matches_replay() {
    for (withdrawal_first, poll_between) in
        [(false, false), (true, false), (true, true), (false, true)]
    {
        let mut b = Batch::new().await;
        let task = TaskId(1);
        let withdraw = |b: &Batch| {
            b.journal(JournalEntry::ScoutChecked {
                task,
                sources: vec![],
                dropped: 1,
                withdrawn: true,
            })
        };
        let report = |b: &Batch| {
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
        };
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
            vec![LandingInfo {
                id: landing,
                kind,
                state: LandingState::Held(HoldReason::Requested),
                flags: vec![],
                landed: vec![],
            }]
        });
        b.chat.app.landings.rendered(true);
        b.chat.app.frame_drawn();
        for code in [KeyCode::Tab, KeyCode::Char('a')] {
            b.chat.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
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
        let mut rows = [
            "→ t1  Queued L1 for your folder",
            "  Planned 1 step",
            "✓ t1  L1 applied in your folder",
        ];
        if !result_first {
            rows.swap(1, 2);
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
            "› next",
            "",
            "→ t1  The sidekick is blocked, waiting for the lead",
            "",
            "● noted",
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
