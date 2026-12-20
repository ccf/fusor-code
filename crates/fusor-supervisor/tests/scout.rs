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
    let h = H::try_new(
        repo,
        Opts {
            reload_policy: Some(reload),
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
