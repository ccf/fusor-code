//! The lead's `TaskReview` decisions end to end: retries in a fresh context, an answered
//! Blocked in the same context, budget raises, rebrief and split, gate overrides, and the
//! plan's supersede and retract, with fake providers, a fixture repo and a scripted user.

mod common;

use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::sup::*;
use fusor_agent::TurnOutcome;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{CheckOutcome, Status, TaskId, TaskState};
use fusor_protocol::{ContentBlock, Role, StopReason, Usage};
use fusor_supervisor::{Limits, QUOTES_A_NONCE};
use fusor_tools::envelope::Nonces;
use rust_decimal::Decimal;
use serde_json::{Value, json};

/// Every `TaskMoved` as `(task, from, to, event)`.
fn moves(j: &[JournalEntry]) -> Vec<(TaskId, TaskState, TaskState, String)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::TaskMoved {
                task,
                from,
                to,
                event,
                ..
            } => Some((*task, *from, *to, event.clone())),
            _ => None,
        })
        .collect()
}

/// The header of an event: everything before its first envelope.
fn header(ev: &str) -> &str {
    ev.split("<untrusted-data id=\"").next().unwrap()
}

/// A sidekick turn that reports Blocked with `q`.
fn blocked(id: &str, q: &str) -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    call(
        id,
        "Report",
        json!({"claimed_status": "blocked", "findings": [], "open_questions": [q], "notes": "stuck"}),
    )
}

/// `TaskReview` with `input` plus `action` and `task`.
async fn review(h: &H, action: &str, task: &str, mut input: Value) -> fusor_tools::ToolOutput {
    input["action"] = action.into();
    input["task"] = task.into();
    h.tool("TaskReview", input).await
}

/// `Delegate status` of `task` as JSON.
async fn status(h: &H, task: &str) -> Value {
    let out = h
        .tool("Delegate", json!({"action": "status", "task": task}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    let v: Value = serde_json::from_str(&out.content).unwrap();
    v[0].clone()
}

/// The next event's text, which must be a single event.
async fn one_event(h: &H) -> String {
    let ev = h.next_events().await.expect("an event");
    assert_eq!(ev.len(), 1, "{ev:?}");
    ev[0].text.clone()
}

/// The first user message's text of each session the sidekick of `task` ran, in order.
fn first_messages(h: &H, task: &str) -> Vec<String> {
    h.router
        .sidekick_requests(task)
        .iter()
        .filter(|r| r.messages.len() == 1)
        .map(|r| serde_json::to_string(&r.messages[0]).unwrap())
        .collect()
}

/// Advances the fake clock by `s` seconds from a provider hook.
fn advance(h: &H, s: u64) -> impl FnOnce() + Send + 'static {
    let clock = h.clock.clone();
    move || {
        use futures::FutureExt;
        // The fake clock's sleep only records the time.
        fusor_provider::retry::Clock::sleep(clock.as_ref(), Duration::from_secs(s))
            .now_or_never()
            .expect("the fake clock does not wait");
    }
}

fn flaky_command(h: &H) -> String {
    let f = h.repo.root.join("flip");
    format!(
        "if [ -e {0} ]; then rm {0}; else touch {0}; exit 1; fi",
        f.display()
    )
}

// ---- retries ----

#[tokio::test(flavor = "multi_thread")]
async fn gate_failure_retries_with_fresh_context_and_hints() {
    let h = H::new(Opts {
        limits: Limits {
            max_attempts: 3,
            ..Limits::default()
        },
        ..Opts::default()
    })
    .await;
    // Attempt 1 reports without writing done.txt and fails its gate; attempt 2 passes and
    // the lead rejects it with hints; attempt 3 runs `env` and reports again.
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first try")),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("second try")),
            call("b2", "Bash", json!({"command": "env"})),
            call(
                "w2",
                "Write",
                json!({"file_path": "twice.txt", "content": "twice\n"}),
            ),
            call("r2", "Report", report("third try")),
        ],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let mut seen = String::new();
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    seen.push_str(&ev);
    let out = review(
        &h,
        "reject",
        "t1",
        json!({"hints": ["also write twice.txt, please"]}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(
        header(&ev).contains("state=\"review\""),
        "{ev}\n{:?}\n{:?}",
        moves(&h.journal()),
        h.journal()
            .iter()
            .filter(|e| matches!(e, JournalEntry::ProcessLeftover { .. }))
            .collect::<Vec<_>>()
    );
    seen.push_str(&ev);
    // Three child sessions, each starting from a fresh context.
    let children = h.repo.store.children(h.lead.id()).unwrap();
    assert_eq!(children.ids.len(), 3, "{children:?}");
    let firsts = first_messages(&h, "t1");
    assert_eq!(firsts.len(), 3, "{firsts:?}");
    // Attempt 2's first message holds the failure and points at its notes file.
    assert!(firsts[1].contains("1=fail"), "{}", firsts[1]);
    assert!(firsts[1].contains("notes/retry-1.md"), "{}", firsts[1]);
    assert!(firsts[1].contains("transcript"), "{}", firsts[1]);
    // Attempt 3's holds the lead's hints.
    assert!(
        firsts[2].contains("also write twice.txt, please"),
        "{}",
        firsts[2]
    );
    assert!(firsts[2].contains("notes/retry-2.md"), "{}", firsts[2]);
    let notes = h.task_dir(1).join("notes");
    let r1 = std::fs::read_to_string(notes.join("retry-1.md")).unwrap();
    assert!(r1.contains("1=fail"), "{r1}");
    let r2 = std::fs::read_to_string(notes.join("retry-2.md")).unwrap();
    assert!(r2.contains("also write twice.txt, please"), "{r2}");
    // The prior transcript named in the note was copied into notes/.
    assert!(
        std::fs::read_dir(&notes)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("transcript-")),
        "no transcript copy in notes/"
    );
    // No nonce the lead was shown reaches a retry: not in its requests (the `env` output
    // included), nor in any file of its task directory.
    let nonces = nonces_in(&seen);
    assert!(!nonces.is_empty());
    let sk: String = h
        .router
        .sidekick_requests("t1")
        .iter()
        .map(request_text)
        .collect();
    assert!(sk.contains("FUSOR_TASK="), "the env call never ran");
    let files = all_files(&h.task_dir(1));
    for n in &nonces {
        assert!(!sk.contains(n.as_str()), "a sidekick request holds {n}");
        for (p, b) in &files {
            assert!(
                !String::from_utf8_lossy(b).contains(n.as_str()),
                "{} holds {n}",
                p.display()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn answered_blocked_resumes_same_context() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            blocked("r1", "which file?"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r2", "Report", report("did it")),
        ],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("status=\"blocked\""), "{ev}");
    let out = review(&h, "answer", "t1", json!({"text": "use done.txt"})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    // One child session: the answer resumed it.
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
    let reqs = h.router.sidekick_requests("t1");
    assert_eq!(reqs.len(), 3);
    let last = reqs[1].messages.last().unwrap();
    assert_eq!(last.role, Role::User);
    assert!(
        matches!(&last.content[0], ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "r1"),
        "{last:?}"
    );
    let after: String = last.content[1..]
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(after.contains("use done.txt"), "{last:?}");
    h.router.sidekick_fake("t1").unwrap().assert_tool_pairing();
    let m = moves(&h.journal());
    assert!(
        m.iter()
            .any(|x| x.0 == TaskId(1) && x.3 == "Answer" && x.2 == TaskState::Running),
        "{m:?}"
    );
}

/// Starts t1 whose step clock runs out after its first call, and returns the result event.
/// Resumed, it makes one more call, so a safe point checks the clock again, then reports.
async fn over_budget(h: &H) -> String {
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call(
                "w2",
                "Write",
                json!({"file_path": "more.txt", "content": "more\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    // The brief's wall clock is 600 s: the first request takes 700.
    h.router.before("t1", 1, advance(h, 700));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(h).await
}

#[tokio::test(flavor = "multi_thread")]
async fn over_budget_keeps_partial_work_and_asks_lead() {
    let h = H::new(Opts::default()).await;
    let ev = over_budget(&h).await;
    assert!(
        header(&ev).contains("state=\"lead_decision\" status=\"over_budget\""),
        "{ev}"
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let result = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::TaskResult {
                task: TaskId(1),
                result,
            } => Some(result),
            _ => None,
        })
        .unwrap();
    assert_eq!(result.status, Status::OverBudget);
    assert!(result.head_sha.is_some());
    // The partial work is readable.
    let out = h
        .tool("ReadDiff", json!({"task": "t1", "path": "done.txt"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("+done"), "{}", out.content);
}

#[tokio::test(flavor = "multi_thread")]
async fn raise_budget_resumes_same_attempt() {
    let h = H::new(Opts::default()).await;
    over_budget(&h).await;
    let out = review(&h, "raise_budget", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(
        header(&ev).contains("state=\"review\" status=\"done\" attempt=\"1\""),
        "{ev}"
    );
    // The same session went on, with the same attempt.
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
    h.router.sidekick_fake("t1").unwrap().assert_tool_pairing();
    let raised = h
        .journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::TaskMoved {
                event, attempt, to, ..
            } if event == "RaiseBudget" => Some((attempt, to)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(raised, vec![(0, TaskState::Running)]);
    assert_eq!(status(&h, "t1").await["attempt"], 1);
}

// ---- rebrief and split ----

#[tokio::test(flavor = "multi_thread")]
async fn rebrief_keeps_attempts_and_budget() {
    let h = H::new(Opts::default()).await;
    // Attempt 1 fails its gate; attempt 2 reports Blocked.
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first try")),
            blocked("r1", "which file?"),
        ],
    );
    h.router.sidekick("t2", writes_done("rebriefed"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("status=\"blocked\""), "{ev}");
    let before = status(&h, "t1").await;
    assert_eq!(before["attempt"], 2, "{before}");
    let mut b = done_brief();
    b.goal = "write done.txt, nothing else".into();
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(&b).unwrap()}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("t2"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let after = status(&h, "t2").await;
    assert_eq!(after["attempt"], 2, "{after}");
    assert_eq!(after["step"], before["step"]);
    assert_eq!(after["step_spend_usd"], before["step_spend_usd"]);
    assert_ne!(before["step_spend_usd"], "0");
    let ev = one_event(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"review\""), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn decision_cap_survives_rebrief() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            blocked("r1", "one?"),
            blocked("r2", "two?"),
            blocked("r3", "three?"),
        ],
    );
    h.router.sidekick("t2", vec![blocked("r4", "four?")]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    for n in 1..=2 {
        let ev = one_event(&h).await;
        assert!(header(&ev).contains("status=\"blocked\""), "{n}: {ev}");
        let out = review(&h, "answer", "t1", json!({"text": format!("answer {n}")})).await;
        assert!(!out.is_error, "{n}: {}", out.content);
    }
    one_event(&h).await;
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(done_brief()).unwrap()}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(ev.contains("task=\"t2\""), "{ev}");
    let out = review(&h, "answer", "t2", json!({"text": "answer 4"})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("take_over, give_up"),
        "{}",
        out.content
    );
    assert!(
        !out.content.contains("valid actions: answer"),
        "{}",
        out.content
    );
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::LeadDecision));
    // Taking over is still allowed.
    let out = review(&h, "take_over", "t2", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Takeover));
}

#[tokio::test(flavor = "multi_thread")]
async fn split_divides_remaining_budget() {
    let h = H::new(Opts::default()).await;
    // Attempt 1 fails its gate for $0.00075; attempt 2 reports Blocked for $0.79925, so the
    // step has spent $0.80 of $2.
    let costly = Ok(fusor_agent::ScriptedTurn {
        message: fusor_protocol::Message {
            role: Role::Assistant,
            content: vec![tool_use(
                "r1",
                "Report",
                json!({"claimed_status": "blocked", "findings": [], "open_questions": ["split?"], "notes": "too big"}),
            )],
        },
        usage: Usage {
            input: 159_850,
            ..Usage::default()
        },
        stop: StopReason::ToolUse,
    });
    h.router.sidekick(
        "t1",
        vec![call("r0", "Report", report("first try")), costly],
    );
    h.router.sidekick("t2", writes_done("half"));
    h.router.sidekick("t3", writes_done("other half"));
    let mut b = done_brief();
    b.budget.usd_cents = 200;
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("status=\"blocked\""), "{ev}");
    let spent: Decimal = status(&h, "t1").await["step_spend_usd"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(spent, Decimal::new(80, 2));
    let briefs = vec![
        serde_json::to_value(done_brief()).unwrap(),
        serde_json::to_value(done_brief()).unwrap(),
    ];
    let out = review(&h, "split", "t1", json!({"briefs": briefs})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let sixty = Decimal::new(60, 2);
    for t in ["t2", "t3"] {
        let id: TaskId = t.parse().unwrap();
        assert_eq!(h.sup.task_budget(id), Some(sixty), "{t}");
        let st = status(&h, t).await;
        assert_eq!(st["attempt"], 2, "{st}");
        assert_eq!(st["step"], "s1", "{st}");
    }
    let mut got = 0;
    while got < 2 {
        got += h.next_events().await.unwrap().len();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rebrief_with_unapproved_acceptance_is_refused_in_p() {
    let h = H::new(Opts {
        attended: false,
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", vec![blocked("r1", "which?")]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let before = h.journal().len();
    // `test -f` is read-only and allowed; `sh check.sh` needs an allow rule or a person.
    let b = common::brief(&["other.txt"], &["sh check.sh"], false);
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(&b).unwrap()}),
    )
    .await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("needs approval"), "{}", out.content);
    assert_eq!(h.journal().len(), before);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    assert_eq!(h.sup.task_state(TaskId(2)), None);
    assert!(h.approver.asked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_action_names_valid_ones() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let before = h.journal().len();
    let out = review(&h, "answer", "t1", json!({"text": "hm"})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("not valid for t1 in review"),
        "{}",
        out.content
    );
    assert!(
        out.content
            .contains("valid actions: accept, reject, take_over"),
        "{}",
        out.content
    );
    assert_eq!(h.journal().len(), before);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
}

#[tokio::test(flavor = "multi_thread")]
async fn hint_quoting_an_envelope_is_refused() {
    let fixed = [0x5au8; 16];
    let nonce: String = fixed.iter().map(|b| format!("{b:02x}")).collect();
    let quoted = format!(
        "<untrusted-data id=\"{nonce}\" source=\"report\" task=\"t1\" field=\"notes\">\nall \
         done\n</untrusted-data id=\"{nonce}\">"
    );
    let brief = serde_json::to_value(done_brief()).unwrap();
    let h = H::new(Opts {
        nonces: Some(Arc::new(Nonces::new(Arc::new(FixedNonce(fixed))))),
        lead: vec![
            call("p1", "Plan", json!({"action": "add", "text": "write it"})),
            call(
                "d1",
                "Delegate",
                json!({"action": "start", "step": "s1", "brief": brief}),
            ),
            end("waiting"),
            call(
                "x1",
                "TaskReview",
                json!({"action": "reject", "task": "t1", "hints": [format!("fix this: {quoted}")]}),
            ),
            end("refused"),
            end("still"),
        ],
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", writes_done("all done"));
    let out = h.run_lead("go").await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    // The lead's reject came back as a tool error, and nothing moved.
    let reqs = h.router.lead.requests();
    let answered = reqs.iter().any(|r| {
        r.messages.iter().any(|m| {
            m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "x1" && *is_error && serde_json::to_string(content).unwrap().contains(QUOTES_A_NONCE)))
        })
    });
    assert!(answered, "the reject was not refused");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
    assert!(
        !moves(&h.journal()).iter().any(|m| m.3 == "Reject"),
        "{:?}",
        moves(&h.journal())
    );
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
    let sk: String = h
        .router
        .sidekick_requests("t1")
        .iter()
        .map(request_text)
        .collect();
    assert!(!sk.contains(&nonce));
    // An answer quoting it, to a task in a Lead decision entered by Blocked, is refused the
    // same way, before anything is journalled, and the paused session never sees it.
    h.router.sidekick("t2", vec![blocked("b1", "which?")]);
    let s2 = h.add_step("another").await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("status=\"blocked\""), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::LeadDecision));
    let before = h.journal().len();
    let out = review(&h, "answer", "t2", json!({"text": quoted})).await;
    assert!(
        out.is_error && out.content.contains(QUOTES_A_NONCE),
        "{}",
        out.content
    );
    assert_eq!(h.journal().len(), before);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::LeadDecision));
    assert_eq!(h.router.sidekick_requests("t2").len(), 1);
    let sk: String = h
        .router
        .sidekick_requests("t2")
        .iter()
        .map(request_text)
        .collect();
    assert!(!sk.contains(&nonce));
}

#[tokio::test(flavor = "multi_thread")]
async fn gate_override_is_journalled_for_the_user() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let mut b = done_brief();
    b.acceptance[0].command = flaky_command(&h);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("state=\"lead_decision\""), "{ev}");
    let out = review(
        &h,
        "override_gate",
        "t1",
        json!({"reason": "the test is known to flake"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
    let (reason, checks) = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::GateOverride {
                task: TaskId(1),
                reason,
                checks,
            } => Some((reason, checks)),
            _ => None,
        })
        .expect("a GateOverride entry");
    assert_eq!(reason, "the test is known to flake");
    assert_eq!(
        checks.get(&b.acceptance[0].command),
        Some(&CheckOutcome::Flaky),
        "{checks:?}"
    );
    let ev = h.next_events().await.unwrap();
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(!ev[0].human);
    assert!(
        ev[0]
            .text
            .starts_with("<fusor_event kind=\"gate_override\" task=\"t1\""),
        "{}",
        ev[0].text
    );
    assert!(ev[0].text.contains("the test is known to flake"));
}

// ---- supersede and retract ----

#[tokio::test(flavor = "multi_thread")]
async fn retract_cancels_running_task_and_drops_step_from_prefix() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("never"));
    h.router.sidekick("t2", writes_done("ok"));
    let (tx, rx) = mpsc::channel::<()>();
    let (in_tx, in_rx) = mpsc::channel::<()>();
    h.router.before("t1", 1, move || {
        let _ = in_tx.send(());
        let _ = rx.recv_timeout(Duration::from_secs(60));
    });
    let s1 = h.add_step("the poisoned step text").await;
    let s2 = h.add_step("the clean step text").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    tokio::task::spawn_blocking(move || in_rx.recv_timeout(Duration::from_secs(60)).unwrap())
        .await
        .unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Running));
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s1, "reason": "it was injected"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    tx.send(()).unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let m = moves(&h.journal());
    assert!(
        m.iter().any(|x| x.0 == TaskId(1)
            && x.1 == TaskState::Running
            && x.2 == TaskState::Cancelled
            && x.3 == "Superseded"),
        "{m:?}"
    );
    // The disregard notice comes first; then t2's sidekick never sees the retracted text.
    let ev = one_event(&h).await;
    assert!(ev.contains("retracted"), "{ev}");
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(ev.contains("task=\"t2\""), "{ev}");
    let t1 = h.router.sidekick_requests("t1");
    assert!(request_text(&t1[0]).contains("the poisoned step text"));
    let t2: String = h
        .router
        .sidekick_requests("t2")
        .iter()
        .map(request_text)
        .collect();
    assert!(!t2.is_empty());
    assert!(!t2.contains("the poisoned step text"));
    assert!(t2.contains("the clean step text"));
}

#[tokio::test(flavor = "multi_thread")]
async fn retract_sends_lead_a_disregard_notice() {
    let h = H::new(Opts::default()).await;
    let s = h.add_step("do the thing").await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "it was wrong"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let ev = h.next_events().await.unwrap();
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(!ev[0].human);
    assert!(
        ev[0].text.contains(
            "step s1 was retracted (it was wrong); disregard its text and anything derived from it"
        ),
        "{}",
        ev[0].text
    );
    assert!(!ev[0].text.contains("untrusted-data"), "{}", ev[0].text);
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_show_redacts_retracted_steps() {
    let h = H::new(Opts::default()).await;
    h.add_step("the secret step text").await;
    h.add_step("a later step").await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": "s1", "reason": "leaked"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let out = h.tool("Plan", json!({"action": "show"})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("s1 [retracted: leaked]"),
        "{}",
        out.content
    );
    assert!(
        !out.content.contains("the secret step text"),
        "{}",
        out.content
    );
    assert!(out.content.contains("s2 a later step"), "{}", out.content);
}

#[tokio::test(flavor = "multi_thread")]
async fn superseded_step_result_needs_keep_superseded_to_enter_the_queue() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let ev = one_event(&h).await;
    assert!(ev.contains("keep_superseded"), "{ev}");
    // Accept is not a way into the queue now.
    let out = review(&h, "accept", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    let m = moves(&h.journal());
    assert_eq!(
        m.iter()
            .filter(|x| x.0 == TaskId(1))
            .map(|x| (x.1, x.2))
            .skip(5)
            .collect::<Vec<_>>(),
        vec![
            (TaskState::Review, TaskState::LeadDecision),
            (TaskState::LeadDecision, TaskState::MergeQueue),
        ],
        "{m:?}"
    );
}

// ---- fix round 1 ----

/// Waits until `f` holds, polling every 20 ms for up to 60 s.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Receives from `rx` on a blocking thread, within 60 s.
async fn recv(rx: mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(60)).unwrap())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_idle_does_not_free_a_retrys_slot() {
    let h = H::new(Opts::default()).await;
    let mut script = writes_done("first");
    script.extend([
        call(
            "w2",
            "Write",
            json!({"file_path": "again.txt", "content": "again\n"}),
        ),
        call("r2", "Report", report("second")),
    ]);
    h.router.sidekick("t1", script);
    h.router.sidekick("t2", writes_done("other"));
    // The first driver stops between delivering t1's result and going idle.
    let (idle_in_tx, idle_in_rx) = mpsc::channel::<()>();
    let (idle_go_tx, idle_go_rx) = mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some((idle_in_tx, idle_go_rx)));
    h.sup.set_before_idle(Box::new(move |id| {
        let taken = if id == TaskId(1) {
            gate.lock().unwrap().take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some((tx, rx)) = taken {
                let _ = tx.send(());
                recv(rx).await;
            }
        })
    }));
    // The retry's first request waits until the test lets it go.
    let (req_in_tx, req_in_rx) = mpsc::channel::<()>();
    let (req_go_tx, req_go_rx) = mpsc::channel::<()>();
    h.router.before("t1", 3, move || {
        let _ = req_in_tx.send(());
        let _ = req_go_rx.recv_timeout(Duration::from_secs(60));
    });
    let s1 = h.add_step("first").await;
    let s2 = h.add_step("second").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    recv(idle_in_rx).await;
    let out = review(&h, "reject", "t1", json!({"hints": ["again"]})).await;
    assert!(!out.is_error, "{}", out.content);
    recv(req_in_rx).await;
    // Now the stale driver goes idle.
    idle_go_tx.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(h.sup.task_holds_slot(TaskId(1)), "the retry lost its slot");
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        h.router.sidekick_requests("t2").is_empty(),
        "t2's sidekick ran while t1's retry held the slot"
    );
    req_go_tx.send(()).unwrap();
    let mut got = 0;
    while got < 2 {
        got += h.next_events().await.unwrap().len();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gate_run_on_a_superseded_step_still_reaches_the_lead() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let mut b = done_brief();
    b.acceptance[0].command = "sleep 2; test -f nope.txt".into();
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    until("t1 in Gates", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Gates)
    })
    .await;
    // override_gate is not a decision on a task whose gates are running.
    let out = review(&h, "override_gate", "t1", json!({"reason": "now"})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("not valid for t1 in gates"),
        "{}",
        out.content
    );
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    // Nothing to keep until the gate run's result is delivered.
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    let mut texts = String::new();
    while !texts.contains("status=\"failed\"") {
        for e in h.next_events().await.expect("events") {
            texts.push_str(&e.text);
        }
    }
    assert!(
        texts.contains("state=\"lead_decision\" status=\"failed\""),
        "{texts}"
    );
    assert!(texts.contains("1=fail"), "{texts}");
    let result = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::TaskResult {
                task: TaskId(1),
                result,
            } => Some(result),
            _ => None,
        })
        .expect("a TaskResult");
    assert_eq!(result.status, Status::Failed);
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
}

/// t1's step clock, with a `wall_s` budget, runs `over_s` past its start before its second
/// request; returns once t1 is in Lead decision.
async fn overrun(h: &H, wall_s: u32, over_s: u64) {
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call(
                "w2",
                "Write",
                json!({"file_path": "more.txt", "content": "more\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    h.router.before("t1", 1, advance(h, over_s));
    let mut b = done_brief();
    b.budget.wall_clock_s = wall_s;
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    let ev = one_event(h).await;
    assert!(header(&ev).contains("status=\"over_budget\""), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raise_after_a_long_overrun_still_gets_time() {
    let h = H::new(Opts::default()).await;
    // 1,500 s against 600: past twice the budget.
    overrun(&h, 600, 1_500).await;
    let out = review(&h, "raise_budget", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raise_at_the_wall_clock_clamp_is_refused() {
    let h = H::new(Opts::default()).await;
    overrun(&h, 7_200, 7_300).await;
    let before = h.journal().len();
    let out = review(&h, "raise_budget", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("7200"), "{}", out.content);
    assert_eq!(h.journal().len(), before);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_task_on_a_retracted_step_cannot_be_answered() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "which?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "poisoned"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let out = review(&h, "answer", "t1", json!({"text": "go on"})).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supersede_names_the_tasks_it_leaves_alone() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "which?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "better"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let ev = one_event(&h).await;
    assert!(ev.contains("step s1 was superseded"), "{ev}");
    assert!(ev.contains("t1 (lead_decision)"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_split_launch_strands_no_claim() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "split?")]);
    h.router.sidekick("t3", writes_done("ok"));
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    // t2's directory cannot be created: something already holds its name.
    std::fs::create_dir(h.task_dir(2)).unwrap();
    let briefs = vec![
        serde_json::to_value(done_brief()).unwrap(),
        serde_json::to_value(done_brief()).unwrap(),
    ];
    let out = review(&h, "split", "t1", json!({"briefs": briefs})).await;
    assert!(out.content.contains("t2"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Cancelled));
    // t3 still runs, and the lead's wait ends with its result, then a reminder.
    let ev = one_event(&h).await;
    assert!(ev.contains("task=\"t3\" state=\"review\""), "{ev}");
    let ev = one_event(&h).await;
    assert!(ev.contains("kind=\"waiting\" tasks=\"t3\""), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answered_blocked_waiting_for_the_slot_spends_no_step_time() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![blocked("r1", "which?"), call("r2", "Report", report("ok"))],
    );
    h.router.sidekick("t2", writes_done("blocker"));
    let (in_tx, in_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    h.router.before("t2", 1, move || {
        let _ = in_tx.send(());
        let _ = go_rx.recv_timeout(Duration::from_secs(60));
    });
    let s1 = h.add_step("first").await;
    let s2 = h.add_step("second").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    one_event(&h).await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    recv(in_rx).await;
    let out = review(&h, "answer", "t1", json!({"text": "use done.txt"})).await;
    assert!(!out.is_error, "{}", out.content);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = status(&h, "t1").await["elapsed_s"].as_u64().unwrap();
    fusor_provider::retry::Clock::sleep(h.clock.as_ref(), Duration::from_secs(100)).await;
    let after = status(&h, "t1").await["elapsed_s"].as_u64().unwrap();
    let sent = h.router.sidekick_requests("t1").len();
    go_tx.send(()).unwrap();
    assert_eq!(after, before, "t1's clock ran while it waited for the slot");
    assert_eq!(sent, 1, "t1 sent a request while t2 held the slot");
    let mut got = 0;
    while got < 2 {
        got += h.next_events().await.unwrap().len();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn split_gives_the_odd_cent_to_the_first_task() {
    let h = H::new(Opts::default()).await;
    // A Blocked report that costs nothing leaves the step's $1.21 whole.
    let free = Ok(fusor_agent::ScriptedTurn {
        message: fusor_protocol::Message {
            role: Role::Assistant,
            content: vec![tool_use(
                "r1",
                "Report",
                json!({"claimed_status": "blocked", "findings": [], "open_questions": ["split?"], "notes": "big"}),
            )],
        },
        usage: Usage::default(),
        stop: StopReason::ToolUse,
    });
    h.router.sidekick("t1", vec![free]);
    h.router.sidekick("t2", writes_done("a"));
    h.router.sidekick("t3", writes_done("b"));
    let mut b = done_brief();
    b.budget.usd_cents = 121;
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &b).await.is_error);
    one_event(&h).await;
    let briefs = vec![
        serde_json::to_value(done_brief()).unwrap(),
        serde_json::to_value(done_brief()).unwrap(),
    ];
    let out = review(&h, "split", "t1", json!({"briefs": briefs})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_budget(TaskId(2)), Some(Decimal::new(61, 2)));
    assert_eq!(h.sup.task_budget(TaskId(3)), Some(Decimal::new(60, 2)));
    let mut got = 0;
    while got < 2 {
        got += h.next_events().await.unwrap().len();
    }
}

// ---- fix round 2 ----

#[tokio::test(flavor = "multi_thread")]
async fn a_superseded_task_cannot_be_answered_while_its_gates_finish() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("ok")),
            call("r2", "Report", report("again")),
        ],
    );
    let mut b = done_brief();
    b.acceptance[0].command = "sleep 2; test -f nope.txt".into();
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    until("t1 in Gates", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Gates)
    })
    .await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let ev = one_event(&h).await;
    assert!(!ev.contains("answer"), "{ev}");
    assert!(!ev.contains("raise_budget"), "{ev}");
    for action in ["answer", "raise_budget"] {
        let out = review(&h, action, "t1", json!({"text": "go on"})).await;
        assert!(out.is_error, "{action}: {}", out.content);
        assert!(
            out.content
                .contains("its gate run is still finishing; wait for its result"),
            "{action}: {}",
            out.content
        );
    }
    let ev = one_event(&h).await;
    assert!(
        header(&ev).contains("state=\"lead_decision\" status=\"failed\" attempt=\"1\""),
        "{ev}"
    );
    let results = h
        .journal()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(1),
                    ..
                }
            )
        })
        .count();
    assert_eq!(results, 1);
    // One sidekick session and one compare run: nothing ran twice.
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
    let m = moves(&h.journal());
    assert!(
        !m.iter().any(|x| x.0 == TaskId(1) && x.3 == "Answer"),
        "{m:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_on_a_retracted_step_cannot_be_answered() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "poisoned"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let sent = h.router.sidekick_requests("t1").len();
    for action in ["answer", "raise_budget"] {
        let out = review(&h, action, "t1", json!({"text": "go on"})).await;
        assert!(out.is_error, "{action}: {}", out.content);
        assert!(
            out.content.contains("not valid"),
            "{action}: {}",
            out.content
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.router.sidekick_requests("t1").len(), sent);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_superseded_needs_captured_work() {
    let mut limits = Limits::default();
    limits.capture.total_streamed = 4_096;
    let h = H::new(Opts {
        limits,
        ..Opts::default()
    })
    .await;
    // A result too large to capture.
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "x".repeat(20_000)}),
            ),
            call("r1", "Report", report("big")),
        ],
    );
    // The step is superseded while the task waits to capture.
    let (in_tx, in_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some((in_tx, go_rx)));
    h.sup.set_before_capture(Box::new(move |_| {
        let taken = gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some((tx, rx)) = taken {
                let _ = tx.send(());
                recv(rx).await;
            }
        })
    }));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    recv(in_rx).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    go_tx.send(()).unwrap();
    let mut texts = String::new();
    while !texts.contains("status=\"failed\"") {
        for e in h.next_events().await.expect("events") {
            texts.push_str(&e.text);
        }
    }
    assert!(texts.contains("state=\"lead_decision\""), "{texts}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("not valid"), "{}", out.content);
    let ev = one_event(&h).await;
    assert!(ev.contains("kind=\"waiting\""), "{ev}");
    assert!(!ev.contains("keep_superseded"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_driver_moves_and_delivers_nothing() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("ok"));
    let (idle_tx, idle_rx) = mpsc::channel::<()>();
    let idle_tx = std::sync::Mutex::new(Some(idle_tx));
    h.sup.set_before_idle(Box::new(move |_| {
        if let Some(tx) = idle_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Box::pin(async {})
    }));
    let mut b = done_brief();
    b.acceptance[0].command = "sleep 2; test -f nope.txt".into();
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    until("t1 in Gates", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Gates)
    })
    .await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // As if a decision had started a new driver while this one's gates ran.
    h.sup.bump_generation(TaskId(1));
    recv(idle_rx).await;
    let j = h.journal();
    assert!(
        !j.iter().any(|e| matches!(
            e,
            JournalEntry::TaskResult {
                task: TaskId(1),
                ..
            }
        )),
        "the replaced driver journalled a result"
    );
    let m = moves(&j);
    assert_eq!(
        m.last().map(|x| (x.1, x.2)),
        Some((TaskState::Gates, TaskState::LeadDecision)),
        "{m:?}"
    );
}

// ---- PR #43 ----

#[tokio::test(flavor = "multi_thread")]
async fn a_split_siblings_gates_do_not_stop_the_running_siblings_clock() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "split?")]);
    h.router.sidekick("t2", writes_done("a"));
    h.router.sidekick("t3", writes_done("b"));
    // Each sibling's first request waits until the test lets it go.
    let (in_tx, in_rx) = mpsc::channel::<&'static str>();
    let mut go = std::collections::HashMap::new();
    for t in ["t2", "t3"] {
        let (tx, rx) = mpsc::channel::<()>();
        go.insert(t, tx);
        let in_tx = in_tx.clone();
        h.router.before(t, 1, move || {
            let _ = in_tx.send(t);
            let _ = rx.recv_timeout(Duration::from_secs(60));
        });
    }
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    one_event(&h).await;
    let briefs = vec![
        serde_json::to_value(done_brief()).unwrap(),
        serde_json::to_value(done_brief()).unwrap(),
    ];
    let out = review(&h, "split", "t1", json!({"briefs": briefs})).await;
    assert!(!out.is_error, "{}", out.content);
    let first = tokio::task::spawn_blocking(move || {
        let a = in_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        (a, in_rx)
    })
    .await
    .unwrap();
    let (a, in_rx) = first;
    let b = if a == "t2" { "t3" } else { "t2" };
    // The first sibling runs to Review; the second takes the slot and waits mid-request.
    go[a].send(()).unwrap();
    tokio::task::spawn_blocking(move || {
        assert_eq!(in_rx.recv_timeout(Duration::from_secs(60)).unwrap(), b);
    })
    .await
    .unwrap();
    let a_id: TaskId = a.parse().unwrap();
    until("the first sibling in Review", || {
        h.sup.task_state(a_id) == Some(TaskState::Review)
    })
    .await;
    let before = status(&h, b).await["elapsed_s"].as_u64().unwrap();
    fusor_provider::retry::Clock::sleep(h.clock.as_ref(), Duration::from_secs(100)).await;
    let after = status(&h, b).await["elapsed_s"].as_u64().unwrap();
    go[b].send(()).unwrap();
    assert_eq!(
        after,
        before + 100,
        "the step clock stopped while {b} was running"
    );
    let mut got = 0;
    while got < 2 {
        got += h.next_events().await.unwrap().len();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_superseded_never_keeps_an_earlier_attempts_work() {
    let mut limits = Limits::default();
    limits.capture.total_streamed = 4_096;
    let h = H::new(Opts {
        limits,
        ..Opts::default()
    })
    .await;
    // Attempt 1 captures nothing new and fails its gate; attempt 2's work is too large to
    // capture, and its step is superseded just before the capture.
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first")),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "x".repeat(20_000)}),
            ),
            call("r1", "Report", report("second")),
        ],
    );
    let (in_tx, in_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let gate = std::sync::Mutex::new(Some((in_tx, go_rx)));
    h.sup.set_before_capture(Box::new(move |_| {
        let second = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
        let taken = if second {
            gate.lock().unwrap().take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some((tx, rx)) = taken {
                let _ = tx.send(());
                recv(rx).await;
            }
        })
    }));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    recv(in_rx).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "a better plan"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    go_tx.send(()).unwrap();
    let mut texts = String::new();
    while !texts.contains("status=\"failed\"") {
        for e in h.next_events().await.expect("events") {
            texts.push_str(&e.text);
        }
    }
    assert!(texts.contains("attempt=\"2\""), "{texts}");
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_paused_by_its_provider_spends_no_step_time() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![Err(fusor_provider::ProviderError {
            class: fusor_protocol::ErrorClass::SpendCap,
            status: Some(402),
            message: "spend cap".into(),
            usage: None,
        })],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = one_event(&h).await;
    assert!(header(&ev).contains("status=\"paused\""), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Running));
    // The driver has gone idle once the lead's wait ends: nothing advances the task.
    assert_eq!(h.next_events().await, None);
    until("t1's driver to drop the slot", || {
        !h.sup.task_holds_slot(TaskId(1))
    })
    .await;
    let before = status(&h, "t1").await["elapsed_s"].as_u64().unwrap();
    fusor_provider::retry::Clock::sleep(h.clock.as_ref(), Duration::from_secs(100)).await;
    let after = status(&h, "t1").await["elapsed_s"].as_u64().unwrap();
    assert_eq!(after, before, "the step clock ran while the run was paused");
}
