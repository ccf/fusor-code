//! The ordinary Delegate query path, through a real sidekick session.
mod common;
use common::{brief, sup::*};
use fusor_policy::PermissionMode;
use fusor_protocol::journal::JournalEntry as J;
use fusor_protocol::task::{TaskBrief, TaskId, TaskKind, TaskState};
use serde_json::json;
use std::fs;

fn question() -> TaskBrief {
    let mut b = brief(&[], &[], false);
    b.kind = TaskKind::Query;
    b.goal = "Who promised delivery?".into();
    b
}

fn report() -> serde_json::Value {
    json!({"claimed_status":"done","findings":[
        {"path":"t1a1e1","start_line":2,"end_line":2,"quote":"Ada said Friday"},
        {"path":"t1a1e1","start_line":2,"end_line":2,"quote":"fiction"},
        {"path":"t1a2e1","start_line":2,"end_line":2,"quote":"Ada said Friday"}
    ],"notes":"Check the minutes.","open_questions":[]})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_scouts_live_outside_the_folder_without_a_checkout() {
    let h = H::new(Opts {
        attended: false,
        ..Opts::default()
    })
    .await;
    let minutes = h.repo.root.join("minutes.txt");
    fs::write(&minutes, "Thursday\nAda said Friday\n").unwrap();
    let step = h.add_step("Check the minutes").await;
    let dir = h.task_dir(1);
    h.router.before("t1", 2, move || {
        assert!(!dir.exists());
        fs::write(minutes, "Monday\n").unwrap();
    });
    h.router.sidekick(
        "t1",
        vec![
            call(
                "read",
                "Read",
                json!({"file_path":h.repo.root.join("minutes.txt")}),
            ),
            call("report", "Report", report()),
        ],
    );
    let out = h.start(&step, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    let text = &events[0].text;
    assert!(text.contains("1 checked live, 2 dropped"), "{text}");
    assert!(
        text.contains("stale") && !text.contains("fiction"),
        "{text}"
    );
    assert!(
        text.contains("Ada said Friday") && text.contains("<untrusted-data"),
        "{text}"
    );
    let requests = h.router.sidekick_requests("t1");
    let names: Vec<_> = requests[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["Read", "Glob", "Grep", "Bash", "ReadStored", "Report"]
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Delivered));
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::MarkCreated { .. } | J::Snapshot { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_rules_and_bypass_never_enable_writes_or_lead_controls() {
    let h = H::new(Opts {
        allow: vec!["*".into()],
        ..Opts::default()
    })
    .await;
    h.sup.set_mode(PermissionMode::BypassPermissions);
    let step = h.add_step("Look only").await;
    let target = h.repo.user.join("planted");
    let mut script = vec![
        call("w", "Write", json!({"file_path":target,"content":"bad"})),
        call(
            "e",
            "Edit",
            json!({"file_path":target,"old_string":"bad","new_string":"worse"}),
        ),
        call(
            "p",
            "apply_patch",
            json!({"patch":"*** Begin Patch\n*** Add File: planted\n+bad\n*** End Patch"}),
        ),
        call("a", "Plan", json!({"action":"add","text":"fake plan"})),
    ];
    for (i, command) in [
        "touch planted",
        "pwd && touch planted",
        "echo bad > planted",
        "cat /dev/null | tee planted",
        "printf '%s' \"$(touch planted)\"",
    ]
    .iter()
    .enumerate()
    {
        script.push(call(&format!("b{i}"), "Bash", json!({"command":command})));
    }
    script.push(call("r", "Report", report()));
    h.router.sidekick("t1", script);
    let out = h.start(&step, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    assert!(events[0].text.contains("3 dropped"), "{events:?}");
    let requests = h.router.sidekick_requests("t1");
    assert!(
        request_text(requests.last().unwrap())
            .matches("permission denied")
            .count()
            >= 5
    );
    assert!(!target.exists());
    assert_eq!(
        h.journal()
            .iter()
            .filter(|e| matches!(e, J::Plan { .. }))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_card_scrubs_a_value_only_in_the_live_scout_prefix() {
    use fusor_config::{RuleOrigin, Scope};
    use std::sync::Arc;

    let repo = Repo::new();
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("DEMO_TOKEN", &format!("t1 in {}", repo.user.display()));
    let mut policy = repo.policy(true, &[]);
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: repo.user.clone(),
    };
    policy
        .ask
        .push(fusor_policy::parse_rule("Report", origin).unwrap());
    let reviewer = Scripted::yes();
    let h = H::try_new(
        repo,
        Opts {
            scanner: Some(scanner),
            reviewer: Some(reviewer.clone()),
            reload_policy: Some(Arc::new(move || Ok(policy.clone()))),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    h.router
        .sidekick("t1", vec![call("report", "Report", report())]);
    let step = h.add_step("Check the minutes").await;
    let out = h.start(&step, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Delivered, 15).await;

    let asks = reviewer.asked();
    assert_eq!(asks.len(), 1);
    let req = &asks[0];
    let reason = "Report matches the ask rule Report";
    assert_eq!(
        req.reason,
        format!("Live scout t1 in {}. {reason}", h.repo.user.display())
    );
    assert_eq!(
        req.details.explanation(&req.reason),
        format!("Live scout [redacted: DEMO_TOKEN]. {reason}")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_follow_new_rules_mode_and_brief_without_acquiring_worker_limits() {
    use fusor_config::{RuleOrigin, Scope};
    use fusor_policy::parse_rule;
    use std::sync::Arc;
    let repo = Repo::new();
    for name in ["reload", "brief", "ask", "hidden", ".env"] {
        fs::write(repo.user.join(name), format!("forbidden-{name}-data")).unwrap();
    }
    fs::write(repo.user.join(".fusorignore"), "hidden\n").unwrap();
    let settings = repo.fusor.join("settings.json");
    let changed = settings.clone();
    let base = repo.policy(true, &[]);
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: repo.user.clone(),
    };
    let reload = Arc::new(move || {
        let mut p = base.clone();
        p.ask
            .push(parse_rule("Read(./ask)", origin.clone()).unwrap());
        p.ask.push(parse_rule("Report", origin.clone()).unwrap());
        if settings.exists() {
            p.deny
                .push(parse_rule("Read(./reload)", origin.clone()).unwrap());
        }
        Ok(p)
    });
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("DEMO_TOKEN", "ask rule Report");
    let h = H::try_new(
        repo,
        Opts {
            reload_policy: Some(reload),
            scanner: Some(scanner.clone()),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let mut q = question();
    q.capabilities.deny.push("Read(./brief)".into());
    let mut script = Vec::new();
    for (i, name) in ["README.md", "reload", "brief", "ask", "hidden", ".env"]
        .iter()
        .enumerate()
    {
        script.push(call(&format!("read{i}"), "Read", json!({"file_path":name})));
    }
    script.push(call("report", "Report", report()));
    h.router.sidekick("t1", script);
    let sup = h.sup.clone();
    h.router.before("t1", 2, move || {
        fs::write(changed, "{}").unwrap();
        sup.set_mode(PermissionMode::BypassPermissions);
    });
    let sup = h.sup.clone();
    h.router.before("t1", 4, move || {
        sup.set_mode(PermissionMode::DontAsk);
    });
    let sup = h.sup.clone();
    h.router.before("t1", 7, move || {
        sup.set_mode(PermissionMode::Default);
    });
    let s = h.add_step("test permissions").await;
    let out = h.start(&s, &q).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Delivered, 15).await;
    let reqs = h.router.sidekick_requests("t1");
    let content = request_text(reqs.last().unwrap());
    assert!(
        content.contains("hello") && content.contains("dontAsk"),
        "{content}"
    );
    assert!(!content.contains("forbidden-"), "{content}");
    let asks = h.approver.asked();
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].tool, "Report");
    assert!(asks[0].reason.contains("Live scout"));
    assert_eq!(asks[0].cwd, h.repo.user);
    let req = &asks[0];
    assert!(req.reason.contains("ask rule Report"), "{}", req.reason);
    assert_eq!(
        req.details.explanation(&req.reason),
        scanner.redact(&req.reason).text
    );
    let p = h.sup.task_policy_for_tests(TaskId(1)).unwrap();
    assert!(p.worker.is_none());
    assert_eq!(p.project_root, h.repo.user);
    assert!(
        h.journal()
            .iter()
            .any(|e| matches!(e, J::PolicyRebuilt { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn live_command_is_checked_and_accounted_for_even_with_no_space_for_edits() {
    let mut o = Opts::default();
    o.limits.min_free_bytes = u64::MAX;
    let h = H::new(o).await;
    fs::write(h.repo.user.join("live.log"), "Monday\nAda said Friday\n").unwrap();
    h.router.sidekick(
        "t1",
        vec![
            call("log", "Bash", json!({"command":"tail -n 2 live.log"})),
            call("r", "Report", report()),
        ],
    );
    let s = h.add_step("Check the log").await;
    assert!(h.private_query(&s, &question()).await.is_error);
    assert!(!h.start(&s, &question()).await.is_error);
    let text = &h.next_events().await.unwrap()[0].text;
    assert!(
        text.contains("Ada said Friday")
            && text.contains("exit 0")
            && text.contains("tail -n 2 live.log"),
        "{text}"
    );
    assert!(h.meter.spent() > rust_decimal::Decimal::ZERO);
    assert!(
        h.journal()
            .iter()
            .any(|e| matches!(e,J::StepSpend{usd,..} if *usd == h.meter.spent()))
    );
    assert!(!h.task_dir(1).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawing_a_queued_result_drops_the_checked_quotes() {
    let h = H::new(Opts::default()).await;
    fs::write(h.repo.user.join("minutes"), "Monday\nAda said Friday\n").unwrap();
    h.router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"minutes"})),
            call("r", "Report", report()),
        ],
    );
    let s = h.add_step("Read the minutes").await;
    assert!(!h.start(&s, &question()).await.is_error);
    h.until_state_within(1, TaskState::Delivered, 10).await;
    let out = h
        .tool(
            "Plan",
            json!({"action":"retract","step":s,"reason":"no longer needed"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    assert!(events.iter().all(|e| !e.text.contains("Ada said Friday")));
    assert!(events.iter().any(|e| e.text.contains("dropped")));
    assert!(h.journal().iter().any(|e| matches!(
        e,
        J::ScoutChecked {
            withdrawn: true,
            ..
        }
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_scout_never_delivers_checked_text() {
    let h = H::new(Opts::default()).await;
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = gate.clone();
    h.sup.set_before_capture(Box::new(move |_| {
        Box::pin(release.clone().notified_owned())
    }));
    let s = h.add_step("Check and cancel").await;
    h.router.sidekick("t1", vec![call("r", "Report", report())]);
    assert!(!h.start(&s, &question()).await.is_error);
    h.until_state_within(1, TaskState::CitationCheck, 10).await;
    let out = h
        .tool(
            "Delegate",
            json!({"action":"cancel","task":"t1","reason":"done"}),
        )
        .await;
    gate.notify_one();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::TaskResult { .. }))
    );
    assert!(h.journal().iter().any(|e| matches!(
        e,
        J::ScoutChecked {
            withdrawn: true,
            ..
        }
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_step_clock_stops_a_live_read_without_capture() {
    use futures::FutureExt;
    use std::time::Duration;
    let h = H::new(Opts::default()).await;
    let clock = h.clock.clone();
    h.router.before("t1", 1, move || {
        fusor_provider::retry::Clock::sleep(clock.as_ref(), Duration::from_secs(700))
            .now_or_never()
            .unwrap();
    });
    h.router.sidekick(
        "t1",
        vec![call("read", "Read", json!({"file_path":"README.md"}))],
    );
    let s = h.add_step("look").await;
    assert!(!h.start(&s, &question()).await.is_error);
    let text = &h.next_events().await.unwrap()[0].text;
    assert!(text.contains("over_budget"), "{text}");
    assert!(!h.task_dir(1).exists());
    h.sup.cancel_tasks().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_first_copy_does_not_end_the_plan_or_stop_live_questions() {
    let repo = Repo::new();
    fs::write(repo.user.join("large"), vec![b'x'; 8192]).unwrap();
    let mut opts = Opts {
        lazy_copy: true,
        ..Opts::default()
    };
    opts.limits.capture.total_streamed = 1024;
    let h = H::try_new(repo, opts).await.unwrap();
    let s = h.add_step("Read greetings").await;
    assert!(!h.repo.tasks.exists());
    let out = h.start(&s, &done_brief()).await;
    assert!(
        out.is_error && out.content.contains("snapshot"),
        "{}",
        out.content
    );
    h.router.sidekick("t1", vec![call("r", "Report", report())]);
    assert!(!h.start(&s, &question()).await.is_error);
    let _ = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Delivered));
    assert!(
        h.journal()
            .iter()
            .any(|e| matches!(e, J::CopyUnavailable { .. }))
    );
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::SessionInit { .. } | J::MarkCreated { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn private_query_sees_an_unlanded_edit_while_the_live_folder_does_not() {
    use fusor_protocol::journal::LandMode;
    let h = H::new(Opts {
        lazy_copy: true,
        attended: false,
        land: LandMode::Hold,
        ..Opts::default()
    })
    .await;
    let s = h.add_step("write a result").await;
    h.router.sidekick("t1", writes_done("written"));
    assert!(!h.start(&s, &done_brief()).await.is_error);
    assert!(h.next_events().await.unwrap()[0].text.contains("review"));
    let accepted = h
        .tool("TaskReview", json!({"task":"t1","action":"accept"}))
        .await;
    assert!(!accepted.is_error, "{}", accepted.content);
    h.until_state_within(1, TaskState::Merged, 60).await;
    let tip = h
        .repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap();
    let s = h.add_step("inspect the proposal").await;
    let mut result = report();
    result["findings"] = json!([{"path":"done.txt","start_line":1,"end_line":1,"quote":"done"}]);
    h.router.sidekick("t2", vec![call("r", "Report", result)]);
    assert!(!h.private_query(&s, &question()).await.is_error);
    h.until_state_within(2, TaskState::Delivered, 60).await;
    let mut text = String::new();
    while !text.contains("checked at base") {
        for e in h.next_events().await.unwrap() {
            text.push_str(&e.text);
        }
    }
    assert!(
        text.contains("1 checked at base") && text.contains(tip.as_str()),
        "{text}"
    );
    assert!(!h.repo.user.join("done.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn redaction_precedes_storing_a_long_untrusted_report_for_the_lead() {
    use fusor_secrets::{KnownSecrets, Scanner};
    let secret = "fake-supervisor-test-secret-value";
    let scanner = Scanner::new(KnownSecrets::from_env(
        &Default::default(),
        &[("TEST_KEY", secret)],
    ));
    let h = H::new(Opts {
        scanner: Some(std::sync::Arc::new(scanner)),
        ..Opts::default()
    })
    .await;
    let mut r = report();
    r["notes"] = json!(format!("Untrusted notes {secret}"));
    r["open_questions"] = json!([format!("{} {secret}", "what ".repeat(1200))]);
    h.router.sidekick("t1", vec![call("r", "Report", r)]);
    let s = h.add_step("check").await;
    assert!(!h.start(&s, &question()).await.is_error);
    let ev = &h.next_events().await.unwrap()[0].text;
    assert!(
        ev.contains("ReadStored") && ev.contains("untrusted-data") && !ev.contains(secret),
        "{ev}"
    );
    for (path, data) in all_files(&h.repo.fusor.join("sessions")) {
        assert!(
            !String::from_utf8_lossy(&data).contains(secret),
            "{}",
            path.display()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_report_wins_over_the_scout_session_grant() {
    let h = H::new(Opts::default()).await;
    let mut q = question();
    q.capabilities.deny.push("Report".into());
    h.router.sidekick(
        "t1",
        vec![
            call("r", "Report", report()),
            end("blocked"),
            end("blocked"),
        ],
    );
    let s = h.add_step("check").await;
    assert!(!h.start(&s, &q).await.is_error);
    let _ = h.next_events().await;
    let requests = h.router.sidekick_requests("t1");
    assert!(request_text(&requests[1]).contains("permission denied"));
    assert_ne!(h.sup.task_state(TaskId(1)), Some(TaskState::Delivered));
    h.sup.cancel_tasks().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_read_rule_prevents_a_freshness_read_at_delivery() {
    use fusor_config::{RuleOrigin, Scope};
    use std::sync::Arc;
    let repo = Repo::new();
    let settings = repo.fusor.join("settings.json");
    let changed = settings.clone();
    let base = repo.policy(true, &[]);
    let deny = fusor_policy::parse_rule(
        "Read(./README.md)",
        RuleOrigin {
            scope: Scope::Flag,
            base_dir: repo.user.clone(),
        },
    )
    .unwrap();
    let reload = Arc::new(move || {
        let mut policy = base.clone();
        if settings.exists() {
            policy.deny.push(deny.clone());
        }
        Ok(policy)
    });
    let h = H::try_new(
        repo,
        Opts {
            reload_policy: Some(reload),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    h.router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"README.md"})),
            call("report", "Report", report()),
        ],
    );
    h.router
        .before("t1", 2, move || fs::write(changed, "{}").unwrap());
    let s = h.add_step("Read and report").await;
    assert!(!h.start(&s, &question()).await.is_error);
    h.until_state_within(1, TaskState::Delivered, 15).await;
    let mut text = String::new();
    while !text.contains("checked live") {
        for event in h.next_events().await.unwrap() {
            text.push_str(&event.text);
        }
    }
    assert!(text.contains("freshness check needs permission"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawing_a_blocked_scout_keeps_its_notes_out_of_compaction() {
    let h = H::new(Opts::default()).await;
    let mut blocked = report();
    blocked["claimed_status"] = json!("blocked");
    blocked["notes"] = json!("obsolete scout notes");
    let s = h.add_step("Check the log").await;
    h.router.sidekick("t1", vec![call("r", "Report", blocked)]);
    assert!(!h.start(&s, &question()).await.is_error);
    assert!(
        h.next_events().await.unwrap()[0]
            .text
            .contains("obsolete scout notes")
    );
    let summary = || serde_json::to_string(&h.sup.compactor().reinject().unwrap()).unwrap();
    assert!(summary().contains("obsolete scout notes"));
    let out = h
        .tool(
            "Delegate",
            json!({"action":"cancel","task":"t1","reason":"withdrawn"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(!summary().contains("obsolete scout notes"));
}

#[tokio::test(flavor = "multi_thread")]
async fn private_worker_limits_keep_the_real_tasks_root_after_lazy_setup() {
    let repo = Repo::new();
    let link = repo.root.join("configured-tasks");
    fs::create_dir(&repo.tasks).unwrap();
    std::os::unix::fs::symlink(&repo.tasks, &link).unwrap();
    let h = H::try_new(
        repo,
        Opts {
            tasks_dir: Some(link.clone()),
            lazy_copy: true,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let s = h.add_step("inspect a copy").await;
    h.router
        .sidekick("t1", vec![call("report", "Report", report())]);
    let out = h.private_query(&s, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    let _ = h.next_events().await.unwrap();
    fs::remove_file(link).unwrap();
    let policy = h.sup.worker_policy(TaskId(2), &Default::default()).unwrap();
    assert_eq!(policy.tasks_dir.as_ref(), Some(&h.repo.tasks));
    assert!(policy.worker.unwrap().never_write.contains(&h.repo.tasks));
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_utf8_is_never_citable_but_valid_adjacent_lines_are() {
    let h = H::new(Opts::default()).await;
    fs::write(
        h.repo.user.join("records"),
        b"before\nword \xfe\nword \xef\xbf\xbd\nafter\n",
    )
    .unwrap();
    let mut r = report();
    r["findings"] = json!([
        {"path":"t1a1e1","start_line":2,"end_line":2,"quote":"word \u{fffd}"},
        {"path":"t1a1e1","start_line":1,"end_line":3,"quote":"before\nword \u{fffd}\nword \u{fffd}"},
        {"path":"t1a1e1","start_line":3,"end_line":4,"quote":"word \u{fffd}\nafter"},
    ]);
    h.router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"records"})),
            call("r", "Report", r),
        ],
    );
    let step = h.add_step("Read the records").await;
    assert!(!h.start(&step, &question()).await.is_error);
    let events = h.next_events().await.unwrap();
    let text = &events[0].text;
    assert!(
        text.contains("1 checked live, 2 dropped") && text.contains("UTF-8"),
        "{text}"
    );
    assert!(h.journal().iter().any(|e|matches!(e,J::TaskResult{result,..} if result.report.findings.len()==1 && result.report.findings[0].start_line==3)));
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupt_before_live_delivery_cannot_publish_a_result() {
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    let h = H::new(Opts {
        lazy_copy: true,
        ..Opts::default()
    })
    .await;
    fs::write(h.repo.user.join("minutes"), "Monday\nAda said Friday\n").unwrap();
    let ready = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (at_gate, resume) = (ready.clone(), release.clone());
    h.sup.set_before_delivery(Box::new(move |_| {
        at_gate.notify_one();
        Box::pin(resume.clone().notified_owned())
    }));
    h.router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"minutes"})),
            call("r", "Report", report()),
        ],
    );
    let step = h.add_step("Check the minutes").await;
    assert!(!h.start(&step, &question()).await.is_error);
    tokio::time::timeout(Duration::from_secs(15), ready.notified())
        .await
        .unwrap();
    let at_check = h.sup.task_state(TaskId(1));
    h.sup.cancel_tasks().await;
    release.notify_one();
    h.sup.end_run(fusor_supervisor::RunEnd::Interrupted).await;
    let journal = h.journal();
    assert!(
        !journal.iter().any(|e| matches!(
            e,
            J::TaskResult { .. }
                | J::TaskMoved {
                    to: TaskState::Delivered,
                    ..
                }
                | J::ScoutChecked {
                    withdrawn: false,
                    ..
                }
        )),
        "{journal:?}"
    );
    assert_eq!(at_check, Some(TaskState::CitationCheck));
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(journal.iter().any(|e| matches!(
        e,
        J::ScoutChecked {
            withdrawn: true,
            ..
        }
    )));
    assert!(
        h.inbox
            .at_safe_point()
            .await
            .events
            .iter()
            .all(|e| !e.text.contains("Ada said Friday"))
    );
}

/// Inspect the output the scripted scout actually received from Bash.
async fn scout_environment_output(repo: Repo, mut opts: Opts, command: &str) -> String {
    opts.lazy_copy = true;
    let h = H::try_new(repo, opts).await.unwrap();
    scout_command(&h, command).await
}

async fn scout_command(h: &H, command: &str) -> String {
    let (output, failed) = scout_commands(h, &[command]).await.pop().unwrap();
    assert!(!failed, "{output}");
    output
}

async fn scout_commands(h: &H, commands: &[&str]) -> Vec<(String, bool)> {
    let mut script: Vec<_> = commands
        .iter()
        .enumerate()
        .map(|(i, cmd)| call(&format!("g{i}"), "Bash", json!({"command":cmd})))
        .collect();
    script.push(call("report", "Report", common::sup::report("done")));
    h.router.sidekick("t1", script);
    let step = h.add_step("Check the live environment").await;
    let out = h.start(&step, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Delivered, 30).await;
    assert!(h.approver.asked().is_empty());
    scout_results(h, commands.len())
}

/// Return the actual tool results from the final request, excluding
/// the prompt, generated calls and earlier copies of the same results.
fn scout_results(h: &H, count: usize) -> Vec<(String, bool)> {
    let mut requests = h.router.sidekick_requests("t1");
    assert_eq!(requests.len(), count + 1);
    let results: Vec<_> = requests
        .pop()
        .unwrap()
        .messages
        .into_iter()
        .flat_map(|m| m.content)
        .filter_map(|block| match block {
            fusor_protocol::ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content, is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), count);
    results
}

#[tokio::test]
async fn scout_environment_drops_exported_shell_functions() {
    let mut opts = Opts::default();
    for name in ["BASH_FUNC_cat%%", "BASH_FUNC_ls()", "BASH_FUNC_probe"] {
        opts.parent_env
            .insert(name.into(), "() { echo from-function; }".into());
    }
    let out = scout_environment_output(Repo::new(), opts, "cat README.md && env").await;
    assert!(out.lines().any(|line| line == "hello"), "{out}");
    assert!(
        !out.contains("BASH_FUNC_") && !out.contains("from-function"),
        "{out}"
    );
}

#[tokio::test]
async fn scout_environment_skips_relative_project_and_aliased_path_entries() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for kind in ["empty", "relative", "absolute", "alias", "all unsafe"] {
        let repo = Repo::new();
        let bin = repo.user.join("bin");
        fs::create_dir(&bin).unwrap();
        let link = repo.root.join("alias");
        symlink(&bin, &link).unwrap();
        for shadow in [bin.join("cat"), repo.user.join("cat")] {
            fs::write(&shadow, "#!/bin/sh\necho from-project\n").unwrap();
            fs::set_permissions(&shadow, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A sibling with the same prefix should stay on PATH.
        let external = repo.root.join("user-tools");
        fs::create_dir(&external).unwrap();
        let first = match kind {
            "empty" => "",
            "relative" => "bin",
            "absolute" => bin.to_str().unwrap(),
            "alias" => link.to_str().unwrap(),
            _ => ".",
        };
        let path = if kind == "all unsafe" {
            ":.:bin".to_owned()
        } else {
            format!("{first}:{}:/usr/bin:/bin", external.display())
        };
        let mut opts = Opts::default();
        opts.parent_env.insert("PATH".into(), path);
        let out = scout_environment_output(repo, opts, "cat README.md && env").await;
        assert!(out.lines().any(|line| line == "hello"), "{kind}: {out}");
        assert!(!out.contains("from-project"), "{kind}: {out}");
        let path = out
            .lines()
            .find_map(|line| line.strip_prefix("PATH="))
            .unwrap();
        if kind != "all unsafe" {
            assert_eq!(
                path,
                format!("{}:/usr/bin:/bin", external.display()),
                "{kind}"
            );
        }
        assert!(
            std::env::split_paths(path).all(|entry| entry.is_absolute()),
            "{kind}: {path}"
        );
    }
}

#[tokio::test]
async fn scout_environment_drops_ripgrep_configuration() {
    let mut opts = Opts::default();
    opts.parent_env
        .insert("RIPGREP_CONFIG_PATH".into(), "/test/rg-options".into());
    let out = scout_environment_output(Repo::new(), opts, "env").await;
    assert!(!out.contains("RIPGREP_CONFIG_PATH"), "{out}");
}

#[tokio::test]
async fn scout_environment_matches_sidekick_credential_rules_and_opt_in() {
    let remote = [
        "SSH_AUTH_SOCK",
        "AWS_PROFILE",
        "KUBECONFIG",
        "GIT_ASKPASS",
        "ssh_agent_pid",
    ];
    for keep_remote in [false, true] {
        let mut opts = Opts {
            keep_remote,
            ..Opts::default()
        };
        for name in remote {
            opts.parent_env.insert(name.into(), format!("/test/{name}"));
        }
        for name in [
            "PGPASSWORD",
            "OPENAI_API_KEY",
            "AWS_SHARED_CREDENTIALS_FILE",
        ] {
            opts.parent_env
                .insert(name.into(), "fake-removed-value".into());
        }
        opts.parent_env
            .insert("XDG_CACHE_HOME".into(), "/test/lead-cache".into());
        let out = scout_environment_output(Repo::new(), opts, "env").await;
        for name in remote {
            assert_eq!(
                out.lines()
                    .any(|line| line == format!("{name}=/test/{name}")),
                keep_remote,
                "{out}"
            );
        }
        assert!(!out.contains("fake-removed-value"), "{out}");
        assert!(out.contains("XDG_CACHE_HOME=/test/lead-cache"), "{out}");
        assert!(!out.contains("FUSOR_TASK="), "{out}");
    }
}

#[tokio::test]
async fn scout_environment_ignores_inherited_repository_selection() {
    let mut opts = Opts::default();
    for name in [
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    ] {
        opts.parent_env
            .insert(name.into(), "/test/inherited-repository".into());
    }
    let out = scout_environment_output(Repo::new(), opts, "env").await;
    assert!(!out.contains("/test/inherited-repository"), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn live_git_status_disables_the_file_system_monitor_and_signature_checks() {
    use std::process::Command;

    let repo = Repo::new();
    common::git(
        &repo.home,
        &repo.user,
        &["config", "core.fsmonitor", "true"],
    );
    common::git(
        &repo.home,
        &repo.user,
        &["config", "log.showSignature", "true"],
    );
    fs::write(repo.user.join("README.md"), "changed\n").unwrap();
    let trace = repo.root.join("git.trace");
    let mut opts = Opts {
        lazy_copy: true,
        ..Opts::default()
    };
    // Trace2 catches a daemon launch even if it exits immediately. The
    // command-scope settings are checked even on Git builds without fsmonitor.
    opts.parent_env
        .insert("GIT_TRACE2_EVENT".into(), trace.display().to_string());
    opts.parent_env.insert(
        "GIT_TRACE2_CONFIG_PARAMS".into(),
        "core.fsmonitor,core.hooksPath,log.showSignature,safe.bareRepository".into(),
    );
    // Git reads inherited parameters after GIT_CONFIG_COUNT.
    opts.parent_env.insert(
        "GIT_CONFIG_PARAMETERS".into(),
        "'core.fsmonitor'='true' 'log.showSignature'='true'".into(),
    );
    let h = H::try_new(repo, opts).await.unwrap();
    let monitor = |action| {
        Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &h.repo.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&h.repo.user)
            .args(["fsmonitor--daemon", action])
            .output()
            .unwrap()
            .status
    };
    h.router.sidekick(
        "t1",
        vec![
            call("status", "Bash", json!({"command":"git status --short"})),
            call("r", "Report", common::sup::report("Checked status")),
        ],
    );
    let step = h.add_step("Check the current changes").await;
    let out = h.start(&step, &question()).await;
    let events = if out.is_error {
        None
    } else {
        h.next_events().await
    };
    let socket = h.repo.user.join(".git/fsmonitor--daemon.ipc").exists();
    let running = monitor("status").success();
    // Stop a fixture daemon before asserting, even on a regressed build.
    if running {
        assert!(monitor("stop").success());
    }

    assert!(!out.is_error, "{}", out.content);
    let event = &events.unwrap()[0].text;
    assert!(event.contains("exit 0"), "{event}");
    let requests = h.router.sidekick_requests("t1");
    assert!(request_text(&requests[1]).contains("M README.md"));
    let lines = fs::read_to_string(trace).unwrap();
    let daemon = lines
        .lines()
        .find(|line| line.contains("fsmonitor--daemon"));
    assert!(
        !running && !socket && daemon.is_none(),
        "running: {running}, socket: {socket}, daemon trace: {daemon:?}"
    );
    let records: Vec<serde_json::Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let status = records
        .iter()
        .find(|r| r["event"] == "cmd_name" && r["name"] == "status")
        .expect("Git traced status");
    for (key, value) in [
        ("safe.barerepository", "explicit"),
        ("core.fsmonitor", "false"),
        ("log.showsignature", "false"),
        ("core.hookspath", "/dev/null"),
    ] {
        let set = records.iter().rev().find(|r| {
            r["sid"] == status["sid"]
                && r["event"] == "def_param"
                && r["scope"] == "command"
                && r["param"] == key
        });
        assert_eq!(
            set.and_then(|r| r["value"].as_str()),
            Some(value),
            "{key}: {set:?}"
        );
    }
}

/// The current tree is available, but older versions of README.md are
/// missing. Only the local file transport is enabled for this test.
fn partial_clone() -> Repo {
    use common::git;
    let repo = Repo::new();
    fs::write(repo.user.join("README.md"), "new version\n").unwrap();
    git(&repo.home, &repo.user, &["commit", "-am", "second"]);
    git(
        &repo.home,
        &repo.user,
        &["config", "uploadpack.allowFilter", "true"],
    );
    let origin = repo.root.join("origin");
    fs::rename(&repo.user, &origin).unwrap();
    git(
        &repo.home,
        &repo.root,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            &format!("file://{}", origin.display()),
            "user",
        ],
    );
    // A failed attempt to contact the remote would leave no new pack. Record
    // even that attempt independently of the object directory comparison.
    git(
        &repo.home,
        &repo.user,
        &[
            "config",
            "remote.origin.uploadpack",
            r#"echo contacted > "$HOME/contacted"; git upload-pack"#,
        ],
    );
    repo
}

const OBJECT_READS: [&str; 6] = [
    "git log -p",
    "git show 'HEAD~1:README.md'",
    "git blame 'HEAD~1' -- README.md",
    "git diff 'HEAD~1' HEAD",
    "git grep hello 'HEAD~1'",
    "git rev-parse 'HEAD~1:README.md'",
];

#[tokio::test(flavor = "multi_thread")]
async fn scout_does_not_fetch_missing_objects_in_a_partial_clone() {
    let repo = partial_clone();
    let objects = repo.user.join(".git/objects");
    let remote = repo.home.join("contacted");

    let trace = repo.root.join("fetch.trace");
    let before = all_files(&objects);
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            parent_env: [
                ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
                ("GIT_NO_LAZY_FETCH".into(), "0".into()),
                ("GIT_TRACE2_EVENT".into(), trace.display().to_string()),
            ]
            .into(),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let results = scout_commands(&h, &OBJECT_READS).await;
    // A protocol restriction alone still lets Git start a fetch. Check
    // Trace2 as well as the remote marker and the object directory.
    let trace = fs::read_to_string(trace).unwrap();
    assert!(
        trace.contains(r#""name":"log""#)
            || results
                .iter()
                .all(|(msg, failed)| *failed && msg.contains("lazy fetch")),
        "{results:?}"
    );
    assert!(
        !trace.contains(r#""fetch""#),
        "a Git command attempted a fetch"
    );
    assert!(
        !remote.exists(),
        "a Git command contacted the local promisor"
    );
    assert_eq!(before, all_files(&objects));

    // Confirm the fixture really is missing this object and that the
    // local upload-pack marker can observe a normal lazy fetch.
    let body = common::git(&h.repo.home, &h.repo.user, &["show", "HEAD~1:README.md"]);
    assert_eq!(body, "hello");
    assert!(remote.exists());
}

/// Run the fixture's real Git with an older Git's version and missing
/// --no-lazy-fetch support. Neither the project nor a relative PATH entry can
/// supply a scout's commands.
fn with_old_git(repo: &Repo, version: &str) -> Opts {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var("PATH").unwrap();
    let bin = repo.root.join("old-git");
    fs::create_dir(&bin).unwrap();
    let old_git = bin.join("git");
    fs::write(
        &old_git,
        format!(
            r#"#!/bin/sh
case "$1" in
    --version) echo 'git version {version}'; exit 0 ;;
    --no-lazy-fetch) exit 129 ;;
esac
unset GIT_NO_LAZY_FETCH
PATH="$ORIGINAL_PATH" exec git "$@"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(old_git, fs::Permissions::from_mode(0o755)).unwrap();
    Opts {
        lazy_copy: true,
        allow: vec!["*".into()],
        parent_env: [
            ("PATH".into(), format!("{}:{path}", bin.display())),
            ("ORIGINAL_PATH".into(), path),
            ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
        ]
        .into(),
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_git_in_a_partial_clone_denies_object_reads_even_with_allow_rules() {
    let repo = partial_clone();
    common::git(
        &repo.home,
        &repo.user,
        &["config", "extensions.partialClone", "origin"],
    );
    let opts = with_old_git(&repo, "2.40.0");
    let h = H::try_new(repo, opts).await.unwrap();
    h.sup.set_mode(PermissionMode::BypassPermissions);

    let mut commands = OBJECT_READS;
    commands[0] = "git --no-pager log -p";
    for (denial, failed) in scout_commands(&h, &commands).await {
        assert!(
            failed
                && denial.contains("permission denied")
                && denial.contains("partial clone")
                && denial.contains("lazy fetch"),
            "{denial}"
        );
    }
    assert!(!h.repo.home.join("contacted").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn scout_denies_branch_on_git_below_the_delegation_minimum() {
    let repo = Repo::new();
    let opts = with_old_git(&repo, "2.17.0");
    let h = H::try_new(repo, opts).await.unwrap();

    for (text, failed) in scout_commands(&h, &["git branch -l proposed", "git status"]).await {
        assert!(failed && text.contains("permission denied"), "{text}");
        assert!(
            text.contains("Scouts need git 2.40 or newer; this machine has 2.17.0."),
            "{text}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_git_rechecks_promisor_settings_between_scout_commands() {
    let repo = Repo::new();
    common::git(
        &repo.home,
        &repo.user,
        &["config", "remote.origin.promisor", "false"],
    );
    let opts = with_old_git(&repo, "2.40.0");
    let h = H::try_new(repo, opts).await.unwrap();
    let home = h.repo.home.clone();
    let user = h.repo.user.clone();
    h.router.before("t1", 2, move || {
        common::git(&home, &user, &["config", "remote.origin.promisor", "true"]);
    });
    let results = scout_commands(&h, &["git show HEAD:README.md"; 2]).await;
    assert!(
        results[0].0.contains("hello") && !results[0].1,
        "{results:?}"
    );
    assert!(
        results[1].0.contains("permission denied") && results[1].1,
        "{results:?}"
    );
}

/// An unchanged file with an out-of-date stat entry triggers a refresh.
fn dirty_index_fixture() -> Repo {
    use std::time::{Duration, UNIX_EPOCH};
    let repo = Repo::with(&[("unchanged", "same content\n")]);
    common::git(
        &repo.home,
        &repo.user,
        &["tag", "-a", "v1", "-m", "baseline"],
    );
    fs::File::open(repo.user.join("unchanged"))
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    fs::write(repo.user.join("README.md"), "new content\n").unwrap();
    repo
}

fn index_snapshot(index: &std::path::Path) -> (Vec<u8>, std::time::SystemTime) {
    (
        fs::read(index).unwrap(),
        fs::metadata(index).unwrap().modified().unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn scout_index_is_unchanged_after_each_git_read() {
    for (cmd, expected) in [
        ("git status", "README.md"),
        ("git diff", "+new content"),
        ("git diff --stat", "1 file changed"),
        ("git describe --dirty", "v1-dirty"),
    ] {
        let h = H::try_new(
            dirty_index_fixture(),
            Opts {
                lazy_copy: true,
                ..Opts::default()
            },
        )
        .await
        .unwrap();
        let index = h.repo.user.join(".git/index");
        let before = index_snapshot(&index);
        let output = scout_command(&h, cmd).await;
        assert!(
            output.contains(expected) && !output.contains("unchanged"),
            "{cmd}: {output}"
        );
        assert!(!index.with_extension("lock").exists());
        assert!(
            index_snapshot(&index) == before,
            "{cmd} rewrote the live index"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn scout_index_and_its_lock_are_private_and_removed_on_diff_cancellation() {
    use std::time::Duration;
    let repo = dirty_index_fixture();
    // Stop in a real git diff, after it has opened the index, with a
    // rendezvous outside the worktree instead of relying on elapsed time.
    fs::write(repo.user.join(".gitattributes"), "README.md diff=slow\n").unwrap();
    common::git(
        &repo.home,
        &repo.user,
        &[
            "config",
            "diff.slow.textconv",
            r#"echo "${GIT_INDEX_FILE-unset}" > "$HOME/start" && mv "$HOME/start" "$HOME/ready" && sleep 60 && cat"#,
        ],
    );
    let ready = repo.home.join("ready");
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let index = h.repo.user.join(".git/index");
    let before = index_snapshot(&index);
    h.router.sidekick(
        "t1",
        vec![
            call("slow", "Bash", json!({"command":"git diff"})),
            call("done", "Report", common::sup::report("done")),
        ],
    );
    let step = h.add_step("Read the diff").await;
    assert!(!h.start(&step, &question()).await.is_error);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let private = std::path::PathBuf::from(fs::read_to_string(ready).unwrap().trim_end());
    let copied =
        private.starts_with(&h.repo.fusor) && fs::read(&private).ok().as_ref() == Some(&before.0);
    let locked = index.with_extension("lock").exists();
    // Simulate a private lock left behind when Git is killed mid-refresh.
    if copied {
        fs::write(private.with_extension("lock"), b"").unwrap();
    }
    h.sup.cancel_tasks().await;
    h.sup.end_run(fusor_supervisor::RunEnd::Interrupted).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(!locked && !index.with_extension("lock").exists());
    assert_eq!(index_snapshot(&index), before);
    assert!(
        copied,
        "expected the session's private index, got {private:?}"
    );
    assert!(!private.exists() && !private.with_extension("lock").exists());
}

#[tokio::test]
async fn scout_index_follows_the_worktree_and_is_fresh_for_each_command() {
    let mut repo = Repo::new();
    let linked = repo.root.join("other tree");
    common::git(
        &repo.home,
        &repo.user,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    repo.user = linked;
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let home = h.repo.home.clone();
    let user = h.repo.user.clone();
    h.router.before("t1", 2, move || {
        fs::write(user.join("added"), "new\n").unwrap();
        common::git(&home, &user, &["add", "added"]);
    });
    let results = scout_commands(&h, &["git status --short && env"; 2]).await;
    assert!(!results[0].0.contains("A  added"));
    assert!(results[1].0.contains("A  added"), "{results:?}");
    let paths: Vec<_> = results
        .iter()
        .map(|(out, failed)| {
            assert!(!failed, "{out}");
            assert!(out.contains("GIT_OPTIONAL_LOCKS=0"), "{out}");
            let path = out
                .lines()
                .find_map(|s| s.strip_prefix("GIT_INDEX_FILE="))
                .unwrap();
            let path = std::path::Path::new(path);
            assert!(
                path.starts_with(&h.repo.fusor) && !path.exists(),
                "{path:?}"
            );
            path
        })
        .collect();
    assert_ne!(paths[0], paths[1]);
}

#[tokio::test]
async fn scout_index_is_unset_in_a_worktree_without_an_index() {
    let repo = Repo::new();
    fs::remove_file(repo.user.join(".git/index")).unwrap();
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let output = scout_command(&h, "git rev-parse HEAD && env").await;
    assert!(
        !output.contains("GIT_INDEX_FILE=") && !output.contains("GIT_OPTIONAL_LOCKS="),
        "{output}"
    );
    assert!(!h.repo.user.join(".git/index").exists());
}

#[tokio::test]
async fn scout_index_keeps_gits_same_timestamp_change_detection() {
    let repo = Repo::new();
    common::git(
        &repo.home,
        &repo.user,
        &["config", "core.trustctime", "false"],
    );
    // Reproduce the same-size, same-mtime ambiguity on a coarse file system.
    // Git only rechecks this file's contents if the index is no newer.
    let file = repo.user.join("README.md");
    let mtime = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, "world\n").unwrap();
    fs::File::open(&file).unwrap().set_modified(mtime).unwrap();
    fs::File::open(repo.user.join(".git/index"))
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let out = scout_environment_output(repo, Opts::default(), "git diff").await;
    assert!(out.contains("+world"), "{out}");
}

#[tokio::test]
async fn scout_index_failure_blocks_git_but_leaves_ordinary_reads_available() {
    let repo = Repo::new();
    fs::rename(repo.user.join(".git"), repo.root.join("saved")).unwrap();
    fs::write(repo.user.join(".git"), "gitdir: unavailable\n").unwrap();
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let results = scout_commands(&h, &["cat README.md", "echo reading && git status"]).await;
    assert!(
        !results[0].1 && results[0].0.contains("hello"),
        "{results:?}"
    );
    assert!(
        results[1].1 && results[1].0.contains("Git index"),
        "{results:?}"
    );
}

#[tokio::test]
async fn scout_environment_ignores_git_programs_and_overrides_pagers() {
    let repo = Repo::new();
    fs::write(repo.user.join("README.md"), "live edit\n").unwrap();
    let mut opts = Opts::default();
    for name in ["GIT_EXTERNAL_DIFF", "GIT_SSH_COMMAND", "GIT_PAGER", "PAGER"] {
        opts.parent_env
            .insert(name.into(), "echo inherited-program".into());
    }
    opts.parent_env
        .insert("GIT_EXEC_PATH".into(), repo.home.display().to_string());
    let out = scout_environment_output(repo, opts, "git diff && env").await;
    assert!(
        out.contains("+live edit") && !out.contains("inherited-program"),
        "{out}"
    );
    for name in ["GIT_EXTERNAL_DIFF", "GIT_EXEC_PATH", "GIT_SSH_COMMAND"] {
        assert!(!out.contains(&format!("{name}=")), "{out}");
    }
    for name in ["GIT_PAGER", "PAGER"] {
        assert!(out.lines().any(|l| l == format!("{name}=cat")), "{out}");
    }
}

#[tokio::test]
async fn scout_environment_rejects_project_git_config_and_loader_paths() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    let alias = repo.root.join("alias");
    symlink(&repo.user, &alias).unwrap();
    fs::write(
        repo.user.join("settings"),
        "[diff]\n\texternal = echo from-config\n",
    )
    .unwrap();
    fs::write(repo.user.join("README.md"), "live edit\n").unwrap();
    let mut opts = Opts::default();
    let paths = format!("{}:{}:/tmp", repo.home.display(), alias.display());
    for (name, value) in [
        (
            "GIT_CONFIG_GLOBAL",
            repo.user.join("settings").display().to_string(),
        ),
        (
            "GIT_CONFIG_SYSTEM",
            alias.join("settings").display().to_string(),
        ),
        ("LD_LIBRARY_PATH", paths.clone()),
        (
            "LD_PRELOAD",
            format!("/dev/null {}/settings", alias.display()),
        ),
        ("DYLD_FALLBACK_LIBRARY_PATH", paths),
        ("DYLD_CUSTOM", repo.user.display().to_string()),
    ] {
        opts.parent_env.insert(name.into(), value);
    }
    // macOS can strip DYLD_* on exec. Also inspect the map before that point.
    let env = fusor_tools::task_env::scout_env(&opts.parent_env, &repo.user, false);
    let names: Vec<_> = opts.parent_env.keys().cloned().collect();
    let out = scout_environment_output(repo, opts, "git diff && env").await;
    assert!(
        out.contains("+live edit") && !out.contains("from-config"),
        "{out}"
    );
    for name in names {
        assert!(!env.contains_key(&name), "{name}");
        assert!(!out.contains(&format!("{name}=")), "{out}");
    }
}

#[test]
fn scout_environment_keeps_external_paths_and_checks_each_loader_separator() {
    use fusor_tools::task_env::scout_env;
    let repo = Repo::new();
    let home = repo.home.display();
    let user = repo.user.display();
    for (name, separator) in [
        ("GIT_CONFIG_GLOBAL", ""),
        ("GIT_CONFIG_SYSTEM", ""),
        ("LD_LIBRARY_PATH", ";"),
        ("LD_LIBRARY_PATH", ":"),
        ("LD_PRELOAD", " "),
        ("LD_PRELOAD", ":"),
        ("DYLD_INSERT_LIBRARIES", ":"),
        ("DYLD_LIBRARY_PATH", ":"),
    ] {
        let mut parent = std::collections::BTreeMap::from([(name.to_owned(), home.to_string())]);
        assert_eq!(
            scout_env(&parent, &repo.user, false).get(name),
            parent.get(name),
            "{name}"
        );
        let path = if separator.is_empty() {
            user.to_string()
        } else {
            format!("{home}{separator}{user}")
        };
        parent.insert(name.into(), path);
        assert!(
            !scout_env(&parent, &repo.user, false).contains_key(name),
            "{name}"
        );
    }
}

fn textconv_repo(driver: &str) -> Repo {
    let repo = Repo::new();
    fs::write(
        repo.user.join(".gitattributes"),
        format!("README.md diff={driver}\n"),
    )
    .unwrap();
    fs::write(repo.user.join("README.md"), "changed\n").unwrap();
    common::git(
        &repo.home,
        &repo.user,
        &["config", &format!("diff.{driver}.textconv"), "tr a-z A-Z <"],
    );
    common::git(
        &repo.home,
        &repo.user,
        &["config", &format!("diff.{driver}.cachetextconv"), "true"],
    );
    repo
}

fn refs_and_objects(repo: &Repo) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = ["refs", "objects", "logs"]
        .into_iter()
        .flat_map(|dir| all_files(&repo.user.join(".git").join(dir)))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn scout_textconv_still_converts_without_an_object_or_notes_cache() {
    // Use a fresh cache for each command, so every command must convert the blob.
    let mut wrote = Vec::new();
    for (cmd, expected) in [
        ("git log -p", "+HELLO"),
        ("git show HEAD", "+HELLO"),
        ("git diff", "+CHANGED"),
        ("git blame README.md", "CHANGED"),
    ] {
        let h = H::try_new(
            textconv_repo("up"),
            Opts {
                lazy_copy: true,
                ..Opts::default()
            },
        )
        .await
        .unwrap();
        let before = refs_and_objects(&h.repo);
        let out = scout_command(&h, cmd).await;
        assert!(out.contains(expected), "{cmd}: {out}");
        if refs_and_objects(&h.repo) != before {
            wrote.push(cmd);
        }
    }
    assert!(
        wrote.is_empty(),
        "commands changed refs, logs or objects: {wrote:?}"
    );
}

#[tokio::test]
async fn scout_textconv_guard_preserves_subsection_spelling_and_overrides_inherited_settings() {
    let repo = textconv_repo("Mixed.Up'per");
    let mut opts = Opts {
        lazy_copy: true,
        ..Opts::default()
    };
    // A config-only override must not redirect the lookup away from the
    // configuration used by Git itself. Parameters are read after numbered keys.
    opts.parent_env
        .insert("GIT_CONFIG".into(), "/dev/null".into());
    opts.parent_env.insert(
        "GIT_CONFIG_PARAMETERS".into(),
        r#"'diff.Mixed.Up'\''per.cachetextconv'='true'"#.into(),
    );
    let h = H::try_new(repo, opts).await.unwrap();
    let before = refs_and_objects(&h.repo);
    let output = scout_command(&h, "git diff && env").await;
    assert!(output.contains("+CHANGED"), "{output}");
    assert!(
        output.contains("=diff.Mixed.Up'per.cachetextconv"),
        "{output}"
    );
    assert!(output.contains("=notes.rewrite\n"), "{output}");
    assert!(before == refs_and_objects(&h.repo));
}

#[tokio::test]
async fn scout_textconv_lookup_failure_refuses_the_git_command() {
    use std::os::unix::fs::PermissionsExt;
    let repo = textconv_repo("up");
    let bin = repo.root.join("bin");
    fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    fs::write(
        &git,
        r#"#!/bin/sh
case "$*" in
    config*--name-only*) exit 3 ;;
    diff*) touch "$HOME/diff-ran" ;;
esac
PATH="$ORIGINAL_PATH" exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let h = H::try_new(
        repo,
        Opts {
            lazy_copy: true,
            parent_env: [
                ("PATH".into(), format!("{}:{path}", bin.display())),
                ("ORIGINAL_PATH".into(), path),
            ]
            .into(),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let results = scout_commands(&h, &["git diff", "cat README.md"]).await;
    assert!(
        results[0].1 && results[0].0.contains("textconv"),
        "{results:?}"
    );
    assert!(!h.repo.home.join("diff-ran").exists());
    assert!(
        !results[1].1 && results[1].0.contains("changed"),
        "{results:?}"
    );
}

#[tokio::test]
async fn scout_index_preparation_only_runs_for_a_literal_git_command() {
    let repo = Repo::new();
    let trace = repo.root.join("commands.trace");
    let mut opts = Opts {
        lazy_copy: true,
        ..Opts::default()
    };
    opts.parent_env
        .insert("GIT_TRACE2_EVENT".into(), trace.display().to_string());
    let h = H::try_new(repo, opts).await.unwrap();
    let results = scout_commands(
        &h,
        &[
            "echo git && cat README.md && env",
            "ls && env",
            "echo reading && git status --short && env",
        ],
    )
    .await;
    for (out, failed) in &results[..2] {
        assert!(
            !failed && !out.contains("GIT_INDEX_FILE=") && !out.contains("GIT_OPTIONAL_LOCKS="),
            "{out}"
        );
    }
    assert!(
        !results[2].1 && results[2].0.contains("GIT_INDEX_FILE="),
        "{results:?}"
    );
    let log = fs::read_to_string(trace).unwrap();
    assert_eq!(log.matches(r#""name":"rev-parse""#).count(), 1);
    assert_eq!(log.matches(r#""--name-only""#).count(), 1);
}

/// A search approval must cover the directory request but leave unrelated
/// rules and the next request alone.
async fn scout_directory_searches(ask: &str, attended: bool) -> (H, Vec<(String, bool)>) {
    use fusor_config::{RuleOrigin, Scope};
    use std::sync::Arc;

    let repo = Repo::new();
    fs::create_dir_all(repo.user.join("notes/sub")).unwrap();
    for file in ["sub/visible", "denied", "ask-first", ".env", "excluded"] {
        fs::write(
            repo.user.join("notes").join(file),
            format!("meeting {file}\n"),
        )
        .unwrap();
    }
    fs::write(repo.user.join(".fusorignore"), "notes/excluded\n").unwrap();
    let rule = |s| {
        fusor_policy::parse_rule(
            s,
            RuleOrigin {
                scope: Scope::User,
                base_dir: repo.user.clone(),
            },
        )
        .unwrap()
    };
    let mut policy = repo.policy(attended, &[]);
    policy.ask.push(rule(ask));
    policy.ask.push(rule("Read(./notes/ask-first)"));
    policy.deny.push(rule("Read(./notes/denied)"));
    let h = H::try_new(
        repo,
        Opts {
            attended,
            lazy_copy: true,
            reload_policy: Some(Arc::new(move || Ok(policy.clone()))),
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let grep = json!({"path":"notes","pattern":"meeting","output_mode":"content"});
    h.router.sidekick(
        "t1",
        vec![
            call("lines", "Grep", grep.clone()),
            call("names", "Glob", json!({"path":"notes","pattern":"**/*"})),
            call("again", "Grep", grep),
            call("done", "Report", common::sup::report("done")),
        ],
    );
    let step = h.add_step("Search the meeting notes").await;
    let out = h.start(&step, &question()).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Delivered, 30).await;
    let results = scout_results(&h, 3);
    (h, results)
}

#[tokio::test]
async fn approving_a_scout_directory_search_keeps_child_restrictions_and_reprompts() {
    for ask in ["Read", "Grep", "Glob", "G*", "Read(./not*)"] {
        let (h, results) = scout_directory_searches(ask, true).await;
        let asks = h.approver.asked();
        let expected = match ask {
            "Grep" => vec!["Grep", "Grep"],
            "Glob" => vec!["Glob"],
            _ => vec!["Grep", "Glob", "Grep"],
        };
        assert_eq!(
            asks.iter().map(|r| r.tool.as_str()).collect::<Vec<_>>(),
            expected,
            "{ask}"
        );
        for (i, (out, failed)) in results.iter().enumerate() {
            assert!(
                !failed && out.contains("sub/visible"),
                "{ask} call {i}: {out}"
            );
            if i != 1 {
                assert!(out.contains("meeting sub/visible"), "{ask}: {out}");
            }
            for hidden in ["/denied", "/ask-first", "/.env", "/excluded"] {
                assert!(!out.contains(hidden), "{ask}: {out}");
            }
        }
    }
}

#[tokio::test]
async fn unattended_scout_directory_searches_are_still_refused_when_approval_is_required() {
    for ask in ["Read", "Grep", "Glob", "G*", "Read(./not*)"] {
        let (h, results) = scout_directory_searches(ask, false).await;
        assert!(h.approver.asked().is_empty());
        for (i, (out, failed)) in results.iter().enumerate() {
            if (ask == "Grep" && i == 1) || (ask == "Glob" && i != 1) {
                assert!(!failed && out.contains("sub/visible"), "{ask}: {out}");
            } else {
                assert!(
                    *failed && out.contains(fusor_policy::UNATTENDED_PREFIX),
                    "{ask}: {out}"
                );
                assert!(
                    !out.contains("visible") && !out.contains("evidence"),
                    "{ask}: {out}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_utf8_quotes_from_commands_searches_and_stored_pages_are_dropped() {
    let mut opts = Opts::default();
    opts.limits.scout_cap_chars = 600;
    let h = H::new(opts).await;
    // Both lines look identical after decoding. Only the second is exact.
    let records = b"word \xff\nword \xef\xbf\xbd\n";
    let path = h.repo.user.join("records");
    fs::write(&path, records).unwrap();
    let mut long = vec![b'x'; 1800];
    long.push(b'\n');
    long.extend_from_slice(records);
    // Predict the pointer the scout will get in its own session.
    let pointer = h
        .repo
        .store
        .put_blob(h.lead.lock(), &long)
        .unwrap()
        .to_string();
    fs::write(h.repo.user.join("long"), long).unwrap();
    let word = "word \u{fffd}";
    let mut r = report();
    r["findings"] = json!([
        {"path":"t1a1e1","start_line":1,"end_line":1,"quote":word},
        {"path":"t1a1e1","start_line":1,"end_line":2,"quote":format!("{word}\n{word}")},
        {"path":"t1a1e1","start_line":2,"end_line":2,"quote":word},
        {"path":"t1a1e2","start_line":1,"end_line":1,"quote":format!("{}:1:{word}",path.display())},
        {"path":"t1a1e2","start_line":2,"end_line":2,"quote":format!("{}:2:{word}",path.display())},
        {"path":"t1a1e4","start_line":2,"end_line":2,"quote":word},
        {"path":"t1a1e4","start_line":3,"end_line":3,"quote":word},
    ]);
    h.router.sidekick(
        "t1",
        vec![
            call("cat", "Bash", json!({"command":"cat records"})),
            call(
                "grep",
                "Grep",
                json!({"pattern":"word","path":"records","output_mode":"content"}),
            ),
            call("long", "Bash", json!({"command":"cat long"})),
            call(
                "stored",
                "ReadStored",
                json!({"pointer":pointer,"offset":2,"limit":2}),
            ),
            call("r", "Report", r),
        ],
    );
    let step = h.add_step("Check the records").await;
    assert!(!h.start(&step, &question()).await.is_error);
    let text = &h.next_events().await.unwrap()[0].text;
    let journal = h.journal();
    let findings = journal
        .iter()
        .find_map(|e| match e {
            J::TaskResult { result, .. } => Some(&result.report.findings),
            _ => None,
        })
        .unwrap();
    let kept: Vec<_> = findings
        .iter()
        .map(|f| (f.path.to_str().unwrap(), f.start_line, f.end_line))
        .collect();
    assert_eq!(
        kept,
        [("t1a1e1", 2, 2), ("t1a1e2", 2, 2), ("t1a1e4", 3, 3)],
        "{text}"
    );
    assert!(
        text.contains("3 checked live, 4 dropped") && text.contains("UTF-8"),
        "{text}"
    );
}
