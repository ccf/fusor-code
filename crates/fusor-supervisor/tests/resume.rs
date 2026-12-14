//! Resume a real lead session after its lock is released, using the scripted sidekicks.

mod common;

mod resume {
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    use crate::common::sup::*;
    use fusor_agent::CreatedSession;
    use fusor_protocol::journal::{JournalEntry as J, LandingId};
    use fusor_protocol::task::{PlanRef, StepId, TaskEnvelope, TaskId, TaskState as S};
    use fusor_supervisor::landing::{LandingOutcome, LandingState, Resolution, Resolver};
    use fusor_supervisor::{RunEnd, Supervisor, reconcile};
    use serde_json::json;

    async fn until(mut ready: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !ready() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the session did not settle");
    }

    // As in --continue, reconcile runs with the lock free. Only the new supervisor
    // holds the reopened lead, so a second restart exercises the journal again.
    async fn reopen(h: H) -> H {
        let id = *h.lead.id();
        let H {
            repo,
            router,
            approver,
            sup,
            inbox,
            lead,
            ..
        } = h;
        drop((sup, inbox, lead));
        until(|| repo.store.lock_session(&id).unwrap().is_some()).await;
        let report = reconcile::run(&repo.store, &repo.paths(None), &repo.repo, None).await;
        assert!(report.errors.is_empty(), "{report:?}");
        let lead = CreatedSession::reopen(&repo.store, &id).unwrap();
        let journal = repo.store.read_journal(&id).unwrap();
        let (d, nonces, stored, meter, overlay, policy, cancel, clock) =
            deps(&repo, &mut Opts::default(), &router, &approver, &lead);
        let fusorignore = d.fusorignore.clone();
        let (sup, inbox) = Supervisor::resume(d, &journal).await.unwrap();
        H {
            repo,
            router,
            approver,
            sup,
            inbox,
            lead,
            nonces,
            stored,
            meter,
            overlay,
            policy,
            cancel,
            clock,
            fusorignore,
        }
    }

    fn append(h: &H, entry: J) {
        h.repo.store.journal_append(h.lead.lock(), &entry).unwrap();
    }

    fn claim(h: &H, n: u32) {
        let task = TaskId(n);
        append(
            h,
            J::TaskClaimed {
                task,
                envelope: TaskEnvelope {
                    task_id: task,
                    base_sha: h
                        .repo
                        .harness
                        .resolve(h.sup.integration_ref())
                        .unwrap()
                        .unwrap(),
                    plan_ref: PlanRef {
                        step: StepId(n),
                        version: 1,
                    },
                },
                brief: done_brief(),
            },
        );
    }

    fn moved(h: &H, n: u32, from: S, to: S, event: &str) {
        append(
            h,
            J::TaskMoved {
                task: TaskId(n),
                from,
                to,
                event: event.into(),
                attempt: 0,
            },
        );
    }

    fn restarts(h: &H) -> Vec<(S, S)> {
        h.journal()
            .into_iter()
            .filter_map(|entry| match entry {
                J::TaskMoved {
                    from, to, event, ..
                } if event == "Restart" => Some((from, to)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn journal_fold_restores_task_states() {
        let h = H::new(Opts::default()).await;
        h.add_step("one").await;
        h.add_step("two").await;
        claim(&h, 1);
        claim(&h, 2);
        moved(&h, 1, S::Queued, S::Running, "SlotFree");
        moved(&h, 2, S::Queued, S::Cancelled, "Cancel");
        moved(&h, 1, S::Running, S::LeadDecision, "BudgetEnded");
        moved(&h, 1, S::LeadDecision, S::Abandoned, "GiveUp");
        append(
            &h,
            J::SupervisorStopped {
                reason: "interrupted".into(),
            },
        );
        let h = reopen(h).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Abandoned));
        assert_eq!(h.sup.last_stop_reason().as_deref(), Some("interrupted"));
        assert_eq!(h.sup.task_state(TaskId(2)), Some(S::Cancelled));
        assert!(restarts(&h).is_empty());
        // The interrupt ended the old run. It cannot disable the reopened lead's tools.
        assert_eq!(h.add_step("three").await, "s3");
        assert_eq!(
            h.journal()
                .iter()
                .filter(|e| matches!(e, J::SessionInit { .. }))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn saved_state_is_rebuilt_from_task_moved() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::Queued, S::Running, "SlotFree");
        moved(&h, 1, S::Running, S::Waiting, "ProviderLimit");
        moved(&h, 1, S::Waiting, S::Running, "LimitLifted");
        moved(&h, 1, S::Running, S::Gates, "ReportDone");
        moved(&h, 1, S::Gates, S::Review, "GatesPassed");
        moved(&h, 1, S::Review, S::MergeQueue, "Accept");
        // A crash between the synthetic move and the separate Parked record.
        moved(&h, 1, S::MergeQueue, S::Parked, "Reconcile(exec_config)");
        let h = reopen(h).await;
        assert_eq!(h.sup.task_saved_state(TaskId(1)), Some(S::MergeQueue));
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Parked));
        assert_eq!(
            h.sup.parked_reason(TaskId(1)).as_deref(),
            Some("exec_config")
        );
        assert!(restarts(&h).is_empty());
    }

    #[tokio::test]
    async fn orphaned_task_restarts_into_its_saved_state() {
        let h = H::new(Opts::default()).await;
        h.router.sidekick("t1", writes_done("ready"));
        let step = h.add_step("write a file").await;
        let out = h.start(&step, &done_brief()).await;
        assert!(!out.is_error, "{}", out.content);
        h.until_state_within(1, S::Review, 60).await;
        let h = reopen(h).await;
        assert!(
            h.journal()
                .iter()
                .any(|e| matches!(e, J::Parked { reason, .. } if reason == "orphaned"))
        );
        assert_eq!(restarts(&h), [(S::Parked, S::Review)]);
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review));
        // The restored result must still be reviewable and able to merge.
        accept(&h).await;
    }

    async fn accept(h: &H) {
        let out = h
            .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
            .await;
        assert!(!out.is_error, "{}", out.content);
        h.until_state_within(1, S::Merged, 60).await;
        until(|| h.sup.merging_for_tests().is_none()).await;
    }

    // A provider pause leaves a real checkout and mark, and no driver racing the test.
    fn pause() -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
        Err(fusor_provider::ProviderError {
            class: fusor_protocol::ErrorClass::SpendCap,
            status: Some(402),
            message: "spend cap".into(),
            usage: None,
        })
    }

    async fn running() -> H {
        let h = H::new(Opts::default()).await;
        h.router.sidekick("t1", vec![pause()]);
        let step = h.add_step("make done.txt").await;
        let out = h.start(&step, &done_brief()).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Running));
        h
    }

    #[tokio::test]
    async fn park_and_quit_then_continue_restarts_tasks() {
        let h = running().await;
        let kept = h.task_dir(1).join("work/done.txt");
        fs::write(&kept, "partial work\n").unwrap();
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        h.router
            .sidekick("t1", vec![call("finish", "Report", report("done"))]);
        let h = reopen(h).await;
        assert_eq!(restarts(&h), [(S::Parked, S::Running)]);
        h.until_state_within(1, S::Review, 60).await;
        assert_eq!(fs::read_to_string(kept).unwrap(), "partial work\n");
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
        let children = h
            .repo
            .store
            .sessions()
            .unwrap()
            .sessions
            .into_iter()
            .filter(|(_, m)| m.parent.is_some())
            .count();
        assert_eq!(children, 2, "a fresh sidekick on the same checkout");
    }

    #[tokio::test]
    async fn running_tasks_resume_up_to_the_cap() {
        let h = running().await;
        h.router.sidekick("t1", vec![pause()]);
        let h = reopen(h).await;
        assert_eq!(restarts(&h), [(S::Parked, S::Running)]);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
        let h = reopen(h).await;
        assert_eq!(
            restarts(&h),
            [(S::Parked, S::Running), (S::Parked, S::LeadDecision)]
        );
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::LeadDecision));
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    }

    #[tokio::test]
    async fn pending_landing_survives_resume() {
        let h = H::new(Opts::default()).await;
        h.router.sidekick("t1", writes_done("ready"));
        let s = h.add_step("write done.txt").await;
        assert!(!h.start(&s, &done_brief()).await.is_error);
        assert!(h.next_events().await.is_some());
        h.until_state_within(1, S::Review, 60).await;
        accept(&h).await;
        let path = h.repo.user.join("done.txt");
        fs::write(&path, "my changes\n").unwrap();
        h.inbox.at_safe_point().await;
        let original = h.sup.landings().list();
        assert!(matches!(original[0].state, LandingState::Held(_)));
        let tip = h.repo.harness.resolve(h.sup.integration_ref()).unwrap();
        h.sup.end_run(RunEnd::Quit).await;
        let h = reopen(h).await;
        assert_eq!(h.sup.landings().list(), original);
        assert_eq!(
            h.repo.harness.resolve(h.sup.integration_ref()).unwrap(),
            tip
        );
        fs::remove_file(&path).unwrap();
        let out = h
            .sup
            .landings()
            .resolve(LandingId(1), Resolution::Apply, Resolver::User)
            .await
            .unwrap();
        assert!(matches!(out, LandingOutcome::Landed { .. }), "{out:?}");
        assert_eq!(fs::read_to_string(path).unwrap(), "done\n");
    }

    #[tokio::test]
    async fn budget_parked_task_stays_parked() {
        let h = running().await;
        assert_eq!(h.sup.end_run(RunEnd::Limit).await.parked, [TaskId(1)]);
        let h = reopen(h).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Parked));
        assert_eq!(h.sup.task_saved_state(TaskId(1)), Some(S::Running));
        assert_eq!(h.sup.parked_reason(TaskId(1)).as_deref(), Some("run_limit"));
        assert!(restarts(&h).is_empty());
        assert_eq!(h.sup.end_run(RunEnd::Done).await.parked, [TaskId(1)]);
    }

    #[tokio::test]
    async fn a_park_during_citation_check_keeps_the_submitted_findings() {
        let h = H::new(Opts::default()).await;
        let resume_check = Arc::new(Notify::new());
        let hold = resume_check.clone();
        h.sup
            .set_before_capture(Box::new(move |_| Box::pin(hold.clone().notified_owned())));
        let mut b = crate::common::brief(&[], &[], false);
        b.kind = fusor_protocol::task::TaskKind::Query;
        let mut done = report("found it");
        done["findings"] =
            json!([{"path":"README.md","start_line":1,"end_line":1,"quote":"hello"}]);
        h.router.sidekick("t1", vec![call("r", "Report", done)]);
        let s = h.add_step("check the readme").await;
        assert!(!h.start(&s, &b).await.is_error);
        h.until_state_within(1, S::CitationCheck, 60).await;
        h.sup.end_run(RunEnd::Quit).await;
        resume_check.notify_one();
        let h = reopen(h).await;
        let events = h.next_events().await.unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Delivered));
        assert!(events[0].text.contains("found it"), "{events:?}");
        assert!(
            h.journal().iter().any(
                |e| matches!(e, J::TaskResult {result,..} if result.report.findings.len() == 1)
            )
        );
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    }

    #[tokio::test]
    async fn waiting_then_orphaned_returns_to_running_and_shares_the_sidekick_slot() {
        let h = running().await;
        let s = h.add_step("second task").await;
        h.router.sidekick("t2", vec![pause()]);
        assert!(!h.start(&s, &done_brief()).await.is_error);
        assert!(h.next_events().await.is_some());
        moved(&h, 1, S::Running, S::Waiting, "ProviderLimit");
        let go = Arc::new(Notify::new());
        *h.approver.hold_next.lock().unwrap() = Some(go.clone());
        for task in ["t1", "t2"] {
            h.router.sidekick(
                task,
                vec![
                    call("ask", "Bash", json!({"command": "sh ask.sh"})),
                    pause(),
                ],
            );
        }
        let h = reopen(h).await;
        until(|| !h.approver.asked().is_empty()).await;
        assert_eq!(restarts(&h), [(S::Parked, S::Running); 2]);
        assert_ne!(
            h.sup.task_holds_slot(TaskId(1)),
            h.sup.task_holds_slot(TaskId(2))
        );
        assert_eq!(
            h.router.sidekick_requests("t1").len() + h.router.sidekick_requests("t2").len(),
            1
        );
        go.notify_one();
        until(|| h.sup.task_rows().iter().all(|r| r.paused.is_some())).await;
        assert_eq!(h.router.sidekick_requests("t1").len(), 2);
        assert_eq!(h.router.sidekick_requests("t2").len(), 2);
    }
}
