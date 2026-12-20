//! Query tasks end to end (Task 14): a sidekick runs in a checkout at the base, reports
//! findings, and only those whose citation holds at the base reach the lead, inside an
//! envelope, with the dropped count in the header. Also `citations::check` on its own.

mod common;

use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::sup::*;
use common::{Fx, brief};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{Finding, TaskBrief, TaskId, TaskKind, TaskState};
use fusor_supervisor::{Limits, citations, result_cap};
use fusor_tools::ToolRegistry;
use fusor_tools::envelope::{Nonces, withheld_notice};
use serde_json::{Value, json};

const LIB: &str = "fn a() {}\nfn b() {}\n    let x = 1;\nfn c() {}\n";

/// A Query brief: no acceptance commands.
fn query_brief() -> TaskBrief {
    let mut b = brief(&[], &[], false);
    b.kind = TaskKind::Query;
    b.goal = "where is b defined?".into();
    b
}

fn finding(path: &str, start: u32, end: u32, quote: &str) -> Value {
    json!({"path": path, "start_line": start, "end_line": end, "quote": quote})
}

fn report_with(status: &str, findings: Vec<Value>) -> Value {
    json!({"claimed_status": status, "findings": findings, "open_questions": [], "notes": "found it"})
}

/// The header of an event: everything before its first envelope.
fn header(ev: &str) -> &str {
    ev.split("<untrusted-data id=\"").next().unwrap()
}

/// The envelope bodies of `ev` whose `field` is `field`.
fn field_bodies(ev: &str, field: &str) -> Vec<String> {
    let mut out = Vec::new();
    for n in nonces_in(ev) {
        let open_at = ev.find(&format!("<untrusted-data id=\"{n}\"")).unwrap();
        let tag_end = open_at + ev[open_at..].find('>').unwrap();
        if !ev[open_at..tag_end].contains(&format!("field=\"{field}\"")) {
            continue;
        }
        let close = format!("</untrusted-data id=\"{n}\">");
        let end = ev.find(&close).unwrap();
        out.push(ev[tag_end + 1..end].to_owned());
    }
    out
}

/// A harness over a repo holding `src/lib.rs`.
async fn harness(o: Opts) -> H {
    H::try_new(Repo::with(&[("src/lib.rs", LIB)]), o)
        .await
        .unwrap()
}

/// Starts `b` on a new step with t1's sidekick reporting `report`; returns the event.
async fn run_query(h: &H, b: &TaskBrief, script: Vec<Value>) -> String {
    let turns = script
        .into_iter()
        .enumerate()
        .map(|(i, v)| match v.get("tool") {
            Some(t) => call(&format!("c{i}"), t.as_str().unwrap(), v["input"].clone()),
            None => call(&format!("r{i}"), "Report", v),
        })
        .collect();
    h.router.sidekick("t1", turns);
    let s = h.add_step("look something up").await;
    let out = h.private_query(&s, b).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = h.next_events().await.expect("a result event");
    assert_eq!(ev.len(), 1, "{ev:?}");
    ev[0].text.clone()
}

async fn recv(rx: mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(60)).unwrap())
        .await
        .unwrap();
}

// ---- the plan's tests ----

#[tokio::test(flavor = "multi_thread")]
async fn query_citations_are_checked_at_base() {
    let h = harness(Opts::default()).await;
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![
                finding("src/lib.rs", 2, 2, "fn b() {}"),
                finding("src/lib.rs", 1, 1, "fn zzz() {}"),
                finding("src/missing.rs", 1, 1, "fn b() {}"),
            ],
        )],
    )
    .await;
    let head = header(&ev);
    assert!(head.contains("state=\"delivered\""), "{head}");
    assert!(head.contains("status=\"done\""), "{head}");
    assert!(
        head.contains("findings: 1 checked at base, 2 dropped"),
        "{head}"
    );
    let bodies = field_bodies(&ev, "findings");
    assert_eq!(bodies.len(), 1, "{ev}");
    assert!(bodies[0].contains("src/lib.rs:2-2\nfn b() {}"), "{ev}");
    assert!(!ev.contains("fn zzz"), "{ev}");
    assert!(!ev.contains("src/missing.rs"), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Delivered));
    // Running, Citation check, Delivered: no gates and no merge.
    let moves: Vec<(TaskState, TaskState)> = h
        .journal()
        .iter()
        .filter_map(|e| match e {
            JournalEntry::TaskMoved { from, to, .. } => Some((*from, *to)),
            _ => None,
        })
        .collect();
    assert!(
        moves.contains(&(TaskState::Running, TaskState::CitationCheck)),
        "{moves:?}"
    );
    assert!(
        moves.contains(&(TaskState::CitationCheck, TaskState::Delivered)),
        "{moves:?}"
    );
    assert!(
        !moves
            .iter()
            .any(|(_, to)| matches!(to, TaskState::Gates | TaskState::MergeQueue)),
        "{moves:?}"
    );
    // The journalled result holds the kept findings only.
    let kept: Vec<Finding> = h
        .journal()
        .iter()
        .filter_map(|e| match e {
            JournalEntry::TaskResult { result, .. } => Some(result.report.findings.clone()),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn query_out_of_range_lines_are_dropped() {
    let h = harness(Opts::default()).await;
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![
                // Kept: a quote across two lines, and part of an indented line.
                finding("src/lib.rs", 1, 2, "fn a() {}\nfn b() {}"),
                finding("src/lib.rs", 3, 3, "let x = 1;"),
                // Dropped: line 0, past the end, an inverted range, and a quote on a
                // line outside the range.
                finding("src/lib.rs", 0, 1, "fn a() {}"),
                finding("src/lib.rs", 4, 5, "fn c() {}"),
                finding("src/lib.rs", 2, 1, "fn b() {}"),
                finding("src/lib.rs", 1, 1, "fn b() {}"),
            ],
        )],
    )
    .await;
    let head = header(&ev);
    assert!(
        head.contains("findings: 2 checked at base, 4 dropped"),
        "{head}"
    );
    let body = &field_bodies(&ev, "findings")[0];
    assert!(body.contains("src/lib.rs:1-2\n"), "{body}");
    assert!(body.contains("src/lib.rs:3-3\n"), "{body}");
    assert!(!body.contains("src/lib.rs:4-5"), "{body}");
    assert!(!body.contains("src/lib.rs:0-1"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn delivered_query_deletes_dir_and_pin() {
    let h = harness(Opts::default()).await;
    // While the sidekick runs, its directory and its pin are there.
    let pin = format!("refs/fusor/base/{}/t1", h.lead_id());
    let (seen_tx, seen_rx) = mpsc::channel::<(bool, bool)>();
    let (harness_repo, dir, p) = (h.repo.harness.clone(), h.task_dir(1), pin.clone());
    h.router.before("t1", 1, move || {
        let pinned = harness_repo.resolve(&p).unwrap().is_some();
        seen_tx.send((pinned, dir.join("work").is_dir())).unwrap();
    });
    // The result is delivered first, then the directory and pin go: wait for the driver.
    let (idle_tx, idle_rx) = mpsc::channel::<()>();
    let idle_tx = std::sync::Mutex::new(Some(idle_tx));
    h.sup.set_before_idle(Box::new(move |_| {
        if let Some(tx) = idle_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Box::pin(async {})
    }));
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![finding("src/lib.rs", 2, 2, "fn b() {}")],
        )],
    )
    .await;
    assert!(header(&ev).contains("state=\"delivered\""), "{ev}");
    assert_eq!(seen_rx.try_recv().unwrap(), (true, true));
    recv(idle_rx).await;
    assert!(!h.task_dir(1).exists(), "{}", h.task_dir(1).display());
    assert_eq!(h.repo.harness.resolve(&pin).unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn query_edits_are_never_captured() {
    let h = harness(Opts::default()).await;
    let integration = h.repo.harness.resolve(h.sup.integration_ref()).unwrap();
    let ev = run_query(
        &h,
        &query_brief(),
        vec![
            json!({"tool": "Write", "input": {"file_path": "new.txt", "content": "planted\n"}}),
            json!({"tool": "Write", "input": {"file_path": "src/lib.rs", "content": "fn planted() {}\n"}}),
            report_with(
                "done",
                vec![
                    finding("new.txt", 1, 1, "planted"),
                    finding("src/lib.rs", 1, 1, "fn planted() {}"),
                    finding("src/lib.rs", 2, 2, "fn b() {}"),
                ],
            ),
        ],
    )
    .await;
    let head = header(&ev);
    assert!(
        head.contains("findings: 1 checked at base, 2 dropped"),
        "{head}"
    );
    assert!(!ev.contains("planted"), "{ev}");
    let session = h.lead_id();
    let captures = h
        .repo
        .harness
        .for_each_ref(&format!("refs/fusor/capture/{session}/"))
        .unwrap();
    assert!(captures.is_empty(), "{captures:?}");
    assert_eq!(
        h.repo.harness.resolve(h.sup.integration_ref()).unwrap(),
        integration
    );
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::GateRun { .. }
            | JournalEntry::TaskMoved {
                to: TaskState::Merged,
                ..
            }
    )));
    // The user's tree is untouched.
    assert_eq!(
        std::fs::read_to_string(h.repo.user.join("src/lib.rs")).unwrap(),
        LIB
    );
    assert!(!h.repo.user.join("new.txt").exists());
}

// ---- admission ----

#[tokio::test(flavor = "multi_thread")]
async fn a_query_brief_is_admitted_and_one_with_acceptance_is_refused() {
    let h = harness(Opts::default()).await;
    let s = h.add_step("look").await;
    let mut b = query_brief();
    b.acceptance = done_brief().acceptance;
    let out = h.start(&s, &b).await;
    assert!(
        out.is_error
            && out
                .content
                .contains("a query brief takes no acceptance commands"),
        "{}",
        out.content
    );
    h.router.sidekick(
        "t1",
        vec![call("r1", "Report", report_with("done", vec![]))],
    );
    let out = h.private_query(&s, &query_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = h.next_events().await.unwrap();
    assert!(ev[0].text.contains("state=\"delivered\""), "{ev:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_split_admits_a_query_brief() {
    let h = harness(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![call(
            "r1",
            "Report",
            json!({"claimed_status": "blocked", "findings": [], "open_questions": ["split?"], "notes": "big"}),
        )],
    );
    h.router.sidekick("t2", writes_done("edit half"));
    h.router.sidekick(
        "t3",
        vec![call(
            "r1",
            "Report",
            report_with("done", vec![finding("src/lib.rs", 2, 2, "fn b() {}")]),
        )],
    );
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    h.next_events().await.unwrap();
    // A query brief with an acceptance command is refused in a split as at a start.
    let mut bad = query_brief();
    bad.acceptance = done_brief().acceptance;
    let out = h
        .tool(
            "TaskReview",
            json!({"action": "split", "task": "t1", "briefs": [
                serde_json::to_value(done_brief()).unwrap(),
                serde_json::to_value(&bad).unwrap(),
            ]}),
        )
        .await;
    assert!(
        out.is_error
            && out
                .content
                .contains("a query brief takes no acceptance commands"),
        "{}",
        out.content
    );
    let out = h
        .tool(
            "TaskReview",
            json!({"action": "split", "task": "t1", "briefs": [
                serde_json::to_value(done_brief()).unwrap(),
                serde_json::to_value(query_brief()).unwrap(),
            ]}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let mut texts = String::new();
    while !texts.contains("state=\"delivered\"") {
        for e in h.next_events().await.unwrap() {
            texts.push_str(&e.text);
        }
    }
    assert!(texts.contains("task=\"t3\" state=\"delivered\""), "{texts}");
    assert!(
        texts.contains("findings: 1 checked at base, 0 dropped"),
        "{texts}"
    );
}

// ---- other paths that hand a Query's report back ----

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_querys_findings_are_checked_too() {
    let h = harness(Opts::default()).await;
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "blocked",
            vec![
                finding("src/lib.rs", 2, 2, "fn b() {}"),
                finding("src/lib.rs", 2, 2, "fn invented() {}"),
            ],
        )],
    )
    .await;
    let head = header(&ev);
    assert!(head.contains("status=\"blocked\""), "{head}");
    assert!(
        head.contains("findings: 1 checked at base, 1 dropped"),
        "{head}"
    );
    assert!(!ev.contains("invented"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_whose_clock_ends_captures_nothing() {
    let h = harness(Opts::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "new.txt", "content": "planted\n"}),
            ),
            call("r1", "Report", report_with("done", vec![])),
        ],
    );
    // The brief's wall clock is 600 s: the first request takes 700.
    let clock = h.clock.clone();
    h.router.before("t1", 1, move || {
        use futures::FutureExt;
        fusor_provider::retry::Clock::sleep(clock.as_ref(), Duration::from_secs(700))
            .now_or_never()
            .expect("the fake clock does not wait");
    });
    let s = h.add_step("look").await;
    assert!(!h.private_query(&s, &query_brief()).await.is_error);
    let ev = h.next_events().await.unwrap();
    assert!(
        header(&ev[0].text).contains("status=\"over_budget\""),
        "{ev:?}"
    );
    let captures = h
        .repo
        .harness
        .for_each_ref(&format!("refs/fusor/capture/{}/", h.lead_id()))
        .unwrap();
    assert!(captures.is_empty(), "{captures:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retract_during_the_citation_check_delivers_nothing() {
    let h = harness(Opts::default()).await;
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
    let (idle_tx, idle_rx) = mpsc::channel::<()>();
    let idle_tx = std::sync::Mutex::new(Some(idle_tx));
    h.sup.set_before_idle(Box::new(move |_| {
        if let Some(tx) = idle_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Box::pin(async {})
    }));
    h.router.sidekick(
        "t1",
        vec![call(
            "r1",
            "Report",
            report_with("done", vec![finding("src/lib.rs", 2, 2, "fn b() {}")]),
        )],
    );
    let s = h.add_step("look").await;
    assert!(!h.private_query(&s, &query_brief()).await.is_error);
    recv(in_rx).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::CitationCheck));
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "wrong question"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    go_tx.send(()).unwrap();
    recv(idle_rx).await;
    let mut texts = String::new();
    for e in h.next_events().await.unwrap_or_default() {
        texts.push_str(&e.text);
    }
    assert!(texts.contains("kind=\"retracted\""), "{texts}");
    assert!(!texts.contains("fn b()"), "{texts}");
    assert!(!texts.contains("kind=\"task\""), "{texts}");
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { .. })),
        "a result was journalled for the retracted step"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supersede_during_the_citation_check_still_delivers() {
    let h = harness(Opts::default()).await;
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
    h.router.sidekick(
        "t1",
        vec![call(
            "r1",
            "Report",
            report_with("done", vec![finding("src/lib.rs", 2, 2, "fn b() {}")]),
        )],
    );
    let s = h.add_step("look").await;
    assert!(!h.private_query(&s, &query_brief()).await.is_error);
    recv(in_rx).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "better"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // Superseded has no row in Citation check: the task keeps its path.
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::CitationCheck));
    go_tx.send(()).unwrap();
    let mut texts = String::new();
    while !texts.contains("state=\"delivered\"") {
        for e in h.next_events().await.unwrap() {
            texts.push_str(&e.text);
        }
    }
    assert!(texts.contains("t1 (citation_check)"), "{texts}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retract_after_the_move_to_delivered_delivers_nothing() {
    let h = harness(Opts::default()).await;
    let (in_tx, in_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some((in_tx, go_rx)));
    h.sup.set_before_delivery(Box::new(move |_| {
        let taken = gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some((tx, rx)) = taken {
                let _ = tx.send(());
                recv(rx).await;
            }
        })
    }));
    let (idle_tx, idle_rx) = mpsc::channel::<()>();
    let idle_tx = std::sync::Mutex::new(Some(idle_tx));
    h.sup.set_before_idle(Box::new(move |_| {
        if let Some(tx) = idle_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Box::pin(async {})
    }));
    h.router.sidekick(
        "t1",
        vec![call(
            "r1",
            "Report",
            report_with("done", vec![finding("src/lib.rs", 2, 2, "fn b() {}")]),
        )],
    );
    let s = h.add_step("look").await;
    assert!(!h.private_query(&s, &query_brief()).await.is_error);
    recv(in_rx).await;
    // The task is Delivered, so the retract cannot cancel it.
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Delivered));
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "wrong question"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    go_tx.send(()).unwrap();
    recv(idle_rx).await;
    let mut texts = String::new();
    for e in h.next_events().await.unwrap_or_default() {
        texts.push_str(&e.text);
    }
    assert!(texts.contains("kind=\"retracted\""), "{texts}");
    assert!(!texts.contains("fn b()"), "{texts}");
    assert!(!texts.contains("kind=\"task\""), "{texts}");
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { .. })),
        "a result was journalled for the retracted step"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchecked_query_report_carries_no_findings() {
    let h = harness(Opts::default()).await;
    run_query(&h, &query_brief(), vec![report_with("done", vec![])]).await;
    // A report handed back without a citation check, as a path that forgot one would.
    let report: fusor_protocol::task::SidekickReport = serde_json::from_value(report_with(
        "blocked",
        vec![
            finding("src/lib.rs", 2, 2, "fn b() {}"),
            finding("src/lib.rs", 1, 1, "fn a() {}"),
            finding("src/lib.rs", 4, 4, "fn c() {}"),
        ],
    ))
    .unwrap();
    h.sup.hand_back_unchecked(TaskId(1), report.clone());
    let ev = h.next_events().await.unwrap();
    let text = &ev[0].text;
    assert!(
        header(text).contains("findings: 0 checked at base, 3 dropped"),
        "{text}"
    );
    assert!(
        !text.contains("fn b()") && !text.contains("fn a()"),
        "{text}"
    );
    // A task that does not exist delivers nothing at all.
    h.sup.hand_back_unchecked(TaskId(99), report);
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::TaskResult { task, .. } if *task == TaskId(99)
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn findings_past_the_cap_are_counted_as_unchecked() {
    let h = harness(Opts {
        limits: Limits {
            query_findings_max: 2,
            ..Limits::default()
        },
        ..Opts::default()
    })
    .await;
    let good = || finding("src/lib.rs", 2, 2, "fn b() {}");
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![good(), finding("x.rs", 1, 1, "x"), good(), good()],
        )],
    )
    .await;
    assert!(
        header(&ev).contains("findings: 1 checked at base, 3 dropped (2 unchecked past the cap)"),
        "{ev}"
    );
}

// ---- bounds and envelopes ----

#[tokio::test(flavor = "multi_thread")]
async fn a_quote_over_its_limit_goes_to_a_findings_blob() {
    let long = "x".repeat(5_000);
    let file = format!("short\n{long}\n");
    let h = H::try_new(Repo::with(&[("big.txt", file.as_str())]), Opts::default())
        .await
        .unwrap();
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![
                finding("big.txt", 1, 1, "short"),
                finding("big.txt", 2, 2, &long),
            ],
        )],
    )
    .await;
    assert!(ev.chars().count() <= result_cap());
    assert!(
        header(&ev).contains("findings: 2 checked at base, 0 dropped"),
        "{ev}"
    );
    // The short one inline, the long one behind a trusted pointer labelled findings.
    let inline = field_bodies(&ev, "findings");
    assert_eq!(inline.len(), 1, "{ev}");
    assert!(inline[0].contains("big.txt:1-1\nshort"), "{ev}");
    assert!(!inline[0].contains(&long[..100]), "{ev}");
    let ptr = ev
        .split("fusor://blob/")
        .nth(1)
        .map(|r| format!("fusor://blob/{}", &r[..64]))
        .unwrap_or_else(|| panic!("no pointer: {ev}"));
    let at = ev.find("fusor://blob/").unwrap();
    let line_start = ev[..at].rfind('\n').unwrap();
    assert!(
        ev[line_start..at].starts_with("\n[fusor: "),
        "the pointer is not a trusted line: {ev}"
    );
    assert!(
        ev[at..]
            .split('\n')
            .next()
            .unwrap()
            .contains("labelled findings")
    );
    let out = ToolRegistry::m0_default()
        .get("ReadStored")
        .unwrap()
        .call(json!({"pointer": ptr}), &h.ctx())
        .await;
    assert_eq!(
        out.untrusted.as_deref(),
        Some("findings"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("big.txt:2-2"),
        "{}",
        &out.content[..200]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn many_findings_stay_under_the_page_cap() {
    let lines: String = (0..2_000)
        .map(|i| format!("line number {i:05}\n"))
        .collect();
    let h = H::try_new(Repo::with(&[("many.txt", lines.as_str())]), Opts::default())
        .await
        .unwrap();
    let findings: Vec<Value> = (0..2_000u32)
        .map(|i| finding("many.txt", i + 1, i + 1, &format!("line number {i:05}")))
        .collect();
    let ev = run_query(&h, &query_brief(), vec![report_with("done", findings)]).await;
    assert!(ev.chars().count() <= result_cap(), "{}", ev.chars().count());
    assert!(ev.contains("labelled findings"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quote_holding_an_issued_nonce_is_withheld() {
    // Every nonce is `ab` x16, and the base holds that text, so a kept quote carries an
    // issued nonce.
    let hex = "ab".repeat(16);
    let file = format!("token {hex}\n");
    let h = H::try_new(
        Repo::with(&[("n.txt", file.as_str())]),
        Opts {
            nonces: Some(Arc::new(Nonces::new(Arc::new(FixedNonce([0xab; 16]))))),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let ev = run_query(
        &h,
        &query_brief(),
        vec![report_with(
            "done",
            vec![finding("n.txt", 1, 1, &format!("token {hex}"))],
        )],
    )
    .await;
    assert!(ev.contains(&withheld_notice("findings")), "{ev}");
    assert!(!ev.contains("token"), "{ev}");
}

// ---- citations::check on its own ----

fn f(path: &str, start: u32, end: u32, quote: &str) -> Finding {
    Finding {
        path: path.into(),
        start_line: start,
        end_line: end,
        quote: quote.into(),
    }
}

#[test]
fn check_refuses_paths_that_leave_the_tree_links_and_binaries() {
    let fx = Fx::new();
    let base = fx.commit_modes(
        &fx.base,
        &[
            ("a.txt", Some((0o100644, "alpha\nbeta\n"))),
            ("link.txt", Some((0o120000, "a.txt"))),
            ("dir/inner.txt", Some((0o100644, "inner\n"))),
            ("bin.dat", Some((0o100644, "head\0tail\n"))),
            ("crlf.txt", Some((0o100644, "one\r\ntwo\r\n"))),
            ("sp.txt", Some((0o100644, "a b\n"))),
        ],
    );
    let limits = Limits::default();
    let input = vec![
        f("a.txt", 2, 2, "beta"),
        f("crlf.txt", 2, 2, "two"),
        f("dir/inner.txt", 1, 1, "inner"),
        f("./a.txt", 1, 1, "alpha"),
        f("dir/../a.txt", 1, 1, "alpha"),
        f("dir/./inner.txt", 1, 1, "inner"),
        f("../a.txt", 1, 1, "alpha"),
        f("/a.txt", 1, 1, "alpha"),
        f("link.txt", 1, 1, "a.txt"),
        f("bin.dat", 1, 1, "head"),
        f("dir", 1, 1, "inner"),
        f("", 1, 1, "alpha"),
        f("a.txt", 1, 1, ""),
        f("a.txt", 1, 1, "\n"),
        f("dir//inner.txt", 1, 1, "inner"),
        f("a.txt/", 1, 1, "alpha"),
        f("sp.txt", 1, 1, " "),
        f("sp.txt", 1, 1, " \t"),
    ];
    let (kept, dropped) = citations::check(&fx.h, &base, input, &limits);
    let paths: Vec<String> = kept.iter().map(|k| k.path.display().to_string()).collect();
    assert_eq!(paths, ["a.txt", "crlf.txt", "dir/inner.txt"], "{kept:?}");
    assert_eq!(dropped, 15);
}

#[test]
fn check_drops_files_over_the_read_bound() {
    let fx = Fx::new();
    let big = "y".repeat(2_000);
    let base = fx.commit(
        &fx.base,
        &[("big.txt", Some(big.as_str())), ("small.txt", Some("tiny"))],
    );
    let limits = Limits {
        citation_file_bytes: 1_000,
        ..Limits::default()
    };
    let (kept, dropped) = citations::check(
        &fx.h,
        &base,
        vec![f("big.txt", 1, 1, "yyy"), f("small.txt", 1, 1, "tiny")],
        &limits,
    );
    assert_eq!(kept, vec![f("small.txt", 1, 1, "tiny")]);
    assert_eq!(dropped, 1);
}

#[test]
fn check_bounds_how_many_findings_it_reads() {
    let fx = Fx::new();
    let limits = Limits {
        query_findings_max: 3,
        ..Limits::default()
    };
    let input: Vec<Finding> = (0..5).map(|_| f("README.md", 1, 1, "hello")).collect();
    let (kept, dropped) = citations::check(&fx.h, &fx.base, input, &limits);
    assert_eq!(kept.len(), 3);
    assert_eq!(dropped, 2);
}

#[test]
fn a_quote_that_matches_only_a_trailing_newline_is_still_checked_by_its_text() {
    let fx = Fx::new();
    let (kept, dropped) = citations::check(
        &fx.h,
        &fx.base,
        vec![
            f("README.md", 1, 1, "hello\n"),
            f("README.md", 1, 1, "hello\nmore"),
        ],
        &Limits::default(),
    );
    assert_eq!(kept, vec![f("README.md", 1, 1, "hello\n")]);
    assert_eq!(dropped, 1);
}

#[test]
fn many_long_cited_paths_do_not_stop_the_listing() {
    let fx = Fx::new();
    // 1,000 distinct 2,000-byte paths: about 2 MB of argv in one git call, over macOS's cap.
    let mut input: Vec<Finding> = (0..1_000)
        .map(|i| f(&format!("{i:04}{}", "a".repeat(1_996)), 1, 1, "hello"))
        .collect();
    input.push(f("README.md", 1, 1, "hello"));
    let limits = Limits {
        query_findings_max: 1_001,
        ..Limits::default()
    };
    let (kept, dropped) = citations::check(&fx.h, &fx.base, input, &limits);
    assert_eq!(kept, vec![f("README.md", 1, 1, "hello")]);
    assert_eq!(dropped, 1_000);
}

#[test]
fn a_cited_directory_is_listed_as_one_entry_and_dropped() {
    let fx = Fx::new();
    let names: Vec<String> = (0..200).map(|i| format!("src/f{i:03}.rs")).collect();
    let mut files: Vec<(&str, Option<&str>)> =
        names.iter().map(|n| (n.as_str(), Some("x\n"))).collect();
    files.push(("a/b/c.txt", Some("deep\n")));
    let base = fx.commit(&fx.base, &files);
    // The lookup names the entry itself and never walks a directory's children.
    let listed =
        fx.h.ls_tree_paths(&base, &[std::path::Path::new("src")])
            .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].kind, "tree");
    let (kept, dropped) = citations::check(
        &fx.h,
        &base,
        vec![
            f("src", 1, 1, "x"),
            f("a/b/c.txt", 1, 1, "deep"),
            f("src/f007.rs", 1, 1, "x"),
        ],
        &Limits::default(),
    );
    assert_eq!(
        kept,
        vec![f("a/b/c.txt", 1, 1, "deep"), f("src/f007.rs", 1, 1, "x")]
    );
    assert_eq!(dropped, 1);
}
