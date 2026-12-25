//! Resume a real lead session after its lock is released, using the scripted sidekicks.

mod common;

mod resume {
    mod checkout;
    mod init;
    mod recovery;
    mod setup;

    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    use crate::common::sup::*;
    use fusor_agent::{CreatedSession, Session};
    use fusor_policy::PermissionMode;
    use fusor_protocol::Usage;
    use fusor_protocol::journal::{ClaimedRole, JournalEntry as J, LandingId};
    use fusor_protocol::task::{PlanRef, StepId, TaskEnvelope, TaskId, TaskState as S};
    use fusor_provider::retry::Clock;
    use fusor_supervisor::landing::{LandingOutcome, LandingState, Resolution, Resolver};
    use fusor_supervisor::{Limits, RunEnd, Supervisor, reconcile};
    use fusor_tools::{ToolOutput, ToolRegistry};
    use rust_decimal::Decimal;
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
        resume_with(h, true, |_| {}).await
    }

    async fn resume_with(
        h: H,
        reconcile_first: bool,
        edit: impl FnOnce(&mut Vec<fusor_store::JournalRecord>),
    ) -> H {
        resume_with_opts(h, reconcile_first, edit, Opts::default()).await
    }

    async fn resume_with_opts(
        h: H,
        reconcile_first: bool,
        edit: impl FnOnce(&mut Vec<fusor_store::JournalRecord>),
        opts: Opts,
    ) -> H {
        resume_with_queue(h, reconcile_first, edit, opts, None).await
    }

    async fn resume_with_queue(
        h: H,
        reconcile_first: bool,
        edit: impl FnOnce(&mut Vec<fusor_store::JournalRecord>),
        mut opts: Opts,
        queue: Option<fusor_supervisor::queue::QueueDeps>,
    ) -> H {
        let id = *h.lead.id();
        // Launch supplies the effective mode before the supervisor folds the
        // journal. These resumes have no flag or setting overriding the switch.
        let mode = h.sup.mode();
        let H {
            repo,
            router,
            approver,
            sup,
            inbox,
            lead,
            meter: previous,
            ..
        } = h;
        drop((sup, inbox, lead));
        until(|| repo.store.lock_session(&id).unwrap().is_some()).await;
        if reconcile_first {
            let report =
                reconcile::run(&repo.store, &repo.paths(None), &repo.repo, queue.as_ref()).await;
            assert!(report.errors.is_empty(), "{report:?}");
        }
        let lead = CreatedSession::reopen(&repo.store, &id).unwrap();
        let mut journal = repo.store.read_journal(&id).unwrap();
        edit(&mut journal);
        let (mut d, nonces, stored, meter, overlay, mut policy, cancel, clock) =
            deps(&repo, &mut opts, &router, &approver, &lead);
        let lead = d.lead.clone();
        if !journal
            .iter()
            .any(|r| matches!(r.entry, J::SessionInit { .. }))
        {
            d.harness = None;
        }
        d.base_policy.mode = mode;
        policy.mode = mode;
        // Launch has already counted the lead and its children before resume.
        meter.charge(previous.spent());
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

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_after_interrupting_a_critic_restores_the_packet_without_resending() {
        use fusor_agent::HeldProvider;
        use fusor_protocol::{LogEvent, ProviderId};

        let held = Arc::new(HeldProvider::new(vec![end(DONE_ISSUE)]).with_id(ProviderId::OpenAi));
        let h = H::new(Opts {
            critic: Some(held.clone()),
            ..Opts::default()
        })
        .await;
        drop(h.lead_session());
        h.router.sidekick("t1", writes_done("saved result"));
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        until(|| !held.requests().is_empty()).await;
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        assert!(
            h.journal()
                .iter()
                .any(|e| matches!(e, J::CriticPending { .. }))
        );
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, J::TaskResult { .. }))
        );

        let critic = critic_provider(&[DONE_ISSUE]);
        let h = resume_with_opts(
            h,
            true,
            |_| {},
            Opts {
                critic: Some(critic.clone()),
                ..Opts::default()
            },
        )
        .await;
        let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        let events = h.next_events().await.unwrap();
        let event = events
            .iter()
            .find(|e| e.text.contains("saved result"))
            .unwrap_or_else(|| panic!("{events:?}"));
        assert!(
            event.text.contains("+done") && event.text.contains("1=pass"),
            "{event:?}"
        );
        assert!(!event.text.contains("Missing timestamp"));
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review));
        let accepted = h
            .tool("TaskReview", json!({"action":"accept","task":"t1"}))
            .await;
        assert!(!accepted.is_error, "{}", accepted.content);
        h.until_state_within(1, S::Merged, 60).await;
        assert!(critic.requests().is_empty());
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert_eq!(
            log.iter()
                .filter(|r| matches!(r.event, LogEvent::CriticRequested { .. }))
                .count(),
            1
        );
    }

    // The first attempt costs four cents at the fixture price. Its retry
    // stalls in the provider until the test drops the driver or tool call.
    fn critic_held_on_retry() -> Arc<fusor_agent::HeldProvider> {
        let mut dropped = billed_pause(4).unwrap_err();
        dropped.class = fusor_protocol::ErrorClass::Dropped;
        dropped.status = None;
        Arc::new(
            fusor_agent::HeldProvider::new(vec![Err(dropped), end(DONE_ISSUE)])
                .with_id(fusor_protocol::ProviderId::OpenAi),
        )
    }

    async fn resume_crashed_review(h: H) -> (H, Arc<fusor_agent::FakeProvider>) {
        use fusor_agent::{critic_costs, critic_receipts, unfinished_critic_requests};
        use fusor_protocol::LogEvent;
        use fusor_protocol::critic::{Outcome, Work};

        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        let mut pending = unfinished_critic_requests(&log, false);
        let (missing, retry) = pending.next().unwrap();
        assert_eq!(retry.key.work, Work::Task(TaskId(1)));
        assert_eq!(retry.attempt, 2);
        assert!(pending.next().is_none());
        let known = Decimal::new(4, 2);
        let spent = h.meter.spent();
        assert_eq!(spent, h.sup.task_share_spent(TaskId(1)) + known);
        let check = |h: &H| {
            let log = h.repo.store.read_log(h.lead.id()).unwrap();
            assert_eq!(unfinished_critic_requests(&log, false).count(), 0);
            assert_eq!(critic_costs(&log).collect::<Vec<_>>(), [known]);
            assert_eq!(critic_receipts(&log).count(), 2);
            // Count raw receipts too: deduplication must not mask a second write.
            let mut receipts = log.iter().filter(|r| {
                matches!(
                    r.event, LogEvent::CriticFinished { request, .. } if request == missing
                )
            });
            assert!(matches!(
                &receipts.next().unwrap().event,
                LogEvent::CriticFinished {
                    usage: None, cost_usd: None, billing: None, closed: true,
                    outcome: Outcome::Failure(reason), ..
                } if reason == "interrupted"
            ));
            assert!(receipts.next().is_none());
            assert_eq!(h.meter.spent(), spent);
        };
        let critic = critic_provider(&[DONE_ISSUE]);
        let options = Opts {
            critic: Some(critic.clone()),
            ..Opts::default()
        };
        let h = resume_with_opts(h, true, |_| {}, options).await;
        check(&h); // Even if the lead never starts, the old claim is settled.
        let lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        assert_eq!(lead.reviews().interrupted().len(), 1);
        assert_eq!(lead.spend_usd(), known);
        check(&h);
        drop(lead);
        assert!(critic.requests().is_empty());
        (h, critic)
    }

    async fn reopen_settled_review(h: H, critic: Arc<fusor_agent::FakeProvider>) {
        use fusor_protocol::LogEvent;
        let spent = h.meter.spent();
        let opts = Opts {
            critic: Some(critic.clone()),
            ..Opts::default()
        };
        let h = resume_with_opts(h, true, |_| {}, opts).await;
        let lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        assert!(lead.reviews().interrupted().is_empty());
        assert_eq!(lead.spend_usd(), Decimal::new(4, 2));
        assert_eq!(h.meter.spent(), spent);
        assert!(critic.requests().is_empty());
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert_eq!(
            log.iter()
                .filter(|r| matches!(r.event, LogEvent::CriticFinished { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn delegated_review_crash_recovers_the_pending_packet_without_resending() {
        use fusor_protocol::LogEvent;

        // Dropping the original runtime stops its driver at the provider
        // await, without a quit, a task park or a receipt for the retry.
        let h = tokio::runtime::Runtime::new().unwrap().block_on(async {
            let held = critic_held_on_retry();
            let h = H::new(Opts {
                critic: Some(held.clone()),
                ..Opts::default()
            })
            .await;
            drop(h.lead_session());
            h.router
                .sidekick("t1", writes_done("captured before the crash"));
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &done_brief()).await.is_error);
            until(|| held.requests().len() == 2).await;
            h
        });
        assert!(
            h.journal()
                .iter()
                .any(|e| matches!(e, J::CriticPending { .. }))
        );
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, J::Parked { .. } | J::TaskResult { .. }))
        );
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert!(matches!(
            log.last().unwrap().event,
            LogEvent::CriticRequested { .. }
        ));

        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let (h, critic) = resume_crashed_review(h).await;
            let events = h.next_events().await.unwrap();
            assert!(
                events
                    .iter()
                    .any(|e| e.text.contains("captured before the crash")
                        && e.text.contains("+done")
                        && e.text.contains("1=pass")
                        && e.review.is_none()),
                "{events:?}"
            );
            assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review));
            assert!(critic.requests().is_empty());
            let log = h.repo.store.read_log(h.lead.id()).unwrap();
            assert_eq!(
                log.iter()
                    .filter(|r| matches!(r.event, LogEvent::CriticRequested { .. }))
                    .count(),
                2
            );
            reopen_settled_review(h, critic).await;
        });
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_rewraps_unseen_critic_findings_only_for_the_same_inputs() {
        use fusor_protocol::critic::Depth;

        for (critic_depth, changed) in [
            (Depth::Diff, false),
            (Depth::Diff, true),
            (Depth::Context, false),
            (Depth::Context, true),
        ] {
            let critic = critic_provider(&[DONE_ISSUE]);
            let options = || Opts {
                critic: Some(critic.clone()),
                critic_depth,
                ..Opts::default()
            };
            let h = H::new(options()).await;
            drop(h.lead_session());
            h.router.sidekick("t1", writes_done("saved result"));
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &done_brief()).await.is_error);
            // Take the queued result just before the lead records it in history.
            let old = h.next_events().await.unwrap().remove(0);
            assert!(old.review.is_some() && old.text.contains("Missing timestamp"));
            assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
            let h = resume_with_opts(
                h,
                true,
                |journal| {
                    if changed {
                        for record in journal {
                            match (&mut record.entry, critic_depth) {
                                (J::TaskClaimed { brief, .. }, Depth::Diff) => {
                                    brief.goal = "a different goal".into();
                                }
                                (J::CriticPending { result, .. }, Depth::Context) => {
                                    result.checks.clear();
                                }
                                _ => {}
                            }
                        }
                    }
                },
                options(),
            )
            .await;
            let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
            let event = h.next_events().await.unwrap().remove(0);
            assert!(event.text.contains("+done"), "{event:?}");
            assert_eq!(
                event.text.contains("Missing timestamp"),
                !changed,
                "{event:?}"
            );
            assert_eq!(event.review, if changed { None } else { old.review });
            // The person and the lead both learn that the advice is gone.
            let notice = event.critic_notice.as_deref().unwrap();
            assert_eq!(
                notice
                    == "t1 · An earlier critic review was not delivered because the work changed. This edit was not reviewed.",
                changed,
                "{notice}"
            );
            assert_eq!(event.text.matches(notice).count(), 1, "{event:?}");
            for nonce in nonces_in(&old.text) {
                assert!(!event.text.contains(&nonce));
            }
            assert_eq!(critic.requests().len(), 1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delegated_review_resume_does_not_repeat_a_complete_clean_result() {
        check_clean_resume(CleanResult::Review).await;
        check_clean_resume(CleanResult::MergeConflict).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delegated_review_resume_reports_a_decision_for_a_clean_oversized_diff() {
        check_clean_resume(CleanResult::Oversized).await;
    }

    enum CleanResult {
        Review,
        MergeConflict,
        Oversized,
    }

    async fn check_clean_resume(case: CleanResult) {
        use fusor_protocol::LogEvent;
        let critic = critic_provider(&[NO_ISSUES]);
        let options = || {
            let mut opts = Opts {
                critic: Some(critic.clone()),
                ..Opts::default()
            };
            if matches!(case, CleanResult::Oversized) {
                opts.limits.diff_max_lines = 0;
            }
            opts
        };
        let h = H::new(options()).await;
        drop(h.lead_session());
        h.router.sidekick("t1", writes_done("already delivered"));
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        let old = h.next_events().await.unwrap().remove(0);
        assert!(old.text.contains("Critic found no issues."), "{old:?}");
        assert!(old.review.is_none());
        let state = match case {
            CleanResult::Review => S::Review,
            CleanResult::MergeConflict => {
                // Advance integration with a competing addition, leaving
                // t1's attempt and reviewed head untouched.
                let name = h.sup.integration_ref();
                let tip = h.repo.harness.resolve(name).unwrap().unwrap();
                let commit = format!(
                    "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {tip}\n\
                     M 100644 inline done.txt\ndata 6\nother\n\n"
                );
                h.repo.harness.fast_import(commit.as_bytes()).unwrap();
                let out = h
                    .tool("TaskReview", json!({"action":"accept","task":"t1"}))
                    .await;
                assert!(!out.is_error, "{}", out.content);
                h.until_state_within(1, S::LeadDecision, 60).await;
                assert!(h.journal().iter().any(|e| matches!(
                    e, J::TaskMoved { task: TaskId(1), event, .. } if event == "MergeConflict"
                )));
                S::LeadDecision
            }
            CleanResult::Oversized => {
                assert!(old.text.contains("the diff is too large"), "{old:?}");
                S::LeadDecision
            }
        };
        assert_eq!(h.sup.task_state(TaskId(1)), Some(state));
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);

        let h = resume_with_opts(h, true, |_| {}, options()).await;
        let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(state));
        // No packet is due again, but Lead decision needs its own restart event.
        let events = h.next_events().await.unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        if state == S::LeadDecision {
            assert!(
                event.text.contains("needs a decision after restart"),
                "{event:?}"
            );
            assert!(
                event
                    .text
                    .contains("The task was waiting for a lead decision when it was parked."),
                "{event:?}"
            );
        } else {
            assert!(event.text.contains("kind=\"waiting\""), "{event:?}");
        }
        assert!(
            event.review.is_none() && !event.text.contains("already delivered"),
            "{event:?}"
        );
        assert_eq!(
            h.journal()
                .iter()
                .filter(|e| matches!(e, J::TaskResult { .. }))
                .count(),
            1
        );
        assert_eq!(critic.requests().len(), 1);
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert!(
            !log.iter()
                .any(|r| matches!(r.event, LogEvent::CriticSkipped { .. }))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delegated_review_restores_partial_coverage_even_without_findings() {
        let critic = critic_provider(&[NO_ISSUES]);
        let options = || Opts {
            critic: Some(critic.clone()),
            ..Opts::default()
        };
        let h = H::new(options()).await;
        drop(h.lead_session());
        h.router.sidekick("t1", writes_done("check both files"));
        let path = h.task_dir(1).join("work/restricted.txt");
        h.router
            .before("t1", 2, move || fs::write(path, "withheld\n").unwrap());
        let mut brief = done_brief();
        brief.capabilities.deny.push("Read(/restricted.txt)".into());
        let step = h.add_step("write both files").await;
        assert!(!h.start(&step, &brief).await.is_error);
        let old = h.next_events().await.unwrap().remove(0);
        let review = old.review.expect("the incomplete review needs delivery");
        assert!(old.text.contains("files or paths withheld."), "{old:?}");
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);

        let h = resume_with_opts(h, true, |_| {}, options()).await;
        let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        let event = h.next_events().await.unwrap().remove(0);
        assert_eq!(event.review, Some(review), "{event:?}");
        assert!(event.text.contains("+done"), "{event:?}");
        let (_, body) = event.text.split_once("source=\"critic-feedback\"").unwrap();
        assert!(body.contains("files or paths withheld."), "{body}");
        assert!(!body.contains("restricted.txt"));
        assert_eq!(event.critic_notice, old.critic_notice);
        for nonce in nonces_in(&old.text) {
            assert!(!event.text.contains(&nonce));
        }
        assert_eq!(critic.requests().len(), 1);
    }

    async fn read_after_resume(h: H, pointer: &str) -> ToolOutput {
        let h = reopen(h).await;
        let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        ToolRegistry::m0_default()
            .get("ReadStored")
            .unwrap()
            .call(json!({"pointer": pointer}), &h.ctx())
            .await
    }

    // A failed gate with no retries left gives the lead both pointers at takeover.
    async fn read_takeover_pointer(line: &str, source: &str, body: &str) {
        let h = H::new(Opts {
            allow: vec!["Bash(cat done.txt)".into()],
            limits: Limits {
                max_attempts: 1,
                ..Limits::default()
            },
            ..Opts::default()
        })
        .await;
        drop(h.lead_session());
        h.router
            .sidekick("t1", vec![call("r", "Report", report("did nothing"))]);
        let step = h.add_step("write done.txt").await;
        let brief = crate::common::brief(&["done.txt"], &["cat done.txt"], false);
        assert!(!h.start(&step, &brief).await.is_error);
        let events = h.next_events().await.unwrap();
        let pointer = events[0]
            .text
            .lines()
            .find(|l| l.starts_with(line))
            .and_then(|l| l.split_whitespace().last())
            .unwrap_or_else(|| panic!("{events:?}"));
        assert!(pointer.starts_with("fusor://blob/"), "{pointer}");
        let out = read_after_resume(h, pointer).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.untrusted.as_deref(), Some(source));
        assert!(out.content.starts_with("<untrusted-data "));
        assert!(out.content.contains(&format!("source=\"{source}\"")));
        assert!(out.content.contains(body), "{}", out.content);
    }

    #[tokio::test]
    async fn a_resumed_lead_can_read_a_gate_log_from_before_the_quit() {
        read_takeover_pointer("gate log ", "gate_log", "done.txt").await;
    }

    #[tokio::test]
    async fn a_resumed_lead_can_read_a_gate_log_that_never_reached_a_packet() {
        // The diff is too large for a packet, so only BlobLabelled can restore the log.
        let h = H::new(Opts {
            allow: vec!["Bash(cat done.txt)".into()],
            limits: Limits {
                diff_max_lines: 0,
                ..Limits::default()
            },
            ..Opts::default()
        })
        .await;
        drop(h.lead_session());
        h.router.sidekick("t1", writes_done("ready"));
        let step = h.add_step("write done.txt").await;
        let brief = crate::common::brief(&["done.txt"], &["cat done.txt"], false);
        assert!(!h.start(&step, &brief).await.is_error);
        let events = h.next_events().await.unwrap();
        let pointer = events[0]
            .text
            .lines()
            .find_map(|line| line.strip_prefix("gate log 1-1: "))
            .unwrap_or_else(|| panic!("{events:?}"));
        assert!(h.journal().iter().all(|e| match e {
            J::TaskResult { result, .. } => result.review.logs.is_empty(),
            J::FinalGates { logs, .. } => logs.is_empty(),
            _ => true,
        }));
        let out = read_after_resume(h, pointer).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.untrusted.as_deref(), Some("gate_log"));
        assert!(out.content.contains("source=\"gate_log\""));
        assert!(out.content.contains("done\n"), "{}", out.content);
    }

    #[tokio::test]
    async fn a_resumed_lead_can_read_a_sidekick_transcript_from_before_the_quit() {
        read_takeover_pointer("transcript of sidekick ", "transcript", "did nothing").await;
    }

    #[tokio::test]
    async fn a_resumed_session_still_cannot_read_another_sessions_blob() {
        let h = H::new(Opts::default()).await;
        let other = h.repo.lead(true, false);
        let store = &h.repo.store;
        let blob = store.put_blob(other.lock(), b"private").unwrap();
        store
            .journal_append(
                other.lock(),
                &J::FinalGates {
                    tip: h
                        .repo
                        .harness
                        .resolve(h.sup.integration_ref())
                        .unwrap()
                        .unwrap(),
                    passed: true,
                    checks: Default::default(),
                    logs: vec![blob.clone()],
                },
            )
            .unwrap();
        // Identical bytes in this session's private store and a pasted pointer
        // must not grant the other session's permission to read them.
        assert_eq!(store.put_blob(h.lead.lock(), b"private").unwrap(), blob);
        h.sup.record_human_message(&format!("gate log 1-1: {blob}"));
        let out = read_after_resume(h, &blob.to_string()).await;
        assert!(
            out.is_error && out.content.contains("not a pointer"),
            "{}",
            out.content
        );
    }

    fn claim(h: &H, n: u32) {
        claim_on(h, n, n, 100);
    }

    fn claim_on(h: &H, n: u32, step: u32, cents: u32) {
        claim_in(h, n, step, cents, None);
    }

    fn claim_in(h: &H, n: u32, step: u32, cents: u32, role: Option<ClaimedRole>) {
        let task = TaskId(n);
        let mut brief = done_brief();
        brief.budget.usd_cents = cents;
        append(
            h,
            J::TaskClaimed {
                role,
                task,
                envelope: TaskEnvelope {
                    task_id: task,
                    base_sha: h.repo.harness.resolve(h.sup.integration_ref()).unwrap(),
                    plan_ref: PlanRef {
                        step: StepId(step),
                        version: 1,
                    },
                },
                brief,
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
                elapsed: None,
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
    async fn an_unsettled_merge_intent_is_not_enqueued_again() {
        let h = H::new(Opts::default()).await;
        let tip = h
            .repo
            .harness
            .resolve(h.sup.integration_ref())
            .unwrap()
            .unwrap();
        for n in [1, 3] {
            claim(&h, n);
            moved(&h, n, S::Review, S::MergeQueue, "Accept");
            append(
                &h,
                J::MergeIntent {
                    task: TaskId(n),
                    tip_before: tip.clone(),
                    commit: tip.clone(),
                    patch_id: "pending".into(),
                },
            );
        }
        // An advance that failed twice already left the queue. Its pending
        // decision can still come back without retrying the merge.
        moved(&h, 3, S::MergeQueue, S::MergeQueue, "MergeFlaky");
        moved(&h, 3, S::MergeQueue, S::LeadDecision, "MergeFlaky");
        // A later entry with no intent must still run. Neither synthetic task
        // has a capture, so any merge attempt will send it to LeadDecision.
        claim(&h, 2);
        moved(&h, 2, S::Review, S::MergeQueue, "Accept");
        let mut left = Vec::new();
        let h = resume_with(h, true, |j| left = reconcile::recoverable_tasks(j)).await;
        // The journal alone tells which of them the lead can still act on.
        assert_eq!(left, [TaskId(2), TaskId(3)]);
        assert_eq!(h.sup.unfinished(), left);
        h.until_state_within(2, S::LeadDecision, 60).await;
        assert_eq!(h.sup.task_rows()[0].state, S::MergeQueue);
        assert_eq!(h.sup.task_state(TaskId(3)), Some(S::LeadDecision));
        let report = tokio::time::timeout(Duration::from_secs(5), h.sup.end_run(RunEnd::Quit))
            .await
            .unwrap();
        assert_eq!(report.queued, [TaskId(1)]);
    }

    #[tokio::test]
    async fn a_resume_keeps_the_role_of_a_claim() {
        let h = H::new(Opts::default()).await;
        let role = ClaimedRole {
            name: "docs".into(),
            source: "/work/.claude/agents/docs.md".into(),
            version: "v1".into(),
            model: Some(fusor_protocol::ModelRef {
                provider: fusor_protocol::ProviderId::Anthropic,
                model: "claude-test".into(),
            }),
        };
        claim_in(&h, 1, 1, 100, Some(role.clone()));
        claim(&h, 2);
        for n in [1, 2] {
            moved(&h, n, S::Queued, S::Review, "Delivered");
        }
        let h = reopen(h).await;
        assert_eq!(h.sup.task_role(TaskId(1)), Some(role));
        assert_eq!(h.sup.task_role(TaskId(2)), None);
        assert_eq!(h.sup.task_role(TaskId(3)), None);
    }

    #[tokio::test]
    async fn a_task_reconcile_left_running_is_not_restarted() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::Queued, S::Running, "SlotFree");
        claim(&h, 2);
        moved(&h, 2, S::Queued, S::Running, "SlotFree");
        moved(&h, 2, S::Running, S::Waiting, "ProviderLimit");
        // Reconcile failed before it could orphan either task.
        let (mut all, mut left) = (Vec::new(), Vec::new());
        let h = resume_with(h, false, |j| {
            all = reconcile::unfinished_tasks(j);
            left = reconcile::recoverable_tasks(j);
        })
        .await;
        assert_eq!(all, [TaskId(1), TaskId(2)]);
        assert_eq!((left, h.sup.unfinished()), (vec![], vec![]));
        assert!(restarts(&h).is_empty());
        assert_eq!(
            h.sup
                .task_rows()
                .iter()
                .map(|r| r.state)
                .collect::<Vec<_>>(),
            [S::Running, S::Waiting]
        );
        tokio::task::yield_now().await;
        assert!(!h.sup.task_holds_slot(TaskId(1)));
        assert!(h.router.sidekick_requests("t1").is_empty());
        let out = h
            .tool(
                "Delegate",
                json!({"action":"cancel","task":"t1","reason":"stop"}),
            )
            .await;
        assert!(out.is_error, "{}", out.content);
        assert!(h.sup.end_run(RunEnd::Quit).await.parked.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_journal_with_a_sidekick_changed_move_is_replayed() {
        use fusor_protocol::{CacheIntent, Effort, ErrorClass, ModelRef, ProviderId};
        use fusor_provider::ProviderError;

        let h = H::new(Opts::default()).await;
        h.sup
            .set_limit_wait_for_tests(Some(Box::new(|_| Box::pin(std::future::pending()))));
        let fails = |class| {
            Err(ProviderError {
                class,
                status: None,
                message: "scripted".into(),
                usage: None,
            })
        };
        // Each first attempt uses its "once more". The new one is paused in its turn.
        for (n, class) in [
            (1, ErrorClass::RateLimited { retry_after: None }),
            (2, ErrorClass::RetiredModel),
        ] {
            let mut script = vec![end("no report"), fails(class)];
            script.push(fails(ErrorClass::CreditsExhausted));
            script.extend(writes_done("ready"));
            h.router.sidekick(&format!("t{n}"), script);
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &done_brief()).await.is_error);
            until(|| h.sup.task_rows()[n - 1].paused.is_some()).await;
        }
        let haiku = ModelRef {
            provider: ProviderId::Anthropic,
            model: HAIKU.into(),
        };
        h.sup
            .change_sidekick(fusor_supervisor::SidekickChange {
                model: haiku.clone(),
                lead: haiku.clone(),
                provider: None,
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                fusion: None,
                profile: None,
                confirmed: true,
            })
            .unwrap();
        let again = Some(ErrorClass::CreditsExhausted);
        until(|| h.sup.task_rows().iter().all(|r| r.paused == again)).await;
        until(|| (1..=2).all(|n| !h.sup.task_holds_slot(TaskId(n)))).await;
        let spent: Vec<_> = h.sup.task_rows().iter().map(|r| r.spent).collect();

        let h = reopen(h).await;
        // The new attempt had its "once more" again, so the restart does not go to the lead.
        assert_eq!(
            restarts(&h),
            [(S::Parked, S::Running), (S::Parked, S::Running)]
        );
        let rows = h.sup.task_rows();
        assert!(rows.iter().zip(&spent).all(|(r, s)| r.spent >= *s));
        for n in [1, 2] {
            h.until_state_within(n, S::Review, 60).await;
        }
        let mut models = Vec::new();
        for (id, meta) in h.repo.store.sessions().unwrap().sessions {
            if let Some(parent) = meta.parent {
                assert_eq!(parent.attempt, 1, "{id}");
                models.push(meta.model);
            }
        }
        // Two sessions on the launch's model and one on Haiku for each, then the resume's.
        assert_eq!(models.len(), 8);
        assert_eq!(models.iter().filter(|m| **m == haiku).count(), 2);
    }

    #[tokio::test]
    async fn a_restart_into_lead_decision_tells_the_lead() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::Queued, S::Running, "SlotFree");
        moved(&h, 1, S::Running, S::Running, "Crashed");
        let h = reopen(h).await;
        assert_eq!(restarts(&h), [(S::Parked, S::LeadDecision)]);
        let events = h.inbox.at_safe_point().await.events;
        assert!(
            events.iter().any(|e| e
                .text
                .contains(r#"kind="task" task="t1" state="lead_decision" status="failed""#)),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn one_failed_restart_does_not_stop_the_others() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        // Missing the move into Waiting, so there is no state to return to.
        moved(&h, 1, S::Waiting, S::Parked, "Orphaned");
        claim(&h, 2);
        moved(&h, 2, S::Running, S::Review, "GatesPassed");
        let h = reopen(h).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Parked));
        let reason = h.sup.parked_reason(TaskId(1)).unwrap();
        assert!(reason.contains("saved state"), "{reason}");
        assert_eq!(restarts(&h), [(S::Parked, S::Review)]);
        assert_eq!(h.sup.task_state(TaskId(2)), Some(S::Review));
    }

    #[tokio::test]
    async fn a_first_snapshot_interrupted_after_progress_leaves_the_plan_resumable() {
        let h = H::new(Opts::production()).await;
        let step = h.add_step("write done.txt").await;
        // The process exited during the walk, before a base or a task existed.
        append(
            &h,
            J::SnapshotProgress {
                entries: 1,
                bytes_read: 6,
            },
        );

        let h = reopen(h).await;
        assert!(h.sup.task_rows().is_empty());
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, J::SessionInit { .. }))
        );
        h.router.sidekick("t1", writes_done("ready"));
        let out = h.start(&step, &done_brief()).await;
        assert!(!out.is_error, "{}", out.content);
        h.next_events().await.unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review));
    }

    #[tokio::test]
    async fn journal_fold_restores_task_states() {
        let h = H::new(Opts::default()).await;
        h.add_step("one").await;
        h.add_step("two").await;
        // A routing override is advisory: the fold passes over it.
        append(
            &h,
            J::RouterOverride {
                step: StepId(1),
                advice: "the brief names src/auth/login.rs".into(),
                reason: "a mechanical rename".into(),
            },
        );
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

    #[tokio::test]
    async fn task_rows_keep_the_last_child_model_until_a_new_attempt_starts() {
        use fusor_agent::FakeProvider;
        use fusor_protocol::{ModelRef, ProviderId};

        let original = ModelRef {
            provider: ProviderId::OpenAi,
            model: LUNA.into(),
        };
        let provider = FakeProvider::new(patches_done("ready")).with_id(original.provider);
        let h = H::new(Opts {
            sidekick_model: Some(original.clone()),
            providers: vec![Arc::new(provider)],
            ..Opts::default()
        })
        .await;
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.until_state_within(1, S::Review, 60).await;

        // Reopening configures the default Anthropic model. The task is still
        // under review for the work its OpenAI sidekick performed.
        let h = reopen(h).await;
        assert_eq!(h.sup.task_rows()[0].model, original);
        h.router.sidekick("t1", vec![pause()]);
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"reject","task":"t1","hints":["try again"]}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        until(|| h.sup.task_rows()[0].paused.is_some()).await;
        assert_eq!(h.router.sidekick_requests("t1")[0].model, model().model);
        assert_eq!(h.sup.task_rows()[0].model, model());
    }

    #[tokio::test]
    async fn a_restarted_task_keeps_its_named_skills() {
        let opts = || Opts {
            skills: true,
            allow: vec!["Bash(test -f done.txt)".into(), "Skill".into()],
            ..Opts::default()
        };
        let text = "Check links.\nBody of links.";
        let repo = Repo::with(&[(".claude/skills/links/SKILL.md", text)]);
        let h = H::try_new(repo, opts()).await.unwrap();
        h.router.sidekick("t1", vec![pause()]);
        let step = h.add_step("make done.txt").await;
        let mut b = done_brief();
        b.skills = vec!["links".into()];
        let out = h.start(&step, &b).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);

        let mut script = vec![call("k1", "Skill", json!({"name": "links"}))];
        script.extend(writes_done("finished"));
        h.router.sidekick("t1", script);
        let h = resume_with_opts(h, true, |_| {}, opts()).await;
        h.until_state_within(1, S::Review, 60).await;
        let requests = h.router.sidekick_requests("t1");
        let sent = |n: usize| format!("{:?}", requests[n]);
        assert!(sent(0).contains("links: Check links."));
        assert_eq!(sent(1).matches("Body of links.").count(), 1);
    }

    /// What each request of the lead logged as its prefix.
    fn prefixes(h: &H) -> Vec<fusor_protocol::BlobRef> {
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        log.into_iter()
            .filter_map(|r| match r.event {
                fusor_protocol::LogEvent::ModelTurn { request, .. } => Some(request.prefix),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_resume_keeps_the_prefix_whatever_became_of_the_skills() {
        const NESTED: &str = "web/.claude/skills/links/SKILL.md";
        const ROOT: &str = ".claude/skills/links/SKILL.md";
        for (file, change) in [
            (NESTED, "none"),
            (ROOT, "none"),
            (ROOT, "edited"),
            (ROOT, "removed"),
            (ROOT, "off"),
        ] {
            let opts = || Opts {
                skills: true,
                ..Opts::default()
            };
            let repo = Repo::with(&[(file, "Check links.\nBody."), ("web/a.txt", "a\n")]);
            let h = H::try_new(repo, opts()).await.unwrap();
            let fake = h.router.lead_script(vec![
                call("r1", "Read", json!({"file_path": "web/a.txt"})),
                end("read"),
            ]);
            h.run_lead("read it").await;
            let first = format!("{:?}", fake.requests()[0].tools);
            let offered = file == ROOT;
            assert_eq!(first.contains("\"skills\""), offered);
            // A lead whose tools do not have the field hears of it with the new skill.
            let hint = "A task's brief can name the new ones in `skills`.";
            let second = format!("{:?}", fake.requests()[1].messages);
            assert_eq!(second.contains(hint), !offered, "{second}");

            let live = h.repo.user.join(file);
            match change {
                "edited" => fs::write(&live, "Other links.\nBody.").unwrap(),
                "removed" => fs::remove_file(&live).unwrap(),
                "off" => fs::write(
                    h.repo.fusor.join("settings.json"),
                    r#"{"skills":{"links":{"enabled":false}}}"#,
                )
                .unwrap(),
                _ => {}
            }
            // The second resume finds the choice in what the first one logged.
            let mut h = h;
            for _ in 0..2 {
                h = resume_with_opts(h, true, |_| {}, opts()).await;
                h.router.lead_script(vec![end("again")]);
                let mut lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
                lead.run("again".into(), h.cancel.clone()).await;
            }
            let sent = prefixes(&h);
            assert_eq!(sent.len(), 4);
            assert!(
                sent.iter().all(|p| *p == sent[0]),
                "{file} {change}: {sent:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_restarted_task_says_which_skill_is_gone() {
        let opts = || Opts {
            skills: true,
            allow: vec!["Bash(test -f done.txt)".into(), "Skill".into()],
            ..Opts::default()
        };
        let text = "Check links.\nBody of links.";
        let repo = Repo::with(&[(".claude/skills/links/SKILL.md", text)]);
        let h = H::try_new(repo, opts()).await.unwrap();
        h.router.sidekick("t1", vec![pause()]);
        let step = h.add_step("make done.txt").await;
        let mut b = done_brief();
        b.skills = vec!["links".into()];
        assert!(!h.start(&step, &b).await.is_error);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        fs::write(
            h.repo.fusor.join("settings.json"),
            r#"{"skills":{"links":{"enabled":false}}}"#,
        )
        .unwrap();

        h.router.sidekick("t1", writes_done("finished"));
        let h = resume_with_opts(h, true, |_| {}, opts()).await;
        h.until_state_within(1, S::Review, 60).await;
        let first = format!("{:?}", h.router.sidekick_requests("t1")[0].messages);
        assert!(
            first.contains("it is turned off") && first.contains("in your report"),
            "{first}"
        );
        assert!(!first.contains("<skills>"));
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
    async fn a_raised_budget_survives_resume() {
        let h = running().await;
        moved(&h, 1, S::Running, S::LeadDecision, "BudgetEnded");
        let h = reopen(h).await;
        h.inbox.at_safe_point().await;
        h.router.sidekick("t1", vec![pause()]);
        let out = h
            .tool(
                "TaskReview",
                json!({"action": "raise_budget", "task": "t1"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        append(
            &h,
            J::StepSpend {
                step: StepId(1),
                usd: Decimal::ONE,
            },
        );
        h.router.sidekick("t1", writes_done("finished"));
        let h = resume_with(h, true, |journal| {
            // Both the original dollar and the original 600 s have been spent.
            for r in journal.iter_mut().rev() {
                if let J::TaskMoved {
                    from: S::Running,
                    elapsed,
                    ..
                } = &mut r.entry
                {
                    *elapsed = Some(Duration::from_secs(610));
                    break;
                }
            }
        })
        .await;
        assert_eq!(h.sup.task_rows()[0].spent, Decimal::ONE);
        assert_eq!(elapsed(&h).await, 610);
        let events = h.next_events().await.unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
        assert_eq!(h.router.sidekick_requests("t1").len(), 2);
    }

    #[tokio::test]
    async fn a_split_childs_share_survives_resume() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::LeadDecision, S::Cancelled, "Split");
        claim_on(&h, 2, 1, 50);
        claim_on(&h, 3, 1, 50);
        moved(&h, 2, S::LeadDecision, S::Cancelled, "Rebrief");
        claim_on(&h, 4, 1, 85);
        moved(&h, 3, S::Gates, S::Review, "GatesPassed");
        moved(&h, 4, S::Gates, S::Review, "GatesPassed");
        let h = reopen(h).await;
        for n in [2, 3] {
            assert_eq!(h.sup.task_budget(TaskId(n)), Some(Decimal::new(50, 2)));
        }
        assert_eq!(
            h.sup.task_budget(TaskId(4)),
            None,
            "a rebrief has no separate share"
        );
    }

    #[tokio::test]
    async fn task_rows_count_only_each_split_tasks_tokens_before_and_after_resume() {
        let h = H::new(Opts::default()).await;
        let blocked = call(
            "r",
            "Report",
            json!({"claimed_status":"blocked","findings":[],"open_questions":["split?"],"notes":"too big"}),
        );
        h.router.sidekick("t1", vec![blocked]);
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        assert!(h.next_events().await.is_some());
        h.router.sidekick("t2", writes_done("first half"));
        let mut second = writes_done("other half");
        let usage = &mut second[0].as_mut().unwrap().usage;
        usage.input = 200;
        usage.output = 20;
        h.router.sidekick("t3", second);
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"split","task":"t1","briefs":[done_brief(), done_brief()]}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        for n in [2, 3] {
            h.until_state_within(n, S::Review, 60).await;
        }
        let check = |h: &H| {
            let rows = h.sup.task_rows();
            assert_eq!(rows.len(), 3);
            for row in rows {
                let usage = row.usage.unwrap();
                let n = u64::from(row.id.0);
                assert_eq!((usage.input, usage.output), (100 * n, 10 * n));
                assert_eq!(row.spent, Decimal::new(45, 4));
            }
        };
        check(&h);
        check(&reopen(h).await);
    }

    fn billed_pause(
        cents: u64,
    ) -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
        let mut error = pause().unwrap_err();
        // The fixture charges $5 per million input tokens.
        error.usage = Some(Usage {
            input: cents * 2_000,
            ..Usage::default()
        });
        Err(error)
    }

    #[tokio::test]
    async fn a_split_childs_spend_counts_against_its_share_after_resume() {
        let h = H::new(Opts::default()).await;
        let mut blocked = call(
            "r",
            "Report",
            json!({"claimed_status":"blocked", "findings":[], "open_questions":["split?"], "notes":"too big"}),
        )
        .unwrap();
        blocked.usage = Usage::default();
        h.router.sidekick("t1", vec![Ok(blocked)]);
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        assert!(h.next_events().await.is_some());
        h.router.sidekick("t2", vec![billed_pause(30)]);
        h.router.sidekick("t3", vec![billed_pause(10)]);
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"split", "task":"t1", "briefs":[done_brief(), done_brief()]}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        until(|| {
            h.sup
                .task_rows()
                .iter()
                .filter(|r| r.paused.is_some())
                .count()
                == 2
        })
        .await;
        assert_eq!(h.meter.spent(), Decimal::new(40, 2));
        h.sup.end_run(RunEnd::Quit).await;

        // Both children get a 20-cent turn. Only t2 has used its full 50 cents.
        for task in ["t2", "t3"] {
            let mut read = call("read", "Read", json!({"file_path":"README.md"})).unwrap();
            read.usage = Usage {
                input: 40_000,
                ..Usage::default()
            };
            h.router.sidekick(task, vec![Ok(read), pause()]);
        }
        let h = reopen(h).await;
        assert_eq!(h.meter.spent(), Decimal::new(40, 2));
        assert_eq!(h.sup.task_rows()[0].spent, Decimal::new(40, 2));
        until(|| {
            h.sup
                .task_rows()
                .iter()
                .skip(1)
                .all(|r| r.paused.is_some() || r.state == S::LeadDecision)
        })
        .await;
        assert_eq!(h.router.sidekick_requests("t2").len(), 1);
        assert_eq!(h.sup.task_state(TaskId(2)), Some(S::LeadDecision));
        assert_eq!(h.router.sidekick_requests("t3").len(), 2);
        assert_eq!(h.meter.spent(), Decimal::new(80, 2));
    }

    #[tokio::test]
    async fn spend_from_a_run_that_crashed_before_its_step_spend_is_restored() {
        let h = H::new(Opts::default()).await;
        // The missing Report starts a second sidekick session on the same task.
        h.router
            .sidekick("t1", vec![end("no report"), billed_pause(30)]);
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        assert!(h.next_events().await.is_some());
        let paid = h.meter.spent();
        assert_eq!(paid, Decimal::new(30075, 5));
        let h = resume_with(h, true, |journal| {
            // Keep the first cumulative checkpoint and both child logs.
            let last = journal
                .iter()
                .rposition(|r| matches!(r.entry, J::StepSpend { .. }))
                .unwrap();
            journal.remove(last);
        })
        .await;
        assert_eq!(h.sup.task_rows()[0].spent, paid);
        assert_eq!(h.meter.spent(), paid);
    }

    // The live run and reconcile can both write process records. The last
    // live entry is seven seconds in, and all recovery writes are hours later.
    async fn overnight(h: H, reconcile_first: bool) -> H {
        let last = h.journal().len();
        append(
            &h,
            J::ProcessLeftover {
                task: None,
                pid: 42,
                cmd: "test".into(),
                marked: true,
            },
        );
        resume_with(h, reconcile_first, |journal| {
            let start = journal[last].ts - time::SignedDuration::hours(12);
            for r in &mut journal[..last] {
                r.ts = start;
            }
            journal[last].ts = start + time::SignedDuration::seconds(7);
        })
        .await
    }

    async fn elapsed(h: &H) -> u64 {
        let status = h
            .tool("Delegate", json!({"action": "status", "task": "t1"}))
            .await;
        let rows: serde_json::Value = serde_json::from_str(&status.content).unwrap();
        rows[0]["elapsed_s"].as_u64().unwrap()
    }

    #[tokio::test]
    async fn time_while_closed_is_not_charged_to_a_task_clock() {
        let h = running().await;
        h.router.sidekick("t1", vec![pause()]);
        let h = overnight(h, true).await;
        assert_eq!(restarts(&h), [(S::Parked, S::Running)]);
        assert_eq!(elapsed(&h).await, 7);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Running));
    }

    #[tokio::test]
    async fn time_while_closed_is_not_charged_to_a_takeover_clock() {
        let h = H::new(Opts::default()).await;
        // Reconcile orphans t1 first. Its move and park are already after the gap.
        claim(&h, 1);
        moved(&h, 1, S::Gates, S::Review, "GatesPassed");
        claim(&h, 2);
        moved(&h, 2, S::LeadDecision, S::Takeover, "TakeOver");
        let h = overnight(h, true).await;
        h.clock.sleep(Duration::from_secs(592)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(2)), Some(S::Takeover));
        h.clock.sleep(Duration::from_secs(1)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(2)), Some(S::Abandoned));
    }

    #[tokio::test]
    async fn a_crash_during_takeover_review_excludes_the_wait_from_the_clock() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::LeadDecision, S::Takeover, "TakeOver");
        append(
            &h,
            J::TakeoverReview {
                step: StepId(1),
                elapsed: Duration::from_secs(594),
                paused: true,
            },
        );
        let h = overnight(h, true).await;
        h.clock.sleep(Duration::from_secs(5)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        h.clock.sleep(Duration::from_secs(1)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Abandoned));
    }

    #[tokio::test]
    async fn an_open_clock_stops_at_the_last_session_record() {
        let h = H::new(Opts::default()).await;
        // Only t1 was parked. Its status exposes the step clock shared with
        // the sibling that reconcile could not settle.
        claim_on(&h, 1, 1, 50);
        moved(&h, 1, S::Review, S::Parked, "Orphaned");
        claim_on(&h, 2, 1, 50);
        moved(&h, 2, S::Running, S::Gates, "ReportDone");
        let h = overnight(h, false).await;
        assert!(h.sup.unreconciled(TaskId(2)));
        assert_eq!(elapsed(&h).await, 7);
    }

    #[tokio::test]
    async fn completed_gates_restore_the_measured_step_time() {
        let h = H::new(Opts::default()).await;
        let clock = h.clock.clone();
        h.sup.set_before_capture(Box::new(move |_| {
            let clock = clock.clone();
            Box::pin(async move { clock.sleep(Duration::from_secs(31)).await })
        }));
        h.router.sidekick("t1", writes_done("ready"));
        let step = h.add_step("write a file").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.until_state_within(1, S::Review, 60).await;
        assert_eq!(elapsed(&h).await, 31);
        let h = reopen(h).await;
        assert_eq!(elapsed(&h).await, 31);
    }

    #[tokio::test]
    async fn quitting_preserves_measured_takeover_time() {
        let h = H::new(Opts::default()).await;
        claim(&h, 1);
        moved(&h, 1, S::LeadDecision, S::Takeover, "TakeOver");
        let h = reopen(h).await;
        h.clock.sleep(Duration::from_secs(40)).await;
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        let h = reopen(h).await;
        h.clock.sleep(Duration::from_secs(560)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Abandoned));
    }

    async fn edited_takeover(h: &H) -> std::path::PathBuf {
        h.router.sidekick("t1", vec![call("r", "Report", json!({
            "claimed_status":"blocked", "findings":[], "open_questions":["when?"], "notes":"stuck"
        }))]);
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.next_events().await.unwrap();
        let take = h
            .tool("TaskReview", json!({"action":"take_over","task":"t1"}))
            .await;
        assert!(!take.is_error, "{}", take.content);
        let file = h.task_dir(1).join("work/done.txt");
        fs::write(&file, "done\n").unwrap();
        file
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_removes_only_stranded_takeover_previews_in_this_session() {
        let h = H::new(Opts::default()).await;
        drop(h.lead_session());
        edited_takeover(&h).await;
        // A kill after capture can leave a pin even before the first
        // CriticRequested record. Recovery must also work with review off.
        let repo = h.repo.harness.clone();
        let commit = repo.resolve(h.sup.integration_ref()).unwrap().unwrap();
        let captures = format!("refs/fusor/capture/{}/t1", h.lead_id());
        let preview = format!("{captures}/preview-0123456789abcdef");
        let keep = [
            format!("{captures}/1"),
            format!("{captures}/preview-0123456789abcdef-extra"),
            "refs/fusor/capture/another-session/t1/preview-0123456789abcdef".to_owned(),
        ];
        repo.pin(&preview, &commit).unwrap();
        let companion = fusor_git::fusorignore::filtered_pin(&preview);
        repo.pin(&companion, &commit).unwrap();
        for name in &keep {
            repo.pin(name, &commit).unwrap();
        }
        let h = reopen(h).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        assert!(repo.resolve(&preview).unwrap().is_none());
        assert!(repo.resolve(&companion).unwrap().is_none());
        for name in &keep {
            assert_eq!(
                repo.resolve(name).unwrap().as_ref(),
                Some(&commit),
                "{name}"
            );
        }
    }

    /// Keep the lead's log through the last matching record, as if Fusor had
    /// stopped there.
    fn stop_log_after(h: &H, matching: impl Fn(&serde_json::Value) -> bool) {
        let path = h.repo.store.log_path(h.lead.id());
        let log = fs::read_to_string(&path).unwrap();
        let rows: Vec<_> = log.lines().collect();
        let last = rows
            .iter()
            .rposition(|row| {
                matching(&serde_json::from_str::<serde_json::Value>(row).unwrap()["event"])
            })
            .unwrap();
        assert!(last + 1 < rows.len());
        fs::write(path, rows[..=last].join("\n") + "\n").unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_landing_dates_the_checks_before_it_live_and_after_resume() {
        let critic = critic_provider(&[NO_ISSUES, NO_ISSUES, NO_ISSUES]);
        let options = || Opts {
            critic: Some(critic.clone()),
            critic_depth: fusor_protocol::critic::Depth::Context,
            ..Opts::default()
        };
        let h = H::new(options()).await;
        h.router.sidekick("t1", writes_done("done"));
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.next_events().await.unwrap();
        let accept = json!({"action":"accept","task":"t1"});
        assert!(!h.tool("TaskReview", accept).await.is_error);
        h.until_state_within(1, S::Merged, 90).await;
        until(|| h.sup.merging_for_tests().is_none()).await;
        // The merge lands in the project after the first call.
        h.router.lead_script(vec![
            call("early", "Bash", json!({"command":"test -f done.txt"})),
            call("late", "Bash", json!({"command":"test -s done.txt"})),
            end("checked"),
        ]);
        h.run_lead("Check the work").await;
        assert_eq!(h.sup.landings().list()[0].state, LandingState::Landed);
        let check = |sent: String| {
            let (early, late) = sent.split_once("/commands/2").unwrap();
            let label = "This result predates later edits.";
            assert!(early.contains("exit 1") && early.contains(label), "{sent}");
            assert!(late.contains("exit 0") && !late.contains(label), "{sent}");
        };
        assert_eq!(critic.requests().len(), 2);
        check(request_text(&critic.requests()[1]));

        h.sup.end_run(RunEnd::Quit).await;
        stop_log_after(&h, |event| {
            event["type"] == "tool_result" && event["id"] == "early"
        });
        let h = resume_with_opts(h, true, |_| {}, options()).await;
        h.router.lead_script(vec![
            call("late", "Bash", json!({"command":"test -s done.txt"})),
            end("checked"),
            end("checked"),
        ]);
        let mut lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        lead.run(
            "continue".into(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(critic.requests().len(), 3);
        check(request_text(&critic.requests()[2]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn undelivered_context_advice_survives_a_resume_that_has_no_output() {
        // The finding cites a line of output. An empty report still has to
        // tell the lead that the output it covered was cut.
        let finding = r#"{"findings":[{"path":"/commands/1","line":2,"severity":"major","problem":"Missing timestamp"}]}"#;
        let cut = "/commands/1 output was cut by the tool.";
        let restored = "t1 · Critic feedback restored.";
        let partial =
            "Critic review covered only part of the changes. The lead will check the rest.";
        let dropped = "t1 · An earlier critic review was not delivered because the work changed. This takeover was not reviewed.";
        let both = format!("{restored} {partial}");
        let partial = format!("t1 · {partial}");
        let missing = "Missing timestamp";
        for (reply, file, text, advice, changed, notice) in [
            (finding, "README.md", "hello", missing, false, restored),
            (finding, "README.md", "hello", missing, true, dropped),
            (finding, "long.txt", "a row", cut, false, &*both),
            (NO_ISSUES, "long.txt", "a row", cut, false, &*partial),
            // A clean report had nothing left to deliver.
            (NO_ISSUES, "README.md", "hello", dropped, true, ""),
        ] {
            let critic = critic_provider(&[reply]);
            let options = || Opts {
                critic: Some(critic.clone()),
                critic_depth: fusor_protocol::critic::Depth::Context,
                ..Opts::default()
            };
            let h = H::new(options()).await;
            fs::write(h.repo.user.join("long.txt"), "a row\n".repeat(10_000)).unwrap();
            h.router.sidekick(
                "t1",
                vec![call(
                    "r",
                    "Report",
                    json!({
                        "claimed_status":"blocked", "findings":[],
                        "open_questions":["when?"], "notes":"stuck"
                    }),
                )],
            );
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &done_brief()).await.is_error);
            h.next_events().await.unwrap();
            let dir = h.task_dir(1).join("work");
            let finish = || {
                call(
                    "finish",
                    "TaskReview",
                    json!({"action":"finish_takeover","task":"t1"}),
                )
            };
            let skip = || call("skip", "TaskReview", json!({"action":"skip_critic"}));
            h.router.lead_script(vec![
                call(
                    "take",
                    "TaskReview",
                    json!({"action":"take_over","task":"t1"}),
                ),
                call(
                    "show",
                    "Bash",
                    json!({"command":format!("cat {}/{file}", dir.display())}),
                ),
                finish(),
                skip(),
                end("waiting"),
                end("later"),
            ]);
            h.run_lead("inspect the task").await;
            assert_eq!(critic.requests().len(), 1);
            assert!(request_text(&critic.requests()[0]).contains(&format!("2 {text}")));
            assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
            stop_log_after(&h, |event| event["type"] == "critic_finished");
            let h = resume_with_opts(h, true, |_| {}, options()).await;
            if changed {
                fs::write(dir.join("done.txt"), "done\n").unwrap();
            }
            let lead = h
                .router
                .lead_script(vec![finish(), skip(), end("working"), end("done")]);
            let mut deps = h.lead_deps(None);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            deps.live = Some(tx);
            let mut session = Session::resume(deps, lead_cfg()).unwrap();
            session
                .run(
                    "finish the task".into(),
                    tokio_util::sync::CancellationToken::new(),
                )
                .await;
            assert_eq!(critic.requests().len(), 1);
            let sent = request_text(lead.requests().last().unwrap());
            assert_eq!(sent.contains(advice), !changed, "{sent}");
            // The person sees what the lead is told, once.
            let shown: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|event| match event {
                    fusor_agent::LiveEvent::CriticNotice(line) if line.starts_with("t1") => {
                        Some(line)
                    }
                    _ => None,
                })
                .collect();
            let expected: Vec<_> = Some(notice).filter(|s| !s.is_empty()).into_iter().collect();
            assert_eq!(shown, expected);
            assert!(
                notice.is_empty() || sent.matches(notice).count() == 1,
                "{sent}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mid_takeover_resume_keeps_commands_and_statuses_but_never_replays_output() {
        for (plain, missing) in [(false, false), (true, false), (true, true)] {
            let critic = critic_provider(&[NO_ISSUES]);
            let options = || Opts {
                critic: Some(critic.clone()),
                critic_depth: fusor_protocol::critic::Depth::Context,
                ..Opts::default()
            };
            let h = if plain {
                H::folder(options(), false).await
            } else {
                H::new(options()).await
            };
            let private = "task_private";
            fs::write(h.repo.user.join("restricted.txt"), private).unwrap();
            h.router.sidekick("t1", vec![call("r", "Report", json!({
                "claimed_status":"blocked", "findings":[], "open_questions":["when?"], "notes":"stuck"
            }))]);
            let mut brief = done_brief();
            brief.capabilities.deny.push("Read(/restricted.txt)".into());
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &brief).await.is_error);
            h.next_events().await.unwrap();
            let dir = h.task_dir(1).join("work");
            let skip = || call("skip", "TaskReview", json!({"action":"skip_critic"}));
            let first = h.router.lead_script(vec![
                call(
                    "take",
                    "TaskReview",
                    json!({"action":"take_over","task":"t1"}),
                ),
                call(
                    "read",
                    "Bash",
                    json!({"command":format!("cat {}/restricted.txt",dir.display())}),
                ),
                call(
                    "show",
                    "Bash",
                    json!({"command":format!("cat {}/README.md",dir.display())}),
                ),
                call(
                    "fail",
                    "Bash",
                    json!({"command":format!("cd {} && exit 17",dir.display())}),
                ),
                skip(),
                end("waiting"),
                end("later"),
            ]);
            h.run_lead("inspect the task").await;
            let log = request_text(first.requests().last().unwrap());
            assert!(
                log.contains(private) && log.contains("hello") && log.contains("exit code: 17")
            );
            assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
            assert!(critic.requests().is_empty());
            assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
            if missing {
                let path = h.repo.store.log_path(h.lead.id());
                let log = fs::read_to_string(&path).unwrap();
                let record = r#""type":"critic_call","id":"show""#;
                let kept = log.replace(record, r#""type":"critic_call","id":"another""#);
                assert_ne!(kept, log);
                fs::write(path, kept).unwrap();
            }
            let h = resume_with_opts(h, true, |_| {}, options()).await;
            assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
            h.router.lead_script(vec![
                call(
                    "repeat",
                    "Bash",
                    json!({"command":format!("cd {} && true again",dir.display())}),
                ),
                call(
                    "finish",
                    "TaskReview",
                    json!({"action":"finish_takeover","task":"t1"}),
                ),
                skip(),
                end("working"),
                end("done"),
            ]);
            let mut lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
            lead.run(
                "finish the task".into(),
                tokio_util::sync::CancellationToken::new(),
            )
            .await;
            let sent = only_request(&h, &critic, "after the finish");
            for required in [
                "/commands/1",
                "/commands/2",
                "exit 0",
                "exit 17",
                "Output withheld",
            ] {
                assert!(sent.contains(required), "{required}: {sent}");
            }
            let notice = "Commands run before this resume are not included.";
            assert_eq!(sent.contains(notice), missing, "{sent}");
            assert_eq!(sent.contains("README.md"), !missing, "{sent}");
            assert!(sent.contains("cat [withheld]"), "{sent}");
            assert_eq!(sent.contains("/commands/4"), !missing, "{sent}");
            for forbidden in [private, "hello", "restricted.txt"] {
                assert!(!sent.contains(forbidden), "{sent}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_takeover_check_still_predates_a_later_edit_after_resume() {
        let critic = critic_provider(&[NO_ISSUES]);
        let options = || Opts {
            critic: Some(critic.clone()),
            critic_depth: fusor_protocol::critic::Depth::Context,
            ..Opts::default()
        };
        let h = H::new(options()).await;
        h.router.sidekick(
            "t1",
            vec![call(
                "r",
                "Report",
                json!({
                    "claimed_status":"blocked", "findings":[],
                    "open_questions":["when?"], "notes":"stuck"
                }),
            )],
        );
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.next_events().await.unwrap();
        let dir = h.task_dir(1).join("work");
        let skip = || call("skip", "TaskReview", json!({"action":"skip_critic"}));
        let run = |id: &str, exit: u8| {
            let command = format!("cd {} && exit {exit}", dir.display());
            call(id, "Bash", json!({"command":command}))
        };
        h.router.lead_script(vec![
            call(
                "take",
                "TaskReview",
                json!({"action":"take_over","task":"t1"}),
            ),
            run("early", 17),
            call(
                "edit",
                "Write",
                json!({"file_path":dir.join("done.txt"),"content":"done\n"}),
            ),
            run("late", 18),
            // Nothing in this line can be matched to the checkout.
            call(
                "unreadable",
                "Bash",
                json!({"command":format!("cd {} && diff <(true) <(true)", dir.display())}),
            ),
            skip(),
            end("waiting"),
            end("later"),
        ]);
        h.run_lead("inspect the task").await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        let h = resume_with_opts(h, true, |_| {}, options()).await;
        h.router.lead_script(vec![
            call(
                "finish",
                "TaskReview",
                json!({"action":"finish_takeover","task":"t1"}),
            ),
            skip(),
            end("working"),
            end("done"),
        ]);
        let mut lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        lead.run(
            "finish the task".into(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        let sent = only_request(&h, &critic, "after the finish");
        let (early, late) = sent.split_once("/commands/2").unwrap();
        let label = "This result predates later edits.";
        assert!(early.contains("exit 17") && early.contains(label), "{sent}");
        assert!(late.contains("exit 18") && !late.contains(label), "{sent}");
        assert!(
            sent.contains("Some commands could not be matched to this task"),
            "{sent}"
        );
        assert!(!sent.contains("before this resume"), "{sent}");
    }

    fn context_options(critic: &Arc<fusor_agent::FakeProvider>) -> Opts {
        Opts {
            critic: Some(critic.clone()),
            critic_depth: fusor_protocol::critic::Depth::Context,
            ..Opts::default()
        }
    }

    /// Start a task whose sidekick needs the lead.
    async fn blocked_edit(h: &H, task: &str) {
        let blocked = json!({
            "claimed_status":"blocked", "findings":[], "open_questions":["when?"], "notes":"stuck"
        });
        h.router.sidekick(task, vec![call("r", "Report", blocked)]);
        let step = h.add_step("write done.txt").await;
        assert!(!h.start(&step, &done_brief()).await.is_error);
        h.next_events().await.unwrap();
    }

    type Turn = Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>;

    /// Finish the takeover of a task, after one more check if there is one.
    fn finish_script(task: &str, check: Option<Turn>) -> Vec<Turn> {
        let mut script: Vec<_> = check.into_iter().collect();
        script.extend([
            call(
                "finish",
                "TaskReview",
                json!({"action":"finish_takeover","task":task}),
            ),
            call("skip", "TaskReview", json!({"action":"skip_critic"})),
            end("working"),
            end("done"),
        ]);
        script
    }

    /// What the critic was sent, when it was asked once. A failure shows what the lead was
    /// told, which holds the critic's notices, and the end of the journal.
    fn only_request(h: &H, critic: &fusor_agent::FakeProvider, what: &str) -> String {
        let requests = critic.requests();
        if let [sent] = &requests[..] {
            return request_text(sent);
        }
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        let journal = h.repo.store.read_journal(h.lead.id()).unwrap();
        let tail =
            |mut lines: Vec<String>| lines.split_off(lines.len().saturating_sub(20)).join("\n");
        panic!(
            "{what}: the critic got {} requests\n--- log\n{}\n--- journal\n{}",
            requests.len(),
            tail(log.iter().map(|r| format!("{:?}", r.event)).collect()),
            tail(journal.iter().map(|r| format!("{:?}", r.entry)).collect()),
        );
    }

    async fn go_on(mut lead: Session) {
        lead.run(
            "finish the task".into(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_interrupted_takeover_command_is_reviewed_live_and_after_a_resume() {
        use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint, TurnInterrupt, TurnOutcome};
        use tokio_util::sync::CancellationToken;

        struct Continue;
        #[async_trait::async_trait]
        impl Inbox for Continue {
            async fn at_safe_point(&self) -> SafePoint {
                SafePoint::default()
            }
            async fn wait(&self, why: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
                (why == Pause::Interrupted).then(|| vec![LeadEvent::human("finish the task")])
            }
        }
        for resumed in [false, true] {
            let critic = critic_provider(&[NO_ISSUES]);
            let h = H::new(context_options(&critic)).await;
            blocked_edit(&h, "t1").await;
            let dir = h.task_dir(1).join("work");
            let run = |id: &str, command: &str| {
                let command = format!("cd {} && {command}", dir.display());
                call(id, "Bash", json!({"command":command}))
            };
            let take = json!({"action":"take_over","task":"t1"});
            assert!(!h.tool("TaskReview", take).await.is_error);
            let mut script = vec![
                run("early", "exit 17"),
                run("edit", "echo partial > done.txt && sleep 60"),
            ];
            let mut rest = finish_script("t1", Some(run("late", "exit 18")));
            if !resumed {
                script.append(&mut rest);
            }
            h.router.lead_script(script);
            let (cancel, interrupt) = (CancellationToken::new(), Arc::new(TurnInterrupt::new()));
            let mut deps = h.lead_deps(None);
            deps.interrupt = Some(interrupt.clone());
            deps.inbox = Some(Arc::new(Continue));
            let mut lead = Session::new(deps, lead_cfg()).unwrap();
            let written = dir.join("done.txt");
            let (outcome, ()) =
                tokio::join!(lead.run("work on it".into(), cancel.clone()), async {
                    until(|| fs::read(&written).is_ok_and(|t| !t.is_empty())).await;
                    if resumed {
                        cancel.cancel();
                    } else {
                        interrupt.fire();
                    }
                });
            drop(lead);
            assert_eq!(outcome == TurnOutcome::Interrupted, resumed, "{outcome:?}");
            let h = if resumed {
                assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
                let h = resume_with_opts(h, true, |_| {}, context_options(&critic)).await;
                h.router.lead_script(rest);
                go_on(Session::resume(h.lead_deps(None), lead_cfg()).unwrap()).await;
                h
            } else {
                h
            };
            let sent = only_request(&h, &critic, &format!("resumed: {resumed}"));
            assert!(sent.contains("+partial"), "{sent}");
            let (early, rest) = sent.split_once("/commands/2").unwrap();
            let (edit, late) = rest.split_once("/commands/3").unwrap();
            let label = "This result predates later edits.";
            assert!(early.contains("exit 17") && early.contains(label), "{sent}");
            assert!(
                edit.contains("sleep 60") && edit.contains("interrupted"),
                "{sent}"
            );
            assert!(late.contains("exit 18"), "{sent}");
            assert!(!rest.contains(label), "{sent}");
            assert!(!sent.contains("are not included"), "{sent}");
        }
    }

    /// The person cancels the turn instead of answering.
    struct Cancels(tokio_util::sync::CancellationToken);

    #[async_trait::async_trait]
    impl fusor_agent::Approver for Cancels {
        async fn ask(&self, _: fusor_agent::ApprovalRequest) -> fusor_agent::Answered {
            self.0.cancel();
            std::future::pending().await
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_cancelled_at_its_prompt_is_not_missing_after_a_resume() {
        let critic = critic_provider(&[NO_ISSUES]);
        let h = H::new(context_options(&critic)).await;
        blocked_edit(&h, "t1").await;
        let take = json!({"action":"take_over","task":"t1"});
        assert!(!h.tool("TaskReview", take).await.is_error);
        let command = "curl https://example.invalid/never";
        h.router
            .lead_script(vec![call("asked", "Bash", json!({"command":command}))]);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut deps = h.lead_deps(None);
        deps.policy.mode = fusor_policy::PermissionMode::Default;
        deps.policy.unattended = false;
        deps.approver = Arc::new(Cancels(cancel.clone()));
        let mut lead = Session::new(deps, lead_cfg()).unwrap();
        let outcome = lead.run("work on it".into(), cancel).await;
        assert_eq!(outcome, fusor_agent::TurnOutcome::Interrupted);
        drop(lead);
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert!(log.iter().any(|r| matches!(
            &r.event,
            fusor_protocol::LogEvent::ToolCall {
                decision: fusor_protocol::Decision::Ask { .. },
                ..
            }
        )));
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        let h = resume_with_opts(h, true, |_| {}, context_options(&critic)).await;
        fs::write(h.task_dir(1).join("work/done.txt"), "done\n").unwrap();
        h.router.lead_script(finish_script("t1", None));
        go_on(Session::resume(h.lead_deps(None), lead_cfg()).unwrap()).await;
        let sent = only_request(&h, &critic, "after the finish");
        assert!(sent.contains("+done"), "{sent}");
        assert!(!sent.contains("are not included"), "{sent}");
        assert!(!sent.contains("example.invalid"), "{sent}");
    }

    /// Whatever the machine does between two checks, the live session and a resume agree
    /// on which of them belong to the takeover.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_takeover_keeps_its_checks_until_it_ends_live_and_after_a_resume() {
        use fusor_supervisor::machine::Event as E;

        let both: &[&str] = &["exit 17", "exit 18"];
        let cases: [(&[E], S, &[&str]); 12] = [
            // Suspended, then back in the same takeover.
            (&[E::RunLimit, E::UserAnswered], S::Takeover, both),
            (&[E::ProviderLimit, E::LimitLifted], S::Takeover, both),
            (
                &[E::ProviderLimit, E::RunLimit, E::UserAnswered],
                S::Takeover,
                both,
            ),
            // Its gates sent it back.
            (&[E::TakeoverDone, E::TakeoverGatesFail], S::Takeover, both),
            (&[E::TakeoverDone, E::TakeoverGatesInfra], S::Takeover, both),
            (
                &[
                    E::TakeoverDone,
                    E::RunLimit,
                    E::UserAnswered,
                    E::TakeoverGatesFail,
                ],
                S::Takeover,
                both,
            ),
            // Still suspended when the session ends.
            (&[E::RunLimit], S::Parked, &["exit 17"]),
            (&[E::ProviderLimit], S::Waiting, &["exit 17"]),
            // It ended. A later takeover of the task starts afresh.
            (
                &[
                    E::TakeoverDone,
                    E::TakeoverGatesPass,
                    E::MergeConflict,
                    E::TakeOver,
                ],
                S::Takeover,
                &["exit 18"],
            ),
            (&[E::TakeoverCannot], S::Abandoned, &[]),
            (&[E::Cancel], S::Cancelled, &[]),
            (&[E::RunLimit, E::UserCancelled], S::Cancelled, &[]),
        ];
        let checked = cases.into_iter().map(|(moves, state, kept)| async move {
            for resumed in [false, true] {
                let what = format!("{moves:?}, resumed: {resumed}");
                let critic = critic_provider(&[NO_ISSUES]);
                let h = H::new(context_options(&critic)).await;
                blocked_edit(&h, "t1").await;
                let take = json!({"action":"take_over","task":"t1"});
                assert!(!h.tool("TaskReview", take).await.is_error);
                let dir = h.task_dir(1).join("work");
                let run = |exit: u8| {
                    let command = format!("cd {} && exit {exit}", dir.display());
                    call(&format!("run{exit}"), "Bash", json!({"command":command}))
                };
                let (sup, seen) = (h.sup.clone(), what.clone());
                h.router.before("lead", 2, move || {
                    assert_eq!(sup.move_for_tests(TaskId(1), moves), Some(state), "{seen}");
                });
                let mut script = vec![run(17)];
                if state == S::Takeover {
                    script.push(run(18));
                }
                if state == S::Takeover && !resumed {
                    script.extend(finish_script("t1", None));
                } else {
                    script.extend([
                        call("skip", "TaskReview", json!({"action":"skip_critic"})),
                        end("waiting"),
                        end("later"),
                    ]);
                }
                h.router.lead_script(script);
                let mut lead = h.lead_session();
                lead.run("check it".into(), Default::default()).await;
                let (h, mut lead) = if resumed {
                    drop(lead);
                    h.sup.end_run(RunEnd::Quit).await;
                    let h = resume_with_opts(h, true, |_| {}, context_options(&critic)).await;
                    let lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
                    (h, lead)
                } else {
                    (h, lead)
                };
                if resumed || state != S::Takeover {
                    let (commands, gaps) = lead.reviews().takeover_commands(TaskId(1));
                    assert_eq!(commands.len(), kept.len(), "{what}");
                    assert!(!gaps.unmatched && !gaps.before_resume, "{what}");
                }
                if resumed && h.sup.task_state(TaskId(1)) == Some(S::Takeover) {
                    h.router.lead_script(finish_script("t1", None));
                    lead.run("finish the task".into(), Default::default()).await;
                } else if state != S::Takeover {
                    continue;
                }
                let sent = only_request(&h, &critic, &what);
                for exit in both {
                    assert_eq!(sent.contains(exit), kept.contains(exit), "{what}: {sent}");
                }
            }
        });
        futures::future::join_all(checked).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_landing_in_the_project_does_not_date_the_checks_of_a_takeover() {
        for resumed in [false, true] {
            let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
            let h = H::new(context_options(&critic)).await;
            blocked_edit(&h, "t1").await;
            h.router.sidekick("t2", writes_done("done"));
            let step = h.add_step("write done.txt").await;
            assert!(!h.start(&step, &done_brief()).await.is_error);
            h.next_events().await.unwrap();
            let accept = json!({"action":"accept","task":"t2"});
            assert!(!h.tool("TaskReview", accept).await.is_error);
            h.until_state_within(2, S::Merged, 90).await;
            until(|| h.sup.merging_for_tests().is_none()).await;
            let take = json!({"action":"take_over","task":"t1"});
            assert!(!h.tool("TaskReview", take).await.is_error);
            let dir = h.task_dir(1).join("work");
            let run = |id: &str, exit: u8| {
                let command = format!("cd {} && exit {exit}", dir.display());
                call(id, "Bash", json!({"command":command}))
            };
            // The merge lands in the project after the first call.
            let mut script = vec![run("early", 17), run("late", 18)];
            if resumed {
                script.extend([
                    call("skip", "TaskReview", json!({"action":"skip_critic"})),
                    end("waiting"),
                    end("later"),
                ]);
            } else {
                script.extend(finish_script("t1", None));
            }
            h.router.lead_script(script);
            h.run_lead("check the task").await;
            assert_eq!(h.sup.landings().list()[0].state, LandingState::Landed);
            let marks: Vec<_> = h
                .repo
                .store
                .read_log(h.lead.id())
                .unwrap()
                .into_iter()
                .filter_map(|r| match r.event {
                    fusor_protocol::LogEvent::CriticCall {
                        call: fusor_protocol::critic::Call::Command(ran),
                        ..
                    } => Some(ran.landed),
                    _ => None,
                })
                .collect();
            assert_ne!(marks[0], marks[1]);
            let _h = if resumed {
                assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
                let h = resume_with_opts(h, true, |_| {}, context_options(&critic)).await;
                h.router.lead_script(finish_script("t1", None));
                go_on(Session::resume(h.lead_deps(None), lead_cfg()).unwrap()).await;
                h
            } else {
                h
            };
            // The first request reviewed t2.
            assert_eq!(critic.requests().len(), 2);
            let sent = request_text(&critic.requests()[1]);
            assert!(
                sent.contains("exit 17") && sent.contains("exit 18"),
                "{sent}"
            );
            assert!(!sent.contains("predates later edits"), "{sent}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_never_resends_an_in_flight_takeover_critic_attempt() {
        let held = critic_held_on_retry();
        let h = H::new(Opts {
            critic: Some(held.clone()),
            ..Opts::default()
        })
        .await;
        drop(h.lead_session());
        edited_takeover(&h).await;
        let finish = json!({"action":"finish_takeover","task":"t1"});
        // Hold the call through the retry, then drop it without a receipt.
        let mut call = Box::pin(h.tool("TaskReview", finish.clone()));
        tokio::select! {
            _ = held.wait_for(1) => (),
            out = &mut call => panic!("unexpected finish: {out:?}"),
        }
        let refs = h.preview_refs(1);
        assert_eq!(refs.len(), 1);
        drop(call);
        assert!(h.preview_refs(1).is_empty());
        // A killed process never ran Drop. Restore its exact ref and log state.
        let (name, head) = &refs[0];
        h.repo.harness.pin(name, head).unwrap();
        let (h, critic) = resume_crashed_review(h).await;
        assert!(h.preview_refs(1).is_empty());
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        assert_eq!(h.sup.takeover_spent(TaskId(1)), Some(Decimal::ZERO));
        let out = h.tool("TaskReview", finish).await;
        assert!(out.content.contains("takeover_gates"), "{out:?}");
        h.until_state_within(1, S::Merged, 60).await;
        assert!(critic.requests().is_empty());
        reopen_settled_review(h, critic).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_rewraps_undelivered_takeover_critic_findings_only_for_the_same_capture() {
        for changed in [false, true] {
            let critic = critic_provider(&[DONE_ISSUE]);
            let options = || Opts {
                critic: Some(critic.clone()),
                ..Opts::default()
            };
            let h = H::new(options()).await;
            drop(h.lead_session());
            let file = edited_takeover(&h).await;
            let finish = json!({"action":"finish_takeover","task":"t1"});
            // The tool produced feedback, but the lead never flushed it to history.
            let original = h.tool("TaskReview", finish.clone()).await;
            assert!(original.content.contains("Missing timestamp"));
            assert!(h.preview_refs(1).is_empty());
            // With no worker or gates running, collect the preview in the
            // fixture's private bare repo. Reopening must not read its SHA.
            let revision = h
                .repo
                .store
                .read_log(h.lead.id())
                .unwrap()
                .into_iter()
                .find_map(|r| match r.event {
                    fusor_protocol::LogEvent::CriticRequested { request } => request.revision,
                    _ => None,
                })
                .unwrap();
            let commit = format!("{revision}^{{commit}}");
            assert!(h.repo.harness.resolve(&commit).unwrap().is_some());
            crate::common::git(
                &h.repo.home,
                h.repo.harness.path(),
                &["gc", "-q", "--prune=now"],
            );
            assert!(h.repo.harness.resolve(&commit).unwrap().is_none());
            let old = nonces_in(&original.content);
            assert_eq!(old.len(), 1);
            let h = resume_with_opts(h, true, |_| {}, options()).await;
            let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
            if changed {
                fs::write(file, "done at noon\n").unwrap();
            }
            let out = h.tool("TaskReview", finish).await;
            assert!(!out.is_error, "{out:?}");
            assert!(h.preview_refs(1).is_empty());
            assert_eq!(critic.requests().len(), 1);
            assert_eq!(
                out.content.contains("Missing timestamp"),
                !changed,
                "{out:?}"
            );
            let log = h.repo.store.read_log(h.lead.id()).unwrap();
            let dropped = log.iter().any(|r| {
                matches!(&r.event, fusor_protocol::LogEvent::CriticSkipped { reason, .. }
                    if reason == "The work changed.")
            });
            assert_eq!(dropped, changed);
            if changed {
                assert!(out.content.contains("takeover_gates"), "{out:?}");
                h.until_state_within(1, S::Merged, 60).await;
            } else {
                assert_eq!(out.untrusted.as_deref(), Some("critic-feedback"));
                assert_eq!(nonces_in(&out.content).len(), 1);
                assert!(!out.content.contains(&old[0]));
                assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_keeps_a_delivered_takeover_review_and_allows_only_the_marked_fix() {
        use fusor_protocol::{ContentBlock, LogEvent};

        let critic = critic_provider(&[DONE_ISSUE, NO_ISSUES]);
        let options = || Opts {
            critic: Some(critic.clone()),
            critic_rounds: 2,
            ..Opts::default()
        };
        let finish = json!({"action":"finish_takeover","task":"t1"});
        let h = H::new(Opts {
            lead: vec![
                call("finish", "TaskReview", finish.clone()),
                end("I need to check this."),
                end("Continue later."),
            ],
            ..options()
        })
        .await;
        let mut lead = h.lead_session();
        let file = edited_takeover(&h).await;
        lead.run(
            "finish the takeover".into(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(
            lead.spend_usd(),
            h.meter.spent() - h.sup.task_share_spent(TaskId(1))
        );
        drop(lead);
        assert_eq!(critic.requests().len(), 1);
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        let requests = h.router.lead.requests();
        assert!(requests[1].messages.last().unwrap().content.iter().any(
            |b| matches!(b, ContentBlock::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "finish" && content.contains("Missing timestamp"))
        ));
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);

        let h = resume_with_opts(h, true, |_| {}, options()).await;
        let _lead = Session::resume(h.lead_deps(None), lead_cfg()).unwrap();
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        assert_eq!(critic.requests().len(), 1);
        fs::write(file, "done at noon\n").unwrap();
        let fixed = h
            .tool(
                "TaskReview",
                json!({"action":"fixed","task":"t1","findings":[1]}),
            )
            .await;
        assert!(!fixed.is_error, "{}", fixed.content);
        let out = h.tool("TaskReview", finish).await;
        assert!(out.content.contains("takeover_gates"), "{}", out.content);
        h.until_state_within(1, S::Merged, 60).await;
        let requests = critic.requests();
        assert_eq!(requests.len(), 2);
        assert!(request_text(&requests[1]).contains("done at noon"));
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        let rounds: Vec<_> = log
            .iter()
            .filter_map(|record| match &record.event {
                LogEvent::CriticRequested { request } => Some(request.key.round),
                _ => None,
            })
            .collect();
        assert_eq!(rounds, [1, 2]);
    }

    #[tokio::test]
    async fn step_and_takeover_clocks_continue_after_resume() {
        let h = H::new(Opts {
            lead: vec![end("done")],
            ..Opts::default()
        })
        .await;
        claim(&h, 1);
        moved(&h, 1, S::Queued, S::Running, "SlotFree");
        moved(&h, 1, S::Running, S::Gates, "ReportDone");
        moved(&h, 1, S::Gates, S::LeadDecision, "GatesFailed");
        moved(&h, 1, S::LeadDecision, S::Takeover, "TakeOver");
        h.run_lead("finish").await;
        let paid = h.meter.spent();
        assert!(paid > Decimal::ZERO);
        moved(&h, 1, S::Takeover, S::TakeoverGates, "TakeoverDone");
        moved(&h, 1, S::TakeoverGates, S::Takeover, "TakeoverGatesFail");
        // The last five seconds of work need evidence from the old run.
        let last = h.journal().len();
        h.sup.human_message("continue").unwrap();
        let h = resume_with(h, true, |journal| {
            // Legacy journal. The lead's logged turn falls inside the takeover. The
            // step ran for 90 s, then waited 20 s. Takeover used 590 of 600 s.
            journal.retain(|r| !matches!(r.entry, J::ReconcileStarted));
            let end = journal[last].ts;
            for r in &mut journal[last + 1..] {
                r.ts += time::SignedDuration::hours(12);
            }
            for r in &mut journal[..last] {
                if let J::TaskMoved { to, event, .. } = &r.entry {
                    let ago = match to {
                        S::Running => 700,
                        S::Gates => 640,
                        S::LeadDecision => 610,
                        S::Takeover if event == "TakeOver" => 590,
                        S::TakeoverGates => 15,
                        S::Takeover => 5,
                        _ => unreachable!(),
                    };
                    r.ts = end - time::SignedDuration::seconds(ago);
                }
            }
        })
        .await;
        assert_eq!(elapsed(&h).await, 90);
        assert_eq!(h.sup.takeover_spent(TaskId(1)), Some(paid));
        h.clock.sleep(Duration::from_secs(9)).await;
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        h.clock.sleep(Duration::from_secs(1)).await;
        let events = h.inbox.at_safe_point().await.events;
        assert_eq!(
            h.sup.task_state(TaskId(1)),
            Some(S::Abandoned),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn an_excluded_file_retires_a_parked_folder_copy_before_any_restart() {
        let h = H::folder(Opts::default(), false).await;
        h.router.sidekick("t1", vec![pause()]);
        let step = h.add_step("make done.txt").await;
        let out = h.start(&step, &done_brief()).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(h.next_events().await.is_some());
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        fs::write(h.repo.user.join(".gitignore"), "README.md\n").unwrap();
        h.router.sidekick("t1", vec![pause()]);
        let h = reopen(h).await;
        assert!(restarts(&h).is_empty());
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Parked));
        assert!(h.sup.unreconciled(TaskId(1)));
        assert!(h.router.sidekick_requests("t1").is_empty());
        // The next private task is free to use the safe tree.
        h.router.sidekick("t2", writes_done("new copy"));
        let step = h.add_step("different change").await;
        let out = h.start(&step, &done_brief()).await;
        assert!(!out.is_error, "{}", out.content);
        h.until_state_within(2, S::Review, 60).await;
        assert!(!h.task_dir(2).join("work/README.md").exists());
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
    async fn a_restarted_task_runs_under_the_restored_mode() {
        let h = running().await;
        h.sup.set_mode(PermissionMode::Plan);
        assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
        h.router.sidekick(
            "t1",
            vec![
                call(
                    "w",
                    "Write",
                    json!({"file_path": "done.txt", "content": "done"}),
                ),
                pause(),
            ],
        );
        let h = reopen(h).await;
        assert_eq!(restarts(&h), [(S::Parked, S::Running)]);
        assert!(h.next_events().await.is_some());
        // The sidekick's own tool result exercises worker_policy_on for the
        // restored claim, which was originally admitted under Default.
        let requests = h.router.sidekick_requests("t1");
        assert_eq!(requests.len(), 2);
        assert!(request_text(&requests[1]).contains("plan mode does not change files"));
        assert!(!h.task_dir(1).join("work/done.txt").exists());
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
        resume_held(H::new(Opts::default()).await).await;
    }

    #[tokio::test]
    async fn a_folder_hold_survives_resume_and_uses_its_original_history() {
        resume_held(H::folder(Opts::default(), false).await).await;
    }

    async fn resume_held(h: H) {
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
        let mut left = Vec::new();
        let h = resume_with(h, true, |j| left = reconcile::recoverable_tasks(j)).await;
        assert_eq!(
            (left, h.sup.unfinished()),
            (vec![TaskId(1)], vec![TaskId(1)])
        );
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Parked));
        assert_eq!(h.sup.task_saved_state(TaskId(1)), Some(S::Running));
        assert_eq!(h.sup.parked_reason(TaskId(1)).as_deref(), Some("run_limit"));
        assert!(restarts(&h).is_empty());
        assert_eq!(h.sup.end_run(RunEnd::Done).await.parked, [TaskId(1)]);
    }

    #[tokio::test]
    async fn incomplete_live_delivery_is_withdrawn_once_on_resume() {
        // A crash in older builds could leave the journal ending immediately
        // after CitationsChecked, or after its metadata but before TaskResult.
        for with_sources in [false, true] {
            let h = H::new(Opts {
                lazy_copy: true,
                ..Opts::default()
            })
            .await;
            h.add_step("check the file").await;
            let mut brief = crate::common::brief(&[], &[], false);
            brief.kind = fusor_protocol::task::TaskKind::Query;
            let task = TaskId(1);
            append(
                &h,
                J::TaskClaimed {
                    role: None,
                    task,
                    brief,
                    envelope: TaskEnvelope {
                        task_id: task,
                        base_sha: None,
                        plan_ref: PlanRef {
                            step: StepId(1),
                            version: 1,
                        },
                    },
                },
            );
            moved(&h, 1, S::Queued, S::Running, "SlotFree");
            moved(&h, 1, S::Running, S::CitationCheck, "ReportDone");
            moved(&h, 1, S::CitationCheck, S::Delivered, "CitationsChecked");
            if with_sources {
                append(
                    &h,
                    J::ScoutChecked {
                        task,
                        sources: vec![],
                        dropped: 1,
                        withdrawn: false,
                    },
                );
            }
            let mut h = h;
            for _ in 0..2 {
                h = resume_with(h, false, |_| {}).await;
                assert_eq!(h.sup.task_state(task), Some(S::Cancelled));
                assert!(h.router.sidekick_requests("t1").is_empty());
                let journal = h.journal();
                assert_eq!(
                    journal
                        .iter()
                        .filter(|e| matches!(
                            e,
                            J::ScoutChecked {
                                withdrawn: true,
                                ..
                            }
                        ))
                        .count(),
                    1,
                    "{journal:?}"
                );
                assert!(!journal.iter().any(|e| matches!(e, J::TaskResult { .. })));
                assert!(!h.sup.run_report().needs_you());
            }
        }
    }

    async fn delivered_scout() -> H {
        let h = H::new(Opts {
            lazy_copy: true,
            ..Opts::default()
        })
        .await;
        let step = h.add_step("read the file").await;
        let mut brief = crate::common::brief(&[], &[], false);
        brief.kind = fusor_protocol::task::TaskKind::Query;
        h.router
            .sidekick("t1", vec![call("r", "Report", report("unfinished report"))]);
        assert!(!h.start(&step, &brief).await.is_error);
        assert!(
            h.next_events().await.unwrap()[0]
                .text
                .contains("unfinished report")
        );

        h
    }

    #[tokio::test]
    async fn interrupted_scout_retraction_does_not_replay_its_findings() {
        let h = delivered_scout().await;
        append(
            &h,
            J::Plan {
                entry: fusor_protocol::plan::PlanEntry::Retract {
                    step: StepId(1),
                    reason: "withdrawn".into(),
                },
            },
        );
        let h = resume_with(h, false, |_| {}).await;
        assert!(h.journal().iter().any(|e| matches!(
            e,
            J::ScoutChecked {
                withdrawn: true,
                ..
            }
        )));
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    }

    #[tokio::test]
    async fn interrupted_scout_cannot_publish_its_uncommitted_notes_during_compaction() {
        let h = delivered_scout().await;
        let mut result = h
            .journal()
            .into_iter()
            .find_map(|e| match e {
                J::TaskResult { result, .. } => Some(result),
                _ => None,
            })
            .unwrap();
        let mut q = crate::common::brief(&[], &[], false);
        q.kind = fusor_protocol::task::TaskKind::Query;
        let step = h.add_step("read again").await;
        let release = Arc::new(Notify::new());
        let go = release.clone();
        h.sup
            .set_before_delivery(Box::new(move |_| Box::pin(go.clone().notified_owned())));
        h.router
            .sidekick("t2", vec![call("r", "Report", report("pending"))]);
        assert!(!h.start(&step, &q).await.is_error);
        h.until_state_within(2, S::CitationCheck, 30).await;
        // A concurrent journal reader sees a report but the state snapshot
        // has not seen its final move.
        result.task_id = TaskId(2);
        result.plan_ref = PlanRef {
            step: StepId(2),
            version: 2,
        };
        result.report.notes = "pending scout notes".into();
        append(
            &h,
            J::TaskResult {
                task: TaskId(2),
                result,
            },
        );
        let summary = serde_json::to_string(&h.sup.compactor().reinject().unwrap()).unwrap();
        h.sup.cancel_tasks().await;
        release.notify_one();
        assert!(summary.contains("unfinished report"));
        assert!(!summary.contains("pending scout notes"));
    }

    #[tokio::test]
    async fn a_live_report_cut_before_its_delivery_marker_is_never_replayed() {
        let h = delivered_scout().await;
        // Simulate a crash after TaskResult was durable but the final move was not.
        let journal = h
            .repo
            .store
            .log_path(h.lead.id())
            .with_file_name("journal.jsonl");
        let records = h.journal();
        let result = records
            .iter()
            .position(|e| matches!(e, J::TaskResult { .. }))
            .unwrap();
        assert!(matches!(
            records[result + 1],
            J::TaskMoved {
                from: S::CitationCheck,
                to: S::Delivered,
                ..
            }
        ));
        let bytes = fs::read(&journal).unwrap();
        let cut = bytes
            .split_inclusive(|&b| b == b'\n')
            .take(result + 1)
            .map(<[u8]>::len)
            .sum::<usize>();
        fs::OpenOptions::new()
            .write(true)
            .open(journal)
            .unwrap()
            .set_len(cut as u64)
            .unwrap();
        let h = resume_with(h, false, |_| {}).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Cancelled));
        let pending = h.inbox.at_safe_point().await.events;
        assert!(pending.iter().any(|e| e.text.contains("withdrawn")));
        assert!(!pending.iter().any(|e| e.text.contains("unfinished report")));
        let summary = serde_json::to_string(&h.sup.compactor().reinject().unwrap()).unwrap();
        assert!(!summary.contains("unfinished report"));
        assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    }

    #[tokio::test]
    async fn resumed_scout_result_is_dated_and_a_live_command_is_not_replayed() {
        let h = H::new(Opts {
            lazy_copy: true,
            ..Opts::default()
        })
        .await;
        let step = h.add_step("check the live file").await;
        let mut q = crate::common::brief(&[], &[], false);
        q.kind = fusor_protocol::task::TaskKind::Query;
        let mut r = report("current line");
        r["findings"] = json!([{"path":"t1a1e1","start_line":1,"end_line":1,"quote":"hello"}]);
        h.router.sidekick(
            "t1",
            vec![
                call("b", "Bash", json!({"command":"cat README.md"})),
                call("r", "Report", r),
            ],
        );
        assert!(!h.start(&step, &q).await.is_error);
        let event = &h.next_events().await.unwrap()[0].text;
        let first = h
            .journal()
            .into_iter()
            .find_map(|e| match e {
                J::ScoutChecked { sources, .. } => Some(sources),
                _ => None,
            })
            .unwrap();
        assert!(event.contains(&first[0].time.rfc3339_seconds()));
        assert!(event.contains("1 checked live"));
        fs::write(h.repo.user.join("README.md"), "changed").unwrap();
        let h = resume_with(h, false, |_| {}).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Delivered));
        assert_eq!(h.router.sidekick_requests("t1").len(), 2);
        assert_eq!(h.repo.store.sessions().unwrap().sessions.len(), 2);
        assert!(!h.repo.tasks.exists());
        assert!(
            h.journal()
                .iter()
                .any(|e| matches!(e,J::ScoutChecked{sources,..} if sources==&first))
        );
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
        assert!(!h.private_query(&s, &b).await.is_error);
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

    #[tokio::test]
    async fn a_resumed_lead_can_read_a_stored_result_header_from_before_the_quit() {
        let h = H::new(Opts::default()).await;
        drop(h.lead_session());
        let mut header = String::from("<fusor_event kind=\"task\" task=\"t1\">\nchecks:");
        for n in 1..=100 {
            header.push_str(&format!(" {n}=ok"));
        }
        header.push_str("\n</fusor_event>");
        let event = fusor_supervisor::events::build(
            &header,
            TaskId(1),
            vec![],
            &h.nonces,
            512,
            h.sup.as_ref(),
        );
        let pointer = event
            .split_once("are stored at ")
            .and_then(|(_, rest)| rest.split_once(';'))
            .unwrap_or_else(|| panic!("{event}"))
            .0;
        let out = read_after_resume(h, pointer).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.untrusted, None);
        assert!(out.content.contains("2\tchecks: 1=ok"));
        assert!(out.content.contains("100=ok"));
    }
}
